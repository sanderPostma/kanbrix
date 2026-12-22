import { fireEvent, screen, waitFor, within } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { TOKEN, fail, makeRun, networkError, ok, step } from "../lib/importRunsFake";
import type { ImportRun } from "../lib/importRuns";
import {
  announcer,
  answerWith,
  captureDownloads,
  connect,
  continueRun,
  holdSteps,
  importingRun,
  openRuns,
  readBlob,
  server,
  setUp,
  shown,
  tearDown,
  threeHoursAgo,
} from "./jiraImportKit";
import { chooseDestination, held, pass, pressStart, renderPage } from "./jiraImportPage";
vi.mock("../context/WorkspaceContext", async () => {
  const kit = await import("./jiraImportKit");
  return { useWorkspace: () => kit.workspace };
});
vi.mock("./ui/Toast", async () => {
  const kit = await import("./jiraImportKit");
  return { useToast: () => ({ toast: kit.toast }) };
});

beforeEach(() => setUp());
afterEach(tearDown);


const daysAgo = (days: number) => new Date(Date.now() - days * 86_400_000).toISOString();
const finishedRun = (over: Partial<ImportRun> = {}) =>
  importingRun({ status: "finished", issues: { pending: 0, created: 79_000, updated: 990, skipped: 0, failed: 10 }, created_at: daysAgo(40), finished_at: threeHoursAgo(), ...over });

/** The result of a run, opened from the list. */
async function showResult(run = finishedRun()) {
  openRuns(run);
  const view = renderPage();
  fireEvent.click(await screen.findByRole("button", { name: "Show result" }));
  await screen.findByRole("heading", { name: /^Import (finished|stopped)$/ });
  return view;
}

function retryWithToken() {
  fireEvent.click(screen.getByRole("button", { name: "Retry what failed" }));
  fireEvent.change(screen.getByLabelText("Jira API Token"), { target: { value: TOKEN } });
  fireEvent.click(screen.getByRole("button", { name: "Retry" }));
}

async function importing(over: Partial<ImportRun> = {}) {
  openRuns(importingRun(over));
  renderPage();
  await continueRun(server.run);
  await screen.findByRole("heading", { name: "Importing" });
}

describe("recent imports", () => {
  it("lists what finished and what was stopped in the last 30 days, newest first, ten at most", async () => {
    const old = finishedRun({ id: "r-old", created_at: daysAgo(31), finished_at: daysAgo(31), source: { ...finishedRun().source, project_key: "OLD" } });
    const many = Array.from({ length: 12 }, (_, n) =>
      finishedRun({ id: `r-${n}`, created_at: daysAgo(40 - n), finished_at: daysAgo(n + 1), started_by_name: "John Roe", source: { ...finishedRun().source, project_key: `K${n}` } }),
    );
    const stopped = importingRun({ id: "r-s", status: "cancelled", created_at: daysAgo(40), finished_at: threeHoursAgo() });
    server.on("list", () => ok({ runs: [old, ...many.slice(6), importingRun({ id: "r-open" }), stopped, ...many.slice(0, 6)] }));
    renderPage();
    const items = within(await screen.findByRole("region", { name: "Recent imports" })).getAllByRole("listitem");
    expect(items).toHaveLength(10);
    expect(items[0]).toHaveTextContent('KEY (example.atlassian.net) into "Example project": 12,300 of 80,000 imported. Stopped about 3 hours ago, started by Jane Doe.');
    expect(items[1]).toHaveTextContent('K0 (example.atlassian.net) into "Example project": 79,000 created, 990 updated, 0 skipped, 10 failed. Finished 1 day ago, started by John Roe.');
    expect(items[9]).toHaveTextContent("K8 (example.atlassian.net) into");
  });

  it("opens the result of a finished run, with its report and the retry", async () => {
    await showResult();
    expect(screen.getByText("KEY: 79,000 created, 990 updated, 0 skipped, 10 failed.")).toBeInTheDocument();
    const { blobs } = captureDownloads();
    fireEvent.click(screen.getByRole("button", { name: "Download import report" }));
    await waitFor(() => expect(blobs).toHaveLength(1));
    retryWithToken();
    expect(await screen.findByRole("heading", { name: "10 of 80,000 Jira tickets left to import" })).toBeInTheDocument();
  });

  it("opens the result of a stopped run, with its report and no retry", async () => {
    await showResult(importingRun({ status: "cancelled", finished_at: threeHoursAgo() }));
    expect(screen.queryByRole("button", { name: "Retry what failed" })).not.toBeInTheDocument();
    const { blobs } = captureDownloads();
    fireEvent.click(screen.getByRole("button", { name: "Download import report" }));
    await waitFor(() => expect(blobs).toHaveLength(1));
    expect(JSON.parse(await readBlob(blobs[0])).created).toBe(12_000);
  });

  it("says so when the run is at work again, or cannot be read", async () => {
    openRuns(finishedRun());
    server.on("get", (_call, index) => (index === 0 ? ok(importingRun()) : fail(404, "NOT_FOUND", "Import run not found")));
    renderPage();
    fireEvent.click(await screen.findByRole("button", { name: "Show result" }));
    expect(await screen.findByRole("alert")).toHaveTextContent("This import is at work again. Continue it from the unfinished imports.");
    fireEvent.click(await screen.findByRole("button", { name: "Show result" }));
    await waitFor(() => expect(screen.getByRole("alert")).toHaveTextContent("Import run not found"));
  });
});

