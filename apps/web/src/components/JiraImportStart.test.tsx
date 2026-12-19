import { fireEvent, screen, waitFor } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { EMAIL, TOKEN, fail, networkError, ok } from "../lib/importRunsFake";
import { readyRun } from "../lib/importRunsSimulation";
import type { ImportRun } from "../lib/importRuns";
import { answerWith, connect, holdSteps, importingRun, server, setUp, sim, tearDown, workspace } from "./jiraImportKit";
import { chooseDestination, held, pass, pressStart, renderPage, review } from "./jiraImportPage";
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


const noSprints = { known: true, active: 0, planned: 0, completed: 0, unknown_issues: 0, empty_issues: 0, state: "none" as const, reason: null, imported: 0 };

describe("the sprints of the review", () => {
  it("offers the choice when Jira has no sprints but says that issues are in none, and says what it does", async () => {
    await review({ sprints: { ...noSprints, empty_issues: 3 } });
    const box = screen.getByRole("checkbox", { name: "Import sprints (none in Jira)" });
    expect(box).toBeChecked();
    expect(box).toHaveAccessibleDescription("Issues leave the sprints that an earlier import put them in.");
    await chooseDestination();
    fireEvent.click(box);
    holdSteps();
    pressStart();
    await screen.findByRole("heading", { name: "Importing" });
    expect(sim.started[0].import_sprints).toBe(false);
  });

  it("asks for no sprints when it could not show the choice", async () => {
    await review({ sprints: noSprints });
    expect(screen.queryByRole("checkbox", { name: /Import sprints/ })).not.toBeInTheDocument();
    await chooseDestination();
    holdSteps();
    pressStart();
    await screen.findByRole("heading", { name: "Importing" });
    expect(sim.started[0].import_sprints).toBe(false);
  });

  it("shows the choice of the first start after a retry, also when there is nothing to say about sprints", async () => {
    const options = { keep_source_ids: true, import_attachments: true, import_sprints: true };
    await review({ sprints: noSprints, destination: { project_id: "p-1", project_key: "KEY" }, options });
    const box = screen.getByRole("checkbox", { name: "Import sprints (none in Jira)" });
    expect(box).toBeChecked();
    expect(box).toBeDisabled();
    await chooseDestination();
    holdSteps();
    pressStart();
    await screen.findByRole("heading", { name: "Importing" });
    expect(sim.started[0].import_sprints).toBe(true);
  });

  it("says how many issues have sprints that could not be read, also when there are no sprints", async () => {
    await review({ sprints: { ...noSprints, unknown_issues: 2 } });
    expect(screen.getByText("2 issues have sprints that could not be read. They keep the sprint they have in Kanbrix.")).toBeInTheDocument();
  });
});

describe("a start without an answer", () => {
  /** The server does what `done` says, and the answer is lost. */
  async function startLosing(done: () => void, over: Partial<ImportRun> = {}) {
    await review(over);
    await chooseDestination();
    holdSteps();
    const original = server.handlers.start;
    server.on("start", (call, index, ctx) => {
      void original(call, index, ctx);
      done();
      throw networkError();
    });
    pressStart();
  }

  it("goes on with the import when the server had started it", async () => {
    await startLosing(() => undefined);
    expect(await screen.findByRole("heading", { name: "Importing" })).toBeInTheDocument();
    await waitFor(() => expect(server.calls("step").length).toBeGreaterThan(0));
    expect(screen.queryByRole("alert")).not.toBeInTheDocument();
    expect(screen.queryByText(/Your choices were not used/)).not.toBeInTheDocument();
    expect(server.calls("start")).toHaveLength(1);
  });

  it("shows the result when the import is finished by then", async () => {
    await startLosing(() => {
      server.run = { ...server.run, status: "finished" };
    });
    expect(await screen.findByRole("heading", { name: "Import finished" })).toBeInTheDocument();
  });

  it("says that it has not started when the run is still ready, with the focus on the message and the choices kept", async () => {
    await startLosing(
      () => {
        server.run = readyRun({ statuses: [{ name: "Open", count: 250 }] });
      },
      { attachments: { count: 1, bytes: 1_000_000 } },
    );
    const alert = await screen.findByRole("alert");
    expect(alert).toHaveTextContent("The import has not started. The server could not be reached or did not answer. Try again.");
    await waitFor(() => expect(alert).toHaveFocus());
    expect(screen.getByRole("combobox", { name: "Destination project" })).toHaveValue("p-1");
  });

  it("reads the run again after a 500 as well, and asks again when that fails", async () => {
    vi.useFakeTimers({ shouldAdvanceTime: true });
    await review();
    await chooseDestination();
    holdSteps();
    server.on("start", () => {
      server.run = importingRun();
      return fail(500, "INTERNAL_ERROR", "Boom");
    });
    const reads = server.calls("get").length;
    server.on("get", (_call, index) => (index === reads ? fail(503, "UNAVAILABLE", "Down") : ok(server.run)));
    pressStart();
    expect(await screen.findByText("The server did not answer. Looking whether the import has started.")).toBeInTheDocument();
    await pass(2500);
    expect(await screen.findByRole("heading", { name: "Importing" })).toBeInTheDocument();
    await waitFor(() => expect(server.calls("step").length).toBeGreaterThan(0));
  });
});

