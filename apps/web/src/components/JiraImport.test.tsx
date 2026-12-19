import { act, cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { MemoryRouter } from "react-router-dom";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { JiraImport } from "./JiraImport";
import { EMAIL, TOKEN, WS, fail, makeRun, networkError, ok, step } from "../lib/importRunsFake";
import { WORKFLOW_ROUTE, readyRun } from "../lib/importRunsSimulation";
import type { ImportRun } from "../lib/importRuns";
import {
  announcer,
  answerWith,
  connect,
  continueRun,
  createdAs,
  holdSteps,
  importingRun,
  openRuns,
  readyAtOnce,
  resimulate,
  server,
  setUp,
  shown,
  sim,
  tearDown,
  threeHoursAgo,
  toast,
  workspace,
} from "./jiraImportKit";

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

function renderImport(client = new QueryClient({ defaultOptions: { queries: { retry: false } } })) {
  const view = render(
    <QueryClientProvider client={client}>
      <MemoryRouter>
        <JiraImport workspaceId={WS} />
      </MemoryRouter>
    </QueryClientProvider>,
  );
  return { client, ...view };
}

async function review(over: Partial<ImportRun> = {}, total = 250) {
  readyAtOnce(over, total);
  renderImport();
  connect();
  await screen.findByRole("heading", { name: /Jira tickets? (in preview|left to import)|No Jira tickets are left to import/ });
}

describe("gathering", () => {
  it("shows progress while gathering", async () => {
    server.on("create", () =>
      createdAs(makeRun({ status: "scanning", total: 80000, scanned: 12300, total_is_estimate: false, destination: null })),
    );
    holdSteps();
    renderImport();
    connect();
    const bar = await screen.findByRole("progressbar", { name: "Reading Jira: 12,300 of 80,000 issues" });
    expect(bar).toHaveAttribute("aria-valuenow", "12300");
    expect(bar).toHaveAttribute("aria-valuemax", "80000");
    expect(screen.getByRole("heading", { name: "Reading Jira" })).toBeInTheDocument();
    expect(screen.getByText("Nothing is imported yet. You can close this page and continue later.")).toBeInTheDocument();
    expect(server.calls("create")[0].body).toEqual({
      provider: "jira",
      base_url: "https://example.atlassian.net",
      email: EMAIL,
      token: TOKEN,
      target: "KEY",
    });
    await waitFor(() => expect(server.calls("step").length).toBeGreaterThan(0));
    expect(server.calls("step")[0].body).toEqual({ email: EMAIL, token: TOKEN });
  });

  it("says about only while the total is an estimate, and shows a bar without end when there is none", async () => {
    server.on("create", () =>
      createdAs(makeRun({ status: "listing", total: 80000, scanned: 0, total_is_estimate: true, destination: null })),
    );
    holdSteps();
    renderImport();
    connect();
    expect(await screen.findByRole("progressbar", { name: "Reading Jira: 0 of about 80,000 issues" })).toBeInTheDocument();
    cleanup();

    server.on("create", () =>
      createdAs(makeRun({ status: "listing", total: null, scanned: 0, total_is_estimate: true, destination: null })),
    );
    renderImport();
    connect();
    const bar = await screen.findByRole("progressbar", { name: "Reading Jira: 0 issues" });
    expect(bar).not.toHaveAttribute("aria-valuenow");
  });

  it("goes on to the review by itself when the reading is done", async () => {
    renderImport();
    connect();
    expect(await screen.findByRole("heading", { name: "250 Jira tickets in preview" })).toBeInTheDocument();
    expect(server.run.status).toBe("ready");
  });

  it("offers no other import while one is on the page", async () => {
    server.on("list", () => ok({ runs: [makeRun({ status: "scanning" })] }));
    holdSteps();
    renderImport();
    connect();
    await screen.findByRole("progressbar");
    expect(screen.queryByLabelText("Jira Base URL")).not.toBeInTheDocument();
    expect(screen.queryByText("Unfinished imports")).not.toBeInTheDocument();
  });

  it("shows the server's message when the run cannot be created", async () => {
    server.on("create", () => fail(400, "BAD_REQUEST", "Jira project not found, or not visible to this account"));
    renderImport();
    connect();
    expect(await screen.findByRole("alert")).toHaveTextContent("Jira project not found, or not visible to this account");
    expect(screen.getByLabelText("Jira Base URL")).toBeInTheDocument();
    expect(toast).toHaveBeenCalledWith("Jira project not found, or not visible to this account", "error");
  });
});

describe("unfinished imports", () => {
  it("lists unfinished runs and asks for a token", async () => {
    const importing = importingRun({ created_at: threeHoursAgo() });
    const notStarted = readyRun({ id: "run-2", created_at: threeHoursAgo(), created_by_name: "John Roe" });
    const reading = makeRun({ id: "run-3", status: "scanning", created_at: threeHoursAgo(), source: { ...makeRun().source, project_key: "OTH" }, destination: null, options: null });
    server.on("list", () => ok({ runs: [importing, notStarted, reading] }));
    renderImport();
    expect(await screen.findByRole("heading", { name: "Unfinished imports" })).toBeInTheDocument();
    expect(
      screen.getByText('KEY (example.atlassian.net) into "Example project": 12,300 of 80,000 imported. Opened about 3 hours ago, started by Jane Doe.'),
    ).toBeInTheDocument();
    expect(screen.getByText("KEY (example.atlassian.net): not started yet. Opened about 3 hours ago, read by John Roe.")).toBeInTheDocument();
    expect(screen.getByText("OTH (example.atlassian.net): reading Jira. Opened about 3 hours ago, read by Jane Doe.")).toBeInTheDocument();

    const [first] = screen.getAllByRole("button", { name: "Continue" });
    fireEvent.click(first);
    const form = screen.getByRole("group", { name: "Continue the import of KEY" });
    expect(form).toHaveTextContent("https://example.atlassian.net");
    expect(form).toHaveTextContent("KEY");
    // Email and token only: the site and the key come from the run.
    expect(within(form).getAllByRole("textbox")).toHaveLength(1);
    expect(within(form).queryByLabelText("Jira Base URL")).not.toBeInTheDocument();
    expect(within(form).queryByLabelText("Jira Project Key")).not.toBeInTheDocument();
    expect(server.calls("step")).toHaveLength(0);

    holdSteps();
    server.run = importing;
    fireEvent.change(within(form).getByLabelText(/Atlassian Email/), { target: { value: EMAIL } });
    fireEvent.change(within(form).getByLabelText("Jira API Token"), { target: { value: TOKEN } });
    fireEvent.click(within(form).getByRole("button", { name: "Continue import" }));
    expect(await screen.findByRole("heading", { name: "Importing" })).toBeInTheDocument();
    await waitFor(() => expect(server.calls("step").length).toBeGreaterThan(0));
    expect(server.calls("step").every(call => JSON.stringify(call.body) === JSON.stringify({ email: EMAIL, token: TOKEN }))).toBe(true);
    expect(server.calls("create")).toHaveLength(0);
  });

  it("continues a run that is ready at its review, with the destination of an earlier start", async () => {
    server.run = readyRun({ destination: { project_id: "p-1", project_key: "KEY" } });
    openRuns(server.run);
    renderImport();
    await continueRun(server.run);
    expect(await screen.findByRole("heading", { name: "250 of 250 Jira tickets left to import" })).toBeInTheDocument();
    expect(screen.getByText("Example project (KEY)")).toBeInTheDocument();
  });

  it("stops a run from the list after asking, and the list loses it", async () => {
    const run = importingRun({ created_at: threeHoursAgo() });
    server.run = run;
    let open = [run];
    server.on("list", () => ok({ runs: open }));
    server.on("cancel", () => {
      open = [];
      return ok({ ...run, status: "cancelled" });
    });
    renderImport();
    fireEvent.click(await screen.findByRole("button", { name: "Stop" }));
    const dialog = await screen.findByRole("dialog");
    expect(await within(dialog).findByText("12,300 issues stay in Kanbrix.")).toBeInTheDocument();
    expect(server.calls("cancel")).toHaveLength(0);
    fireEvent.click(within(dialog).getByRole("button", { name: "Stop import" }));
    await waitFor(() => expect(server.calls("cancel")).toHaveLength(1));
    await waitFor(() => expect(screen.queryByText(/12,300 of 80,000 imported/)).not.toBeInTheDocument());
  });

  it("shows nothing when there is no unfinished run", async () => {
    renderImport();
    await waitFor(() => expect(server.calls("list").map(call => call.query.get("open"))).toEqual(["true", null]));
    expect(screen.queryByText("Unfinished imports")).not.toBeInTheDocument();
    expect(screen.queryByText("Recent imports")).not.toBeInTheDocument();
  });
});

describe("review", () => {
  it("shows the exact count, the sample, the statuses with their numbers, and the destination", async () => {
    await review({ statuses: [{ name: "Open", count: 200 }, { name: "Done", count: 80000 }] }, 80200);
    expect(screen.getByRole("heading", { name: "80,200 Jira tickets in preview" })).toBeInTheDocument();
    expect(screen.getByText("KEY-1")).toBeInTheDocument();
    expect(screen.getByText("Migrate auth tokens")).toBeInTheDocument();
    expect(screen.getByText("+80,199 more tickets")).toBeInTheDocument();
    fireEvent.change(screen.getByRole("combobox", { name: "Destination project" }), { target: { value: "p-1" } });
    const done = await screen.findByRole("combobox", { name: "Map status Done" });
    expect(done.closest("label")).toHaveTextContent("Done (80,000 issues)");
    expect(screen.getByRole("combobox", { name: "Map status Open" }).closest("label")).toHaveTextContent("Open (200 issues)");
    expect(done).toHaveValue("column-2");
    expect(screen.getByRole("button", { name: "Sync 80,200 Tickets to Kanbrix" })).toBeEnabled();
  });

  it("maps Jira statuses to destination columns and reloads a stale workflow after a conflict", async () => {
    sim.revision = 7;
    sim.columns = [{ id: "column-1", name: "Release verification" }];
    await review({ statuses: [{ name: "QA Review", count: 1 }] }, 1);
    const sync = screen.getByRole("button", { name: "Sync 1 Ticket to Kanbrix" });
    expect(sync).toBeDisabled();
    fireEvent.change(screen.getByRole("combobox", { name: "Destination project" }), { target: { value: "p-1" } });
    const mapping = await screen.findByRole("combobox", { name: "Map status QA Review" });
    expect(mapping).toHaveValue("");
    expect(screen.getByText("1 Jira status needs a destination column.")).toBeInTheDocument();
    expect(sync).toBeDisabled();

    fireEvent.change(mapping, { target: { value: "column-1" } });
    expect(sync).toBeEnabled();
    // The workflow changes before the start.
    sim.revision = 8;
    sim.columns = [{ id: "column-2", name: "Release testing" }];
    fireEvent.click(sync);
    await screen.findByRole("option", { name: "Release testing" });
    expect(screen.getByRole("alert")).toHaveTextContent(/The workflow of the destination changed/);
    expect(mapping).toHaveValue("");
    expect(sync).toBeDisabled();
    fireEvent.change(mapping, { target: { value: "column-2" } });
    holdSteps();
    fireEvent.click(sync);
    expect(await screen.findByRole("heading", { name: "Importing" })).toBeInTheDocument();
    expect(sim.started.map(body => body.status_mapping)).toEqual([
      { workflow_revision: 7, status_ids: { "QA Review": "column-1" } },
      { workflow_revision: 8, status_ids: { "QA Review": "column-2" } },
    ]);
    expect(sim.started[0].target_project_id).toBe("p-1");
  });

  it("keeps the mapping of the statuses whose column is still there after a conflict", async () => {
    sim.columns = [
      { id: "column-1", name: "Backlog" },
      { id: "column-2", name: "Doing" },
    ];
    await review({ statuses: [{ name: "Alpha", count: 2 }, { name: "Beta", count: 2 }] }, 4);
    fireEvent.change(screen.getByRole("combobox", { name: "Destination project" }), { target: { value: "p-1" } });
    fireEvent.change(await screen.findByRole("combobox", { name: "Map status Alpha" }), { target: { value: "column-1" } });
    fireEvent.change(screen.getByRole("combobox", { name: "Map status Beta" }), { target: { value: "column-2" } });
    sim.revision = 2;
    sim.columns = [
      { id: "column-1", name: "Backlog" },
      { id: "column-3", name: "Testing" },
    ];
    fireEvent.click(screen.getByRole("button", { name: "Sync 4 Tickets to Kanbrix" }));
    await screen.findAllByRole("option", { name: "Testing" });
    expect(screen.getByRole("combobox", { name: "Map status Alpha" })).toHaveValue("column-1");
    expect(screen.getByRole("combobox", { name: "Map status Beta" })).toHaveValue("");
  });

  it("reloads the workflow after a start that finds a column gone, and keeps the mapping that still fits", async () => {
    sim.columns = [
      { id: "column-1", name: "Backlog" },
      { id: "column-2", name: "Doing" },
    ];
    await review({ statuses: [{ name: "Alpha", count: 2 }, { name: "Beta", count: 2 }] }, 4);
    fireEvent.change(screen.getByRole("combobox", { name: "Destination project" }), { target: { value: "p-1" } });
    fireEvent.change(await screen.findByRole("combobox", { name: "Map status Alpha" }), { target: { value: "column-1" } });
    fireEvent.change(screen.getByRole("combobox", { name: "Map status Beta" }), { target: { value: "column-2" } });
    // The column of Beta is deleted; the revision the page knows is still the one the server has.
    sim.columns = [
      { id: "column-1", name: "Backlog" },
      { id: "column-3", name: "Testing" },
    ];
    server.on("start", () => fail(409, "IMPORT_COLUMN_MISSING", "A column of the mapping is gone."));
    fireEvent.click(screen.getByRole("button", { name: "Sync 4 Tickets to Kanbrix" }));
    await screen.findAllByRole("option", { name: "Testing" });
    expect(screen.getByRole("alert")).toHaveTextContent("A column of the mapping is gone.");
    expect(screen.getByRole("combobox", { name: "Map status Alpha" })).toHaveValue("column-1");
    expect(screen.getByRole("combobox", { name: "Map status Beta" })).toHaveValue("");
    expect(screen.getByRole("button", { name: "Sync 4 Tickets to Kanbrix" })).toBeDisabled();
  });

  it("matches a status to the column of the same name", async () => {
    await review({ statuses: [{ name: "open", count: 1 }, { name: "", count: 1 }] }, 2);
    fireEvent.change(screen.getByRole("combobox", { name: "Destination project" }), { target: { value: "p-1" } });
    expect(await screen.findByRole("combobox", { name: "Map status open" })).toHaveValue("column-1");
    expect(screen.getByRole("combobox", { name: "Map status No Jira status" })).toHaveValue("");
  });

  async function startWith(change?: () => void) {
    fireEvent.change(screen.getByRole("combobox", { name: "Destination project" }), { target: { value: "p-1" } });
    await screen.findByRole("combobox", { name: "Map status Open" });
    change?.();
    holdSteps();
    fireEvent.click(screen.getByRole("button", { name: /^Sync / }));
    await screen.findByRole("heading", { name: "Importing" });
    return sim.started[0];
  }

  it("keeps Jira IDs by default and sends the choice", async () => {
    await review();
    expect(screen.getByRole("checkbox", { name: "Keep Jira IDs" })).toBeChecked();
    expect((await startWith()).keep_source_ids).toBe(true);
  });

  it("sends keep_source_ids false when unticked", async () => {
    await review();
    expect((await startWith(() => fireEvent.click(screen.getByRole("checkbox", { name: "Keep Jira IDs" })))).keep_source_ids).toBe(false);
  });

  it("offers the attachments with their files and size, and sends the choice", async () => {
    await review({ attachments: { count: 3, bytes: 1_200_000 } });
    const box = screen.getByRole("checkbox", { name: "Import attachments (3 files, 1.2 MB)" });
    expect(box).toBeChecked();
    expect(screen.getByText(/Imports title, description.*comments, attachments and source ID/)).toBeInTheDocument();
    fireEvent.click(box);
    expect(screen.getByText(/Attachments are excluded/)).toBeInTheDocument();
    expect((await startWith()).import_attachments).toBe(false);
  });

  it("uses the singular for one file", async () => {
    await review({ attachments: { count: 1, bytes: 2_000_000 } });
    expect(screen.getByRole("checkbox", { name: "Import attachments (1 file, 2.0 MB)" })).toBeInTheDocument();
  });

  it("offers no attachments and no comments for Jira Server and Data Center, and says so", async () => {
    await review({ content_copy: false, attachments: { count: 3, bytes: 1_200_000 } });
    expect(screen.queryByRole("checkbox", { name: /Import attachments/ })).not.toBeInTheDocument();
    expect(screen.getByText(/Imports title, description/)).toHaveTextContent("Attachments and comments are excluded.");
  });

  it("offers no attachments when there are none", async () => {
    await review();
    expect(screen.queryByRole("checkbox", { name: /Import attachments/ })).not.toBeInTheDocument();
  });

  const sprints = { known: true, active: 1, planned: 0, completed: 1, unknown_issues: 0, empty_issues: 0, state: "none" as const, reason: null, imported: 0 };

  it("shows the sprints it found, and sends the choice", async () => {
    await review({ sprints });
    const box = screen.getByRole("checkbox", { name: "Import sprints (1 active, 0 planned, 1 completed)" });
    expect(box).toBeChecked();
    expect(screen.getByText(/Sprints are imported too/)).toBeInTheDocument();
    fireEvent.click(box);
    expect(screen.getByText(/Sprints are excluded/)).toBeInTheDocument();
    expect((await startWith()).import_sprints).toBe(false);
  });

  it("says how many issues have sprints that could not be read", async () => {
    await review({ sprints: { ...sprints, unknown_issues: 3 } });
    expect(screen.getByText("3 issues have sprints that could not be read. They keep the sprint they have in Kanbrix.")).toBeInTheDocument();
    cleanup();
    await review({ sprints: { ...sprints, unknown_issues: 1 } });
    expect(screen.getByText("1 issue has sprints that could not be read. It keeps the sprint it has in Kanbrix.")).toBeInTheDocument();
  });

  it("warns when Jira did not share its sprints, and stays quiet when the project has none", async () => {
    await review({ sprints: { ...sprints, known: false, active: 0, completed: 0 } });
    expect(screen.getByText(/Jira did not share its sprint field/)).toBeInTheDocument();
    cleanup();
    await review({ sprints: { ...sprints, active: 0, completed: 0 } });
    expect(screen.queryByText(/sprint field/)).not.toBeInTheDocument();
    expect(screen.queryByRole("checkbox", { name: /Import sprints/ })).not.toBeInTheDocument();
  });

  it("warns about people from the counts of the server and loads more of them in pages", async () => {
    const person = (n: number) => ({
      account_id: `a-${n}`,
      display_name: `Person ${n}`,
      email: `p${n}@example.test`,
      matched: "none" as const,
      user_id: null,
      member_name: null,
    });
    server.on("people", call =>
      call.query.get("after") === "a-2"
        ? ok({ unmatched_count: 300, by_name_count: 0, people: [person(3)], next: null })
        : ok({ unmatched_count: 300, by_name_count: 0, people: [person(1), person(2)], next: "a-2" }),
    );
    await review();
    expect(await screen.findByText("300 people from Jira could not be matched to a workspace member")).toBeInTheDocument();
    expect(screen.getByText(/Person 2/)).toBeInTheDocument();
    expect(screen.queryByText(/Person 3/)).not.toBeInTheDocument();
    fireEvent.click(screen.getByRole("button", { name: "Show more people" }));
    expect(await screen.findByText(/Person 3/)).toBeInTheDocument();
    expect(screen.queryByRole("button", { name: "Show more people" })).not.toBeInTheDocument();
    expect(server.calls("people").map(call => call.query.get("after"))).toEqual([null, "a-2"]);
  });

  it("shows no warning when every person has a match", async () => {
    await review();
    await waitFor(() => expect(server.calls("people")).toHaveLength(1));
    expect(screen.queryByText(/could not be matched/)).not.toBeInTheDocument();
  });

  it("fixes the destination when the run has one, and starts into it with the earlier options", async () => {
    await review({
      destination: { project_id: "p-1", project_key: "KEY" },
      options: { keep_source_ids: false, import_attachments: true, import_sprints: true },
    });
    expect(screen.queryByRole("combobox", { name: "Destination project" })).not.toBeInTheDocument();
    expect(screen.getByText("Example project (KEY)")).toBeInTheDocument();
    expect(screen.getByRole("checkbox", { name: "Keep Jira IDs" })).not.toBeChecked();
    await screen.findByRole("combobox", { name: "Map status Open" });
    holdSteps();
    fireEvent.click(screen.getByRole("button", { name: /^Import / }));
    await screen.findByRole("heading", { name: "Importing" });
    expect(sim.started[0].target_project_id).toBe("p-1");
    expect(sim.started[0].keep_source_ids).toBe(false);
  });
});

describe("review after a retry", () => {
  const later = {
    issues: { pending: 60, created: 79_940, updated: 0, skipped: 0, failed: 0 },
    destination: { project_id: "p-1", project_key: "KEY" },
    options: { keep_source_ids: false, import_attachments: true, import_sprints: false },
    attachments: { count: 3, bytes: 3_000_000 },
    sprints: { known: true, active: 1, planned: 0, completed: 1, unknown_issues: 0, empty_issues: 0, state: "none" as const, reason: null, imported: 0 },
  };
  const why = "This stays as it was when the import started.";

  it("shows the options of the first start, locked, and says why", async () => {
    await review(later, 80_000);
    const keep = screen.getByRole("checkbox", { name: "Keep Jira IDs" });
    const sprints = screen.getByRole("checkbox", { name: /Import sprints/ });
    expect(keep).toBeDisabled();
    expect(keep).not.toBeChecked();
    expect(sprints).toBeDisabled();
    expect(sprints).not.toBeChecked();
    expect(screen.getAllByText(why)).toHaveLength(2);
    const lines = screen.getAllByText(why);
    expect(lines[0].id).not.toBe(lines[1].id);
    expect(keep.getAttribute("aria-describedby")).toContain(lines[0].id);
    expect(sprints.getAttribute("aria-describedby")).toContain(lines[1].id);
    expect(keep.getAttribute("aria-describedby")).not.toContain(lines[1].id);
    expect(sprints.getAttribute("aria-describedby")).not.toContain(lines[0].id);
    expect(keep).toHaveAccessibleDescription(expect.stringContaining(why));
    expect(sprints).toHaveAccessibleDescription(expect.stringContaining(why));
    expect(screen.getByRole("checkbox", { name: /Import attachments/ })).toBeEnabled();
  });

  it("locks them as they were when they were ticked", async () => {
    await review({ ...later, options: { keep_source_ids: true, import_attachments: true, import_sprints: true } });
    expect(screen.getByRole("checkbox", { name: "Keep Jira IDs" })).toBeChecked();
    expect(screen.getByRole("checkbox", { name: /Import sprints/ })).toBeChecked();
  });

  it("offers both checkboxes and no such line before the first start", async () => {
    await review({ sprints: later.sprints });
    expect(screen.getByRole("checkbox", { name: "Keep Jira IDs" })).toBeEnabled();
    expect(screen.getByRole("checkbox", { name: /Import sprints/ })).toBeEnabled();
    expect(screen.queryByText(why)).not.toBeInTheDocument();
  });

  it("says how many tickets are left, and offers to import them", async () => {
    await review(later, 80_000);
    expect(screen.getByRole("heading", { name: "60 of 80,000 Jira tickets left to import" })).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "Import 60 tickets" })).toBeInTheDocument();
    expect(screen.queryByRole("button", { name: /^Sync / })).not.toBeInTheDocument();
    expect(screen.queryByText(/Choose a destination project and map/)).not.toBeInTheDocument();
    expect(screen.getByText("Map Jira statuses to Kanbrix workflow columns.")).toBeInTheDocument();
  });

  it("uses the singular for one ticket left", async () => {
    await review({ ...later, issues: { pending: 1, created: 79_999, updated: 0, skipped: 0, failed: 0 } }, 80_000);
    expect(screen.getByRole("heading", { name: "1 of 80,000 Jira tickets left to import" })).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "Import 1 ticket" })).toBeInTheDocument();
  });

  describe("what it takes over from the first start", () => {
    const retry = (over = {}) =>
      review({ ...later, statuses: [{ name: "Open", count: 80_000 }], mapping: { Open: "column-2" }, ...over }, 80_000);

    it("takes the column a status had, when it still exists, and starts without a new choice", async () => {
      await retry();
      const select = await screen.findByRole("combobox", { name: "Map status Open" });
      expect(select).toHaveValue("column-2");
      expect(screen.queryByText(/needs? a destination column|need destination columns/)).not.toBeInTheDocument();
      holdSteps();
      fireEvent.click(screen.getByRole("button", { name: "Import 60 tickets" }));
      await screen.findByRole("heading", { name: "Importing" });
      expect(sim.started[0].status_mapping.status_ids).toEqual({ Open: "column-2" });
    });

    it("falls back to the column of the same name when the earlier column is gone", async () => {
      await retry({ mapping: { Open: "column-9" } });
      expect(await screen.findByRole("combobox", { name: "Map status Open" })).toHaveValue("column-1");
    });

    it("lets a choice of the user win", async () => {
      await retry();
      const select = await screen.findByRole("combobox", { name: "Map status Open" });
      fireEvent.change(select, { target: { value: "column-1" } });
      expect(select).toHaveValue("column-1");
      holdSteps();
      fireEvent.click(screen.getByRole("button", { name: "Import 60 tickets" }));
      await screen.findByRole("heading", { name: "Importing" });
      expect(sim.started[0].status_mapping.status_ids).toEqual({ Open: "column-1" });
    });

    it("leaves out the numbers that are about the whole run", async () => {
      await retry();
      await screen.findByRole("combobox", { name: "Map status Open" });
      expect(screen.queryByText(/\(\d[\d,]* issues?\)/)).not.toBeInTheDocument();
      expect(screen.getByRole("checkbox", { name: "Import attachments" })).toBeInTheDocument();
      expect(screen.queryByText("KEY-1")).not.toBeInTheDocument();
      expect(screen.queryByText(/more tickets/)).not.toBeInTheDocument();
    });

    it("keeps those numbers on the first review", async () => {
      await review({ attachments: { count: 3, bytes: 3_000_000 } }, 250);
      fireEvent.change(screen.getByRole("combobox", { name: "Destination project" }), { target: { value: "p-1" } });
      await screen.findByRole("combobox", { name: "Map status Open" });
      expect(screen.getByRole("checkbox", { name: "Import attachments (3 files, 3.0 MB)" })).toBeInTheDocument();
      expect(screen.getByText(/250 issues/)).toBeInTheDocument();
      expect(screen.getByText("KEY-1")).toBeInTheDocument();
    });
  });

  describe("with no issue left", () => {
    const none = {
      ...later,
      issues: { pending: 0, created: 80_000, updated: 0, skipped: 0, failed: 0 },
      comments: { pending_issues: 2, total_issues: 9, restricted: 0, removed: 0, failed_issues: 0 },
      files: { pending: 3, copied: 5, failed: 0, failed_issues: 0, left_out: 0 },
    };

    it("says that everything is imported and what is tried again", async () => {
      await review(none, 80_000);
      expect(screen.getByRole("heading", { name: "No Jira tickets are left to import" })).toBeInTheDocument();
      expect(screen.getByText("Only comments or files that failed are tried again.")).toBeInTheDocument();
      expect(screen.getByRole("button", { name: "Try again" })).toBeInTheDocument();
      expect(screen.queryByText(/Map Jira statuses|Choose a destination/)).not.toBeInTheDocument();
      expect(screen.queryByText("Status mapping")).not.toBeInTheDocument();
    });

    it.each([
      [{ sprints: { ...later.sprints, state: "failed" as const, reason: "x" } }, "Only comments, files or sprints that failed are tried again."],
      [{ comments: { ...none.comments, pending_issues: 0 }, files: { ...none.files, pending: 0 }, sprints: { ...later.sprints, state: "failed" as const, reason: "x" } }, "Only sprints that failed are tried again."],
      [{ comments: { ...none.comments, pending_issues: 0 } }, "Only files that failed are tried again."],
    ])("says only what is true for the run: %#", async (over, sentence) => {
      await review({ ...none, ...over }, 80_000);
      expect(screen.getByText(sentence)).toBeInTheDocument();
    });

    it("is not blocked by the mapping, and starts with no status mapped", async () => {
      sim.columns = [{ id: "column-9", name: "Doing" }];
      await review(none, 80_000);
      const again = screen.getByRole("button", { name: "Try again" });
      await waitFor(() => expect(again).toBeEnabled());
      holdSteps();
      fireEvent.click(again);
      await screen.findByRole("heading", { name: "Importing" });
      expect(sim.started[0].status_mapping.status_ids).toEqual({});
      expect(sim.started[0].status_mapping.workflow_revision).toBe(1);
    });

    it("is not blocked when the destination has no columns left", async () => {
      sim.columns = [];
      await review(none, 80_000);
      await waitFor(() => expect(screen.getByRole("button", { name: "Try again" })).toBeEnabled());
      expect(screen.queryByText(/no workflow columns/)).not.toBeInTheDocument();
    });
  });

  it("starts with the options of the run, and the attachments as chosen", async () => {
    await review(later, 80_000);
    await screen.findByRole("combobox", { name: "Map status Open" });
    fireEvent.click(screen.getByRole("checkbox", { name: /Import attachments/ }));
    holdSteps();
    fireEvent.click(screen.getByRole("button", { name: /^Import / }));
    await screen.findByRole("heading", { name: "Importing" });
    expect(sim.started[0]).toMatchObject({ keep_source_ids: false, import_sprints: false });
  });

  it("loads the run again when the server says the options are fixed, shows them and its text, and starts again", async () => {
    await review({ ...later, options: { keep_source_ids: true, import_attachments: true, import_sprints: true } });
    await screen.findByRole("combobox", { name: "Map status Open" });
    const text = "Keep Jira IDs and Import sprints cannot change after the first start.";
    const original = server.handlers.start;
    server.on("start", (call, index, ctx) => {
      if (index > 0) return original(call, index, ctx);
      server.run = { ...server.run, options: { keep_source_ids: false, import_attachments: true, import_sprints: true } };
      return fail(409, "IMPORT_OPTIONS_FIXED", text);
    });
    fireEvent.click(screen.getByRole("button", { name: /^Import / }));
    expect(await screen.findByRole("alert")).toHaveTextContent(text);
    await waitFor(() => expect(screen.getByRole("checkbox", { name: "Keep Jira IDs" })).not.toBeChecked());
    expect(screen.getByRole("checkbox", { name: "Keep Jira IDs" })).toBeDisabled();
    holdSteps();
    fireEvent.click(screen.getByRole("button", { name: /^Import / }));
    await screen.findByRole("heading", { name: "Importing" });
    expect(server.calls("start")).toHaveLength(2);
    expect(sim.started).toHaveLength(1);
    expect(sim.started[0].keep_source_ids).toBe(false);
  });
});

