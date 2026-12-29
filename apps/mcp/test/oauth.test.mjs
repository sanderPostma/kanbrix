import assert from "node:assert/strict";
import { createServer } from "node:http";
import { test } from "node:test";
import { Client } from "@modelcontextprotocol/sdk/client/index.js";
import { StreamableHTTPClientTransport } from "@modelcontextprotocol/sdk/client/streamableHttp.js";
import { exportJWK, generateKeyPair, SignJWT } from "jose";
import { createOAuthMcpServer } from "../dist/oauth.js";

const resource = new URL("https://mcp.example.test/mcp");
const issuer = "https://id.example.test/";
const workspace = "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa";
const project = "bbbbbbbb-bbbb-4bbb-8bbb-bbbbbbbbbbbb";
const issue = "cccccccc-cccc-4ccc-8ccc-cccccccccccc";

async function listen(server, t) {
  await new Promise(resolve => server.listen(0, "127.0.0.1", resolve));
  t.after(() => new Promise(resolve => server.close(resolve)));
  return `http://127.0.0.1:${server.address().port}`;
}

async function fixture(t) {
  const { publicKey, privateKey } = await generateKeyPair("ES256");
  const keys = [{ ...await exportJWK(publicKey), kid: "fixture", alg: "ES256" }];
  const upstreamRequests = [];
  const upstream = await listen(createServer(async (req, res) => {
    let result;
    if (req.url === "/jwks") {
      result = { keys };
    } else {
      const credential = req.headers.authorization;
      upstreamRequests.push([req.method, req.url, credential]);
      if (!["Bearer member-token", "Bearer viewer-token"].includes(credential)) {
        res.writeHead(401).end();
        return;
      }
      if (req.url === "/api/v1/workspaces") {
        result = [{ id: workspace, slug: "engineering", role: credential.includes("viewer") ? "Viewer" : "Member" }];
      } else if (req.url.endsWith("/projects")) {
        result = [{ id: project, workspace_id: workspace, name: "Core", project_key: "CORE" }];
      } else if (req.url === `/api/v1/issues/${issue}`) {
        result = { id: issue, project_id: project, identifier: "CORE-1", title: "OAuth test", type: "Task",
          priority: "Medium", status_name: "Todo", reporter_name: "Member", labels: [], created_at: "", updated_at: "" };
      } else if (req.url === `/api/v1/projects/${project}`) {
        result = { id: project, workspace_id: workspace, name: "Core", project_key: "CORE" };
      } else if (req.url === `/api/v1/issues/${issue}/comments` && req.method === "POST") {
        const parts = [];
        for await (const part of req) parts.push(part);
        const { body } = JSON.parse(Buffer.concat(parts).toString());
        result = { id: issue, issue_id: issue, body, author_name: "Member", created_at: "" };
      } else {
        res.writeHead(404).end();
        return;
      }
    }
    res.writeHead(200, { "Content-Type": "application/json" }).end(JSON.stringify(result));
  }), t);
  const origin = await listen(createOAuthMcpServer({
    resource, issuer, jwks: new URL(upstream + "/jwks"), kanbrixUrl: upstream,
    workspace: "engineering", accounts: new Map([["member", "member-token"], ["viewer", "viewer-token"]]),
  }), t);
  function token({ sub = "member", scope = "kanbrix.read", aud = resource.href, iss = issuer, exp = "5m" } = {}) {
    return new SignJWT({ scope }).setProtectedHeader({ alg: "ES256", kid: "fixture" }).setIssuer(iss)
      .setAudience(aud).setSubject(sub).setIssuedAt().setExpirationTime(exp).sign(privateKey);
  }
  async function connect(jwt) {
    const client = new Client({ name: "oauth-fixture", version: "1.0.0" });
    t.after(() => client.close());
    await client.connect(new StreamableHTTPClientTransport(new URL(origin + "/mcp"), {
      requestInit: { headers: { Authorization: `Bearer ${jwt}` } },
    }));
    return client;
  }
  return { origin, token, connect, upstreamRequests };
}

