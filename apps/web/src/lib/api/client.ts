export class ApiError extends Error {
  code: string;
  status: number;
  details?: any;
  /** Seconds to wait before retrying, from the `Retry-After` header (HTTP 429). */
  retryAfterSeconds?: number;

  constructor(status: number, code: string, message: string, details?: any, retryAfterSeconds?: number) {
    super(message);
    this.name = "ApiError";
    this.status = status;
    this.code = code;
    this.details = details;
    this.retryAfterSeconds = retryAfterSeconds;
  }
}

type UnauthorizedListener = () => void;
const unauthorizedListeners = new Set<UnauthorizedListener>();
const PUBLIC_AUTH_ENDPOINT_RE = /^\/api\/v1\/(auth\/(login|register|logout|me|oidc|password-reset)|public\/(docs|roadmap)|forms)(\/|$|\?)/;

export function onUnauthorized(listener: UnauthorizedListener): () => void {
  unauthorizedListeners.add(listener);
  return () => {
    unauthorizedListeners.delete(listener);
  };
}

export function notifyUnauthorized() {
  unauthorizedListeners.forEach((listener) => { listener(); });
}

export function isPublicAuthEndpoint(url: string): boolean {
  return PUBLIC_AUTH_ENDPOINT_RE.test(url);
}

function parseRetryAfter(value: string | null): number | undefined {
  if (!value || !/^\s*\d+\s*$/.test(value)) return undefined;
  return Number(value);
}

export async function request<T>(endpoint: string, options: RequestInit = {}): Promise<T> {
  const url = endpoint.startsWith("/api") ? endpoint : `/api/v1${endpoint}`;

  const headers = new Headers(options.headers || {});
  if (!headers.has("Content-Type") && !(options.body instanceof FormData)) {
    headers.set("Content-Type", "application/json");
  }

  const response = await fetch(url, {
    ...options,
    headers,
    credentials: "include", // essential for cookies
  });

  if (response.status === 204) {
    return {} as T;
  }

  let data: any;
  const contentType = response.headers.get("content-type");
  if (contentType?.includes("application/json")) {
    data = await response.json();
  } else {
    data = await response.text();
  }

  if (!response.ok) {
    if (response.status === 401 && !isPublicAuthEndpoint(url)) {
      notifyUnauthorized();
    }
    const errorDetails = data?.error;
    throw new ApiError(
      response.status,
      errorDetails?.code || "REQUEST_FAILED",
      errorDetails?.message || (typeof data === "string" ? data : "An error occurred"),
      errorDetails?.details,
      parseRetryAfter(response.headers.get("retry-after")),
    );
  }

  return data as T;
}