describe("starting and importing", () => {
  it("says what the server is doing while it plans, and asks again until it is done", async () => {
    vi.useFakeTimers({ shouldAdvanceTime: true });
    resimulate({ preparing: 1 });
    holdSteps();
    await review();
    fireEvent.change(screen.getByRole("combobox", { name: "Destination project" }), { target: { value: "p-1" } });
    await screen.findByRole("combobox", { name: "Map status Open" });
    fireEvent.click(screen.getByRole("button", { name: /^Sync / }));
    expect(await screen.findByText("Preparing: numbering the issues")).toBeInTheDocument();
    expect(sim.started).toHaveLength(1);
    await act(async () => {
      await vi.advanceTimersByTimeAsync(3000);
    });
    await waitFor(() => expect(sim.started).toHaveLength(2));
    await waitFor(() => expect(screen.queryByText("Preparing: numbering the issues")).not.toBeInTheDocument());
    expect(screen.getByText("Keep this page open until the import is done. If you close it, you can continue later.")).toBeInTheDocument();
  });

  it("goes to the finish screen when the start answers a run that is finished, and calls no step", async () => {
    await review();
    fireEvent.change(screen.getByRole("combobox", { name: "Destination project" }), { target: { value: "p-1" } });
    await screen.findByRole("combobox", { name: "Map status Open" });
    const done = makeRun({
      status: "finished",
      total: 250,
      issues: { pending: 0, created: 250, updated: 0, skipped: 0, failed: 0 },
      mapping: { Open: "column-1" },
    });
    server.on("start", () => answerWith(done));
    const readsBefore = server.calls("get").length;
    fireEvent.click(screen.getByRole("button", { name: /^Sync / }));
    expect(await screen.findByRole("heading", { name: "Import finished" })).toBeInTheDocument();
    expect(screen.getByText("KEY: 250 created, 0 updated, 0 skipped, 0 failed.")).toBeInTheDocument();
    await new Promise(resolve => setTimeout(resolve, 100));
    expect(server.calls("step")).toHaveLength(0);
    expect(server.calls("get")).toHaveLength(readsBefore);
    expect(toast).toHaveBeenCalledWith("Synced 250 tickets into KEY", "success");
    expect(workspace.refreshProjects).toHaveBeenCalled();
  });

  it("goes to the finish screen when a poll reports the run as finished, and calls no step", async () => {
    const done = importingRun({ status: "finished", issues: { pending: 0, created: 80000, updated: 0, skipped: 0, failed: 0 } });
    server.run = importingRun();
    openRuns(server.run);
    server.on("get", () => answerWith(done));
    renderImport();
    await continueRun(server.run);
    expect(await screen.findByRole("heading", { name: "Import finished" })).toBeInTheDocument();
    expect(server.calls("step")).toHaveLength(0);
  });

  it("shows a line for what there is to do, each with its own bar", async () => {
    holdSteps();
    server.run = importingRun({
      sprints: { known: true, active: 1, planned: 0, completed: 1, unknown_issues: 0, empty_issues: 0, state: "pending", reason: null, imported: 0 },
      comments: { pending_issues: 12, total_issues: 20, restricted: 0, removed: 0, failed_issues: 0 },
      files: { pending: 900, copied: 99, failed: 1, failed_issues: 1, left_out: 0 },
    });
    openRuns(server.run);
    renderImport();
    await continueRun(server.run);
    const issues = await screen.findByRole("progressbar", { name: "Issues: 12,300 of 80,000" });
    expect(issues).toHaveAttribute("aria-valuenow", "12300");
    expect(screen.getByRole("progressbar", { name: "Sprints: not imported yet (2 found)" })).toBeInTheDocument();
    const threads = screen.getByRole("progressbar", { name: "Long comment threads: 8 of 20" });
    expect(threads).toHaveAttribute("aria-valuenow", "8");
    expect(threads).toHaveAttribute("aria-valuemax", "20");
    expect(screen.getByRole("progressbar", { name: "Files: 100 of 1,000 (1 failed)" })).toBeInTheDocument();
    expect(screen.getAllByRole("progressbar")).toHaveLength(4);
  });

  it("shows only the issues line when there is nothing else", async () => {
    holdSteps();
    server.run = importingRun();
    openRuns(server.run);
    renderImport();
    await continueRun(server.run);
    await screen.findByRole("progressbar", { name: "Issues: 12,300 of 80,000" });
    expect(screen.getAllByRole("progressbar")).toHaveLength(1);
  });

  it("tells the rate limit and counts it down", async () => {
    vi.useFakeTimers({ shouldAdvanceTime: true });
    server.on("step", () => step({ units: 0, wait_seconds: 45, wait_reason: "rate_limited" }));
    server.run = importingRun();
    openRuns(server.run);
    renderImport();
    await continueRun(server.run);
    expect(await screen.findByText("Jira asks us to slow down. Continuing in 45 seconds.")).toBeInTheDocument();
    await act(async () => {
      await vi.advanceTimersByTimeAsync(5000);
    });
    expect(screen.getByText("Jira asks us to slow down. Continuing in 40 seconds.")).toBeInTheDocument();
  });

  describe("what Jira could not deliver", () => {
    const line = "Trying again what Jira could not deliver. This can take a few minutes.";
    const threads = (pending: number) => ({ pending_issues: pending, total_issues: 5, restricted: 0, removed: 0, failed_issues: 0 });
    const leftOver = (over: Partial<ImportRun> = {}) =>
      importingRun({
        total: 300,
        issues: { pending: 0, created: 300, updated: 0, skipped: 0, failed: 0 },
        comments: threads(2),
        ...over,
      });
    const resting = () => server.on("step", () => step({ units: 0, wait_seconds: 1, wait_reason: "busy" }));
    const pass = (ms: number) =>
      act(async () => {
        await vi.advanceTimersByTimeAsync(ms);
      });
    async function importingWith(run: ImportRun) {
      vi.useFakeTimers({ shouldAdvanceTime: true });
      server.run = run;
      openRuns(run);
      renderImport();
      await continueRun(run);
      await screen.findByRole("heading", { name: "Importing" });
    }

    it("says so, calmly, when only threads or files are left, the steps are busy and the numbers stand still for 10 seconds", async () => {
      resting();
      await importingWith(leftOver());
      await pass(8000);
      expect(shown(line)).toHaveLength(0);
      await pass(4000);
      expect(await screen.findByText(line)).toBeInTheDocument();
      expect(screen.getByText(line).closest("[role=alert]")).toBeNull();
      expect(announcer()).not.toHaveTextContent("Trying again");
    });

    it("says it when the files are what is left", async () => {
      resting();
      await importingWith(leftOver({ comments: threads(0), files: { pending: 1, copied: 9, failed: 0, failed_issues: 0, left_out: 0 } }));
      await pass(13_000);
      expect(await screen.findByText(line)).toBeInTheDocument();
    });

    it("takes it back as soon as the numbers move", async () => {
      resting();
      await importingWith(leftOver());
      await pass(13_000);
      expect(await screen.findByText(line)).toBeInTheDocument();
      server.run = leftOver({ comments: threads(1) });
      await pass(4000);
      await waitFor(() => expect(shown(line)).toHaveLength(0));
      // It does not come back before the numbers have stood still again for more than 10 seconds.
      await pass(8000);
      expect(shown(line)).toHaveLength(0);
      await pass(6000);
      expect(await screen.findByText(line)).toBeInTheDocument();
    });

    it("says nothing while the numbers keep moving", async () => {
      resting();
      await importingWith(leftOver({ comments: threads(40) }));
      for (let n = 1; n <= 6; n += 1) {
        server.run = leftOver({ comments: threads(40 - n) });
        await pass(3000);
      }
      expect(shown(line)).toHaveLength(0);
    });

    it("says nothing while issues are still to be imported", async () => {
      resting();
      await importingWith(leftOver({ issues: { pending: 10, created: 290, updated: 0, skipped: 0, failed: 0 } }));
      await pass(15_000);
      expect(shown(line)).toHaveLength(0);
    });

    it("says nothing when the steps are not busy", async () => {
      holdSteps();
      await importingWith(leftOver());
      await pass(15_000);
      expect(shown(line)).toHaveLength(0);
    });
  });

  it("tells that the server does not answer", async () => {
    vi.useFakeTimers({ shouldAdvanceTime: true });
    server.on("step", () => {
      throw networkError();
    });
    server.run = importingRun();
    openRuns(server.run);
    renderImport();
    await continueRun(server.run);
    expect(await screen.findByText("The server does not answer. Trying again in 2 seconds.")).toBeInTheDocument();
  });

  it("reloads the destination project at the start, at most every 30 seconds, and at the end", async () => {
    vi.useFakeTimers({ shouldAdvanceTime: true });
    const client = new QueryClient({ defaultOptions: { queries: { retry: false } } });
    client.setQueryData(["board-issues", "u-1", "p-1"], []);
    client.setQueryData(["board-issues", "u-1", "p-2"], []);
    const reloaded = vi.spyOn(client, "invalidateQueries");
    const destinations = () =>
      reloaded.mock.calls.filter(([filters]) => {
        const predicate = (filters as { predicate?: (query: { queryKey: unknown[] }) => boolean }).predicate;
        return predicate?.({ queryKey: ["board-issues", "u-1", "p-1"] }) && !predicate({ queryKey: ["board-issues", "u-1", "p-2"] });
      }).length;
    server.on("get", () => ok(server.run));
    server.on("step", async (_call, _index, ctx) => {
      await ctx.delay(3_600_000);
      return step();
    });
    readyAtOnce();
    renderImport(client);
    connect();
    await screen.findByRole("heading", { name: /Jira tickets in preview/ });
    expect(destinations()).toBe(0);
    fireEvent.change(screen.getByRole("combobox", { name: "Destination project" }), { target: { value: "p-1" } });
    await screen.findByRole("combobox", { name: "Map status Open" });
    fireEvent.click(screen.getByRole("button", { name: /^Sync / }));
    await screen.findByRole("heading", { name: "Importing" });
    expect(destinations()).toBe(1);
    expect(workspace.refreshProjects).toHaveBeenCalledTimes(1);

    // The poll finds more issues, but not 30 seconds have passed.
    server.run = { ...server.run, issues: { ...server.run.issues, pending: 100, created: 150 } };
    await act(async () => {
      await vi.advanceTimersByTimeAsync(12_000);
    });
    expect(destinations()).toBe(1);
    await act(async () => {
      await vi.advanceTimersByTimeAsync(20_000);
    });
    expect(destinations()).toBe(2);
    await act(async () => {
      await vi.advanceTimersByTimeAsync(20_000);
    });
    expect(destinations()).toBe(2);

    // The end: a step answers finished.
    server.run = { ...server.run, status: "finished", issues: { ...server.run.issues, pending: 0, created: 250 } };
    await act(async () => {
      await vi.advanceTimersByTimeAsync(4000);
    });
    await screen.findByRole("heading", { name: "Import finished" });
    expect(destinations()).toBe(3);
  });
});

