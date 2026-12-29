import { createHash } from "node:crypto";
import { createServer, type IncomingMessage, type ServerResponse } from "node:http";
import { StreamableHTTPServerTransport } from "@modelcontextprotocol/sdk/server/streamableHttp.js";
import { createRemoteJWKSet, jwtVerify } from "jose";
import { createKanbrixClient } from "./tickets.js";
import { createMcpServer, readScope, writeScope } from "./tools.js";

type Settings = {
  resource: URL;
  issuer?: string;
  jwks?: URL;
  kanbrixUrl: string;
  workspace?: string;
  accounts?: ReadonlyMap<string, string>;
  nativeOAuth?: boolean;
  allowDirectPat?: boolean;
  /** Extra browser Origins allowed besides the MCP resource origin (e.g. ChatGPT, Claude). */
  allowedOrigins?: readonly string[];
  /** TTL in ms for caching active native OAuth token-info lookups (default 15s; 0 disables). */
  tokenInfoCacheTtlMs?: number;
};

type NativeTokenInfo = {
  active?: boolean;
  sub?: string;
  scopes?: unknown;
  resource?: string | null;
  exp?: unknown;
};

const defaultTokenInfoCacheTtlMs = 15_000;
const maxTokenInfoCacheEntries = 1_024;

const patPattern = /^kbx_pat_[0-9a-f]{64}$/;
const oatPattern = /^kbx_oat_[0-9a-f]{64}$/;

const defaultAssistantOrigins = [
  "https://chatgpt.com",
  "https://claude.ai",
  "https://www.claude.ai",
  "https://cursor.com",
  "https://www.cursor.com",
] as const;

const rootMetadataPath = "/.well-known/oauth-protected-resource";
const maximumRequestBytes = 256 * 1024;

function json(response: ServerResponse, status: number, body: unknown) {
  response.writeHead(status, { "Content-Type": "application/json", "Cache-Control": "no-store" });
  response.end(JSON.stringify(body));
}

async function requestBody(request: IncomingMessage, response: ServerResponse): Promise<unknown> {
  let bytes = 0;
  const chunks: Buffer[] = [];
  for await (const chunk of request.iterator({ destroyOnReturn: false })) {
    bytes += chunk.length;
    if (bytes > maximumRequestBytes) {
      response.setHeader("Connection", "close");
      json(response, 413, { error: "MCP request exceeds the size limit." });
      return;
    }
    chunks.push(chunk);
  }
  try {
    return JSON.parse(Buffer.concat(chunks).toString("utf8"));
  } catch {
    json(response, 400, { jsonrpc: "2.0", id: null, error: { code: -32700, message: "Invalid JSON" } });
  }
}

