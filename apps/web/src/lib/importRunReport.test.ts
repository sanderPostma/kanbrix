// @vitest-environment jsdom
import { afterEach, describe, expect, it, vi } from "vitest";
import { FakeServer, RUN, WS, fail, makeRun, ok } from "./importRunsFake";
import { downloadReport } from "./importReport";

afterEach(() => {
  vi.unstubAllGlobals();
  vi.restoreAllMocks();
});

function readBlob(blob: Blob) {
  return new Promise<string>((resolve, reject) => {
    const reader = new FileReader();
    reader.onload = () => resolve(String(reader.result));
    reader.onerror = () => reject(reader.error);
    reader.readAsText(blob);
  });
}

type Rows = Record<string, unknown[]>;
type Collision = { row: number; external_id: string; assigned_number: number };
const SECTIONS = ["outcomes", "number_collisions", "content_failures", "restricted_comments", "restricted_files", "removed_files", "removed_comments", "empty_comments"];

/** Serves each section in pages of the size that was asked for, with the row index as cursor. */
function serve(rows: Rows, run = makeRun()) {
  const server = new FakeServer(run);
  server.on("report", call => {
    const section = String(call.query.get("section"));
    const all = rows[section] ?? [];
    const after = Number(call.query.get("after") ?? 0);
    const limit = Number(call.query.get("limit"));
    const page = all.slice(after, after + limit);
    const next = after + limit < all.length ? String(after + limit) : null;
    return ok({ rows: page, next });
  });
  return server.install();
}

/** What the page puts into the file after a single import today (ExternalSyncPanel). */
function today(rows: Rows, o: { project: string; created: number; updated: number; skipped: number; sprints: number; state?: string; reason?: string | null; unknown?: number; excluded: string[] }) {
  return JSON.stringify(
    {
      project: o.project,
      source: "jira",
      created: o.created,
      updated: o.updated,
      skipped: o.skipped,
      sprints: o.sprints,
      sprints_state: o.state ?? "done",
      sprints_reason: o.reason ?? null,
      sprints_unknown_issues: o.unknown ?? 0,
      excluded_fields: o.excluded,
      outcomes: rows.outcomes ?? [],
      number_collisions: ((rows.number_collisions ?? []) as Collision[]).map(row => ({
        source_key: row.external_id,
        issue_key: `${o.project}-${row.assigned_number}`,
        ...row,
      })),
      content_failures: rows.content_failures ?? [],
      restricted_comments: rows.restricted_comments ?? [],
      restricted_files: rows.restricted_files ?? [],
      removed_files: rows.removed_files ?? [],
      removed_comments: rows.removed_comments ?? [],
      empty_comments: rows.empty_comments ?? [],
    },
    null,
    2,
  );
}

const sample: Rows = {
  outcomes: [
    { row: 1, external_id: "KEY-1", issue_id: "i-1", result: "created" },
    { row: 2, external_id: "KEY-2", issue_id: "i-2", result: "updated" },
    { row: 3, external_id: "KEY-3", result: "skipped", reason: "Moved in Jira" },
    { row: 4, external_id: null, source_issue_id: "10004", result: "not_imported" },
  ],
  number_collisions: [{ row: 1, external_id: "KEY-1", issue_id: "i-1", requested_number: 1, assigned_number: 90001 }],
  removed_files: [{ issue_key: "KEY-2", files: ["c.png"] }],
  content_failures: [{ issue_key: "KEY-12", error: "shot.png: refused" }],
  restricted_comments: [{ issue_key: "KEY-12", count: 2 }],
  restricted_files: [{ issue_key: "KEY-13", files: ["a.png", "b.png"] }],
  removed_comments: [{ issue_key: "KEY-14", count: 1 }],
  empty_comments: [{ issue_key: "KEY-15", count: 3 }],
};
const run = () =>
  makeRun({
    status: "finished",
    issues: { pending: 0, created: 1, updated: 1, skipped: 1, failed: 0 },
    sprints: { known: true, active: 1, planned: 0, completed: 1, unknown_issues: 0, empty_issues: 0, state: "done", reason: null, imported: 2 },
  });