describe("stopping", () => {
  async function importing() {
    holdSteps();
    server.run = importingRun({ destination: { project_id: "p-1", project_key: "KEY" } });
    openRuns(server.run);
    renderImport();
    await continueRun(server.run);
    await screen.findByRole("heading", { name: "Importing" });
  }

  it("explains the gaps before stopping, in a dialog of the app", async () => {
    const confirm = vi.spyOn(window, "confirm");
    await importing();
    fireEvent.click(screen.getByRole("button", { name: "Stop import" }));
    const dialog = await screen.findByRole("dialog", { name: "Stop this import?" });
    expect(dialog).toHaveTextContent("12,300 issues stay in Kanbrix.");
    expect(dialog).toHaveTextContent("67,700 issues will not be imported.");
    expect(dialog).toHaveTextContent(
      "Numbers that were reserved for issues stay as gaps, and issues that were moved keep their new number.",
    );
    expect(dialog).toHaveTextContent("A stopped import cannot be continued.");
    expect(dialog).toHaveTextContent("Just close the page");
    expect(confirm).not.toHaveBeenCalled();
    expect(server.calls("cancel")).toHaveLength(0);
  });

  it("goes on importing when the dialog is dismissed", async () => {
    await importing();
    fireEvent.click(screen.getByRole("button", { name: "Stop import" }));
    fireEvent.click(await screen.findByRole("button", { name: "Keep importing" }));
    await waitFor(() => expect(screen.queryByRole("dialog")).not.toBeInTheDocument());
    expect(server.calls("cancel")).toHaveLength(0);
    expect(screen.getByRole("heading", { name: "Importing" })).toBeInTheDocument();
  });

  const summary = "Stopped. 12,300 of 80,000 issues are imported and stay in Kanbrix. 67,700 are not imported yet.";

  it("cancels the run, says what stays, drops the token and sends nothing more", async () => {
    await importing();
    fireEvent.click(screen.getByRole("button", { name: "Stop import" }));
    fireEvent.click(await within(await screen.findByRole("dialog")).findByRole("button", { name: "Stop import" }));
    await screen.findByText("This import cannot be continued.");
    expect(shown(summary.replace("are not imported yet", "were not imported"))).toHaveLength(1);
    expect(screen.getByText("This import cannot be continued.")).toBeInTheDocument();
    expect(screen.queryByRole("button", { name: "Continue" })).not.toBeInTheDocument();
    const steps = server.calls("step").length;
    await new Promise(resolve => setTimeout(resolve, 100));
    expect(server.calls("step")).toHaveLength(steps);
    fireEvent.click(screen.getByRole("button", { name: "Start another import" }));
    expect(await screen.findByLabelText("Jira Base URL")).toBeInTheDocument();
  });

  it("shows the message of the server when the run cannot be stopped, and goes on", async () => {
    server.on("cancel", () => fail(409, "CONFLICT", "The numbers of this import are being planned. Try again in a moment."));
    await importing();
    fireEvent.click(screen.getByRole("button", { name: "Stop import" }));
    fireEvent.click(await within(await screen.findByRole("dialog")).findByRole("button", { name: "Stop import" }));
    expect(await screen.findByRole("alert")).toHaveTextContent("The numbers of this import are being planned.");
    expect(screen.getByRole("dialog")).toBeInTheDocument();
    expect(server.run.status).toBe("importing");
  });

  it("asks before stopping a run that only reads Jira, and says nothing is imported", async () => {
    server.on("create", () => createdAs(makeRun({ status: "scanning", destination: null, options: null })));
    holdSteps();
    renderImport();
    connect();
    fireEvent.click(await screen.findByRole("button", { name: "Stop import" }));
    const dialog = await screen.findByRole("dialog");
    expect(dialog).toHaveTextContent("Nothing is imported yet.");
    expect(dialog).not.toHaveTextContent("reserved");
  });
});

