import { act, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { onlineManager, QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { beforeEach, describe, expect, it, onTestFinished, vi } from "vitest";
import { JiraNumbers } from "./JiraNumbers";
import { ApiError, request } from "../lib/api";
import { downloadExport } from "../lib/issueExport";

const mocks = vi.hoisted(() => ({
  toast: vi.fn(),
  refreshProjects: vi.fn(async () => {}),
}));

vi.mock("../context/WorkspaceContext", () => ({
  useWorkspace: () => ({ refreshProjects: mocks.refreshProjects }),
}));
vi.mock("./ui/Toast", () => ({
  useToast: () => ({ toast: mocks.toast }),
}));
vi.mock("../lib/api", async importOriginal => ({
  ...await importOriginal<typeof import("../lib/api")>(),
  request: vi.fn(),
}));
vi.mock("../lib/issueExport", () => ({
  downloadExport: vi.fn(),
}));

const PATH = "/workspaces/ws-1/projects/p-1/renumber";
const WARNING = "Older references to a key that changed hands will not update its new issue. Emails that mention such a key become new issues. This cannot be undone.";

function move(from: number, to: number, reason: "jira_id" | "moved_for_jira_id" = "jira_id", title = `Issue ${from}`) {
  return { issue_id: `issue-${from}`, title, external_id: `KEY-${to}`, from, to, reason };
}

function conflict(number: number) {
  return { issue_id: `loser-${number}`, title: `Duplicate ${number}`, external_id: `KEY-${number}`, number };
}

function plan(moves: ReturnType<typeof move>[], conflicts: ReturnType<typeof conflict>[] = [], planId = "abc123") {
  return { project_key: "KEY", plan_id: planId, moves, conflicts };
}

const nothing = plan([], [], "empty");
const one = plan([move(524, 523)]);
const two = plan([move(524, 523), move(530, 529)], [], "def456");

function manyMoves(count: number) {
  return Array.from({ length: count }, (_, index) => move(1000 + index, 500 + index));
}

function mockRequests(handler: (path: string, options?: RequestInit) => unknown) {
  vi.mocked(request).mockImplementation(async (path, options) => handler(path, options) as never);
}

/** Answers the checks in turn, repeating the last answer, and the POST with `post`. */
function mockAnswers(checks: unknown[], post: () => unknown = () => one) {
  let next = 0;
  mockRequests((_, options) => {
    if (options?.method) return post();
    const answer = checks[Math.min(next++, checks.length - 1)];
    if (answer instanceof Error) throw answer;
    return answer;
  });
}

function fail(error: Error) {
  return () => { throw error; };
}

function deferred() {
  let resolve!: (value: unknown) => void;
  const promise = new Promise(done => { resolve = done; });
  return { promise, resolve };
}

function calls(method: "GET" | "POST") {
  return vi.mocked(request).mock.calls.filter(([, options]) => (options?.method ?? "GET") === method);
}

function renderNumbers() {
  const client = new QueryClient();
  const tree = (projectId: string, paused: boolean) => (
    <QueryClientProvider client={client}>
      <JiraNumbers key={projectId} workspaceId="ws-1" projectId={projectId} paused={paused} />
    </QueryClientProvider>
  );
  const view = render(tree("p-1", false));
  return {
    ...view,
    client,
    show: (projectId: string, paused = false) => view.rerender(tree(projectId, paused)),
  };
}

async function settle() {
  await act(async () => { await new Promise(resolve => setTimeout(resolve, 10)); });
}

async function openList() {
  fireEvent.click(await screen.findByRole("button", { name: "Show" }));
}

async function post(button = "Renumber 1 issue") {
  await openList();
  fireEvent.click(screen.getByRole("button", { name: button }));
}

function rows() {
  return within(screen.getByRole("table", { name: "Issues that will get another number" })).getAllByRole("row").slice(1);
}

describe("JiraNumbers", () => {
  beforeEach(() => {
    vi.resetAllMocks();
  });

  describe("check", () => {
    it("asks for the preview of the project as soon as it is shown", async () => {
      mockAnswers([one]);
      renderNumbers();

      await screen.findByRole("status");

      expect(calls("GET")).toEqual([[PATH, { signal: expect.any(AbortSignal) }]]);
    });

    it("asks nothing and shows nothing while paused, and checks afresh afterwards", async () => {
      const second = deferred();
      mockAnswers([one, second.promise]);
      const view = renderNumbers();
      await openList();

      view.show("p-1", true);
      await act(async () => { await view.client.invalidateQueries(); });
      await settle();
      expect(view.container).toBeEmptyDOMElement();
      expect(calls("GET")).toHaveLength(1);

      view.show("p-1");
      await settle();
      expect(view.container).toBeEmptyDOMElement();
      expect(calls("GET")).toHaveLength(2);

      await act(async () => { second.resolve(two); });
      expect(await screen.findByRole("status")).toHaveTextContent("2 issues do not have their Jira number.");
    });

    it("keeps an open list when every query is refreshed, and replaces it only by another list", async () => {
      mockAnswers([one, one, two]);
      const view = renderNumbers();
      await openList();
      const table = screen.getByRole("table");

      await act(async () => { await view.client.invalidateQueries(); });
      expect(screen.getByRole("table")).toBe(table);
      expect(rows()).toHaveLength(1);

      await act(async () => { await view.client.invalidateQueries(); });
      await waitFor(() => expect(rows()).toHaveLength(2));
    });

    it.each([
      ["no moves", nothing],
      ["only conflicts", plan([], [conflict(7)])],
    ])("renders nothing for %s", async (_, answer) => {
      mockAnswers([answer]);
      const view = renderNumbers();

      await waitFor(() => expect(calls("GET")).toHaveLength(1));
      await settle();

      expect(view.container).toBeEmptyDOMElement();
    });

    it("renders nothing while the first check runs", async () => {
      mockAnswers([new Promise(() => {})]);
      const view = renderNumbers();

      await settle();

      expect(calls("GET")).toHaveLength(1);
      expect(view.container).toBeEmptyDOMElement();
    });

    it("says that it could not check, and checks again on request", async () => {
      mockAnswers([new ApiError(500, "INTERNAL", "Broken."), one]);
      renderNumbers();

      expect(await screen.findByText("Could not check the Jira numbers.")).toBeInTheDocument();
      expect(screen.queryByRole("alert")).not.toBeInTheDocument();
      expect(calls("GET")).toHaveLength(1);

      fireEvent.click(screen.getByRole("button", { name: "Try again" }));

      expect(await screen.findByRole("status")).toHaveTextContent("1 issue does not have its Jira number.");
      expect(screen.queryByText("Could not check the Jira numbers.")).not.toBeInTheDocument();
    });

    it("keeps saying that it could not check while it checks again", async () => {
      mockAnswers([new ApiError(500, "INTERNAL", "Broken."), new Promise(() => {})]);
      renderNumbers();

      fireEvent.click(await screen.findByRole("button", { name: "Try again" }));
      await settle();

      expect(calls("GET")).toHaveLength(2);
      expect(screen.getByText("Could not check the Jira numbers.")).toBeInTheDocument();
      expect(screen.getByRole("button", { name: "Try again" })).toBeDisabled();
    });

    it("stays empty while a check that was refused runs again", async () => {
      mockAnswers([new ApiError(403, "FORBIDDEN", "Administrator access required"), new Promise(() => {})]);
      const view = renderNumbers();
      await waitFor(() => expect(calls("GET")).toHaveLength(1));
      await settle();

      await act(async () => { void view.client.invalidateQueries(); });
      await settle();

      expect(calls("GET")).toHaveLength(2);
      expect(view.container).toBeEmptyDOMElement();
    });

    it("shows nothing when the user may not check", async () => {
      mockAnswers([new ApiError(403, "FORBIDDEN", "Administrator access required")]);
      const view = renderNumbers();

      await waitFor(() => expect(calls("GET")).toHaveLength(1));
      await settle();

      expect(view.container).toBeEmptyDOMElement();
    });
  });

  describe("line and list", () => {
    it.each([
      ["one issue", [move(524, 523), move(523, 535, "moved_for_jira_id")], "1 issue does not have its Jira number."],
      ["three issues", [...manyMoves(3), move(523, 535, "moved_for_jira_id")], "3 issues do not have their Jira number."],
    ])("counts %s off the Jira number, without the one that makes room", async (_, moves, sentence) => {
      mockAnswers([plan(moves)]);
      renderNumbers();

      expect(await screen.findByRole("status")).toHaveTextContent(sentence);
      expect(screen.getByRole("button", { name: "Show" })).toHaveAttribute("aria-expanded", "false");
      expect(screen.queryByRole("table")).not.toBeInTheDocument();
    });

    it("opens and closes the list", async () => {
      mockAnswers([one]);
      renderNumbers();
      await openList();

      const hide = screen.getByRole("button", { name: "Hide" });
      expect(hide).toHaveAttribute("aria-expanded", "true");
      expect(screen.getByRole("table")).toBeInTheDocument();
      fireEvent.click(hide);

      expect(screen.queryByRole("table")).not.toBeInTheDocument();
      expect(screen.getByRole("button", { name: "Show" })).toBeInTheDocument();
    });

    it("lists every move in a table with headers, with the warning", async () => {
      mockAnswers([plan([move(524, 523, "jira_id", "Fix login"), move(523, 535, "moved_for_jira_id", "Buy milk")])]);
      renderNumbers();
      await openList();

      expect(screen.getByText("2 issues of KEY will get another number.")).toBeInTheDocument();
      const table = screen.getByRole("table", { name: "Issues that will get another number" });
      expect(within(table).getAllByRole("columnheader").map(header => header.textContent)).toEqual([
        "Current key", "New key", "Reason", "Title",
      ]);
      expect(rows().map(row => within(row).getAllByRole("cell").map(cell => cell.textContent))).toEqual([
        ["KEY-524", "KEY-523", "Matches Jira", "Fix login"],
        ["KEY-523", "KEY-535", "Makes room", "Buy milk"],
      ]);
      expect(screen.getByText(WARNING)).toBeInTheDocument();
      expect(screen.getByRole("button", { name: "Renumber 2 issues" })).toBeEnabled();
    });

    it.each([
      ["one issue", [conflict(7)], "1 issue has the same Jira number as another issue and does not get it."],
      ["two issues", [conflict(7), conflict(8)], "2 issues have the same Jira number as another issue and do not get it."],
    ])("says that %s cannot get the Jira number", async (_, conflicts, sentence) => {
      mockAnswers([plan([move(524, 523)], conflicts)]);
      renderNumbers();
      await openList();

      expect(screen.getByText(sentence)).toBeInTheDocument();
    });

    it.each([
      [100, null],
      [101, "and 1 more"],
      [120, "and 20 more"],
    ])("shows at most 100 rows of %i moves and downloads all of them", async (count, more) => {
      const answer = plan(manyMoves(count));
      mockAnswers([answer]);
      renderNumbers();
      await openList();

      expect(rows()).toHaveLength(100);
      expect(screen.queryByText(/^and \d+ more$/)?.textContent ?? null).toBe(more);
      fireEvent.click(screen.getByRole("button", { name: "Download list" }));
      expect(downloadExport).toHaveBeenCalledWith(JSON.stringify(answer, null, 2), "KEY-renumbering.json", "application/json");
    });

    it("truncates a long title and keeps the full text in title", async () => {
      const longTitle = `${"Migrate the billing exports ".repeat(8)}end`;
      mockAnswers([plan([move(524, 523, "jira_id", longTitle)])]);
      renderNumbers();
      await openList();

      const cell = screen.getByTitle(longTitle);
      expect(cell.textContent!.length).toBeLessThanOrEqual(80);
      expect(cell.textContent!.endsWith("…")).toBe(true);
    });

    it("shows titles that contain HTML as plain text", async () => {
      const title = "<b>Bold</b> <img src=x alt=\"Jane Doe\">";
      mockAnswers([plan([move(524, 523, "jira_id", title)])]);
      const { container } = renderNumbers();
      await openList();

      expect(screen.getByText(title)).toBeInTheDocument();
      expect(container.querySelector("b, img")).toBeNull();
    });

    it("closes the list on Cancel and posts nothing", async () => {
      mockAnswers([one]);
      renderNumbers();
      await openList();

      fireEvent.click(screen.getByRole("button", { name: "Cancel" }));

      expect(screen.queryByRole("table")).not.toBeInTheDocument();
      expect(screen.getByRole("button", { name: "Show" })).toHaveFocus();
      expect(calls("POST")).toHaveLength(0);
    });
  });

  describe("renumbering", () => {
    it("posts the plan_id of the list on the screen", async () => {
      mockAnswers([one, two], () => two);
      const view = renderNumbers();
      await openList();
      await act(async () => { await view.client.invalidateQueries(); });
      fireEvent.click(await screen.findByRole("button", { name: "Renumber 2 issues" }));

      await waitFor(() => expect(calls("POST")).toHaveLength(1));
      expect(calls("POST")[0][0]).toBe(PATH);
      expect(JSON.parse(String(calls("POST")[0][1]?.body))).toEqual({ plan_id: "def456" });
    });

    it("posts once on a double click and disables the buttons meanwhile", async () => {
      mockAnswers([one], () => new Promise(() => {}));
      renderNumbers();
      await openList();
      const button = screen.getByRole("button", { name: "Renumber 1 issue" });

      fireEvent.click(button);
      fireEvent.click(button);

      expect(calls("POST")).toHaveLength(1);
      for (const name of ["Renumber 1 issue", "Cancel", "Download list", "Hide"]) {
        expect(screen.getByRole("button", { name })).toBeDisabled();
      }
    });

    it.each([
      ["another list", two],
      ["no moves", nothing],
    ])("keeps the posted list on the screen when a refresh brings %s", async (_, answer) => {
      mockAnswers([one, answer], () => new Promise(() => {}));
      const view = renderNumbers();
      await post();

      await act(async () => { await view.client.invalidateQueries(); });
      await settle();

      expect(calls("GET")).toHaveLength(2);
      expect(rows()).toHaveLength(1);
      expect(screen.getByRole("status")).toHaveTextContent("1 issue does not have its Jira number.");
      expect(screen.getByRole("button", { name: "Renumber 1 issue" })).toBeInTheDocument();
    });

    it.each([
      [1, "1 issue was renumbered."],
      [12, "12 issues were renumbered."],
    ])("replaces the line and list after renumbering %i issues", async (count, sentence) => {
      const before = plan(manyMoves(count));
      const carriedOut = plan(manyMoves(count), [], "carried-out");
      mockAnswers([before, nothing], () => carriedOut);
      const view = renderNumbers();
      const invalidate = vi.spyOn(view.client, "invalidateQueries");

      await post(`Renumber ${count} ${count === 1 ? "issue" : "issues"}`);

      await waitFor(() => expect(calls("GET")).toHaveLength(2));
      await settle();
      expect(screen.getByRole("status")).toHaveTextContent(sentence);
      expect(screen.queryByRole("table")).not.toBeInTheDocument();
      expect(screen.queryByRole("button", { name: /^(Show|Hide|Renumber)/ })).not.toBeInTheDocument();
      expect(mocks.toast).toHaveBeenCalledWith(sentence, "success");
      expect(mocks.refreshProjects).toHaveBeenCalled();
      expect(invalidate).toHaveBeenCalled();
      fireEvent.click(screen.getByRole("button", { name: "Download list" }));
      expect(JSON.parse(vi.mocked(downloadExport).mock.calls[0][0])).toEqual(carriedOut);
    });

    it("moves the focus to the result line after renumbering", async () => {
      mockAnswers([one, nothing]);
      renderNumbers();

      await post();

      expect(await screen.findByText("1 issue was renumbered.")).toHaveFocus();
    });

    it("does not bring the line back while the check after a renumbering still returns moves", async () => {
      const again = deferred();
      mockAnswers([one, again.promise]);
      renderNumbers();
      await post();
      await waitFor(() => expect(calls("GET")).toHaveLength(2));
      expect(screen.getByRole("status")).toHaveTextContent("1 issue was renumbered.");

      await act(async () => { again.resolve(two); });
      await settle();

      expect(screen.getByRole("status")).toHaveTextContent("1 issue was renumbered.");
      expect(screen.queryByText(/Jira number\./)).not.toBeInTheDocument();
    });

    it("drops the result at the next import", async () => {
      mockAnswers([one, nothing]);
      const view = renderNumbers();
      await post();
      await screen.findByText("1 issue was renumbered.");

      view.show("p-1", true);
      view.show("p-1");
      await settle();

      expect(view.container).toBeEmptyDOMElement();
    });

    it("shows the new list opened after a 409", async () => {
      mockAnswers([one, two], fail(new ApiError(409, "CONFLICT", "The issues changed since you checked.")));
      renderNumbers();

      await post();

      expect(await screen.findByRole("alert")).toHaveTextContent("The issues changed in the meantime. This is the new list.");
      expect(screen.getByRole("status")).toHaveTextContent("2 issues do not have their Jira number.");
      expect(rows()).toHaveLength(2);
      expect(screen.getByRole("button", { name: "Renumber 2 issues" })).toBeEnabled();
      expect(mocks.refreshProjects).not.toHaveBeenCalled();
    });

    it("says after a 409 that no issue needs another number", async () => {
      mockAnswers([one, nothing], fail(new ApiError(409, "CONFLICT", "Changed.")));
      renderNumbers();

      await post();

      expect(await screen.findByRole("alert")).toHaveTextContent("The issues changed in the meantime. No issue needs another number.");
      expect(screen.queryByRole("status")).not.toBeInTheDocument();
      expect(screen.queryByRole("button")).not.toBeInTheDocument();
    });

    it("drops the old list when the check after a 409 fails", async () => {
      mockAnswers([one, new TypeError("Failed to fetch")], fail(new ApiError(409, "CONFLICT", "Changed.")));
      renderNumbers();

      await post();

      expect(await screen.findByText("Could not check the Jira numbers.")).toBeInTheDocument();
      expect(screen.queryByRole("table")).not.toBeInTheDocument();
      expect(screen.queryByRole("status")).not.toBeInTheDocument();
    });

    it.each([
      ["a gateway timeout", new ApiError(504, "GATEWAY_TIMEOUT", "The gateway timed out.")],
      ["a server error", new ApiError(500, "INTERNAL", "Broken.")],
      ["no answer", new TypeError("Failed to fetch")],
    ])("shows the current state after %s", async (_, error) => {
      mockAnswers([one, two], fail(error));
      renderNumbers();

      await post();

      expect(await screen.findByRole("alert")).toHaveTextContent("Could not confirm the renumbering. This is the current state.");
      expect(rows()).toHaveLength(2);
      expect(screen.getByRole("button", { name: "Renumber 2 issues" })).toBeEnabled();
      await waitFor(() => expect(mocks.refreshProjects).toHaveBeenCalled());
    });

    it("says after no answer that no issue needs another number now", async () => {
      mockAnswers([one, nothing], fail(new TypeError("Failed to fetch")));
      renderNumbers();

      await post();

      expect(await screen.findByRole("alert")).toHaveTextContent(
        "Could not confirm the renumbering. No issue needs another number now.",
      );
      expect(screen.queryByRole("button")).not.toBeInTheDocument();
      await waitFor(() => expect(mocks.refreshProjects).toHaveBeenCalled());
    });

    it("offers to try again when the check after no answer fails too", async () => {
      const failed = new TypeError("Failed to fetch");
      mockAnswers([one, failed, failed, two], fail(failed));
      renderNumbers();

      await post();

      expect(await screen.findByRole("alert")).toHaveTextContent(/^Could not confirm the renumbering\.$/);
      expect(screen.queryByRole("table")).not.toBeInTheDocument();
      // The refresh of all queries has checked once more.
      await waitFor(() => expect(calls("GET")).toHaveLength(3));
      await settle();

      fireEvent.click(screen.getByRole("button", { name: "Try again" }));

      expect(await screen.findByRole("status")).toHaveTextContent("2 issues do not have their Jira number.");
      expect(screen.getByRole("alert")).toHaveTextContent("Could not confirm the renumbering. This is the current state.");
    });

    it("keeps saying that it could not confirm while the refresh of the lists checks again", async () => {
      const failed = new TypeError("Failed to fetch");
      mockAnswers([one, failed, new Promise(() => {})], fail(failed));
      renderNumbers();

      await post();
      await waitFor(() => expect(calls("GET")).toHaveLength(3));
      await settle();

      expect(screen.getByRole("alert")).toHaveTextContent(/^Could not confirm the renumbering\.$/);
      expect(screen.getByRole("button", { name: "Try again" })).toBeDisabled();
    });

    it("does not wait for the browser to be online before it says that it could not confirm", async () => {
      onTestFinished(() => onlineManager.setOnline(true));
      mockAnswers([one, new TypeError("Failed to fetch")], () => {
        onlineManager.setOnline(false);
        throw new TypeError("Failed to fetch");
      });
      renderNumbers();

      await post();

      expect(await screen.findByRole("alert")).toHaveTextContent("Could not confirm the renumbering.");
    });

    it("shows the server's message and keeps the list for another client error", async () => {
      mockAnswers([one], fail(new ApiError(422, "VALIDATION", "The renumbering was refused.")));
      renderNumbers();

      await post();

      expect(await screen.findByRole("alert")).toHaveTextContent("The renumbering was refused.");
      expect(rows()).toHaveLength(1);
      expect(screen.getByRole("button", { name: "Renumber 1 issue" })).toBeEnabled();
      expect(calls("GET")).toHaveLength(1);
      expect(mocks.refreshProjects).not.toHaveBeenCalled();
    });
  });

  describe("leaving", () => {
    it("never shows the late answer of another project's check", async () => {
      const first = deferred();
      mockRequests(path => path === PATH ? first.promise : nothing);
      const view = renderNumbers();

      view.show("p-2");
      await act(async () => { first.resolve(one); });
      await settle();

      expect(view.container).toBeEmptyDOMElement();
    });

    it("does not show a list again that may have been carried out", async () => {
      const second = deferred();
      let checksOfFirst = 0;
      mockRequests((path, options) => {
        if (options?.method) return one;
        if (path !== PATH) return nothing;
        return checksOfFirst++ ? second.promise : one;
      });
      const view = renderNumbers();
      await openList();

      view.show("p-2");
      await settle();
      view.show("p-1");

      expect(view.container).toBeEmptyDOMElement();
    });

    it("still tells and refreshes when a renumbering answers after another project was chosen", async () => {
      const answer = deferred();
      mockRequests((path, options) => {
        if (options?.method) return answer.promise;
        return path === PATH ? one : nothing;
      });
      const view = renderNumbers();
      await post();

      view.show("p-2");
      await act(async () => { answer.resolve(one); });

      expect(mocks.toast).toHaveBeenCalledWith("1 issue was renumbered.", "success");
      await waitFor(() => expect(mocks.refreshProjects).toHaveBeenCalled());
      expect(view.container).toBeEmptyDOMElement();
    });
  });
});
