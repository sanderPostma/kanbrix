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
    expect(result).toEqual({ failures: [], restricted: [], restrictedFiles: [], removedFiles: [], removed: [], empty: [] });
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

  it("lists the files removed from each issue in import order, also without a file request", async () => {
    vi.mocked(request).mockImplementation(async (_path, options) => {
      const key = JSON.parse(String(options?.body)).issue_key as string;
      return {
        imported: 0, updated: 0, restricted: 1,
        removed_files: { "PLAT-1": ["a.png", "b.png"], "PLAT-2": [], "PLAT-3": ["c.png"] }[key],
      };
    });
    const result = await copy(items);
    expect(result.removedFiles).toEqual([{ issue_key: "PLAT-1", files: ["a.png", "b.png"] }, { issue_key: "PLAT-3", files: ["c.png"] }]);
    expect(sent().filter(call => call.path.endsWith("/attachments"))).toHaveLength(0);
  });

  it("treats a response without removed files as none", async () => {
    vi.mocked(request).mockResolvedValue({ imported: 0, updated: 0, restricted: 1 });
    expect((await copy(items)).removedFiles).toEqual([]);
  });

  it("treats a response without a restricted count as none", async () => {
    vi.mocked(request).mockResolvedValue({ imported: 1, updated: 0 });
    expect(await copy(items)).toEqual({ failures: [], restricted: [], restrictedFiles: [], removedFiles: [], removed: [], empty: [] });
  });

  it("handles an issue without comments", async () => {
    vi.mocked(request).mockResolvedValue({ imported: 0, updated: 0, restricted: 0 });
    expect(await copy([items[0]])).toEqual({ failures: [], restricted: [], restrictedFiles: [], removedFiles: [], removed: [], empty: [] });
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
    expect(result).toEqual({ failures: [], restricted: [{ issue_key: "PLAT-1", count: 1 }], restrictedFiles: [], removedFiles: [], removed: [], empty: [] });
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
    expect(await copy([], (done, total) => progress.push([done, total]))).toEqual({ failures: [], restricted: [], restrictedFiles: [], removedFiles: [], removed: [], empty: [] });
    expect(request).not.toHaveBeenCalled();
    expect(progress).toEqual([]);
  });

  describe("attachments", () => {
    const file = (n: number) => ({ id: `att-${n}`, filename: `file-${n}.png`, size: 10, mime_type: "image/png" });
    const withFiles = (issueKey: string, issueId: string, count: number): ContentItem => ({
      issueId, issueKey, attachments: Array.from({ length: count }, (_, i) => file(i + 1)),
    });
    const fileRequests = () => sent().filter(call => call.path.endsWith("/attachments"));
    const commentRequests = () => sent().filter(call => call.path.endsWith("/comments"));
    const fileId = (call: ReturnType<typeof sent>[number]) => (call.body.attachments as { id: string }[])[0].id;
    const rateLimited = () => new ApiError(429, "RATE_LIMITED", "Jira rate limit");

    it("posts one request per file with only its id and what the comments reported, after the comments", async () => {
      vi.mocked(request).mockImplementation(async path =>
        path.endsWith("/attachments")
          ? { imported: 1, skipped: 0, failed: [], left_out: [] }
          : { imported: 1, updated: 0, restricted: 1, restricted_files: ["plan.pdf"], restricted_files_also_public: ["both.png"] });
      const result = await copy([withFiles("PLAT-1", "id-1", 2)]);
      expect(result).toEqual({ failures: [], restricted: [{ issue_key: "PLAT-1", count: 1 }], restrictedFiles: [], removedFiles: [], removed: [], empty: [] });
      const calls = sent();
      expect(calls.map(call => call.path.split("/").pop())).toEqual(["comments", "attachments", "attachments"]);
      expect(calls.slice(1).map(call => call.body.attachments)).toEqual([[{ id: "att-1" }], [{ id: "att-2" }]]);
      // Name, size and type come from Jira, and the server needs no full list.
      expect(calls.slice(1).every(call => !("all_attachments" in call.body))).toBe(true);
      expect(calls.slice(1).map(call => call.body.comment_files)).toEqual([
        { restricted: ["plan.pdf"], also_public: ["both.png"], restricted_unnamed: false, public: [] },
        { restricted: ["plan.pdf"], also_public: ["both.png"], restricted_unnamed: false, public: [] },
      ]);
    });

    it("passes on that a restricted comment embeds a file without a name, with the public names", async () => {
      vi.mocked(request).mockImplementation(async path =>
        path.endsWith("/attachments")
          ? { imported: 0, skipped: 0, failed: [], left_out: ["file-1.png"] }
          : { imported: 1, updated: 0, restricted: 1, restricted_unnamed: true, public_files: ["used.png"] });
      const result = await copy([withFiles("PLAT-1", "id-1", 1)]);
      expect(sent()[1].body.comment_files).toEqual({ restricted: [], also_public: [], restricted_unnamed: true, public: ["used.png"] });
      expect(result.restrictedFiles).toEqual([{ issue_key: "PLAT-1", files: ["file-1.png"] }]);
    });

    it("passes the public names on whenever the comments report a restricted file, named or not", async () => {
      vi.mocked(request).mockImplementation(async path =>
        path.endsWith("/attachments")
          ? { imported: 0, skipped: 0, failed: [], left_out: ["file-1.png"] }
          : { imported: 1, updated: 0, restricted: 1, restricted_files: ["Quarterly numbers"], public_files: ["used.png"] });
      await copy([withFiles("PLAT-1", "id-1", 1)]);
      expect(sent()[1].body.comment_files).toEqual({ restricted: ["Quarterly numbers"], also_public: [], restricted_unnamed: false, public: ["used.png"] });
    });

    it("reports a file that Jira lists without an id by its name and the server's reason", async () => {
      vi.mocked(request).mockImplementation(async path =>
        path.endsWith("/attachments")
          ? { imported: 0, skipped: 0, failed: [{ filename: "no-id.png", reason: "Jira gave no id for this file" }], left_out: [] }
          : { imported: 1, updated: 0, restricted: 0 });
      const item: ContentItem = { issueId: "id-1", issueKey: "PLAT-1", attachments: [{ id: "missing:0", filename: "no-id.png", size: 0 }] };
      const result = await copy([item]);
      expect(fileRequests().map(fileId)).toEqual(["missing:0"]);
      expect(result.failures).toEqual([{ issue_key: "PLAT-1", error: "no-id.png: Jira gave no id for this file" }]);
    });

    it("passes empty lists on when the comments response has none", async () => {
      vi.mocked(request).mockImplementation(async path =>
        path.endsWith("/attachments") ? { imported: 1, skipped: 0, failed: [] } : { imported: 1, updated: 0, restricted: 0 });
      await copy([withFiles("PLAT-1", "id-1", 1)]);
      expect(sent()[1].body.comment_files).toEqual({ restricted: [], also_public: [], restricted_unnamed: false, public: [] });
    });

    it("lists the files the server left out per issue and names a file that is not on the issue", async () => {
      vi.mocked(request).mockImplementation(async (path, options) => {
        if (path.endsWith("/comments")) return { imported: 1, updated: 0, restricted: 1 };
        const id = (JSON.parse(String(options?.body)).attachments as { id: string }[])[0].id;
        if (id === "att-1") return { imported: 0, skipped: 0, failed: [], left_out: ["file-1.png"] };
        if (id === "att-2") return { imported: 0, skipped: 0, failed: [{ filename: "att-2", reason: "Not attached to this issue in Jira" }], left_out: [] };
        return { imported: 1, skipped: 0, failed: [], left_out: [] };
      });
      const result = await copy([withFiles("PLAT-1", "id-1", 3), withFiles("PLAT-2", "id-2", 1)]);
      expect(result.restrictedFiles).toEqual([{ issue_key: "PLAT-1", files: ["file-1.png"] }, { issue_key: "PLAT-2", files: ["file-1.png"] }]);
      expect(result.failures).toEqual([
        { issue_key: "PLAT-1", error: "file-2.png: Not attached to this issue in Jira" },
      ]);
    });

    it("copies no files of an issue whose comments could not be read and says so once", async () => {
      vi.mocked(request).mockImplementation(async path => {
        if (path.endsWith("/comments")) throw new ApiError(400, "BAD_REQUEST", "Jira refused");
        return { imported: 1, skipped: 0, failed: [] };
      });
      const result = await copy([withFiles("PLAT-1", "id-1", 3), { issueId: "id-2", issueKey: "PLAT-2" }]);
      expect(fileRequests()).toHaveLength(0);
      expect(result.failures).toEqual([
        { issue_key: "PLAT-1", error: "Files were not copied because the comments or the attachment list could not be read. Run the import again." },
        { issue_key: "PLAT-1", error: "Jira refused" },
        { issue_key: "PLAT-2", error: "Jira refused" },
      ]);
    });

    it("keeps going after a failed and an exhausted file and reports both", async () => {
      vi.mocked(request).mockImplementation(async (path, options) => {
        if (path.endsWith("/comments")) return { imported: 1, updated: 0, restricted: 0 };
        const id = (JSON.parse(String(options?.body)).attachments as { id: string }[])[0].id;
        if (id === "att-1") throw new ApiError(404, "NOT_FOUND", "Not found in Jira");
        if (id === "att-2") throw rateLimited();
        return { imported: 1, skipped: 0, failed: [] };
      });
      const result = await copyIssueContent({
        workspaceId: "ws-1", credentials, items: [withFiles("PLAT-1", "id-1", 3)], onProgress: () => {},
        pool: { sleep: async () => {}, maxRetries: 2 },
      });
      expect(result.failures).toEqual([
        { issue_key: "PLAT-1", error: "file-1.png: Not found in Jira" },
        { issue_key: "PLAT-1", error: "file-2.png: Jira rate limit" },
      ]);
      expect(commentRequests()).toHaveLength(1);
      const requested = fileRequests().map(fileId);
      expect(requested.filter(id => id === "att-1")).toHaveLength(1);
      expect(requested.filter(id => id === "att-2")).toHaveLength(3);
      expect(requested.filter(id => id === "att-3")).toHaveLength(1);
    });

    it("retries only the rate-limited file request, never the ones that succeeded", async () => {
      let limited = false;
      vi.mocked(request).mockImplementation(async (path, options) => {
        if (path.endsWith("/comments")) return { imported: 1, updated: 0, restricted: 0 };
        const id = (JSON.parse(String(options?.body)).attachments as { id: string }[])[0].id;
        if (id === "att-2" && !limited) {
          limited = true;
          throw rateLimited();
        }
        return { imported: 1, skipped: 0, failed: [] };
      });
      const result = await copy([withFiles("PLAT-1", "id-1", 3)]);
      expect(result.failures).toEqual([]);
      expect(commentRequests()).toHaveLength(1);
      expect(fileRequests().map(fileId)).toEqual(["att-1", "att-2", "att-2", "att-3"]);
    });

    it("reports a comments request that stays rate limited and copies no files", async () => {
      vi.mocked(request).mockImplementation(async path => {
        if (path.endsWith("/comments")) throw rateLimited();
        return { imported: 1, skipped: 0, failed: [] };
      });
      const result = await copyIssueContent({
        workspaceId: "ws-1", credentials, items: [withFiles("PLAT-1", "id-1", 2)], onProgress: () => {},
        pool: { sleep: async () => {}, maxRetries: 1 },
      });
      expect(result.failures.map(failure => failure.error)).toEqual([
        "Files were not copied because the comments or the attachment list could not be read. Run the import again.",
        "Jira rate limit",
      ]);
      expect(commentRequests()).toHaveLength(2);
      expect(fileRequests()).toHaveLength(0);
    });

    it("reports failures the server lists per file as filename: reason", async () => {
      vi.mocked(request).mockImplementation(async (path, options) => {
        if (path.endsWith("/comments")) return { imported: 1, updated: 0, restricted: 0 };
        const id = (JSON.parse(String(options?.body)).attachments as { id: string }[])[0].id;
        return id === "att-1"
          ? { imported: 0, skipped: 0, failed: [{ filename: "file-1.png", reason: "File is larger than 100 MiB" }] }
          : { imported: 1, skipped: 0, failed: [] };
      });
      const result = await copy([withFiles("PLAT-1", "id-1", 2)]);
      expect(result.failures).toEqual([{ issue_key: "PLAT-1", error: "file-1.png: File is larger than 100 MiB" }]);
    });

    it("orders failures by issue position, then message, whatever finishes first", async () => {
      vi.mocked(request).mockImplementation(async (path, options) => {
        const body = JSON.parse(String(options?.body));
        // The first issue is the slowest, so it completes last.
        if (body.issue_id === "id-1") await new Promise(resolve => setTimeout(resolve, 20));
        if (path.endsWith("/comments")) return { imported: 1, updated: 0, restricted: 0 };
        throw new ApiError(502, "BAD_REQUEST", "Jira refused");
      });
      const result = await copy([withFiles("PLAT-1", "id-1", 2), withFiles("PLAT-2", "id-2", 1)]);
      expect(result.failures).toEqual([
        { issue_key: "PLAT-1", error: "file-1.png: Jira refused" },
        { issue_key: "PLAT-1", error: "file-2.png: Jira refused" },
        { issue_key: "PLAT-2", error: "file-1.png: Jira refused" },
      ]);
    });
  });

  describe("leaving the page", () => {
    const withFiles = (issueKey: string, issueId: string): ContentItem => ({
      issueId, issueKey, attachments: [{ id: "att-1", filename: "file-1.png", size: 10, mime_type: null }],
    });

    it("sends the signal with every request and starts nothing after an abort", async () => {
      const controller = new AbortController();
      vi.mocked(request).mockImplementation(async () => {
        controller.abort();
        return { imported: 1, updated: 0, restricted: 0 };
      });
      const list = Array.from({ length: 10 }, (_, i) => withFiles(`PLAT-${i + 1}`, `id-${i + 1}`));
      await expect(copyIssueContent({
        workspaceId: "ws-1", credentials, items: list, onProgress: () => {}, pool: noWait, signal: controller.signal,
      })).rejects.toMatchObject({ name: "AbortError" });
      const calls = vi.mocked(request).mock.calls;
      expect(calls.length).toBeLessThanOrEqual(4);
      expect(calls.every(([, options]) => options?.signal === controller.signal)).toBe(true);
      expect(calls.every(([path]) => path.endsWith("/comments"))).toBe(true);
    });

    it("stops between the comments and the files of an issue", async () => {
      const controller = new AbortController();
      vi.mocked(request).mockImplementation(async () => {
        controller.abort();
        return { imported: 1, updated: 0, restricted: 0 };
      });
      await expect(copyIssueContent({
        workspaceId: "ws-1", credentials, items: [withFiles("PLAT-1", "id-1")], onProgress: () => {}, pool: noWait,
        signal: controller.signal,
      })).rejects.toMatchObject({ name: "AbortError" });
      expect(vi.mocked(request)).toHaveBeenCalledTimes(1);
    });

    it("returns normally without a signal", async () => {
      vi.mocked(request).mockResolvedValue({ imported: 1, updated: 0, restricted: 0 });
      await expect(copy(items)).resolves.toMatchObject({ failures: [] });
    });
  });
});
