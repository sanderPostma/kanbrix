import { afterEach, expect, it, vi } from "vitest";
import {
  cancelRun,
  changeMapping,
  createRun,
  getReportPage,
  getRun,
  listOpenRuns,
  listPeople,
  listRuns,
  retryRun,
  startImport,
  stepRun,
} from "./importRuns";

afterEach(() => vi.unstubAllGlobals());

const ws = "ws-1";
const run = "run-1";
const base = `/api/v1/workspaces/${ws}/sync/runs`;
const body = { target_project_id: "p-1", status_mapping: { workflow_revision: 4, status_ids: { "In Progress": "s-1" } }, keep_source_ids: true, import_attachments: true, import_sprints: true };

const cases: [string, string, string, () => Promise<unknown>, unknown?][] = [
  ["create", "POST", base, () => createRun(ws, { provider: "jira", base_url: "https://example.atlassian.net", email: "jane@example.test", token: "t", target: "KEY" }), { provider: "jira", base_url: "https://example.atlassian.net", email: "jane@example.test", token: "t", target: "KEY" }],
  ["list open", "GET", `${base}?open=true`, () => listOpenRuns(ws)],
  ["list all", "GET", base, () => listRuns(ws)],
  ["get", "GET", `${base}/${run}`, () => getRun(ws, run)],
  ["step", "POST", `${base}/${run}/step`, () => stepRun(ws, run, { email: "jane@example.test", token: "t" }), { email: "jane@example.test", token: "t" }],
  ["people", "GET", `${base}/${run}/people?after=a%3A1&limit=200`, () => listPeople(ws, run, { after: "a:1", limit: 200 })],
  ["people without paging", "GET", `${base}/${run}/people`, () => listPeople(ws, run)],
  ["start", "POST", `${base}/${run}/start`, () => startImport(ws, run, body), body],
  ["mapping", "PATCH", `${base}/${run}/mapping`, () => changeMapping(ws, run, { "In Progress": "s-2" }), { status_ids: { "In Progress": "s-2" } }],
  ["retry", "POST", `${base}/${run}/retry`, () => retryRun(ws, run)],
  ["cancel", "POST", `${base}/${run}/cancel`, () => cancelRun(ws, run)],
  ["report page", "GET", `${base}/${run}/report?section=outcomes&after=1%3A2&limit=1000`, () => getReportPage(ws, run, "outcomes", { after: "1:2", limit: 1000 })],
  ["first report page", "GET", `${base}/${run}/report?section=number_collisions&limit=1000`, () => getReportPage(ws, run, "number_collisions")],
];

it.each(cases)("%s sends the expected request", async (_name, method, url, call, payload) => {
  const fetchMock = vi.fn<typeof fetch>().mockResolvedValue(new Response(JSON.stringify({}), { status: 200, headers: { "content-type": "application/json" } }));
  vi.stubGlobal("fetch", fetchMock);
  await call();
  const [sent, init] = fetchMock.mock.calls[0];
  expect(sent).toBe(url);
  expect(init?.method ?? "GET").toBe(method);
  expect(init?.credentials).toBe("include");
  if (payload === undefined) expect(init?.body).toBeUndefined();
  else expect(JSON.parse(String(init?.body))).toEqual(payload);
});

it("list open returns the runs of the answer", async () => {
  vi.stubGlobal("fetch", vi.fn<typeof fetch>().mockResolvedValue(new Response(JSON.stringify({ runs: [{ id: "r-1" }] }), { status: 200, headers: { "content-type": "application/json" } })));
  expect(await listOpenRuns(ws)).toEqual([{ id: "r-1" }]);
});

it("passes the signal on to the request", async () => {
  const fetchMock = vi.fn<typeof fetch>().mockResolvedValue(new Response(JSON.stringify({}), { status: 200, headers: { "content-type": "application/json" } }));
  vi.stubGlobal("fetch", fetchMock);
  const controller = new AbortController();
  await getRun(ws, run, controller.signal);
  fetchMock.mockReturnValue(new Promise(() => undefined));
  void getRun(ws, run, controller.signal);
  const signal = fetchMock.mock.calls[1][1]?.signal;
  expect(signal?.aborted).toBe(false);
  controller.abort();
  expect(signal?.aborted).toBe(true);
});

/** A server that takes the request and never answers. */
const silent = () =>
  vi.stubGlobal("fetch", (_url: string, init?: RequestInit) =>
    new Promise((_, reject) => {
      init?.signal?.addEventListener("abort", () => reject(new DOMException("aborted", "AbortError")));
    }),
  );

it.each([
  ["step", 60_000, () => stepRun(ws, run, { token: "t" })],
  ["get", 60_000, () => getRun(ws, run)],
  ["start", 60_000, () => startImport(ws, run, body)],
  // Looking the project up is four requests to Jira, of 15 seconds each at most.
  ["create", 90_000, () => createRun(ws, { provider: "jira", token: "t", target: "KEY" })],
])("gives up a %s that never ends after %i ms", async (_name, limit, call) => {
  vi.useFakeTimers();
  silent();
  let error: unknown;
  call().catch((failure: unknown) => {
    error = failure;
  });
  await vi.advanceTimersByTimeAsync(limit - 1);
  expect(error).toBeUndefined();
  await vi.advanceTimersByTimeAsync(1);
  expect(error).toBeInstanceOf(Error);
  expect((error as Error).name).not.toBe("AbortError");
  expect((error as Error).message).toBe("The server took too long to answer.");
  expect(vi.getTimerCount()).toBe(0);
  vi.useRealTimers();
});