describe("the lists of runs", () => {
  it("are loaded again when the start of the page is shown after a run, and show nothing old", async () => {
    const { client } = renderPage();
    await waitFor(() => expect(server.calls("list")).toHaveLength(2));
    connect();
    await screen.findByRole("heading", { name: /in preview/ });
    await chooseDestination();
    pressStart();
    await screen.findByRole("heading", { name: "Import finished" });
    const before = server.calls("list").length;
    expect(client.getQueryCache().findAll({ queryKey: ["import-runs"] })).toHaveLength(0);
    server.on("list", () => ok({ runs: [server.run] }));
    fireEvent.click(screen.getByRole("button", { name: "Start another import" }));
    expect(await screen.findByText(/250 created/)).toBeInTheDocument();
    expect(server.calls("list")).toHaveLength(before + 2);
  });

  it("offer to load again when that failed", async () => {
    server.on("list", (_call, index) => (index < 4 ? fail(403, "FORBIDDEN", "No") : ok({ runs: [importingRun()] })));
    renderPage();
    expect(await screen.findByText(/Could not load the unfinished imports/)).toBeInTheDocument();
    server.on("list", () => ok({ runs: [importingRun()] }));
    fireEvent.click(screen.getAllByRole("button", { name: "Try again" })[0]);
    expect(await screen.findByText("Unfinished imports")).toBeInTheDocument();
  });
});

describe("a retry that fails", () => {
  it("says why, on the result", async () => {
    await showResult();
    server.on("retry", () => fail(409, "CONFLICT", "Nothing to retry"));
    retryWithToken();
    expect(await screen.findByRole("alert")).toHaveTextContent("Nothing to retry");
    expect(screen.getByRole("heading", { name: "Import finished" })).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "Retry" })).toBeInTheDocument();
  });

  it("goes on when the retry was made, here without an answer or by somebody else", async () => {
    await showResult();
    const original = server.handlers.retry;
    server.on("retry", (call, index, ctx) => {
      void original(call, index, ctx);
      throw networkError();
    });
    retryWithToken();
    expect(await screen.findByRole("heading", { name: "10 of 80,000 Jira tickets left to import" })).toBeInTheDocument();
  });

  it("does not replace the page that came after it", async () => {
    await showResult();
    const answer = held<void>();
    server.on("retry", async () => {
      await answer.promise;
      return answerWith(importingRun());
    });
    retryWithToken();
    await waitFor(() => expect(server.calls("retry")).toHaveLength(1));
    fireEvent.click(screen.getByRole("button", { name: "Start another import" }));
    await screen.findByLabelText("Jira Base URL");
    answer.release();
    await new Promise(resolve => setTimeout(resolve, 50));
    expect(screen.getByLabelText("Jira Base URL")).toBeInTheDocument();
    expect(screen.getByRole("button", { name: /Fetch & Preview/ })).toBeEnabled();
    expect(server.calls("step")).toHaveLength(0);
  });

  it("has the same for a run that is created while another one is continued", async () => {
    openRuns(importingRun());
    holdSteps();
    const answer = held<void>();
    server.on("create", async () => {
      await answer.promise;
      return ok(makeRun({ id: "run-2", status: "ready" }), 201);
    });
    renderPage();
    await screen.findByText("Unfinished imports");
    connect();
    await waitFor(() => expect(server.calls("create")).toHaveLength(1));
    await continueRun(server.run);
    await screen.findByRole("heading", { name: "Importing" });
    answer.release();
    await new Promise(resolve => setTimeout(resolve, 50));
    expect(screen.getByRole("heading", { name: "Importing" })).toBeInTheDocument();
  });
});

describe("the note that somebody else started the import", () => {
  it("goes with the import it is about: not into the review of a retry", async () => {
    renderPage();
    connect();
    await screen.findByRole("heading", { name: /in preview/ });
    await chooseDestination();
    server.on("start", () => answerWith(finishedRun({ mapping: { Open: "column-2" } })));
    pressStart();
    expect(await screen.findByText(/Your choices were not used/)).toBeInTheDocument();
    retryWithToken();
    await screen.findByRole("heading", { name: /left to import/ });
    expect(screen.queryByText(/Your choices were not used/)).not.toBeInTheDocument();
  });
});

