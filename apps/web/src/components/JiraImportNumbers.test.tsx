// What the import page says about issue numbers and removed files, and the check of the Jira numbers.
import { fireEvent, screen, waitFor, within } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { fail, makeRun, ok } from "../lib/importRunsFake";
import type { ImportRun } from "../lib/importRuns";
import { renumberRoute } from "../lib/importRunsSimulation";
import { captureDownloads, connect, continueRun, createdAs, holdSteps, importingRun, openRuns, readBlob, server, setUp, tearDown, workspace } from "./jiraImportKit";
import { chooseDestination, pressStart, renderPage, review } from "./jiraImportPage";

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

const LINE = "1 issue does not have its Jira number.";
const offNumber = {
  project_key: "KEY", plan_id: "abc123", conflicts: [],
  moves: [{ issue_id: "issue-1", title: "First", external_id: "KEY-1", from: 2, to: 1, reason: "jira_id" }],
};
const nothing = { ...offNumber, moves: [] };

/** The check of `project` gets these answers one after the other, the last one from then on. */
function checksAnswer(project: string, ...answers: unknown[]) {
  server.on(renumberRoute(project), (call, index) =>
    ok(call.method === "POST" ? offNumber : answers[Math.min(index, answers.length - 1)]),
  );
}

const finished = (over: Partial<ImportRun> = {}) =>
  makeRun({
    status: "finished",
    issues: { pending: 0, created: 5, updated: 0, skipped: 0, failed: 0 },
    destination: { project_id: "p-1", project_key: "KEY" },
    ...over,
  });

async function result(over: Partial<ImportRun> = {}) {
  server.on("create", () => createdAs(finished(over)));
  renderPage();
  connect();
  await screen.findByRole("heading", { name: "Import finished" });
}

const files = { pending: 0, copied: 0, failed: 0, failed_issues: 0, left_out: 0, removed: 0 };