describe("downloadReport", () => {
  it("builds the same file as the page does today for the same data", async () => {
    serve(sample, run());
    const blob = await downloadReport(WS, RUN);
    expect(blob.type).toBe("application/json");
    expect(await readBlob(blob)).toBe(
      today(sample, { project: "KEY", created: 1, updated: 1, skipped: 1, sprints: 2, excluded: [] }),
    );
  });

  it("builds the same file when every section is empty", async () => {
    serve({}, run());
    expect(await readBlob(await downloadReport(WS, RUN))).toBe(
      today({}, { project: "KEY", created: 1, updated: 1, skipped: 1, sprints: 2, excluded: [] }),
    );
  });

  it.each([
    ["files are turned off", { options: { keep_source_ids: true, import_attachments: false, import_sprints: true } }, ["attachments"]],
    ["sprints are turned off and the project has some", { options: { keep_source_ids: true, import_attachments: true, import_sprints: false } }, ["sprints"]],
    ["the source copies no content", { content_copy: false }, ["attachments", "comments"]],
  ])("names the left-out fields when %s", async (_name, over, excluded) => {
    serve(sample, { ...run(), ...over });
    const report = JSON.parse(await readBlob(await downloadReport(WS, RUN)));
    expect(report.excluded_fields).toEqual(excluded);
  });

  it("reads every section in pages of 1,000 and follows the cursors", async () => {
    const outcomes = Array.from({ length: 2500 }, (_, i) => ({ row: i + 1, external_id: `KEY-${i + 1}`, result: "created" }));
    const server = serve({ ...sample, outcomes }, run());
    const report = JSON.parse(await readBlob(await downloadReport(WS, RUN)));
    expect(report.outcomes).toEqual(outcomes);
    const calls = server.calls("report");
    expect(calls.filter(call => call.query.get("section") === "outcomes").map(call => call.query.get("after"))).toEqual([null, "1000", "2000"]);
    expect(calls.every(call => call.query.get("limit") === "1000")).toBe(true);
    expect([...new Set(calls.map(call => call.query.get("section")))].sort()).toEqual([...SECTIONS].sort());
    expect(calls.length).toBe(3 + SECTIONS.length - 1);
  });

  it("does not need the whole object: 80,000 rows are written page by page", async () => {
    const outcomes = Array.from({ length: 80_000 }, (_, i) => ({ row: i + 1, external_id: `KEY-${i + 1}`, result: "created" }));
    serve({ outcomes }, run());
    const sizes: number[] = [];
    const original = JSON.stringify;
    vi.spyOn(JSON, "stringify").mockImplementation(((value: unknown, ...rest: [never, never]) => {
      if (value && typeof value === "object") {
        const arrays = Array.isArray(value) ? [value] : Object.values(value).filter(Array.isArray);
        for (const array of arrays) sizes.push(array.length);
      }
      return original(value, ...rest);
    }) as typeof JSON.stringify);
    const blob = await downloadReport(WS, RUN);
    vi.restoreAllMocks();
    expect(Math.max(...sizes)).toBeLessThanOrEqual(1000);
    const report = JSON.parse(await readBlob(blob));
    expect(report.outcomes).toHaveLength(80_000);
    expect(report.outcomes[79_999].external_id).toBe("KEY-80000");
  }, 60_000);

  it("says what became of the sprints, why, and how many issues have sprints that nobody could read", async () => {
    const reason = "The sprints could not be written.";
    serve(sample, { ...run(), sprints: { ...run().sprints, state: "failed", reason, unknown_issues: 4, imported: 0 } });
    expect(await readBlob(await downloadReport(WS, RUN))).toBe(
      today(sample, { project: "KEY", created: 1, updated: 1, skipped: 1, sprints: 0, state: "failed", reason, unknown: 4, excluded: [] }),
    );
  });

  it("names the sprints as left out when they were turned off and Jira has none any more", async () => {
    const off = { keep_source_ids: true, import_attachments: true, import_sprints: false };
    serve(sample, { ...run(), options: off, sprints: { ...run().sprints, active: 0, completed: 0, empty_issues: 3 } });
    expect(JSON.parse(await readBlob(await downloadReport(WS, RUN))).excluded_fields).toEqual(["sprints"]);
  });

  describe("when a page fails", () => {
    async function settle<T>(promise: Promise<T>) {
      let result: { value: T } | { error: unknown } | undefined;
      promise.then(
        value => {
          result = { value };
        },
        (error: unknown) => {
          result = { error };
        },
      );
      for (let elapsed = 0; !result && elapsed < 200_000; elapsed += 500) await vi.advanceTimersByTimeAsync(500);
      return result;
    }
    afterEach(() => vi.useRealTimers());

    it("asks for the same page again, after the waits of a step", async () => {
      vi.useFakeTimers();
      const server = serve(sample, run());
      const page = server.handlers.report;
      const bad = [fail(503, "UNAVAILABLE", "Down"), fail(500, "INTERNAL_ERROR", "Boom"), fail(429, "AUTH_BUSY", "Please retry shortly", { "retry-after": "7" })];
      server.on("report", (call, index, ctx) => bad[index] ?? page(call, index, ctx));
      const from = Date.now();
      expect(await settle(downloadReport(WS, RUN))).toHaveProperty("value");
      expect(server.calls("report").slice(0, 4).map(call => [call.query.get("section"), call.at - from])).toEqual([
        ["outcomes", 0],
        ["outcomes", 2000],
        ["outcomes", 6000],
        ["outcomes", 13_000],
      ]);
    });

    it("gives up after the sixth failure in a row, and at once on an answer that will not change", async () => {
      vi.useFakeTimers();
      const server = serve(sample, run()).on("report", () => fail(500, "INTERNAL_ERROR", "Boom"));
      expect(await settle(downloadReport(WS, RUN))).toHaveProperty("error");
      expect(server.calls("report")).toHaveLength(6);
      const other = serve(sample, run()).on("report", () => fail(403, "FORBIDDEN", "No access"));
      expect(await settle(downloadReport(WS, RUN))).toHaveProperty("error.message", "No access");
      expect(other.calls("report")).toHaveLength(1);
    });
  });

  it.each([
    ["the status", { status: "ready" as const }],
    ["a count", { files: { ...run().files, copied: 5 } }],
    ["the number of collisions", { number_collision_count: 2 }],
    ["the number of removed files", { files: { ...run().files, removed: 1 } }],
  ])("gives no file when %s changed meanwhile", async (_what, over) => {
    const server = serve(sample, run());
    server.on("get", (_call, index) => ok(index === 0 ? run() : { ...run(), ...over }));
    await expect(downloadReport(WS, RUN)).rejects.toThrow("The import changed while the report was downloaded. Download it again.");
    expect(server.calls("get")).toHaveLength(2);
  });

  it("gives no file of a run that is at work again", async () => {
    const server = serve(sample, { ...run(), status: "importing" });
    await expect(downloadReport(WS, RUN)).rejects.toThrow("This import is at work again");
    expect(server.calls("report")).toHaveLength(0);
  });

  it("stops when the signal is aborted", async () => {
    const server = serve(sample, run());
    const controller = new AbortController();
    controller.abort();
    await expect(downloadReport(WS, RUN, controller.signal)).rejects.toMatchObject({ name: "AbortError" });
    expect(server.seen).toEqual([]);
  });
});
