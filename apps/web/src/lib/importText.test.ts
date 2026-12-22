import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { makeRun } from "./importRunsFake";
import {
  describeOpenRun,
  describeRecentRun,
  formatCount,
  formatSize,
  importLines,
  readingLabel,
  retryScope,
  siteOf,
  reviewHeading,
  startLabel,
  stoppedSummary,
  waitSentence,
} from "./importText";

beforeEach(() => {
  vi.useFakeTimers();
  vi.setSystemTime(new Date("2026-12-18T13:00:00Z"));
});
afterEach(() => vi.useRealTimers());

const importing = (over = {}) =>
  makeRun({
    status: "importing",
    total: 80000,
    issues: { pending: 67700, created: 12000, updated: 300, skipped: 0, failed: 0 },
    ...over,
  });

describe("formatCount and formatSize", () => {
  it("groups thousands", () => {
    expect(formatCount(80000)).toBe("80,000");
    expect(formatCount(12)).toBe("12");
  });

  it("gives megabytes below a gigabyte and gigabytes above", () => {
    expect(formatSize(1_200_000)).toBe("1.2 MB");
    expect(formatSize(73_400_320_000)).toBe("73.4 GB");
  });
});

describe("readingLabel", () => {
  it("says about only while the total is an estimate", () => {
    const run = makeRun({ status: "scanning", scanned: 12300, total: 80000, total_is_estimate: true, destination: null });
    expect(readingLabel(run)).toBe("Reading Jira: 12,300 of about 80,000 issues");
    expect(readingLabel({ ...run, total_is_estimate: false })).toBe("Reading Jira: 12,300 of 80,000 issues");
  });

  it("says that Jira is read again once the import has started", () => {
    expect(readingLabel(makeRun({ status: "scanning", scanned: 248, total: 250 }))).toBe("Reading Jira again: 248 of 250 issues");
  });

  it("leaves the total out when there is none", () => {
    expect(readingLabel(makeRun({ status: "listing", scanned: 0, total: null, total_is_estimate: true, destination: null }))).toBe(
      "Reading Jira: 0 issues",
    );
  });
});

describe("describeOpenRun", () => {
  const threeHoursAgo = () => new Date(Date.now() - 3 * 3600_000).toISOString();

  it("names the key, the destination, the counts and who started it", () => {
    expect(describeOpenRun(importing({ created_at: threeHoursAgo(), started_by_name: "John Roe" }), "Example project")).toBe(
      'KEY (example.atlassian.net) into "Example project": 12,300 of 80,000 imported. Opened about 3 hours ago, started by John Roe.',
    );
  });

  it("says not started yet before a destination is chosen, and reading Jira while it reads", () => {
    const ready = makeRun({ status: "ready", destination: null, options: null, created_at: threeHoursAgo() });
    expect(describeOpenRun(ready, null)).toBe("KEY (example.atlassian.net): not started yet. Opened about 3 hours ago, read by Jane Doe.");
    expect(describeOpenRun({ ...ready, status: "scanning" }, null)).toBe(
      "KEY (example.atlassian.net): reading Jira. Opened about 3 hours ago, read by Jane Doe.",
    );
  });

  it("leaves the name out when nobody is known", () => {
    expect(describeOpenRun(makeRun({ status: "scanning", created_by_name: null, destination: null, created_at: threeHoursAgo() }), null)).toBe(
      "KEY (example.atlassian.net): reading Jira. Opened about 3 hours ago.",
    );
  });
});

describe("describeRecentRun", () => {
  const ended = (over = {}) =>
    importing({
      status: "finished",
      total: 10,
      issues: { pending: 0, created: 10, updated: 0, skipped: 0, failed: 0 },
      created_at: "2026-11-01T10:00:00Z",
      finished_at: "2026-12-17T13:00:00Z",
      started_by_name: "John Roe",
      ...over,
    });

  it("says when it finished and who started it, or else who created it", () => {
    expect(describeRecentRun(ended(), null)).toBe(
      'KEY (example.atlassian.net) into "KEY": 10 created, 0 updated, 0 skipped, 0 failed. Finished 1 day ago, started by John Roe.',
    );
    expect(describeRecentRun(ended({ started_by_name: null }), null)).toContain("Finished 1 day ago, started by Jane Doe.");
    expect(describeRecentRun(ended({ started_by_name: null, created_by_name: null }), null)).toMatch(/Finished 1 day ago\.$/);
  });

  it("says who had Jira read when the run was stopped before it started", () => {
    expect(describeRecentRun(ended({ status: "cancelled", destination: null, started_by_name: null }), null)).toBe(
      "KEY (example.atlassian.net): nothing imported. Stopped 1 day ago, read by Jane Doe.",
    );
  });
});