describe("when it stops by itself", () => {
  async function stoppedWith(reply: () => ReturnType<typeof fail>, over: Partial<ImportRun> = {}) {
    server.on("step", reply);
    server.run = importingRun({ ...over });
    openRuns(server.run);
    renderImport();
    await continueRun(server.run);
    await screen.findByRole("heading", { name: "Import stopped" });
  }
  const summary = "Stopped. 12,300 of 80,000 issues are imported and stay in Kanbrix. 67,700 are not imported yet.";

  it("says what was and was not imported when the token is refused, and continues with a new one", async () => {
    await stoppedWith(() => fail(400, "SOURCE_CREDENTIALS", "The source did not accept the credentials."));
    expect(shown(summary)).toHaveLength(1);
    expect(screen.getByText("Jira no longer accepts the token. Enter a new one to continue.")).toBeInTheDocument();
    server.on("step", async (_call, _index, ctx) => {
      await ctx.delay(20);
      return step();
    });
    const before = server.calls("step").length;
    fireEvent.change(screen.getByLabelText("Jira API Token"), { target: { value: "tok-new-456" } });
    fireEvent.click(screen.getByRole("button", { name: "Continue" }));
    await waitFor(() => expect(server.calls("step").length).toBeGreaterThan(before));
    expect(server.calls("step").slice(before).every(call => (call.body as { token: string }).token === "tok-new-456")).toBe(true);
    expect(shown(summary)).toHaveLength(0);
  });

  it("fills in the email that was used, and puts the focus on the empty token field, when the token is refused", async () => {
    await stoppedWith(() => fail(400, "SOURCE_CREDENTIALS", "The source did not accept the credentials."));
    expect(screen.getByLabelText(/Atlassian Email/)).toHaveValue(EMAIL);
    const token = screen.getByLabelText("Jira API Token");
    expect(token).toHaveValue("");
    await waitFor(() => expect(token).toHaveFocus());
    expect(document.body.innerHTML).not.toContain(TOKEN);
  });

  it("does the same when the token is refused at the first step after connecting", async () => {
    server.on("step", () => fail(400, "SOURCE_CREDENTIALS", "The source did not accept the credentials."));
    renderImport();
    connect();
    await screen.findByRole("heading", { name: "Import stopped" });
    expect(screen.getByLabelText(/Atlassian Email/)).toHaveValue(EMAIL);
    const token = screen.getByLabelText("Jira API Token");
    expect(token).toHaveValue("");
    await waitFor(() => expect(token).toHaveFocus());
  });

  it("does not move the focus to the token field when the import stops for another reason", async () => {
    await stoppedWith(() => fail(409, "IMPORT_PROJECT_ARCHIVED", "The destination project was archived."));
    expect(screen.queryByLabelText("Jira API Token")).not.toBeInTheDocument();
    expect(document.activeElement).not.toBeInstanceOf(HTMLInputElement);
  });

  it("does not use the refused token again and does not go on without a new one", async () => {
    await stoppedWith(() => fail(400, "SOURCE_CREDENTIALS", "The source did not accept the credentials."));
    const steps = server.calls("step").length;
    expect(screen.getByRole("button", { name: "Continue" })).toBeDisabled();
    await new Promise(resolve => setTimeout(resolve, 50));
    expect(server.calls("step")).toHaveLength(steps);
  });

  it("says that the server did not answer, and continues with the token it still has", async () => {
    vi.useFakeTimers({ shouldAdvanceTime: true });
    server.on("step", () => fail(500, "INTERNAL_ERROR", "Boom"));
    server.run = importingRun();
    openRuns(server.run);
    renderImport();
    await continueRun(server.run);
    await act(async () => {
      await vi.advanceTimersByTimeAsync(70_000);
    });
    await screen.findByRole("heading", { name: "Import stopped" });
    expect(shown(summary)).toHaveLength(1);
    expect(screen.queryByLabelText("Jira API Token")).not.toBeInTheDocument();
    server.on("step", async (_call, _index, ctx) => {
      await ctx.delay(3_600_000);
      return step();
    });
    fireEvent.click(screen.getByRole("button", { name: "Continue" }));
    await screen.findByRole("heading", { name: "Importing" });
    const steps = server.calls("step");
    const last = steps[steps.length - 1];
    expect(last?.body).toEqual({ email: EMAIL, token: TOKEN });
  });

  const columnGone = () => fail(409, "IMPORT_COLUMN_MISSING", "Words that the page does not need to read.");
  const gone = "Words that the page does not need to read.";

  it("lets the user choose a new column for a status whose column is gone, then continues", async () => {
    sim.columns = [{ id: "column-9", name: "Doing" }];
    await stoppedWith(columnGone);
    expect(shown(summary)).toHaveLength(1);
    const select = await screen.findByRole("combobox", { name: "New column for In Progress" });
    const go = screen.getByRole("button", { name: "Continue" });
    expect(go).toBeDisabled();
    fireEvent.change(select, { target: { value: "column-9" } });
    server.on("step", async (_call, _index, ctx) => {
      await ctx.delay(3_600_000);
      return step();
    });
    fireEvent.click(go);
    await waitFor(() => expect(sim.mapped).toEqual([{ "In Progress": "column-9" }]));
    await screen.findByRole("heading", { name: "Importing" });
  });

  it("offers a new column for every status whose column is gone, and for no other", async () => {
    sim.columns = [
      { id: "column-2", name: "Review" },
      { id: "column-9", name: "Doing" },
    ];
    await stoppedWith(columnGone, {
      statuses: [
        { name: "In Progress", count: 10 },
        { name: "Review", count: 10 },
        { name: "", count: 5 },
      ],
      mapping: { "In Progress": "column-1", Review: "column-2", "": "column-3" },
    });
    expect(await screen.findByRole("combobox", { name: "New column for In Progress" })).toBeInTheDocument();
    expect(screen.getByRole("combobox", { name: "New column for No Jira status" })).toBeInTheDocument();
    expect(screen.queryByRole("combobox", { name: "New column for Review" })).not.toBeInTheDocument();
    const go = screen.getByRole("button", { name: "Continue" });
    fireEvent.change(screen.getByRole("combobox", { name: "New column for In Progress" }), { target: { value: "column-9" } });
    expect(go).toBeDisabled();
    fireEvent.change(screen.getByRole("combobox", { name: "New column for No Jira status" }), { target: { value: "column-2" } });
    expect(go).toBeEnabled();
    holdSteps();
    fireEvent.click(go);
    await waitFor(() => expect(sim.mapped).toEqual([{ "In Progress": "column-9", "": "column-2" }]));
  });

  it("loads the columns of the destination again when the import stops, and does not trust what it had", async () => {
    sim.columns = [{ id: "column-9", name: "Doing" }];
    server.on(WORKFLOW_ROUTE, async (_call, _index, ctx) => {
      await ctx.delay(200);
      return ok({ revision: 1, columns: sim.columns });
    });
    const client = new QueryClient({ defaultOptions: { queries: { retry: false } } });
    client.setQueryData(["import-destination-workflow", WS, "p-1"], { revision: 1, columns: [{ id: "column-1", name: "Open" }] });
    server.on("step", columnGone);
    server.run = importingRun();
    openRuns(server.run);
    renderImport(client);
    await continueRun(server.run);
    await screen.findByRole("heading", { name: "Import stopped" });
    expect(screen.getByText("Checking the columns of the destination…")).toBeInTheDocument();
    expect(screen.queryByRole("button", { name: "Continue" })).not.toBeInTheDocument();
    expect(await screen.findByRole("combobox", { name: "New column for In Progress" })).toBeInTheDocument();
    expect(screen.queryByText("Checking the columns of the destination…")).not.toBeInTheDocument();
  });

  it("shows the text of the server and Continue when no column turns out to be missing", async () => {
    await stoppedWith(columnGone);
    expect(await screen.findByText(gone)).toBeInTheDocument();
    expect(screen.queryByRole("combobox")).not.toBeInTheDocument();
    expect(screen.getByRole("button", { name: "Continue" })).toBeEnabled();
    expect(server.calls(WORKFLOW_ROUTE).length).toBeGreaterThan(0);
  });

  it("does not read the message to find a column conflict: the code decides", async () => {
    sim.columns = [{ id: "column-9", name: "Doing" }];
    await stoppedWith(() =>
      fail(
        409,
        "CONFLICT",
        'The column that the Jira status "In Progress" is mapped to no longer exists in the destination. Choose another column for it, then go on with the import.',
      ),
    );
    expect(screen.getByText(/no longer exists in the destination/)).toBeInTheDocument();
    expect(screen.queryByRole("combobox")).not.toBeInTheDocument();
    expect(screen.getByRole("button", { name: "Continue" })).toBeEnabled();
  });

  it("shows the message of the server when the new column is refused", async () => {
    sim.columns = [{ id: "column-9", name: "Doing" }];
    await stoppedWith(columnGone);
    server.on("mapping", () => fail(409, "IMPORT_COLUMN_MISSING", "The column you chose is gone, too."));
    fireEvent.change(await screen.findByRole("combobox", { name: "New column for In Progress" }), { target: { value: "column-9" } });
    fireEvent.click(screen.getByRole("button", { name: "Continue" }));
    expect(await screen.findByRole("alert")).toHaveTextContent("The column you chose is gone, too.");
    expect(screen.getByRole("heading", { name: "Import stopped" })).toBeInTheDocument();
  });

  it("shows the text of an archived destination, with Continue and Stop", async () => {
    const text = "The destination project was archived. Restore it to go on with the import, or stop the import.";
    await stoppedWith(() => fail(409, "IMPORT_PROJECT_ARCHIVED", text));
    expect(screen.getByText(text)).toBeInTheDocument();
    expect(screen.queryByRole("combobox")).not.toBeInTheDocument();
    expect(screen.getByRole("button", { name: "Continue" })).toBeEnabled();
    expect(screen.getByRole("button", { name: "Stop import" })).toBeInTheDocument();
  });

  it("shows the text of any other conflict and continues", async () => {
    await stoppedWith(() => fail(409, "CONFLICT", "The run is busy."));
    expect(screen.getByText("The run is busy.")).toBeInTheDocument();
    expect(screen.queryByRole("combobox")).not.toBeInTheDocument();
    expect(screen.getByRole("button", { name: "Continue" })).toBeEnabled();
  });

  it("shows only the text when Kanbrix says no", async () => {
    await stoppedWith(() => fail(403, "FORBIDDEN", "You may no longer manage integrations in this workspace."));
    expect(screen.getByText("You may no longer manage integrations in this workspace.")).toBeInTheDocument();
    expect(shown(summary)).toHaveLength(1);
    expect(screen.queryByRole("button", { name: "Continue" })).not.toBeInTheDocument();
  });

  it("shows the text of an error that nobody planned for and offers to continue", async () => {
    await stoppedWith(() => fail(400, "BAD_REQUEST", "An API token is required"));
    expect(screen.getByText("An API token is required")).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "Continue" })).toBeInTheDocument();
  });

  it("can stop the import for good from there", async () => {
    await stoppedWith(() => fail(409, "IMPORT_PROJECT_ARCHIVED", "The destination project was archived. Restore it to go on with the import."));
    fireEvent.click(screen.getByRole("button", { name: "Stop import" }));
    fireEvent.click(await within(await screen.findByRole("dialog")).findByRole("button", { name: "Stop import" }));
    expect(await screen.findByText("This import cannot be continued.")).toBeInTheDocument();
    expect(server.calls("cancel")).toHaveLength(1);
  });
});