describe("the words of the single import", () => {
  it("explains Keep Jira IDs: an existing issue never moves", async () => {
    await review();
    expect(screen.getByRole("checkbox", { name: "Keep Jira IDs" })).toHaveAccessibleDescription(
      "Imported issues get their Jira number when it is free. Existing issues never move; when a number is taken, the imported issue gets the next free one.",
    );
  });

  it.each([
    [1, "1 issue got another number because its own was already in use."],
    [2, "2 issues got another number because theirs were already in use."],
    [1200, "1,200 issues got another number because theirs were already in use."],
  ])("says how many issues got another number (%s), with nothing about a repair", async (count, sentence) => {
    await result({ number_collision_count: count });
    expect(screen.getByText(sentence)).toBeInTheDocument();
    expect(document.body.textContent).not.toMatch(/repair|renumbered/);
  });

  it.each([
    [1, "1 restricted comment was not copied."],
    [2, "2 restricted comments were not copied."],
  ])("says how many restricted comments were not copied (%s)", async (restricted, sentence) => {
    await result({ comments: { pending_issues: 0, total_issues: 0, restricted, removed: 0, failed_issues: 0 } });
    expect(screen.getByText(sentence)).toBeInTheDocument();
  });

  it("says that the chosen destination is gone", async () => {
    const projects = workspace.projects;
    try {
      await review();
      await chooseDestination();
      workspace.projects = projects.filter(project => project.id !== "p-1");
      fireEvent.click(screen.getByRole("checkbox", { name: "Keep Jira IDs" }));
      expect(screen.getByText("This destination is no longer available. Choose another project.")).toBeInTheDocument();
      expect(screen.queryByText("Choose a destination project to load its workflow columns.")).not.toBeInTheDocument();
    } finally {
      workspace.projects = projects;
    }
  });

  it.each([
    [1, "1 file copied earlier was removed because it is now in a restricted comment."],
    [2, "2 files copied earlier were removed because they are now in restricted comments."],
  ])("says how many copied files were removed (%s)", async (removed, sentence) => {
    await result({ files: { ...files, removed } });
    expect(screen.getByText(sentence)).toBeInTheDocument();
  });

  it.each([
    [1, "1 file of a restricted comment was not copied."],
    [2, "2 files of restricted comments were not copied."],
  ])("says how many files of restricted comments were not copied (%s)", async (left_out, sentence) => {
    await result({ files: { ...files, left_out } });
    expect(screen.getByText(sentence)).toBeInTheDocument();
  });

  it("says nothing of numbers or removed files when there are none", async () => {
    await result();
    expect(document.body.textContent).not.toMatch(/another number|removed/);
  });

  async function report(over: Partial<ImportRun>, rows: Record<string, unknown[]>) {
    server.on("report", call => ok({ rows: rows[String(call.query.get("section"))] ?? [], next: null }));
    await result(over);
    const { blobs } = captureDownloads();
    fireEvent.click(screen.getByRole("button", { name: "Download import report" }));
    await waitFor(() => expect(blobs).toHaveLength(1));
    return JSON.parse(await readBlob(blobs[0]));
  }

  it("lists the collisions and the removed files in the report under the names of the single import", async () => {
    const collision = { row: 1, external_id: "KEY-340", issue_id: "i-1", requested_number: 340, assigned_number: 341 };
    const file = await report(
      { number_collision_count: 1, files: { ...files, removed: 2 }, options: { keep_source_ids: true, import_attachments: false, import_sprints: true } },
      {
        number_collisions: [collision],
        removed_files: [{ issue_key: "KEY-340", files: ["plan.pdf"] }, { issue_key: "KEY-342", files: ["shot.png"] }],
      },
    );
    expect(file.number_collisions).toEqual([{ source_key: "KEY-340", issue_key: "KEY-341", ...collision }]);
    expect(file.removed_files).toEqual([{ issue_key: "KEY-340", files: ["plan.pdf"] }, { issue_key: "KEY-342", files: ["shot.png"] }]);
    expect(file).not.toHaveProperty("renumbered");
  });

  it("has empty lists in the report when there was no collision and no removed file", async () => {
    const file = await report({}, {});
    expect(file.number_collisions).toEqual([]);
    expect(file.removed_files).toEqual([]);
  });
});