describe("a start that Kanbrix has no time for", () => {
  it("looks whether an earlier call of it has worked, instead of giving up", async () => {
    await review();
    await chooseDestination();
    holdSteps();
    server.on("start", () => {
      server.run = importingRun();
      return fail(429, "AUTH_BUSY", "Please retry shortly");
    });
    pressStart();
    expect(await screen.findByRole("heading", { name: "Importing" })).toBeInTheDocument();
    await waitFor(() => expect(server.calls("step").length).toBeGreaterThan(0));
  });
});

describe("a start that is refused", () => {
  async function refused(reply: ReturnType<typeof fail>, now?: ImportRun) {
    await review();
    await chooseDestination();
    holdSteps();
    server.on("start", () => {
      if (now) server.run = now;
      return reply;
    });
    pressStart();
  }
  const conflict = fail(409, "CONFLICT", "This run is not ready to start.");

  it("shows that the import was stopped when somebody stopped it, and drops the token", async () => {
    await refused(conflict, importingRun({ status: "cancelled" }));
    expect(await screen.findByText("This import cannot be continued.")).toBeInTheDocument();
    expect(server.calls("step")).toHaveLength(0);
  });

  it("shows the result when it was finished by somebody else", async () => {
    await refused(conflict, importingRun({ status: "finished" }));
    expect(await screen.findByRole("heading", { name: "Import finished" })).toBeInTheDocument();
  });

  it("works along when somebody else started it, and says that the choices were not used", async () => {
    await refused(conflict, importingRun({ options: { keep_source_ids: false, import_attachments: true, import_sprints: true } }));
    expect(await screen.findByRole("heading", { name: "Importing" })).toBeInTheDocument();
    expect(screen.getByText("This import was already started. Your choices were not used.")).toBeInTheDocument();
    await waitFor(() => expect(server.calls("step").length).toBeGreaterThan(0));
  });

  it("puts the focus on the error when the run is still ready", async () => {
    await refused(fail(409, "CONFLICT", "The workflow of the destination changed."));
    const alert = await screen.findByRole("alert");
    expect(alert).toHaveTextContent("The workflow of the destination changed.");
    await waitFor(() => expect(alert).toHaveFocus());
  });

  it.each([[403], [404]])("goes to the start of the page with the message on %i", async status => {
    await refused(fail(status, "NO", "You may not import into this project."));
    expect(await screen.findByLabelText("Jira Base URL")).toBeInTheDocument();
    expect(screen.getByRole("alert")).toHaveTextContent("You may not import into this project.");
    expect(screen.getByLabelText("Jira API Token")).toHaveValue("");
    expect(workspace.refreshProjects).toHaveBeenCalled();
  });
});

