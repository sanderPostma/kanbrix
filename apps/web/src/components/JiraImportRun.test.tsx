import { act, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { MemoryRouter } from "react-router-dom";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { JiraImport } from "./JiraImport";
import { TOKEN, WS, fail, makeRun, step } from "../lib/importRunsFake";
import type { Handler } from "../lib/importRunsFake";
import type { ImportRun } from "../lib/importRuns";
import type { SimulationOptions } from "../lib/importRunsSimulation";
import {
  announcer,
  answerWith,
  captureDownloads,
  connect,
  createdAs,
  holdSteps,
  readBlob,
  server,
  setUp,
  sim,
  tearDown,
  toast,
} from "./jiraImportKit";

vi.mock("../context/WorkspaceContext", async () => {
  const kit = await import("./jiraImportKit");
  return { useWorkspace: () => kit.workspace };
});
vi.mock("./ui/Toast", async () => {
  const kit = await import("./jiraImportKit");
  return { useToast: () => ({ toast: kit.toast }) };
});

const options: SimulationOptions = {};
beforeEach(() => {
  options.failing = 0;
  options.total = 250;
  setUp(options);
});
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

async function toReview() {
  const view = renderImport();
  connect();
  await screen.findByRole("heading", { name: /Jira tickets? (in preview|left to import)|Jira tickets? (are|is) imported/ });
  return view;
}

async function start() {
  fireEvent.change(screen.getByRole("combobox", { name: "Destination project" }), { target: { value: "p-1" } });
  await screen.findByRole("combobox", { name: "Map status Open" });
  fireEvent.click(screen.getByRole("button", { name: /^Sync / }));
}

async function importAll() {
  const view = await toReview();
  await start();
  await screen.findByRole("heading", { name: "Import finished" });
  return view;
}

/** Lets a step through only when the test says so. */
function gateSteps() {
  let open: () => void = () => undefined;
  let gate = new Promise<void>(resolve => {
    open = resolve;
  });
  const original = server.handlers.step as Handler;
  server.on("step", async (call, index, ctx) => {
    await gate;
    return original(call, index, ctx);
  });
  return {
    release() {
      open();
      gate = Promise.resolve();
    },
  };
}

describe("finishing", () => {
  it("says what was imported and what failed, and that later Jira issues come next time", async () => {
    options.failing = 10;
    await importAll();
    expect(screen.getByText("KEY: 240 created, 0 updated, 0 skipped, 10 failed.")).toBeInTheDocument();
    expect(
      screen.getByText("Issues that were created or changed in Jira after the reading began may come with the next import."),
    ).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "Retry what failed" })).toBeInTheDocument();
    expect(toast).toHaveBeenCalledWith(expect.stringContaining("KEY"), "success");
  });

  it("offers no retry when nothing failed", async () => {
    await importAll();
    expect(screen.getByText("KEY: 250 created, 0 updated, 0 skipped, 0 failed.")).toBeInTheDocument();
    expect(screen.queryByRole("button", { name: "Retry what failed" })).not.toBeInTheDocument();
    expect(screen.getByRole("button", { name: "Download import report" })).toBeInTheDocument();
  });

  it("tells about threads, files, restricted comments, sprints, taken numbers and unknown sources", async () => {
    const done: Partial<ImportRun> = {
      status: "finished",
      total: 1000,
      issues: { pending: 0, created: 900, updated: 50, skipped: 40, failed: 10 },
      comments: { pending_issues: 0, total_issues: 30, restricted: 4, removed: 6, failed_issues: 2 },
      files: { pending: 0, copied: 90, failed: 3, failed_issues: 2, left_out: 2, removed: 3 },
      sprints: { known: true, active: 1, planned: 0, completed: 2, unknown_issues: 0, empty_issues: 0, state: "done", reason: null, imported: 3 },
      number_collision_count: 17,
      unknown_source_count: 5,
    };
    server.on("create", () => createdAs(makeRun(done)));
    renderImport();
    connect();
    await screen.findByRole("heading", { name: "Import finished" });
    const text = document.body.textContent ?? "";
    expect(text).toContain("KEY: 900 created, 50 updated, 40 skipped, 10 failed.");
    expect(text).toContain("2 issues could not get all their comments. See the import report for details.");
    expect(text).toContain("3 files in 2 issues could not be copied. See the import report for details.");
    expect(text).toContain("6 comments that Jira no longer returns were removed.");
    expect(text).toContain("2 files of restricted comments were not copied.");
    expect(text).toContain("3 files copied earlier were removed because they are now in restricted comments.");
    expect(text).toContain("4 restricted comments were not copied.");
    expect(text).toContain("3 sprints imported.");
    expect(text).toContain("17 issues got another number because theirs were already in use.");
    expect(text).toContain("5 matched existing issues with an unknown source. See the import report for details.");
  });

  it.each([
    [{ removed: 1 }, "1 comment that Jira no longer returns was removed."],
    [{ removed: 6 }, "6 comments that Jira no longer returns were removed."],
  ])("says how many comments were removed because Jira no longer returns them: %j", async (comments, sentence) => {
    server.on("create", () =>
      createdAs(makeRun({ status: "finished", comments: { pending_issues: 0, total_issues: 6, restricted: 0, failed_issues: 0, ...comments } })),
    );
    renderImport();
    connect();
    expect(await screen.findByText(sentence)).toBeInTheDocument();
  });

  it("says nothing of removed comments when none were removed", async () => {
    server.on("create", () => createdAs(makeRun({ status: "finished" })));
    renderImport();
    connect();
    await screen.findByRole("heading", { name: "Import finished" });
    expect(document.body.textContent).not.toContain("no longer returns");
  });

  it.each([
    [{ failed: 1, failed_issues: 1 }, "1 file in 1 issue could not be copied. See the import report for details."],
    [{ failed: 2, failed_issues: 1 }, "2 files in 1 issue could not be copied. See the import report for details."],
    [{ failed: 3, failed_issues: 2 }, "3 files in 2 issues could not be copied. See the import report for details."],
  ])("says in how many issues the files could not be copied: %j", async (files, sentence) => {
    server.on("create", () =>
      createdAs(makeRun({ status: "finished", files: { pending: 0, copied: 9, left_out: 0, removed: 0, ...files } })),
    );
    renderImport();
    connect();
    expect(await screen.findByText(sentence)).toBeInTheDocument();
  });

  it("says why the sprints were left out", async () => {
    const reason = "You may not manage sprints in this workspace, so none were imported.";
    server.on("create", () =>
      createdAs(
        makeRun({
          status: "finished",
          sprints: { known: true, active: 1, planned: 0, completed: 0, unknown_issues: 0, empty_issues: 0, state: "skipped", reason, imported: 0 },
        }),
      ),
    );
    renderImport();
    connect();
    expect(await screen.findByText("You may not manage sprints in this workspace, so none were imported.")).toBeInTheDocument();
  });

  it("says that Jira Server and Data Center runs have no comments and no files", async () => {
    server.on("create", () => createdAs(makeRun({ status: "finished", content_copy: false })));
    renderImport();
    connect();
    expect(await screen.findByText("Comments and attachments are not imported from Jira Server and Data Center.")).toBeInTheDocument();
  });

  it("retries failed issues: asks for the token again, reads, shows the review with the destination fixed, and imports", async () => {
    options.failing = 10;
    await importAll();
    const stepsBefore = server.calls("step").length;
    fireEvent.click(screen.getByRole("button", { name: "Retry what failed" }));
    expect(server.calls("retry")).toHaveLength(0);
    options.failing = 0;
    fireEvent.change(screen.getByLabelText("Jira API Token"), { target: { value: "tok-retry-789" } });
    fireEvent.click(screen.getByRole("button", { name: "Retry" }));
    expect(await screen.findByRole("heading", { name: /Jira tickets? (in preview|left to import)|Jira tickets? (are|is) imported/ })).toBeInTheDocument();
    expect(server.calls("retry")).toHaveLength(1);
    expect(screen.getByRole("heading", { name: "10 of 250 Jira tickets left to import" })).toBeInTheDocument();
    expect(screen.queryByRole("combobox", { name: "Destination project" })).not.toBeInTheDocument();
    expect(screen.getByText("Example project (KEY)")).toBeInTheDocument();
    await screen.findByRole("combobox", { name: "Map status Open" });
    fireEvent.click(screen.getByRole("button", { name: /^Import / }));
    await screen.findByText("KEY: 250 created, 0 updated, 0 skipped, 0 failed.");
    expect(sim.started).toHaveLength(2);
    expect(sim.started[1].target_project_id).toBe("p-1");
    const tokens = server.calls("step").map(call => (call.body as { token: string }).token);
    expect(tokens.slice(0, stepsBefore).every(token => token === TOKEN)).toBe(true);
    expect(tokens.slice(stepsBefore).length).toBeGreaterThan(0);
    expect(tokens.slice(stepsBefore).every(token => token === "tok-retry-789")).toBe(true);
  });

  it("starts another import from the finished page", async () => {
    await importAll();
    fireEvent.click(screen.getByRole("button", { name: "Start another import" }));
    expect(await screen.findByLabelText("Jira Base URL")).toBeInTheDocument();
  });

  it("downloads the report of the run as a file", async () => {
    await importAll();
    const { blobs, click } = captureDownloads();
    fireEvent.click(screen.getByRole("button", { name: "Download import report" }));
    await waitFor(() => expect(click).toHaveBeenCalledTimes(1));
    expect((click.mock.contexts[0] as HTMLAnchorElement).download).toBe("KEY-import-report.json");
    expect(server.calls("report")).toHaveLength(8);
    const report = JSON.parse(await readBlob(blobs[0]));
    expect(report).toMatchObject({ project: "KEY", source: "jira", created: 250, updated: 0, skipped: 0 });
  });

  it("shows a message when the report cannot be built", async () => {
    await importAll();
    server.on("report", () => fail(403, "FORBIDDEN", "You may no longer manage integrations."));
    fireEvent.click(screen.getByRole("button", { name: "Download import report" }));
    expect(await screen.findByRole("alert")).toHaveTextContent("You may no longer manage integrations.");
  });
});

