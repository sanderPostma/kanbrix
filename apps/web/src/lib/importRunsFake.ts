// A small in-memory stand-in for the import run routes of the server, used by the tests of the
// runner. It replaces `fetch`, so the real `request` helper (errors, headers, signals) is under test too.
import { vi } from "vitest";
import type { ImportRun, StepAnswer } from "./importRuns";

export const WS = "ws-1";
export const RUN = "run-1";
export const TOKEN = "tok-secret-123";
export const EMAIL = "jane@example.test";
export const credentials = { email: EMAIL, token: TOKEN };

export function makeRun(over: Partial<ImportRun> = {}): ImportRun {
  return {
    id: RUN,
    provider: "jira",
    status: "importing",
    source: {
      id: "jira:https://example.atlassian.net:10000",
      base_url: "https://example.atlassian.net",
      project_key: "KEY",
      project_name: "Example project",
    },
    content_copy: true,
    created_by_name: "Jane Doe",
    created_at: "2026-12-18T10:00:00Z",
    started_by_name: null,
    finished_at: null,
    total: 100,
    total_is_estimate: false,
    scanned: 100,
    issues: { pending: 100, created: 0, updated: 0, skipped: 0, failed: 0 },
    unknown_source_count: 0,
    comments: { pending_issues: 0, total_issues: 0, restricted: 0, removed: 0, failed_issues: 0 },
    files: { pending: 0, copied: 0, failed: 0, failed_issues: 0, left_out: 0, removed: 0 },
    mapping: null,
    statuses: [],
    attachments: { count: 0, bytes: 0 },
    sample: [],
    destination: { project_id: "project-1", project_key: "KEY" },
    options: { keep_source_ids: true, import_attachments: true, import_sprints: true },
    number_collision_count: 0,
    sprints: { known: true, active: 0, planned: 0, completed: 0, unknown_issues: 0, empty_issues: 0, state: "none", reason: null, imported: 0 },
    ...over,
  };
}

export type Reply = { status: number; body?: unknown; headers?: Record<string, string> };
export const ok = (body: unknown, status = 200): Reply => ({ status, body });
export const fail = (status: number, code: string, message: string, headers?: Record<string, string>): Reply => ({
  status,
  body: { error: { code, message } },
  headers,
});
export const step = (answer: Partial<StepAnswer> = {}): Reply =>
  ok({ status: "importing", phase: "issues", units: 1, wait_seconds: 0, wait_reason: null, ...answer });
export const networkError = () => new TypeError("Failed to fetch");

/** One request the fake server saw. */
export type Seen = {
  route: string;
  method: string;
  query: URLSearchParams;
  body: unknown;
  /** `Date.now()` when the request arrived. */
  at: number;
  signal: AbortSignal | null | undefined;
};

export type Handler = (call: Seen, index: number, ctx: { delay: (ms: number) => Promise<void> }) => Reply | Promise<Reply>;

export class FakeServer {
  seen: Seen[] = [];
  run: ImportRun;
  handlers: Record<string, Handler> = {};
  inFlight: Record<string, number> = {};
  peak: Record<string, number> = {};

  constructor(run: ImportRun = makeRun()) {
    this.run = run;
    this.handlers.get = () => ok(this.run);
  }

  on(route: string, handler: Handler) {
    this.handlers[route] = handler;
    return this;
  }

  calls(route: string) {
    return this.seen.filter(call => call.route === route);
  }

  install() {
    vi.stubGlobal("fetch", (input: RequestInfo | URL, init?: RequestInit) => this.fetch(String(input), init));
    return this;
  }

  private async fetch(input: string, init: RequestInit = {}): Promise<Response> {
    const url = new URL(input, "http://localhost");
    const prefix = `/api/v1/workspaces/${WS}/sync/runs`;
    let rest = url.pathname.startsWith(prefix) ? url.pathname.slice(prefix.length) : url.pathname;
    rest = rest.replace(`/${RUN}`, "").replace(/^\//, "");
    const method = init.method ?? "GET";
    const route = rest === "" ? (url.pathname.endsWith(`/${RUN}`) ? "get" : method === "POST" ? "create" : "list") : rest;
    const signal = init.signal;
    const call: Seen = {
      route,
      method,
      query: url.searchParams,
      body: typeof init.body === "string" ? JSON.parse(init.body) : undefined,
      at: Date.now(),
      signal,
    };
    const index = this.calls(route).length;
    this.seen.push(call);
    if (signal?.aborted) throw new DOMException("aborted", "AbortError");
    this.inFlight[route] = (this.inFlight[route] ?? 0) + 1;
    this.peak[route] = Math.max(this.peak[route] ?? 0, this.inFlight[route]);

    const timers = new Set<ReturnType<typeof setTimeout>>();
    let onAbort: (() => void) | undefined;
    const aborted = new Promise<never>((_, reject) => {
      onAbort = () => {
        for (const timer of timers) clearTimeout(timer);
        reject(new DOMException("aborted", "AbortError"));
      };
      signal?.addEventListener("abort", onAbort, { once: true });
    });
    const delay = (ms: number) =>
      new Promise<void>(resolve => {
        timers.add(setTimeout(resolve, ms));
      });
    try {
      const handler = this.handlers[route];
      if (!handler) throw new Error(`no handler for ${route}`);
      const reply = await Promise.race([Promise.resolve(handler(call, index, { delay })), aborted]);
      // The run is as the step says it is, unless the test serves it by hand.
      const said = route === "step" && reply.status === 200 ? (reply.body as StepAnswer).status : null;
      if (said === "ready") this.run = { ...this.run, status: said };
      if (said === "finished" || said === "cancelled") this.run = { ...this.run, status: said, finished_at: new Date().toISOString() };
      const headers = { "content-type": "application/json", ...reply.headers };
      return new Response(reply.body === undefined ? null : JSON.stringify(reply.body), { status: reply.status, headers });
    } finally {
      this.inFlight[route] -= 1;
      if (onAbort) signal?.removeEventListener("abort", onAbort);
      for (const timer of timers) clearTimeout(timer);
      aborted.catch(() => undefined);
    }
  }
}