describe("the download of the report", () => {
  function holdReport() {
    const answer = held<void>();
    server.on("report", async () => {
      await answer.promise;
      return ok({ rows: [], next: null });
    });
    return answer;
  }

  it("ends when its screen is left, and saves nothing", async () => {
    await showResult();
    const { blobs } = captureDownloads();
    const answer = holdReport();
    fireEvent.click(screen.getByRole("button", { name: "Download import report" }));
    await waitFor(() => expect(server.calls("report")).toHaveLength(1));
    fireEvent.click(screen.getByRole("button", { name: "Start another import" }));
    await screen.findByLabelText("Jira Base URL");
    expect(server.calls("report")[0].signal?.aborted).toBe(true);
    answer.release();
    await new Promise(resolve => setTimeout(resolve, 50));
    expect(server.calls("report")).toHaveLength(1);
    expect(blobs).toHaveLength(0);
  });

  it("keeps the retry back while it runs, and the other way round", async () => {
    await showResult();
    captureDownloads();
    fireEvent.click(screen.getByRole("button", { name: "Retry what failed" }));
    fireEvent.change(screen.getByLabelText("Jira API Token"), { target: { value: TOKEN } });
    const report = holdReport();
    fireEvent.click(screen.getByRole("button", { name: "Download import report" }));
    expect(screen.getByRole("button", { name: "Retry" })).toBeDisabled();
    report.release();
    await waitFor(() => expect(screen.getByRole("button", { name: "Retry" })).toBeEnabled());
    server.on("retry", () => new Promise(() => undefined));
    fireEvent.click(screen.getByRole("button", { name: "Retry" }));
    await waitFor(() => expect(screen.getByRole("button", { name: "Download import report" })).toBeDisabled());
  });

  it("says on the page that the import changed meanwhile, and saves nothing", async () => {
    await showResult();
    const { blobs } = captureDownloads();
    server.on("report", () => {
      server.run = { ...server.run, status: "ready" };
      return ok({ rows: [], next: null });
    });
    fireEvent.click(screen.getByRole("button", { name: "Download import report" }));
    expect(await screen.findByRole("alert")).toHaveTextContent("The import changed while the report was downloaded. Download it again.");
    expect(blobs).toHaveLength(0);
  });
});

describe("stopping", () => {
  const dialog = () => screen.findByRole("dialog", { name: "Stop this import?" });

  it("reads the run before it shows numbers, and names the threads, files and sprints that are left", async () => {
    holdSteps();
    await importing();
    const fresh = importingRun({
      issues: { pending: 60_000, created: 20_000, updated: 0, skipped: 0, failed: 0 },
      comments: { pending_issues: 12, total_issues: 20, restricted: 0, removed: 0, failed_issues: 0 },
      files: { pending: 900, copied: 0, failed: 0, failed_issues: 0, left_out: 0, removed: 0 },
      sprints: { ...importingRun().sprints, active: 2, state: "pending" },
    });
    const answer = held<void>();
    server.on("get", async () => {
      await answer.promise;
      return ok(fresh);
    });
    fireEvent.click(screen.getByRole("button", { name: "Stop import" }));
    expect(await dialog()).toHaveTextContent("Looking how far the import is…");
    expect(await dialog()).not.toHaveTextContent("12,300");
    expect(within(await dialog()).getByRole("button", { name: "Stop import" })).toBeDisabled();
    answer.release();
    expect(await within(await dialog()).findByText("20,000 issues stay in Kanbrix.")).toBeInTheDocument();
    expect(await dialog()).toHaveTextContent("60,000 issues will not be imported.");
    expect(await dialog()).toHaveTextContent("12 long comment threads, 900 files and the sprints are not copied yet, and will be left out.");
  });

  it("says when it cannot read the run, and does not offer to stop on old numbers", async () => {
    openRuns(importingRun());
    server.on("get", (_call, index) => (index === 0 ? fail(403, "FORBIDDEN", "No access") : ok(server.run)));
    renderPage();
    fireEvent.click(await screen.findByRole("button", { name: "Stop" }));
    expect(await within(await dialog()).findByRole("alert")).toHaveTextContent("No access");
    expect(within(await dialog()).getByRole("button", { name: "Stop import" })).toBeDisabled();
    fireEvent.click(within(await dialog()).getByRole("button", { name: "Try again" }));
    expect(await within(await dialog()).findByText("12,300 issues stay in Kanbrix.")).toBeInTheDocument();
  });

  it("from the list: says when the import has ended by now", async () => {
    openRuns(importingRun());
    server.run = finishedRun();
    renderPage();
    fireEvent.click(await screen.findByRole("button", { name: "Stop" }));
    expect(await within(await dialog()).findByText("This import has ended already. There is nothing to stop.")).toBeInTheDocument();
    expect(within(await dialog()).queryByRole("button", { name: "Stop import" })).not.toBeInTheDocument();
  });

  it("from the list: shows the numbers of the answer afterwards", async () => {
    openRuns(importingRun());
    server.on("cancel", () =>
      answerWith(importingRun({ status: "cancelled", issues: { pending: 50_000, created: 30_000, updated: 0, skipped: 0, failed: 0 } })),
    );
    renderPage();
    fireEvent.click(await screen.findByRole("button", { name: "Stop" }));
    await within(await dialog()).findByText("12,300 issues stay in Kanbrix.");
    fireEvent.click(within(await dialog()).getByRole("button", { name: "Stop import" }));
    await screen.findByText("This import cannot be continued.");
    expect(document.body.textContent).toContain("Stopped. 30,000 of 80,000 issues are imported and stay in Kanbrix. 50,000 were not imported.");
  });

  it("shows how the import ended when it ended before it could be stopped", async () => {
    holdSteps();
    await importing();
    server.on("cancel", () => {
      server.run = finishedRun();
      return fail(409, "CONFLICT", "This import has finished and cannot be cancelled");
    });
    fireEvent.click(screen.getByRole("button", { name: "Stop import" }));
    await within(await dialog()).findByText("12,300 issues stay in Kanbrix.");
    fireEvent.click(within(await dialog()).getByRole("button", { name: "Stop import" }));
    expect(await screen.findByRole("heading", { name: "Import finished" })).toBeInTheDocument();
  });

  it("shows that somebody else stopped it when a step says so first", async () => {
    server.on("step", () => {
      server.run = importingRun({ status: "cancelled" });
      return fail(409, "IMPORT_STOPPED", "This import was stopped.");
    });
    openRuns(importingRun());
    renderPage();
    await continueRun(server.run);
    expect(await screen.findByText("This import cannot be continued.")).toBeInTheDocument();
  });
});