describe("the token", () => {
  const holdsToken = (text: string) => text.includes(TOKEN);

  function everywhere(client: QueryClient) {
    return {
      local: JSON.stringify({ ...localStorage }),
      session: JSON.stringify({ ...sessionStorage }),
      cache: JSON.stringify(client.getQueryCache().getAll().map(query => [query.queryKey, query.state.data, query.state.error])),
      document: document.documentElement.outerHTML,
      fields: Array.from(document.querySelectorAll("input")).map(input => input.value).join("|"),
      address: window.location.href,
      requests: JSON.stringify(
        server.seen.filter(call => call.route !== "step" && call.route !== "create").map(call => [call.route, call.query.toString(), call.body]),
      ),
    };
  }

  it("keeps the token out of storage, the query cache, the page and the requests that need none", async () => {
    const view = await toReview();
    for (const where of Object.values(everywhere(view.client))) expect(holdsToken(where)).toBe(false);
    await start();
    await screen.findByRole("heading", { name: "Import finished" });
    const { blobs } = captureDownloads();
    fireEvent.click(screen.getByRole("button", { name: "Download import report" }));
    await waitFor(() => expect(blobs).toHaveLength(1));
    const report = await readBlob(blobs[0]);
    expect(holdsToken(report)).toBe(false);
    for (const [name, where] of Object.entries(everywhere(view.client))) {
      expect(holdsToken(where), name).toBe(false);
    }
    // The token went to the server in the two calls that carry it, and nowhere else.
    expect(server.calls("create")).toHaveLength(1);
    expect((server.calls("step")[0].body as { token: string }).token).toBe(TOKEN);
  });

  it("drops the token when the run is finished: another retry needs it again", async () => {
    options.failing = 10;
    await importAll();
    const steps = server.calls("step").length;
    fireEvent.click(screen.getByRole("button", { name: "Retry what failed" }));
    await new Promise(resolve => setTimeout(resolve, 50));
    expect(server.calls("retry")).toHaveLength(0);
    expect(server.calls("step")).toHaveLength(steps);
    expect(screen.getByLabelText("Jira API Token")).toHaveValue("");
  });

  it("does not keep the token in the form after the run was created", async () => {
    holdSteps();
    renderImport();
    connect();
    await screen.findByRole("heading", { name: /Reading Jira/ });
    expect(screen.queryByLabelText("Jira API Token")).not.toBeInTheDocument();
    expect(holdsToken(document.documentElement.outerHTML)).toBe(false);
  });
});