describe("siteOf", () => {
  const from = (base_url: string | null) => siteOf(makeRun({ source: { ...makeRun().source, base_url } }));

  it("gives the host only, and nothing when there is no site", () => {
    expect(from("https://example.atlassian.net")).toBe("example.atlassian.net");
    expect(from("https://jira.example.test:8443/jira")).toBe("jira.example.test:8443");
    expect(from(null)).toBeNull();
  });
});

describe("stoppedSummary", () => {
  it("says how many are imported and how many are not", () => {
    expect(stoppedSummary(importing())).toBe(
      "Stopped. 12,300 of 80,000 issues are imported and stay in Kanbrix. 67,700 are not imported yet.",
    );
  });

  it("uses the singular", () => {
    const run = importing({ total: 2, issues: { pending: 1, created: 1, updated: 0, skipped: 0, failed: 0 } });
    expect(stoppedSummary(run)).toBe("Stopped. 1 of 2 issues are imported and stays in Kanbrix. 1 is not imported yet.");
  });

  it("says nothing is imported before the import started", () => {
    expect(stoppedSummary(makeRun({ status: "scanning", destination: null, options: null }))).toBe(
      "Stopped. Nothing is imported yet.",
    );
  });

  it("tells skipped and failed issues apart from those that are still to come", () => {
    const run = importing({ issues: { pending: 0, created: 100, updated: 0, skipped: 7899, failed: 1 }, total: 8000 });
    expect(stoppedSummary(run)).toBe(
      "Stopped. 100 of 8,000 issues are imported and stay in Kanbrix. 7,899 were skipped. 1 failed.",
    );
  });

  it("names the threads, files and sprints that are left", () => {
    const run = importing({
      total: 100,
      issues: { pending: 0, created: 100, updated: 0, skipped: 0, failed: 0 },
      comments: { pending_issues: 1, total_issues: 3, restricted: 0, removed: 0, failed_issues: 0 },
      files: { pending: 3, copied: 0, failed: 0, failed_issues: 0, left_out: 0, removed: 0 },
      sprints: { ...makeRun().sprints, active: 1, state: "pending" },
    });
    expect(stoppedSummary(run)).toBe(
      "Stopped. 100 of 100 issues are imported and stay in Kanbrix. 1 long comment thread, 3 files and the sprints are not copied yet.",
    );
    expect(stoppedSummary({ ...run, status: "cancelled" })).toContain("1 long comment thread, 3 files and the sprints were not copied.");
  });

  it("does not say yet of an import that was stopped for good", () => {
    expect(stoppedSummary(importing({ status: "cancelled" }))).toBe(
      "Stopped. 12,300 of 80,000 issues are imported and stay in Kanbrix. 67,700 were not imported.",
    );
    expect(stoppedSummary(makeRun({ status: "cancelled", destination: null, options: null }))).toBe("Stopped. Nothing was imported.");
  });
});