test("publishes OAuth discovery and rejects invalid or unlinked access before contacting Kanbrix", async t => {
  const { origin, token, upstreamRequests } = await fixture(t);
  const health = await fetch(origin + "/health");
  assert.equal(health.status, 200);
  assert.deepEqual(await health.json(), { status: "ok" });
  const metadata = await fetch(origin + "/.well-known/oauth-protected-resource/mcp");
  assert.equal(metadata.status, 200);
  assert.deepEqual(await metadata.json(), {
    resource: resource.href, authorization_servers: [issuer],
    scopes_supported: ["kanbrix.read", "kanbrix.write"], bearer_methods_supported: ["header"],
  });
  const post = (jwt, requestOrigin) => fetch(origin + "/mcp", {
    method: "POST",
    headers: {
      Accept: "application/json, text/event-stream", "Content-Type": "application/json",
      ...(jwt ? { Authorization: `Bearer ${jwt}` } : {}),
      ...(requestOrigin ? { Origin: requestOrigin } : {}),
    },
    body: "{}",
  });
  const missing = await post();
  assert.equal(missing.status, 401);
  assert.match(missing.headers.get("www-authenticate"), /resource_metadata="https:\/\/mcp\.example\.test\/\.well-known\/oauth-protected-resource\/mcp"/);
  for (const invalid of ["invalid", await token({ aud: "https://other.example.test/mcp" }),
    await token({ iss: "https://other-id.example.test/" }), await token({ exp: -1 })]) {
    assert.equal((await post(invalid)).status, 401);
  }
  assert.equal((await post(await token({ scope: "something.else" }))).status, 403);
  assert.equal((await post(await token({ sub: "unknown" }))).status, 403);
  assert.equal((await post(await token(), "https://other.example.test")).status, 403);
  assert.deepEqual(upstreamRequests, []);
});

test("uses each user's Kanbrix credential and requires both OAuth write scope and a writable role", async t => {
  const { token, connect, upstreamRequests } = await fixture(t);
  const readOnly = await connect(await token());
  const { tools } = await readOnly.listTools();
  assert.equal(tools.length, 22);
  for (const name of ["kanbrix_search_issues", "kanbrix_list_issues", "kanbrix_list_sprints", "kanbrix_get_report"]) {
    assert.deepEqual(tools.find(tool => tool.name === name)._meta.securitySchemes,
      [{ type: "oauth2", scopes: ["kanbrix.read"] }]);
  }
  assert.deepEqual(tools.find(tool => tool.name === "kanbrix_list_projects")._meta.securitySchemes,
    [{ type: "oauth2", scopes: ["kanbrix.read"] }]);
  assert.deepEqual(tools.find(tool => tool.name === "kanbrix_add_comment")._meta.securitySchemes,
    [{ type: "oauth2", scopes: ["kanbrix.read", "kanbrix.write"] }]);
  assert.equal((await readOnly.callTool({ name: "kanbrix_list_projects" })).structuredContent.projects[0].project_key, "CORE");
  const comment = { name: "kanbrix_add_comment", arguments: { reference: issue, body: "Through OAuth" } };
  const missingWrite = await readOnly.callTool(comment);
  assert.equal(missingWrite.isError, true);
  assert.match(missingWrite._meta["mcp/www_authenticate"][0], /kanbrix\.write/);
  assert.ok(upstreamRequests.every(([method, , credential]) => method === "GET" && credential === "Bearer member-token"));

  const viewer = await connect(await token({ sub: "viewer", scope: "kanbrix.read kanbrix.write" }));
  const denied = await viewer.callTool(comment);
  assert.equal(denied.isError, true);
  assert.match(denied.content[0].text, /Member, Admin, or Owner/);
  assert.ok(upstreamRequests.some(([, , credential]) => credential === "Bearer viewer-token"));
  assert.ok(upstreamRequests.every(([method]) => method === "GET"));

  const writer = await connect(await token({ scope: "kanbrix.read kanbrix.write" }));
  const added = await writer.callTool(comment);
  assert.equal(added.structuredContent?.body, "Through OAuth", JSON.stringify(added));
  assert.deepEqual(upstreamRequests.filter(([method]) => method === "POST"),
    [["POST", `/api/v1/issues/${issue}/comments`, "Bearer member-token"]]);
});