describe("leaving the page", () => {
  it("stops the runner and sends nothing afterwards", async () => {
    holdSteps();
    server.on("create", () => createdAs(makeRun({ status: "importing" })));
    const view = renderImport();
    connect();
    await waitFor(() => expect(server.calls("step").length).toBeGreaterThan(0));
    view.unmount();
    expect(server.calls("step").every(call => call.signal?.aborted)).toBe(true);
    const seen = server.seen.length;
    await new Promise(resolve => setTimeout(resolve, 100));
    expect(server.seen).toHaveLength(seen);
  });

  const leave = () => {
    const event = new Event("beforeunload", { cancelable: true });
    window.dispatchEvent(event);
    return event.defaultPrevented;
  };

  it("warns before the tab is closed only while an import is running", async () => {
    expect(leave()).toBe(false);
    const gate = gateSteps();
    const view = renderImport();
    connect();
    await screen.findByRole("heading", { name: "Reading Jira" });
    // Nothing is imported while Jira is read: the page may be closed.
    expect(leave()).toBe(false);
    gate.release();
    await screen.findByRole("heading", { name: /Jira tickets? (in preview|left to import)|Jira tickets? (are|is) imported/ });
    expect(leave()).toBe(false);

    const second = gateSteps();
    await start();
    await screen.findByRole("heading", { name: "Importing" });
    expect(leave()).toBe(true);
    second.release();
    await screen.findByRole("heading", { name: "Import finished" });
    expect(leave()).toBe(false);
    view.unmount();
    expect(leave()).toBe(false);
  });

  it("does not warn after the import was stopped", async () => {
    holdSteps();
    server.on("create", () => createdAs(makeRun({ status: "importing" })));
    renderImport();
    connect();
    await screen.findByRole("heading", { name: "Importing" });
    expect(leave()).toBe(true);
    fireEvent.click(screen.getByRole("button", { name: "Stop import" }));
    fireEvent.click(await within(await screen.findByRole("dialog")).findByRole("button", { name: "Stop import" }));
    await screen.findByText("This import cannot be continued.");
    expect(leave()).toBe(false);
  });
});