export function createOAuthMcpServer(settings: Settings) {
  const externalOAuthEnabled = Boolean(settings.issuer && settings.jwks && settings.accounts);
  const nativeOAuthEnabled = Boolean(settings.nativeOAuth);
  const oauthEnabled = externalOAuthEnabled || nativeOAuthEnabled;
  if (!oauthEnabled && !settings.allowDirectPat) {
    throw new Error("Configure native OAuth, external OAuth (issuer, jwks, accounts), or enable allowDirectPat.");
  }
  const authorizationServers: string[] = [];
  if (nativeOAuthEnabled) authorizationServers.push(settings.kanbrixUrl.replace(/\/+$/, ""));
  if (externalOAuthEnabled && settings.issuer) {
    if (!authorizationServers.includes(settings.issuer)) authorizationServers.push(settings.issuer);
  }
  const metadataPath = rootMetadataPath + settings.resource.pathname;
  const metadata = new URL(metadataPath, settings.resource);
  const jwks = settings.jwks ? createRemoteJWKSet(settings.jwks, { timeoutDuration: 5_000 }) : undefined;
  const allowedOrigins = new Set<string>([
    settings.resource.origin,
    ...defaultAssistantOrigins,
    ...(settings.allowedOrigins ?? []),
  ]);
  const challenge = (error?: "invalid_token" | "insufficient_scope", scope = readScope) =>
    `Bearer resource_metadata="${metadata.href}", scope="${scope}"${error ? `, error="${error}"` : ""}`;

  const corsAllowHeaders = "Authorization, Content-Type, Mcp-Session-Id, Last-Event-ID";
  const corsExposeHeaders = "WWW-Authenticate, Mcp-Session-Id";
  const tokenInfoCacheTtlMs = Math.max(0, settings.tokenInfoCacheTtlMs ?? defaultTokenInfoCacheTtlMs);
  const tokenInfoCache = new Map<string, { info: NativeTokenInfo; expiresAt: number }>();

  async function resolveNativeTokenInfo(bearer: string): Promise<NativeTokenInfo | undefined> {
    const now = Date.now();
    const cacheKey = tokenInfoCacheTtlMs > 0
      ? createHash("sha256").update(bearer).digest("hex")
      : undefined;
    if (cacheKey) {
      const cached = tokenInfoCache.get(cacheKey);
      if (cached && cached.expiresAt > now) {
        return cached.info;
      }
      if (cached) tokenInfoCache.delete(cacheKey);
    }

    const infoUrl = new URL("/api/v1/oauth/token-info", settings.kanbrixUrl);
    const tokenInfo = await fetch(infoUrl, {
      headers: { Authorization: `Bearer ${bearer}` },
      signal: AbortSignal.timeout(5_000),
    }).then(async (res) => {
      if (!res.ok) return undefined;
      return res.json() as Promise<NativeTokenInfo>;
    }, () => undefined);

    if (cacheKey && tokenInfo?.active && typeof tokenInfo.sub === "string" && tokenInfo.sub) {
      const tokenExpMs = typeof tokenInfo.exp === "number" ? tokenInfo.exp * 1000 : Number.POSITIVE_INFINITY;
      const expiresAt = Math.min(now + tokenInfoCacheTtlMs, tokenExpMs);
      if (expiresAt > now) {
        if (tokenInfoCache.size >= maxTokenInfoCacheEntries) {
          const oldestKey = tokenInfoCache.keys().next().value;
          if (oldestKey !== undefined) tokenInfoCache.delete(oldestKey);
        }
        tokenInfoCache.set(cacheKey, { info: tokenInfo, expiresAt });
      }
    }
    return tokenInfo;
  }

  async function handle(request: IncomingMessage, response: ServerResponse) {
    const origin = request.headers.origin;
    response.setHeader("Vary", "Origin");
    if (origin && !allowedOrigins.has(origin)) {
      return json(response, 403, { error: "Unrecognized request origin." });
    }
    if (origin) {
      response.setHeader("Access-Control-Allow-Origin", origin);
      response.setHeader("Access-Control-Expose-Headers", corsExposeHeaders);
    }

    const isMetadataPath = request.url === metadataPath || request.url === rootMetadataPath;
    const isMcpPath = request.url === settings.resource.pathname;

    if (request.method === "OPTIONS" && (isMcpPath || (oauthEnabled && isMetadataPath))) {
      response.setHeader("Access-Control-Allow-Methods", isMcpPath ? "POST, OPTIONS" : "GET, OPTIONS");
      response.setHeader("Access-Control-Allow-Headers", corsAllowHeaders);
      response.writeHead(204);
      response.end();
      return;
    }

    if (request.method === "GET" && (request.url === "/health" || request.url === "/ready")) {
      return json(response, 200, { status: "ok" });
    }
    if (oauthEnabled && request.method === "GET" && isMetadataPath) {
      return json(response, 200, {
        resource: settings.resource.href,
        authorization_servers: authorizationServers,
        scopes_supported: [readScope, writeScope],
        bearer_methods_supported: ["header"],
      });
    }
    if (!isMcpPath) {
      return json(response, 404, { error: "Not found." });
    }
    if (request.method !== "POST") {
      response.setHeader("Allow", "POST, OPTIONS");
      return json(response, 405, { error: "This endpoint uses stateless MCP over HTTP POST." });
    }

    const bearer = request.headers.authorization?.match(/^Bearer (\S+)$/i)?.[1];
    if (!bearer) {
      if (oauthEnabled) response.setHeader("WWW-Authenticate", challenge());
      return json(response, 401, { error: "Authorization is required." });
    }

    let credential: string | undefined;
    let oauthOptions: { scopes: ReadonlySet<string>; writeChallenge: string } | undefined;

    if (settings.allowDirectPat && patPattern.test(bearer)) {
      credential = bearer;
    } else if (nativeOAuthEnabled && oatPattern.test(bearer)) {
      const tokenInfo = await resolveNativeTokenInfo(bearer);

      if (!tokenInfo?.active || typeof tokenInfo.sub !== "string" || !tokenInfo.sub) {
        response.setHeader("WWW-Authenticate", challenge("invalid_token"));
        return json(response, 401, { error: "The OAuth access token is invalid or expired." });
      }
      if (
        tokenInfo.resource &&
        tokenInfo.resource.replace(/\/+$/, "") !== settings.resource.href.replace(/\/+$/, "")
      ) {
        response.setHeader("WWW-Authenticate", challenge("invalid_token"));
        return json(response, 401, { error: "The OAuth access token is not valid for this MCP resource." });
      }
      const scopes = new Set(
        Array.isArray(tokenInfo.scopes)
          ? tokenInfo.scopes.filter((s): s is string => typeof s === "string")
          : [],
      );
      if (!scopes.has(readScope)) {
        response.setHeader("WWW-Authenticate", challenge("insufficient_scope"));
        return json(response, 403, { error: "Kanbrix read access is required." });
      }
      credential = bearer;
      oauthOptions = { scopes, writeChallenge: challenge("insufficient_scope", `${readScope} ${writeScope}`) };
    } else if (externalOAuthEnabled && jwks && settings.accounts) {
      const claims = await jwtVerify(bearer, jwks, {
        issuer: settings.issuer!,
        audience: settings.resource.href,
        algorithms: ["RS256", "ES256"],
        requiredClaims: ["sub", "exp", "iat"],
      }).then(result => result.payload, () => undefined);
      if (!claims || typeof claims.sub !== "string" || !claims.sub) {
        response.setHeader("WWW-Authenticate", challenge("invalid_token"));
        return json(response, 401, { error: "The OAuth access token is invalid or expired." });
      }
      const scopes = new Set(typeof claims.scope === "string" ? claims.scope.split(/\s+/) : []);
      if (!scopes.has(readScope)) {
        response.setHeader("WWW-Authenticate", challenge("insufficient_scope"));
        return json(response, 403, { error: "Kanbrix read access is required." });
      }
      credential = settings.accounts.get(claims.sub);
      if (!credential) {
        return json(response, 403, { error: "This OAuth identity has no linked Kanbrix account." });
      }
      oauthOptions = { scopes, writeChallenge: challenge("insufficient_scope", `${readScope} ${writeScope}`) };
    } else {
      return json(response, 401, { error: "Invalid Bearer token." });
    }

    if (request.headers["content-type"]?.split(";", 1)[0].trim().toLowerCase() !== "application/json") {
      return json(response, 415, { error: "MCP requests must use application/json." });
    }
    const message = await requestBody(request, response);
    if (response.writableEnded) return;

    const server = createMcpServer(createKanbrixClient({
      url: settings.kanbrixUrl,
      workspace: settings.workspace,
      token: credential,
    }), oauthOptions);
    const transport = new StreamableHTTPServerTransport({ sessionIdGenerator: undefined, enableJsonResponse: true });
    response.once("close", () => { void server.close().catch(() => undefined); });
    await server.connect(transport);
    await transport.handleRequest(request, response, message);
  }

  return createServer((request, response) => {
    void handle(request, response).catch(() => {
      if (!response.headersSent) json(response, 500, { error: "Could not process the MCP request." });
      else if (!response.writableEnded) response.destroy();
    });
  });
}