test("supports direct PAT Bearer auth without OAuth when allowDirectPat is enabled", async t => {
  const upstream = await listen(createServer(async (req, res) => {
    if (req.url === "/api/v1/workspaces") {
      res.writeHead(200, { "Content-Type": "application/json" }).end(JSON.stringify([
        { id: workspace, name: "Engineering", slug: "engineering", role: "Member" },
      ]));
      return;
    }
    if (req.url === `/api/v1/workspaces/${workspace}/projects`) {
      res.writeHead(200, { "Content-Type": "application/json" }).end(JSON.stringify([
        { id: project, workspace_id: workspace, name: "Core", project_key: "CORE" },
      ]));
      return;
    }
    res.writeHead(404).end();
  }), t);

  const origin = await listen(createOAuthMcpServer({
    resource,
    kanbrixUrl: upstream,
    allowDirectPat: true,
  }), t);

  const pat = `kbx_pat_${"a".repeat(64)}`;
  const metadata = await fetch(origin + "/.well-known/oauth-protected-resource/mcp");
  assert.equal(metadata.status, 404);

  const client = new Client({ name: "pat-fixture", version: "1.0.0" });
  t.after(() => client.close());
  await client.connect(new StreamableHTTPClientTransport(new URL(origin + "/mcp"), {
    requestInit: { headers: { Authorization: `Bearer ${pat}` } },
  }));
  const listed = await client.callTool({ name: "kanbrix_list_projects", arguments: {} });
  assert.equal(listed.structuredContent.projects[0].project_key, "CORE");
});

test("handles CORS headers and OPTIONS preflight on /mcp and OAuth metadata endpoints", async t => {
  const { origin } = await fixture(t);
  const allowedOrigin = "https://claude.ai";

  const mcpPreflight = await fetch(origin + "/mcp", {
    method: "OPTIONS",
    headers: {
      Origin: allowedOrigin,
      "Access-Control-Request-Method": "POST",
      "Access-Control-Request-Headers": "Authorization, Content-Type, Mcp-Session-Id",
    },
  });
  assert.equal(mcpPreflight.status, 204);
  assert.equal(mcpPreflight.headers.get("access-control-allow-origin"), allowedOrigin);
  assert.equal(mcpPreflight.headers.get("access-control-allow-methods"), "POST, OPTIONS");
  assert.equal(
    mcpPreflight.headers.get("access-control-allow-headers"),
    "Authorization, Content-Type, Mcp-Session-Id, Last-Event-ID",
  );
  assert.equal(
    mcpPreflight.headers.get("access-control-expose-headers"),
    "WWW-Authenticate, Mcp-Session-Id",
  );
  assert.equal(mcpPreflight.headers.get("vary"), "Origin");

  const metadataPreflight = await fetch(origin + "/.well-known/oauth-protected-resource", {
    method: "OPTIONS",
    headers: { Origin: allowedOrigin },
  });
  assert.equal(metadataPreflight.status, 204);
  assert.equal(metadataPreflight.headers.get("access-control-allow-origin"), allowedOrigin);
  assert.equal(metadataPreflight.headers.get("access-control-allow-methods"), "GET, OPTIONS");
  assert.equal(metadataPreflight.headers.get("vary"), "Origin");

  const metadataGet = await fetch(origin + "/.well-known/oauth-protected-resource/mcp", {
    headers: { Origin: allowedOrigin },
  });
  assert.equal(metadataGet.status, 200);
  assert.equal(metadataGet.headers.get("access-control-allow-origin"), allowedOrigin);
  assert.equal(
    metadataGet.headers.get("access-control-expose-headers"),
    "WWW-Authenticate, Mcp-Session-Id",
  );
  assert.equal(metadataGet.headers.get("vary"), "Origin");

  const disallowedPreflight = await fetch(origin + "/mcp", {
    method: "OPTIONS",
    headers: { Origin: "https://evil.example.test" },
  });
  assert.equal(disallowedPreflight.status, 403);
  assert.equal(disallowedPreflight.headers.get("access-control-allow-origin"), null);
});