describe("a start that somebody else made first", () => {
  it.each([
    ["another mapping", { mapping: { Open: "column-2" } }, true],
    ["another destination", { destination: { project_id: "p-2", project_key: "OTH" }, mapping: { Open: "column-1" } }, true],
    ["the same choices", { mapping: { Open: "column-1" } }, false],
  ])("compares what the server has with what was asked: %s", async (_name, over, says) => {
    await review();
    await chooseDestination();
    holdSteps();
    const options = { keep_source_ids: true, import_attachments: true, import_sprints: false };
    server.on("start", () => answerWith(importingRun({ options, ...over })));
    pressStart();
    await screen.findByRole("heading", { name: "Importing" });
    expect(screen.queryAllByText("This import was already started. Your choices were not used.")).toHaveLength(says ? 1 : 0);
  });

  it("names the person who started it", async () => {
    await review();
    await chooseDestination();
    holdSteps();
    server.on("start", () => answerWith(importingRun({ created_by_name: "John Roe", started_by_name: "Jane Doe", mapping: { Open: "column-2" } })));
    pressStart();
    expect(await screen.findByText("This import was already started by Jane Doe. Your choices were not used.")).toBeInTheDocument();
  });

  it("does not name the person who created the run as the one who started it", async () => {
    await review();
    await chooseDestination();
    holdSteps();
    server.on("start", () => answerWith(importingRun({ created_by_name: "Jane Doe", mapping: { Open: "column-2" } })));
    pressStart();
    await screen.findByText(/Your choices were not used/);
    expect(document.body.textContent).not.toContain("started by Jane Doe");
  });
});

describe("the review", () => {
  it("has a way back that leaves the run open", async () => {
    await review({}, 0);
    fireEvent.click(screen.getByRole("button", { name: "Back" }));
    expect(await screen.findByLabelText("Jira Base URL")).toBeInTheDocument();
    expect(server.calls("cancel")).toHaveLength(0);
  });

  it("starts once on a double click", async () => {
    await review();
    await chooseDestination();
    const answer = held<void>();
    server.on("start", async () => {
      await answer.promise;
      return ok(importingRun());
    });
    const button = screen.getByRole("button", { name: /^Sync / });
    button.click();
    button.click();
    await waitFor(() => expect(server.calls("start")).toHaveLength(1));
    answer.release();
    await screen.findByRole("heading", { name: "Importing" });
    expect(server.calls("start")).toHaveLength(1);
  });

  it("keeps a chosen column for its own project only, also when the next one has the same revision", async () => {
    server.on("api/v1/projects/p-2/workflow", () => ok({ revision: 1, columns: [{ id: "other-1", name: "Open" }] }));
    await review();
    await chooseDestination();
    fireEvent.change(screen.getByRole("combobox", { name: "Map status Open" }), { target: { value: "column-2" } });
    const destination = screen.getByRole("combobox", { name: "Destination project" });
    fireEvent.change(destination, { target: { value: "p-2" } });
    await waitFor(() => expect(screen.getByRole("combobox", { name: "Map status Open" })).toHaveValue("other-1"));
  });

  it("says how many issues could not be read or are skipped, so are not imported", async () => {
    await review({ issues: { pending: 247, created: 0, updated: 0, skipped: 1, failed: 2 } });
    expect(
      screen.getByText("2 issues could not be read from Jira and 1 issue is skipped. They are not imported; the report gives the reasons."),
    ).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "Sync 247 Tickets to Kanbrix" })).toBeInTheDocument();
  });
});

