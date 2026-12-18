import { beforeEach, describe, expect, it, vi } from "vitest";
import { ApiError, request } from "./api";
import type { PoolOptions } from "./importPool";
import { copyIssueContent, type ContentItem } from "./jiraContentCopy";

vi.mock("./api", async importOriginal => ({
  ...await importOriginal<typeof import("./api")>(),
  request: vi.fn(),
}));

const credentials = { baseUrl: "https://example.atlassian.net", email: "jane@example.test", token: "secret-token" };
const items: ContentItem[] = [
  { issueId: "id-1", issueKey: "PLAT-1" },
  { issueId: "id-2", issueKey: "PLAT-2" },
  { issueId: "id-3", issueKey: "PLAT-3" },
];
const noWait: PoolOptions = { sleep: async () => {} };

function copy(list: ContentItem[], onProgress: (done: number, total: number) => void = () => {}, pool: PoolOptions = noWait) {
  return copyIssueContent({ workspaceId: "ws-1", credentials, items: list, onProgress, pool });
}

function sent() {
  return vi.mocked(request).mock.calls.map(([path, options]) => ({ path, options, body: JSON.parse(String(options?.body)) }));
}

beforeEach(() => {
  vi.mocked(request).mockReset();
});

describe("copyIssueContent", () => {
  it("posts one comment request per issue with the credentials and issue ids", async () => {
    vi.mocked(request).mockResolvedValue({ imported: 1, updated: 0, restricted: 0 });
    const result = await copy(items);
    expect(result).toEqual({ failures: [], restricted: [], removed: [], empty: [] });
    const calls = sent();
    expect(calls).toHaveLength(3);
    expect(calls.every(call => call.path === "/workspaces/ws-1/sync/jira/comments")).toBe(true);
    expect(calls.every(call => call.options?.method === "POST")).toBe(true);
    expect(calls.map(call => call.body).sort((a, b) => a.issue_key.localeCompare(b.issue_key))).toEqual([
      { base_url: credentials.baseUrl, email: credentials.email, token: credentials.token, issue_id: "id-1", issue_key: "PLAT-1" },
      { base_url: credentials.baseUrl, email: credentials.email, token: credentials.token, issue_id: "id-2", issue_key: "PLAT-2" },
      { base_url: credentials.baseUrl, email: credentials.email, token: credentials.token, issue_id: "id-3", issue_key: "PLAT-3" },
    ]);
  });

  it("collects a failed issue by key and keeps copying the others", async () => {
    vi.mocked(request).mockImplementation(async (_path, options) => {
      if (JSON.parse(String(options?.body)).issue_key === "PLAT-2") throw new ApiError(400, "BAD_REQUEST", "Jira refused");
      return { imported: 1, updated: 0, restricted: 0 };
    });
    const result = await copy(items);
    expect(result.failures).toEqual([{ issue_key: "PLAT-2", error: "Jira refused" }]);
    expect(vi.mocked(request)).toHaveBeenCalledTimes(3);
  });

  it("reports progress from 0 to the number of issues", async () => {
    vi.mocked(request).mockResolvedValue({ imported: 0, updated: 0, restricted: 0 });
    const progress: [number, number][] = [];
    await copy(items, (done, total) => progress.push([done, total]));
    expect(progress).toEqual([[0, 3], [1, 3], [2, 3], [3, 3]]);
  });

  it("lists restricted comments per issue in import order, only above zero", async () => {
    vi.mocked(request).mockImplementation(async (_path, options) => {
      const key = JSON.parse(String(options?.body)).issue_key;
      // The first issue answers last, so completion order differs from import order.
      if (key === "PLAT-1") await new Promise(resolve => setTimeout(resolve, 20));
      return { imported: 0, updated: 0, restricted: { "PLAT-1": 2, "PLAT-2": 0, "PLAT-3": 1 }[key as string] };
    });
    const result = await copy(items);
    expect(result.restricted).toEqual([
      { issue_key: "PLAT-1", count: 2 },
      { issue_key: "PLAT-3", count: 1 },
    ]);
  });

  it("lists removed and empty comments per issue in import order, only above zero", async () => {
    vi.mocked(request).mockImplementation(async (_path, options) => {
      const key = JSON.parse(String(options?.body)).issue_key as string;
      return {
        imported: 0, updated: 0, restricted: 0,
        removed: { "PLAT-1": 0, "PLAT-2": 2, "PLAT-3": 1 }[key],
        empty: { "PLAT-1": 3, "PLAT-2": 0, "PLAT-3": 0 }[key],
      };
    });
    const result = await copy(items);
    expect(result.removed).toEqual([{ issue_key: "PLAT-2", count: 2 }, { issue_key: "PLAT-3", count: 1 }]);
    expect(result.empty).toEqual([{ issue_key: "PLAT-1", count: 3 }]);
  });

  it("treats a response without a restricted count as none", async () => {
    vi.mocked(request).mockResolvedValue({ imported: 1, updated: 0 });
    expect(await copy(items)).toEqual({ failures: [], restricted: [], removed: [], empty: [] });
  });

  it("handles an issue without comments", async () => {
    vi.mocked(request).mockResolvedValue({ imported: 0, updated: 0, restricted: 0 });
    expect(await copy([items[0]])).toEqual({ failures: [], restricted: [], removed: [], empty: [] });
  });

  it("retries a rate-limited first request of one issue without failing it", async () => {
    const waits: number[] = [];
    const attempts: Record<string, number> = {};
    vi.mocked(request).mockImplementation(async (_path, options) => {
      const key = JSON.parse(String(options?.body)).issue_key as string;
      attempts[key] = (attempts[key] ?? 0) + 1;
      if (key === "PLAT-1" && attempts[key] === 1) {
        const err = new ApiError(429, "RATE_LIMITED", "Slow down");
        err.retryAfterSeconds = 7;
        throw err;
      }
      return { imported: 1, updated: 0, restricted: key === "PLAT-1" ? 1 : 0 };
    });
    const result = await copy(items, () => {}, { sleep: async ms => { waits.push(ms); } });
    expect(result).toEqual({ failures: [], restricted: [{ issue_key: "PLAT-1", count: 1 }], removed: [], empty: [] });
    expect(waits).toEqual([7000]);
    expect(attempts).toEqual({ "PLAT-1": 2, "PLAT-2": 1, "PLAT-3": 1 });
  });

  it("fails an issue whose 429 outlasts the retries", async () => {
    vi.mocked(request).mockImplementation(async (_path, options) => {
      if (JSON.parse(String(options?.body)).issue_key === "PLAT-3") throw new ApiError(429, "RATE_LIMITED", "Slow down");
      return { imported: 1, updated: 0, restricted: 0 };
    });
    const result = await copyIssueContent({
      workspaceId: "ws-1", credentials, items, onProgress: () => {}, pool: { sleep: async () => {}, maxRetries: 2 },
    });
    expect(result.failures).toEqual([{ issue_key: "PLAT-3", error: "Slow down" }]);
    expect(sent().filter(call => call.body.issue_key === "PLAT-3")).toHaveLength(3);
  });

  it("does nothing for an empty list", async () => {
    const progress: [number, number][] = [];
    expect(await copy([], (done, total) => progress.push([done, total]))).toEqual({ failures: [], restricted: [], removed: [], empty: [] });
    expect(request).not.toHaveBeenCalled();
    expect(progress).toEqual([]);
  });

  describe("leaving the page", () => {
    it("sends the signal with every request and starts nothing after an abort", async () => {
      const controller = new AbortController();
      vi.mocked(request).mockImplementation(async () => {
        controller.abort();
        return { imported: 1, updated: 0, restricted: 0 };
      });
      const list = Array.from({ length: 10 }, (_, i) => ({ issueId: `id-${i + 1}`, issueKey: `PLAT-${i + 1}` }));
      await expect(copyIssueContent({
        workspaceId: "ws-1", credentials, items: list, onProgress: () => {}, pool: noWait, signal: controller.signal,
      })).rejects.toMatchObject({ name: "AbortError" });
      const calls = vi.mocked(request).mock.calls;
      expect(calls.length).toBeLessThanOrEqual(4);
      expect(calls.every(([, options]) => options?.signal === controller.signal)).toBe(true);
    });

    it("returns normally without a signal", async () => {
      vi.mocked(request).mockResolvedValue({ imported: 1, updated: 0, restricted: 0 });
      await expect(copy(items)).resolves.toMatchObject({ failures: [] });
    });
  });
});