test("supports native Kanbrix OAuth 2.1 tokens via /api/v1/oauth/token-info", async t => {
  const readOnlyOat = "kbx_oat_" + "a".repeat(64);
  const fullOat = "kbx_oat_" + "b".repeat(64);
  let readOnlyInfoLookups = 0;

  const upstream = await listen(createServer(async (req, res) => {
    const auth = req.headers.authorization;
    if (req.url === "/api/v1/oauth/token-info") {
      if (auth === `Bearer ${readOnlyOat}`) {
        readOnlyInfoLookups += 1;
        res.writeHead(200, { "Content-Type": "application/json" }).end(JSON.stringify({
          active: true,
          sub: "user-1",
          client_id: "kbx_client_test",
          scopes: ["kanbrix.read"],
          resource: resource.href,
          exp: Math.floor(Date.now() / 1000) + 3600,
        }));
        return;
      }
      if (auth === `Bearer ${fullOat}`) {
        res.writeHead(200, { "Content-Type": "application/json" }).end(JSON.stringify({
          active: true,
          sub: "user-2",
          client_id: "kbx_client_test",
          scopes: ["kanbrix.read", "kanbrix.write"],
          resource: resource.href,
          exp: Math.floor(Date.now() / 1000) + 3600,
        }));
        return;
      }
      res.writeHead(401, { "Content-Type": "application/json" }).end(JSON.stringify({ error: "invalid_token" }));
      return;
    }
    if (auth !== `Bearer ${readOnlyOat}` && auth !== `Bearer ${fullOat}`) {
      res.writeHead(401).end();
      return;
    }
    if (req.url === "/api/v1/workspaces") {
      res.writeHead(200, { "Content-Type": "application/json" }).end(JSON.stringify([
        { id: workspace, name: "Engineering", slug: "engineering", role: "Member" },
      ]));
      return;
    }
    if (req.url === `/api/v1/workspaces/${workspace}/projects`) {
      res.writeHead(200, { "Content-Type": "application/json" }).end(JSON.stringify([
        { id: project, workspace_id: workspace, name: "Core", project_key: "CORE" },
      ]));
      return;
    }
    res.writeHead(404).end();
  }), t);

  const origin = await listen(createOAuthMcpServer({
    resource,
    kanbrixUrl: upstream,
    nativeOAuth: true,
  }), t);

  const meta = await fetch(origin + "/.well-known/oauth-protected-resource/mcp").then(r => r.json());
  assert.deepEqual(meta.authorization_servers, [upstream]);

  // Invalid token returns 401 with WWW-Authenticate challenge
  const invalid = await fetch(origin + "/mcp", {
    method: "POST",
    headers: {
      Authorization: `Bearer kbx_oat_${"f".repeat(64)}`,
      "Content-Type": "application/json",
    },
    body: JSON.stringify({ jsonrpc: "2.0", id: 1, method: "initialize", params: {} }),
  });
  assert.equal(invalid.status, 401);
  assert.match(invalid.headers.get("www-authenticate") ?? "", /invalid_token/);

  // Valid read-only native OAuth token can list projects, but is blocked from write tools
  const client = new Client({ name: "native-oauth-test", version: "1.0.0" });
  const transport = new StreamableHTTPClientTransport(new URL(origin + "/mcp"), {
    requestInit: { headers: { Authorization: `Bearer ${readOnlyOat}` } },
  });
  await client.connect(transport);
  t.after(() => client.close());

  const projects = await client.callTool({ name: "kanbrix_list_projects", arguments: {} });
  assert.equal(projects.isError, undefined);
  assert.equal(projects.structuredContent.projects[0].project_key, "CORE");

  const deniedWrite = await client.callTool({
    name: "kanbrix_add_comment",
    arguments: { reference: issue, body: "Should be blocked" },
  });
  assert.equal(deniedWrite.isError, true);
  assert.match(deniedWrite.content[0].text, /write access/i);
  assert.equal(readOnlyInfoLookups, 1, "active token-info should be cached across consecutive MCP calls");
});