describe("importLines", () => {
  it("shows the issues line and nothing else when there is nothing else", () => {
    const lines = importLines(importing({ options: { keep_source_ids: true, import_attachments: true, import_sprints: true } }));
    expect(lines.map(line => line.label)).toEqual(["Issues: 12,300 of 80,000"]);
  });

  it("adds sprints, threads and files when there are some", () => {
    const run = importing({
      sprints: { known: true, active: 1, planned: 0, completed: 2, unknown_issues: 0, empty_issues: 0, state: "pending", reason: null, imported: 0 },
      comments: { pending_issues: 12, total_issues: 20, restricted: 0, removed: 0, failed_issues: 0 },
      files: { pending: 900, copied: 99, failed: 1, failed_issues: 1, left_out: 0, removed: 0 },
    });
    expect(importLines(run).map(line => line.label)).toEqual([
      "Issues: 12,300 of 80,000",
      "Sprints: not imported yet (3 found)",
      "Long comment threads: 8 of 20",
      "Files: 100 of 1,000 (1 failed)",
    ]);
  });

  it("has no files line for a Jira that does not copy files or when attachments are turned off", () => {
    const files = { pending: 5, copied: 0, failed: 0, failed_issues: 0, left_out: 0, removed: 0 };
    expect(importLines(importing({ files, content_copy: false })).some(line => line.id === "files")).toBe(false);
    expect(
      importLines(importing({ files, options: { keep_source_ids: true, import_attachments: false, import_sprints: true } })).some(
        line => line.id === "files",
      ),
    ).toBe(false);
  });

  it("counts the threads that are done, so that their bar has an end", () => {
    const run = importing({ comments: { pending_issues: 3, total_issues: 10, restricted: 0, removed: 0, failed_issues: 0 } });
    expect(importLines(run).find(line => line.id === "threads")).toEqual({
      id: "threads",
      label: "Long comment threads: 7 of 10",
      done: 7,
      total: 10,
    });
  });

  it("keeps the threads line, full, when every thread is done", () => {
    const run = importing({ comments: { pending_issues: 0, total_issues: 10, restricted: 0, removed: 0, failed_issues: 0 } });
    expect(importLines(run).find(line => line.id === "threads")?.label).toBe("Long comment threads: 10 of 10");
  });

  it("has no threads line when no issue has a long thread", () => {
    expect(importLines(importing()).some(line => line.id === "threads")).toBe(false);
  });
});

describe("waitSentence", () => {
  it("says what the runner waits for", () => {
    expect(waitSentence("rate_limited", 45)).toBe("Jira asks us to slow down. Continuing in 45 seconds.");
    expect(waitSentence("rate_limited", 1)).toBe("Jira asks us to slow down. Continuing in 1 second.");
    expect(waitSentence("kanbrix_busy", 4)).toBe("Kanbrix gets too many requests. Continuing in 4 seconds.");
    expect(waitSentence("unavailable", 4)).toBe("The server does not answer. Trying again in 4 seconds.");
  });

  it("says nothing of the routine wait of a busy lane", () => {
    expect(waitSentence("busy", 2)).toBeNull();
  });
});

describe("the review of a run that has a destination", () => {
  const retried = (pending: number, over = {}) =>
    makeRun({ status: "ready", total: 80000, issues: { pending, created: 80000 - pending, updated: 0, skipped: 0, failed: 0 }, ...over });

  it("says how many tickets are left, and how many there are", () => {
    expect(reviewHeading(retried(60))).toBe("60 of 80,000 Jira tickets left to import");
    expect(reviewHeading(retried(1))).toBe("1 of 80,000 Jira tickets left to import");
    expect(reviewHeading(retried(1, { total: 1 }))).toBe("1 of 1 Jira ticket left to import");
    expect(reviewHeading(retried(0))).toBe("No Jira tickets are left to import");
    expect(reviewHeading(retried(0, { total: 1 }))).toBe("No Jira tickets are left to import");
  });

  it("keeps the heading of the first review for a run without a destination", () => {
    expect(reviewHeading(retried(80000, { destination: null }))).toBe("80,000 Jira tickets in preview");
    expect(reviewHeading(retried(1, { total: 1, destination: null }))).toBe("1 Jira ticket in preview");
  });

  it("names the button for what it does", () => {
    expect(startLabel(retried(60))).toBe("Import 60 tickets");
    expect(startLabel(retried(1))).toBe("Import 1 ticket");
    expect(startLabel(retried(0))).toBe("Try again");
    expect(startLabel(retried(80000, { destination: null }))).toBe("Sync 80,000 Tickets to Kanbrix");
  });

  it("says only what is tried again", () => {
    const run = retried(0, { comments: { pending_issues: 1, total_issues: 1, restricted: 0, removed: 0, failed_issues: 0 } });
    expect(retryScope(run)).toBe("Only comments that failed are tried again.");
    expect(retryScope(retried(0))).toBeNull();
    const files = { pending: 2, copied: 0, failed: 0, failed_issues: 0, left_out: 0, removed: 0 };
    // A thread is also read again for a file in it, and the run does not say which of the two it was.
    expect(retryScope({ ...run, files })).toBe("Only comments or files that failed are tried again.");
    expect(retryScope({ ...run, files }, true)).toBe("Only comments and files that failed are tried again.");
    expect(retryScope({ ...run, files }, false)).toBe("Only files that failed are tried again.");
    expect(retryScope(retried(5, { comments: run.comments }))).toBeNull();
  });
});