describe("while it works", () => {
  it("says that Jira is read again after a retry, and not that nothing is imported", async () => {
    holdSteps();
    openRuns(importingRun({ status: "scanning", total: 250, scanned: 248, issues: { pending: 2, created: 248, updated: 0, skipped: 0, failed: 0 } }));
    renderPage();
    expect(await screen.findByText(/KEY \(example\.atlassian\.net\) into "Example project": reading Jira again, 248 of 250 imported\./)).toBeInTheDocument();
    await continueRun(server.run);
    expect(await screen.findByRole("heading", { name: "Reading Jira again" })).toBeInTheDocument();
    expect(screen.getByText("Reading again what could not be read before. 248 issues are imported already.")).toBeInTheDocument();
    expect(document.body.textContent).not.toContain("Nothing is imported yet");
  });

  it("keeps a wait for Jira on the page when another lane hears that the work is busy", async () => {
    vi.useFakeTimers({ shouldAdvanceTime: true });
    server.on("step", async (_call, index, ctx) => {
      if (index === 0) return step({ units: 0, wait_seconds: 45, wait_reason: "rate_limited" });
      await ctx.delay(25);
      return step({ units: 0, wait_seconds: 1, wait_reason: "busy" });
    });
    await importing();
    await pass(3000);
    expect(shown(/Jira asks us to slow down/)).toHaveLength(1);
    await pass(45_000);
    expect(shown(/Jira asks us to slow down/)).toHaveLength(0);
  });

  it("does not call a limit of Kanbrix one of Jira", async () => {
    server.on("step", () => fail(429, "AUTH_BUSY", "Please retry shortly", { "retry-after": "40" }));
    await importing();
    expect(await screen.findByText(/^Kanbrix gets too many requests\. Continuing in (40|39) seconds\.$/)).toBeInTheDocument();
    expect(announcer()).toHaveTextContent("Kanbrix gets too many requests.");
    expect(document.body.textContent).not.toContain("Jira asks us");
  });

  it("says aloud how the files go when only files are left", async () => {
    vi.useFakeTimers({ shouldAdvanceTime: true });
    holdSteps();
    const files = (copied: number) => ({ pending: 10 - copied, copied, failed: 0, failed_issues: 0, left_out: 0, removed: 0 });
    const issues = { pending: 0, created: 80_000, updated: 0, skipped: 0, failed: 0 };
    await importing({ issues, files: files(1) });
    await waitFor(() => expect(announcer()).toHaveTextContent("Files: 1 of 10"));
    server.run = importingRun({ issues, files: files(9) });
    await pass(3500);
    expect(announcer()).toHaveTextContent("Files: 9 of 10");
  });
});