describe("the Jira numbers on the import page", () => {
  const checks = (project = "p-1") => server.calls(renumberRoute(project));

  it("are checked in the review as soon as a destination is chosen", async () => {
    checksAnswer("p-1", offNumber);
    await review();
    expect(checks()).toHaveLength(0);
    await chooseDestination();
    expect(await screen.findByText(LINE)).toBeInTheDocument();
    expect(checks()).toHaveLength(1);
  });

  it("are not shown while the run works, also with the stop dialog open", async () => {
    server.on(renumberRoute("p-1"), (_call, index) => (index === 0 ? ok(offNumber) : new Promise(() => {})));
    await review();
    await chooseDestination();
    await screen.findByText(LINE);
    const work = server.handlers.step;
    holdSteps();
    pressStart();
    await screen.findByRole("heading", { name: "Importing" });
    expect(screen.queryByText(LINE)).not.toBeInTheDocument();
    expect(checks()).toHaveLength(1);
    server.on("step", work);
    fireEvent.click(screen.getByRole("button", { name: "Stop import" }));
    await screen.findByRole("dialog", { name: "Stop this import?" });
    expect(checks()).toHaveLength(1);
  });

  it("are checked again below the result, without showing the old numbers", async () => {
    server.on(renumberRoute("p-1"), (_call, index) => (index === 0 ? ok(offNumber) : new Promise(() => {})));
    await review();
    await chooseDestination();
    await screen.findByText(LINE);
    // Each step takes a moment, as a request does.
    const work = server.handlers.step;
    server.on("step", async (call, index, ctx) => {
      await ctx.delay(5);
      return work(call, index, ctx);
    });
    pressStart();
    await screen.findByRole("heading", { name: "Import finished" });
    await waitFor(() => expect(checks().length).toBeGreaterThan(1));
    expect(screen.queryByText(LINE)).not.toBeInTheDocument();
  });

  it("are shown below the result for the project of that run", async () => {
    checksAnswer("p-2", offNumber);
    await result({ destination: { project_id: "p-2", project_key: "OTH" } });
    expect(await screen.findByText(LINE)).toBeInTheDocument();
    expect(checks("p-2")).toHaveLength(1);
    expect(checks("p-1")).toHaveLength(0);
  });

  it("are checked in the review of a retry, whose destination is fixed", async () => {
    checksAnswer("p-1", offNumber);
    await review({ destination: { project_id: "p-1", project_key: "KEY" }, options: { keep_source_ids: true, import_attachments: true, import_sprints: true } });
    expect(await screen.findByText(LINE)).toBeInTheDocument();
  });

  it("say nothing when all numbers are right", async () => {
    checksAnswer("p-1", nothing);
    await result();
    await waitFor(() => expect(checks()).toHaveLength(1));
    await new Promise(resolve => setTimeout(resolve, 20));
    expect(document.body.textContent).not.toContain("Jira number");
    expect(screen.queryByRole("button", { name: "Show" })).not.toBeInTheDocument();
  });

  it("are not checked for a run whose project is not in the workspace any more", async () => {
    checksAnswer("p-1", offNumber);
    await result({ destination: { project_id: "p-gone", project_key: "OLD" } });
    await new Promise(resolve => setTimeout(resolve, 20));
    expect(server.seen.filter(call => call.route.endsWith("/renumber"))).toEqual([]);
    expect(screen.queryByRole("button", { name: "Try again" })).not.toBeInTheDocument();
  });

  it("show the server's refusal to renumber and keep the list", async () => {
    const refusal = "An import into this project has not finished. Finish or stop it, then renumber.";
    server.on(renumberRoute("p-1"), call => (call.method === "POST" ? fail(400, "BAD_REQUEST", refusal) : ok(offNumber)));
    await result();
    await screen.findByText(LINE);
    fireEvent.click(screen.getByRole("button", { name: "Show" }));
    fireEvent.click(screen.getByRole("button", { name: "Renumber 1 issue" }));
    expect(await screen.findByRole("alert")).toHaveTextContent(refusal);
    expect(screen.getByRole("table", { name: "Issues that will get another number" })).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "Renumber 1 issue" })).toBeEnabled();
  });

  it("are not checked while a working run is continued", async () => {
    openRuns(importingRun());
    holdSteps();
    renderPage();
    await continueRun(server.run);
    await screen.findByRole("heading", { name: "Importing" });
    await new Promise(resolve => setTimeout(resolve, 20));
    expect(server.seen.filter(call => call.route.endsWith("/renumber"))).toEqual([]);
  });

  it("are not checked for a run that was stopped", async () => {
    checksAnswer("p-1", offNumber);
    server.on("create", () => createdAs(finished({ status: "cancelled" })));
    renderPage();
    connect();
    await screen.findByRole("heading", { name: "Import stopped" });
    await new Promise(resolve => setTimeout(resolve, 20));
    expect(checks()).toHaveLength(0);
  });

  it("keep the result of a renumbering while the report is downloaded", async () => {
    checksAnswer("p-1", offNumber);
    await result();
    const line = await screen.findByText(LINE);
    fireEvent.click(within(line.parentElement!).getByRole("button", { name: "Show" }));
    fireEvent.click(screen.getByRole("button", { name: "Renumber 1 issue" }));
    await screen.findByText("1 issue was renumbered.");
    const { blobs } = captureDownloads();
    fireEvent.click(screen.getByRole("button", { name: "Download import report" }));
    await waitFor(() => expect(blobs).toHaveLength(1));
    expect(screen.getByText("1 issue was renumbered.")).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "Download list" })).toBeInTheDocument();
  });
});