describe("the form that connects", () => {
  it("empties the token at once, keeps the email, and has the focus in the token field after a refusal", async () => {
    const answer = held<void>();
    server.on("create", async () => {
      await answer.promise;
      return fail(400, "SOURCE_CREDENTIALS", "The source did not accept the credentials.");
    });
    renderPage();
    connect();
    expect(screen.getByLabelText("Jira API Token")).toHaveValue("");
    await waitFor(() => expect(server.calls("create")).toHaveLength(1));
    expect((server.calls("create")[0].body as { token: string }).token).toBe(TOKEN);
    answer.release();
    expect(await screen.findByRole("alert")).toHaveTextContent("The source did not accept the credentials.");
    await waitFor(() => expect(screen.getByLabelText("Jira API Token")).toHaveFocus());
    expect(screen.getByLabelText("Jira API Token")).toHaveValue("");
    expect(screen.getByLabelText(/Atlassian Email/)).toHaveValue(EMAIL);
    fireEvent.submit(screen.getByLabelText("Jira API Token").closest("form") as HTMLFormElement);
    expect(server.calls("create")).toHaveLength(1);
  });

  it("shows an address that is an example", () => {
    renderPage();
    expect(screen.getByPlaceholderText("you@example.com")).toBeInTheDocument();
  });

  it("says in words of its own that the server did not answer", async () => {
    server.on("create", () => {
      throw networkError();
    });
    renderPage();
    connect();
    expect(await screen.findByRole("alert")).toHaveTextContent("The server could not be reached or did not answer.");
  });
});

describe("the check of the people", () => {
  const nobody = { unmatched_count: 0, by_name_count: 0, people: [], next: null };

  it("says that it is running, and lets the import start meanwhile", async () => {
    server.on("people", () => new Promise(() => undefined));
    await review();
    expect(screen.getByText("Checking which people from Jira are members of this workspace…")).toBeInTheDocument();
    await chooseDestination();
    expect(screen.getByRole("button", { name: /^Sync / })).toBeEnabled();
  });

  it("says that it failed, offers it again, and lets the import start", async () => {
    server.on("people", (_call, index) => (index === 0 ? fail(500, "INTERNAL_ERROR", "Boom") : ok(nobody)));
    await review();
    expect(await screen.findByText(/The people could not be checked/)).toHaveTextContent(
      "The people could not be checked. The server could not be reached or did not answer. You can start the import without this check.",
    );
    await chooseDestination();
    expect(screen.getByRole("button", { name: /^Sync / })).toBeEnabled();
    fireEvent.click(screen.getByRole("button", { name: "Try again" }));
    expect(await screen.findByText("Everybody the reading found is matched to a workspace member by email.")).toBeInTheDocument();
  });

  it("says that the next page failed and keeps the people it has", async () => {
    const person = { account_id: "a-1", display_name: "John Roe", email: null, matched: "none", user_id: null, member_name: null };
    server.on("people", (_call, index) =>
      index === 1 ? fail(500, "INTERNAL_ERROR", "Boom") : ok({ unmatched_count: 2, by_name_count: 0, people: [person], next: "a-1" }),
    );
    await review();
    fireEvent.click(await screen.findByRole("button", { name: "Show more people" }));
    expect(await screen.findByText(/More people could not be loaded/)).toBeInTheDocument();
    expect(screen.getByText("John Roe")).toBeInTheDocument();
  });

  it("says after a retry what it covers", async () => {
    await review({ destination: { project_id: "p-1", project_key: "KEY" } });
    expect(await screen.findByText("Among the people of the issues that were read again, everybody is matched by email.")).toBeInTheDocument();
  });

  it("is made again after a retry, and its data does not outlive the review", async () => {
    setUp({ failing: 10 });
    const { client } = renderPage();
    connect();
    await screen.findByRole("heading", { name: /in preview/ });
    await waitFor(() => expect(server.calls("people")).toHaveLength(1));
    await chooseDestination();
    pressStart();
    await screen.findByRole("heading", { name: "Import finished" });
    await waitFor(() => expect(client.getQueryCache().findAll({ queryKey: ["import-run-people"] })).toHaveLength(0));
    fireEvent.click(screen.getByRole("button", { name: "Retry what failed" }));
    fireEvent.change(screen.getByLabelText("Jira API Token"), { target: { value: TOKEN } });
    fireEvent.click(screen.getByRole("button", { name: "Retry" }));
    await screen.findByRole("heading", { name: "10 of 250 Jira tickets left to import" });
    await waitFor(() => expect(server.calls("people")).toHaveLength(2));
  });
});