describe("telling the screen reader", () => {
  it("announces politely, not on every poll: at each tenth and at each change of phase", async () => {
    vi.useFakeTimers({ shouldAdvanceTime: true });
    holdSteps();
    const reading = (scanned: number) =>
      makeRun({ status: "scanning", total: 10000, total_is_estimate: false, scanned, destination: null, options: null });
    server.on("create", () => createdAs(reading(0)));
    server.on("get", (_call, index) => answerWith(reading(Math.min(index, 11) * 400)));
    renderImport();
    connect();
    await screen.findByRole("progressbar");
    expect(announcer()).toHaveAttribute("aria-live", "polite");
    const heard = new Set<string>();
    for (let poll = 0; poll < 12; poll += 1) {
      await act(async () => {
        await vi.advanceTimersByTimeAsync(3000);
      });
      heard.add(announcer().textContent ?? "");
    }
    // 12 polls moved the bar from 0 to 44 per cent: five tenths, five messages at most.
    expect(heard.size).toBeLessThanOrEqual(5);
    expect(heard.size).toBeGreaterThan(1);
    expect([...heard].every(text => text.startsWith("Reading Jira"))).toBe(true);
  });

  it("announces a new phase at once", async () => {
    const gate = gateSteps();
    renderImport();
    connect();
    await screen.findByRole("heading", { name: "Reading Jira" });
    expect(announcer()).toHaveTextContent(/Reading Jira/);
    gate.release();
    await screen.findByRole("heading", { name: /Jira tickets? (in preview|left to import)|Jira tickets? (are|is) imported/ });
    await waitFor(() => expect(announcer()).toHaveTextContent("250 Jira tickets are ready to review."));
  });

  it("announces a rate limit once, and not the countdown", async () => {
    vi.useFakeTimers({ shouldAdvanceTime: true });
    await toReview();
    server.on("step", () => step({ units: 0, wait_seconds: 45, wait_reason: "rate_limited" }));
    server.on("start", () => answerWith(makeRun({ status: "importing" })));
    await start();
    await screen.findByText(/Continuing in/);
    const first = announcer().textContent;
    expect(first).toBe("Jira asks us to slow down.");
    await act(async () => {
      await vi.advanceTimersByTimeAsync(5000);
    });
    expect(announcer().textContent).toBe(first);
  });
});

describe("focus", () => {
  it("moves to the heading of a phase the user caused, and not to one that comes by itself", async () => {
    const reading = gateSteps();
    renderImport();
    connect();
    const gathering = await screen.findByRole("heading", { name: "Reading Jira" });
    expect(gathering).toHaveFocus();

    reading.release();
    const preview = await screen.findByRole("heading", { name: /Jira tickets? (in preview|left to import)|Jira tickets? (are|is) imported/ });
    expect(preview).not.toHaveFocus();

    const importing = gateSteps();
    await start();
    const heading = await screen.findByRole("heading", { name: "Importing" });
    expect(heading).toHaveFocus();

    importing.release();
    const finished = await screen.findByRole("heading", { name: "Import finished" });
    expect(finished).not.toHaveFocus();
  });
});
