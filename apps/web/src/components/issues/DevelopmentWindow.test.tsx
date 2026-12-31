import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { act, fireEvent, render, screen, type queries, waitFor, within } from "@testing-library/react";
import { MemoryRouter } from "react-router-dom";
import { afterEach, describe, expect, it, vi } from "vitest";
import { developmentApi, type IssueDevelopmentData } from "../../lib/api/development";
import { ToastProvider } from "../ui/Toast";
import { DevelopmentSummary } from "./DevelopmentSummary";
import { branch, build, development, kanbrixPullId, kanbrixRepository, pull, removed } from "./developmentFixtures";

vi.mock("../../context/AuthContext", () => ({ useAuth: () => ({ user: { id: "viewer" } }) }));
vi.mock("../../context/useLiveDevelopment", () => ({ useLiveDevelopment: vi.fn() }));

afterEach(() => vi.restoreAllMocks());

async function openWindow(data: IssueDevelopmentData, { canEditIssues = true, onLeave = vi.fn() } = {}) {
  let current = data;
  const get = vi.spyOn(developmentApi, "get").mockImplementation(async () => current);
  const client = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  render(
    <MemoryRouter>
      <ToastProvider>
        <QueryClientProvider client={client}>
          <DevelopmentSummary issueId="issue-1" issueKey="KEY-393" canEditIssues={canEditIssues} onLeave={onLeave} />
        </QueryClientProvider>
      </ToastProvider>
    </MemoryRouter>,
  );
  fireEvent.click(await screen.findByRole("button", { name: "Show all" }));
  const dialog = within(screen.getByRole("dialog", { name: "Development KEY-393" }));
  return { dialog, get, client, onLeave, serve: (next: IssueDevelopmentData) => { current = next; } };
}

/** The table rows below the header. */
function rows(dialog: ReturnType<typeof within<typeof queries>>): HTMLElement[] {
  return dialog.getAllByRole("row").slice(1);
}

const mixed = () => development({
  branches: [branch({ repository: "example/docs" }), branch({ name: "feature/KEY-12-login", pull_request: 217 })],
  pull_requests: [
    pull({ number: 1, title: "Closed one", state: "closed", updated_at: "2026-12-09T00:00:00Z" }),
    pull({ number: 2, title: "Merged one", state: "merged", updated_at: "2026-12-08T00:00:00Z" }),
    pull({ number: 3, title: "Older open", updated_at: "2026-12-03T00:00:00Z" }),
    pull({ number: 4, title: "Newer draft", state: "draft", updated_at: "2026-12-05T00:00:00Z" }),
  ],
});

describe("repository names", () => {
  const long = "example-organization/identity-development-kit";

  it.each(["Overview", "Branches 1", "Pull requests 1", "Builds 1"])("are never cut off: %s", async tab => {
    const { dialog } = await openWindow(development({
      branches: [branch({ repository: long })], pull_requests: [pull({ repository: long })], builds: [build({ repository: long })],
    }));
    fireEvent.click(dialog.getByRole("tab", { name: tab }));
    const cell = within(rows(dialog)[0]).getAllByRole("cell")[0];
    expect(cell).toHaveTextContent(long);
    expect(cell.querySelector(".truncate")).toBeNull();
    // As one block, the name goes below the owner instead of breaking at a hyphen.
    expect(within(cell).getByText("identity-development-kit")).toHaveClass("inline-block");
  });

  it("have no owner in Kanbrix's own repositories", async () => {
    const { dialog } = await openWindow(development({ pull_requests: [pull({ ...kanbrixRepository, repository: "tools/web" })] }));
    const cell = within(rows(dialog)[0]).getAllByRole("cell")[0];
    expect(within(cell).getByText("tools/web")).toBeInTheDocument();
  });
});

describe("overview", () => {
  it("lists open first, then branches without a pull request, merged and closed", async () => {
    const { dialog } = await openWindow(mixed());
    expect(dialog.getAllByRole("columnheader").map(header => header.textContent).slice(0, 5))
      .toEqual(["Repository", "Pull request", "Review", "Builds", "Updated"]);
    const texts = rows(dialog).map(row => row.textContent);
    expect(texts).toHaveLength(5);
    ["Newer draft", "Older open", "branch feature/KEY-12-text, no pull request yet", "Merged one", "Closed one"]
      .forEach((text, index) => { expect(texts[index]).toContain(text); });
    expect(texts[0]).toContain("#4");
    expect(texts[0]).toContain("draft");
    expect(texts[0]).toContain("feature/KEY-12-login → main");
  });

  it.each([
    ["Not finished: 2 of 3 pull requests are open, 1 branch has no pull request", mixed()],
    ["Not finished: 1 of 2 pull requests is open", development({ pull_requests: [pull(), pull({ number: 2, state: "merged" })] })],
    ["Not finished: the pull request is open", development({ pull_requests: [pull(), pull({ number: 2, state: "closed" })] })],
    ["Not finished: 2 branches have no pull request", development({ branches: [branch(), branch({ name: "b" })] })],
    ["The pull request is merged", development({ pull_requests: [pull({ state: "merged" }), pull({ number: 2, state: "closed" })] })],
    ["All 2 pull requests are merged", development({ pull_requests: [pull({ state: "merged" }), pull({ number: 2, state: "merged" })] })],
    ["No open pull requests", development({ pull_requests: [pull({ state: "closed" })] })],
    ["No branches or pull requests", development({ mentioned: [pull({ place: "description" })] })],
  ])("sums up: %s", async (sentence, data) => {
    const { dialog } = await openWindow(data);
    expect(dialog.getByText(sentence, { exact: true })).toBeInTheDocument();
  });

  it.each([
    ["1 branch, 2 pull requests", "Could not read the branches of tools.", ["tools"],
      [pull({ state: "merged" }), pull({ number: 2, state: "merged" })]],
    ["1 branch, 1 pull request", "Could not read the branches of tools, api, web.", ["tools", "api", "web"],
      [pull({ state: "merged" })]],
    ["1 branch, 0 pull requests", "Could not read the branches of tools, api, web and 2 more.",
      ["tools", "api", "web", "docs", "site"], []],
  ])("sums up unread branches with the counts %s", async (counts, notice, unread, pulls) => {
    const { dialog } = await openWindow(development({
      unread, pull_requests: pulls, branches: [branch({ pull_request: 217 })],
    }));
    expect(dialog.getByText(counts, { exact: true })).toBeInTheDocument();
    expect(dialog.getByText(notice, { exact: true })).toBeInTheDocument();
    expect(dialog.queryByText(/pull requests? (is|are) merged/)).not.toBeInTheDocument();
  });

  it("still says what is not finished when branches could not be read", async () => {
    const { dialog } = await openWindow(development({ unread: ["tools"], pull_requests: [pull()] }));
    expect(dialog.getByText("Not finished: the pull request is open")).toBeInTheDocument();
    expect(dialog.getByText("Could not read the branches of tools.")).toBeInTheDocument();
  });

  it("labels the source only when both occur", async () => {
    const { dialog } = await openWindow(development({
      pull_requests: [pull(), pull({ ...kanbrixRepository, id: kanbrixPullId, number: 2, url: null })],
    }));
    expect(dialog.getByText("GitHub")).toBeInTheDocument();
    expect(dialog.getByText("Kanbrix")).toBeInTheDocument();
  });

  it.each([
    ["only GitHub", development({ pull_requests: [pull()] })],
    ["only Kanbrix", development({ pull_requests: [pull({ ...kanbrixRepository, id: kanbrixPullId, url: null })] })],
  ])("has no source label with %s data", async (_name, data) => {
    const { dialog } = await openWindow(data);
    expect(dialog.queryByText(/^(GitHub|Kanbrix)$/)).not.toBeInTheDocument();
  });

  it("says why each row is there, visibly, also for branches and in Mentioned in", async () => {
    const { dialog } = await openWindow(development({
      branches: [branch()],
      pull_requests: [
        pull({ number: 1, place: "title", updated_at: "2026-12-04T00:00:00Z" }),
        pull({ number: 2, place: "closes", updated_at: "2026-12-03T00:00:00Z" }),
      ],
      mentioned: [pull({ number: 4, place: "description" })],
    }));
    fireEvent.click(dialog.getByRole("button", { name: "Mentioned in (1)" }));
    ["Found in the title", "Closes this issue", "Found in the branch name", "Named in the description"]
      .forEach(reason => {
        const text = dialog.getByText(reason);
        expect(text).not.toHaveClass("sr-only");
        expect(text).toHaveClass("text-muted-foreground");
      });
    rows(dialog).forEach(row => { expect(row).not.toHaveAttribute("title"); });
    fireEvent.click(dialog.getByRole("tab", { name: "Branches 1" }));
    expect(dialog.getByText("Found in the branch name")).not.toHaveClass("sr-only");
  });

  it("keeps Mentioned in closed at first", async () => {
    const { dialog } = await openWindow(development({ mentioned: [pull({ title: "Release notes", place: "description" })] }));
    const toggle = dialog.getByRole("button", { name: "Mentioned in (1)" });
    expect(toggle).toHaveAttribute("aria-expanded", "false");
    expect(dialog.queryByText("Release notes")).not.toBeInTheDocument();
    fireEvent.click(toggle);
    expect(toggle).toHaveAttribute("aria-expanded", "true");
    expect(dialog.getByText("Release notes")).toBeInTheDocument();
  });

  it("shows when GitHub was last heard from, only with GitHub data", async () => {
    const heard = new Date(Date.now() - 3 * 3_600_000).toISOString();
    const { dialog } = await openWindow(development({ last_heard_at: heard, pull_requests: [pull()] }));
    expect(dialog.getByText("Last heard from GitHub about 3 hours ago")).toBeInTheDocument();
  });

  it.each([
    ["only Kanbrix data", development({ last_heard_at: "2026-12-01T00:00:00Z", pull_requests: [pull({ ...kanbrixRepository, url: null })] })],
    ["no time", development({ pull_requests: [pull()] })],
  ])("does not mention GitHub's last message with %s", async (_name, data) => {
    const { dialog } = await openWindow(data);
    expect(dialog.queryByText(/Last heard/)).not.toBeInTheDocument();
  });

  it("handles a pull request without author and reviewers, and shows verdicts of reviewers", async () => {
    const { dialog } = await openWindow(development({
      pull_requests: [
        pull({ author: null, reviewers: [], updated_at: "2026-12-04T00:00:00Z" }),
        pull({ number: 2, reviewers: [{ name: "Ada", verdict: "approved" }, { name: "Bo", verdict: "changes_requested" }] }),
      ],
    }));
    expect(within(rows(dialog)[1]).getByText("Ada: approved")).toBeInTheDocument();
    expect(within(rows(dialog)[1]).getByText("Bo: changes requested")).toBeInTheDocument();
    expect(within(rows(dialog)[0]).getByText("No reviewers")).toBeInTheDocument();
    fireEvent.click(dialog.getByRole("tab", { name: "Pull requests 2" }));
    expect(within(rows(dialog)[0]).getByText("Unknown author")).toBeInTheDocument();
  });

  it("lists 60 pull requests", async () => {
    const { dialog } = await openWindow(development({
      pull_requests: Array.from({ length: 60 }, (_, index) => pull({ number: index + 1 })),
    }));
    expect(rows(dialog)).toHaveLength(60);
    expect(dialog.getByText("Not finished: 60 of 60 pull requests are open")).toBeInTheDocument();
  });

  it("keeps a branch and a pull request apart that share a number as name", async () => {
    const errors = vi.spyOn(console, "error");
    const { dialog } = await openWindow(development({ pull_requests: [pull()], branches: [branch({ name: "217" })] }));
    expect(rows(dialog)).toHaveLength(2);
    expect(errors).not.toHaveBeenCalledWith(expect.stringContaining("same key"), expect.anything(), expect.anything());
  });

  it("renders outside names as text, shortened with the full text as title", async () => {
    const title = `<img src=x> ${"long ".repeat(200)}`.trim();
    const { dialog } = await openWindow(development({ pull_requests: [pull({ title })] }));
    const link = dialog.getByRole("link", { name: title });
    expect(link).toHaveAttribute("title", title);
    expect(link).toHaveClass("truncate");
    expect(link.querySelector("img")).toBeNull();
  });
});

describe("links", () => {
  it("opens GitHub rows in a new tab", async () => {
    const { dialog } = await openWindow(development({ pull_requests: [pull()], branches: [branch()] }));
    for (const [name, href] of [
      ["Start node form", "https://github.com/example/web/pull/217"],
      ["feature/KEY-12-text", "https://github.com/example/web/tree/feature/KEY-12-text"],
    ]) {
      const link = dialog.getByRole("link", { name });
      expect(link).toHaveAttribute("href", href);
      expect(link).toHaveAttribute("target", "_blank");
      expect(link).toHaveAttribute("rel", "noopener noreferrer");
    }
  });

  it.each([
    "javascript:alert(1)", "http://github.com/example/web/pull/1", "https://github.com.example.test/x", null,
  ])("keeps a GitHub row with the address %s as text", async url => {
    const { dialog } = await openWindow(development({ pull_requests: [pull({ url })] }));
    expect(dialog.getByText("Start node form")).toBeInTheDocument();
    expect(dialog.queryByRole("link")).not.toBeInTheDocument();
  });

  it("links Kanbrix rows to the pull request on the Code page and leaves the issue", async () => {
    const onLeave = vi.fn();
    const { dialog } = await openWindow(development({
      pull_requests: [pull({ ...kanbrixRepository, id: kanbrixPullId, url: null })],
    }), { onLeave });
    const link = dialog.getByRole("link", { name: "Start node form" });
    expect(link).toHaveAttribute("href",
      `/code?project=${kanbrixRepository.project_id}&repository=${kanbrixRepository.repository_ref}&pull=${kanbrixPullId}`);
    expect(link).not.toHaveAttribute("target");
    fireEvent.click(link, { ctrlKey: true });
    expect(onLeave).not.toHaveBeenCalled();
    fireEvent.click(link);
    expect(onLeave).toHaveBeenCalledOnce();
  });
});

describe("tabs", () => {
  it("follows the tab pattern, with arrow keys and counts", async () => {
    const { dialog } = await openWindow(mixed());
    const overview = dialog.getByRole("tab", { name: "Overview" });
    const branches = dialog.getByRole("tab", { name: "Branches 2" });
    const pulls = dialog.getByRole("tab", { name: "Pull requests 4" });
    expect(overview).toHaveAttribute("aria-selected", "true");
    expect(branches).toHaveAttribute("tabindex", "-1");
    fireEvent.keyDown(overview, { key: "ArrowRight" });
    expect(branches).toHaveFocus();
    expect(branches).toHaveAttribute("aria-selected", "true");
    expect(dialog.getByRole("tabpanel", { name: "Branches 2" })).toBeInTheDocument();
    const builds = dialog.getByRole("tab", { name: "Builds 0" });
    fireEvent.keyDown(branches, { key: "End" });
    expect(builds).toHaveFocus();
    fireEvent.keyDown(builds, { key: "ArrowRight" });
    expect(overview).toHaveFocus();
    fireEvent.keyDown(overview, { key: "ArrowLeft" });
    expect(builds).toHaveFocus();
    fireEvent.keyDown(builds, { key: "ArrowLeft" });
    expect(pulls).toHaveFocus();
    fireEvent.keyDown(pulls, { key: "Home" });
    expect(overview).toHaveFocus();
  });

  it("lists branches with last commit and pull request", async () => {
    const { dialog } = await openWindow(mixed());
    fireEvent.click(dialog.getByRole("tab", { name: "Branches 2" }));
    expect(rows(dialog)).toHaveLength(2);
    expect(rows(dialog)[0]).toHaveTextContent("example/docs");
    expect(rows(dialog)[0]).toHaveTextContent("Add text");
    expect(rows(dialog)[0]).toHaveTextContent("Jane Doe");
    expect(rows(dialog)[0]).toHaveTextContent("No pull request yet");
    expect(rows(dialog)[1]).toHaveTextContent("#217");
  });

  it("lists pull requests newest first as sent, with status and author", async () => {
    const { dialog } = await openWindow(mixed());
    fireEvent.click(dialog.getByRole("tab", { name: "Pull requests 4" }));
    expect(rows(dialog).map(row => row.textContent!.includes("Jane Doe"))).toEqual([true, true, true, true]);
    expect(rows(dialog)[0]).toHaveTextContent("Closed one");
    expect(rows(dialog)[0]).toHaveTextContent("closed");
  });

  it("says why a tab is empty", async () => {
    const { dialog } = await openWindow(development({ mentioned: [pull({ place: "description" })] }));
    fireEvent.click(dialog.getByRole("tab", { name: "Branches 0" }));
    expect(dialog.getByText("No branch names this issue.")).toBeInTheDocument();
    fireEvent.click(dialog.getByRole("tab", { name: "Pull requests 0" }));
    expect(dialog.getByText("No pull request names this issue in its branch or title.")).toBeInTheDocument();
  });

  it("filters a list by repository only with more than five repositories", async () => {
    const many = (count: number) => Array.from({ length: count }, (_, index) =>
      pull({ repository: `example/r${index}`, repository_ref: String(index), title: `Change ${index}` }));
    const { dialog, serve } = await openWindow(development({ pull_requests: many(6) }));
    serve(development({ pull_requests: many(6) }));
    fireEvent.click(dialog.getByRole("tab", { name: "Pull requests 6" }));
    fireEvent.change(dialog.getByRole("combobox", { name: "Repository" }), { target: { value: "github:2" } });
    expect(rows(dialog)).toHaveLength(1);
    expect(rows(dialog)[0]).toHaveTextContent("Change 2");
  });

  it("has no repository filter with five", async () => {
    const { dialog } = await openWindow(development({
      pull_requests: Array.from({ length: 5 }, (_, index) => pull({ repository_ref: String(index) })),
    }));
    fireEvent.click(dialog.getByRole("tab", { name: "Pull requests 5" }));
    expect(dialog.queryByRole("combobox")).not.toBeInTheDocument();
  });
});

describe("corrections", () => {
  const two = () => development({ pull_requests: [pull(), pull({ number: 2, title: "Keep me" })] });
  const correction = { source: "github", repository_ref: "123456", kind: "pull_request", item: "217" };
  const action = () => ({ name: "Not this issue: pull request #217 in example/web" });

  it("removes the row at once and can undo it from the toast", async () => {
    let done: () => void = () => {};
    const remove = vi.spyOn(developmentApi, "remove").mockReturnValue(new Promise(resolve => { done = () => resolve(); }));
    const restore = vi.spyOn(developmentApi, "restore").mockResolvedValue(undefined);
    const { dialog, serve } = await openWindow(two());
    serve(development({ pull_requests: [pull({ number: 2, title: "Keep me" })], removed: [removed({ item: "217" })] }));
    fireEvent.click(dialog.getByRole("button", action()));
    await waitFor(() => expect(dialog.queryByText("Start node form")).not.toBeInTheDocument());
    expect(dialog.getByRole("button", { name: "Removed (1)" })).toBeInTheDocument();
    await waitFor(() => expect(remove).toHaveBeenCalledWith("issue-1", correction));

    fireEvent.click(screen.getByRole("button", { name: "Undo" }));
    expect(await dialog.findByText("Start node form")).toBeInTheDocument();
    expect(restore).not.toHaveBeenCalled();
    serve(two());
    await act(async () => done());
    await waitFor(() => expect(restore).toHaveBeenCalledWith("issue-1", correction));
    await act(async () => {});
    expect(dialog.getByText("Start node form")).toBeInTheDocument();
    expect(dialog.queryByRole("button", { name: /^Removed/ })).not.toBeInTheDocument();
  });

  it("brings the row back with an error when removing fails", async () => {
    vi.spyOn(developmentApi, "remove").mockRejectedValue(new Error("down"));
    const { dialog } = await openWindow(two());
    fireEvent.click(dialog.getByRole("button", action()));
    expect(await screen.findByRole("alert")).toHaveTextContent("Could not remove pull request #217");
    expect(dialog.getByText("Start node form")).toBeInTheDocument();
    expect(dialog.queryByRole("button", { name: /^Removed/ })).not.toBeInTheDocument();
  });

  it("removes a branch and a mentioned pull request", async () => {
    const remove = vi.spyOn(developmentApi, "remove").mockResolvedValue(undefined);
    const { dialog, serve } = await openWindow(development({
      branches: [branch()], mentioned: [pull({ place: "description" })],
    }));
    serve(development({ mentioned: [pull({ place: "description" })] }));
    fireEvent.click(dialog.getByRole("button", { name: "Not this issue: branch feature/KEY-12-text in example/web" }));
    await waitFor(() => expect(remove).toHaveBeenCalledWith("issue-1",
      { source: "github", repository_ref: "123456", kind: "branch", item: "feature/KEY-12-text" }));
    fireEvent.click(dialog.getByRole("button", { name: "Mentioned in (1)" }));
    fireEvent.click(dialog.getByRole("button", action()));
    await waitFor(() => expect(remove).toHaveBeenCalledWith("issue-1", correction));
  });

  it("shows removed entries in a closed list and takes them back", async () => {
    const restore = vi.spyOn(developmentApi, "restore").mockResolvedValue(undefined);
    const { dialog, serve } = await openWindow(development({
      removed: [removed(), removed({ kind: "branch", item: "feature/KEY-12-old", title: null })],
    }));
    const toggle = dialog.getByRole("button", { name: "Removed (2)" });
    expect(toggle).toHaveAttribute("aria-expanded", "false");
    expect(dialog.queryByText("Unrelated work")).not.toBeInTheDocument();
    fireEvent.click(toggle);
    expect(dialog.getByText("Unrelated work")).toBeInTheDocument();
    expect(dialog.getByText("feature/KEY-12-old")).toBeInTheDocument();
    serve(development({ removed: [removed({ kind: "branch", item: "feature/KEY-12-old", title: null })], pull_requests: [pull({ number: 9, title: "Unrelated work" })] }));
    fireEvent.click(dialog.getByRole("button", { name: "Show again: pull request #9 in example/web" }));
    await waitFor(() => expect(restore).toHaveBeenCalledWith("issue-1", { ...correction, item: "9" }));
    expect(await dialog.findByRole("button", { name: "Removed (1)" })).toBeInTheDocument();
    expect(await dialog.findByRole("link", { name: "Unrelated work" })).toBeInTheDocument();
  });

  it("keeps the entry with an error when showing it again fails", async () => {
    vi.spyOn(developmentApi, "restore").mockRejectedValue(new Error("down"));
    const { dialog } = await openWindow(development({ removed: [removed()] }));
    fireEvent.click(dialog.getByRole("button", { name: "Removed (1)" }));
    fireEvent.click(dialog.getByRole("button", { name: "Show again: pull request #9 in example/web" }));
    expect(await screen.findByRole("alert")).toHaveTextContent("Could not show pull request #9");
    expect(dialog.getByRole("button", { name: "Removed (1)" })).toBeInTheDocument();
  });

  it("does not let a read bring a row back while removals are on their way", async () => {
    const sent: (() => void)[] = [];
    vi.spyOn(developmentApi, "remove").mockImplementation(() => new Promise(resolve => { sent.push(() => resolve()); }));
    const { dialog, client, get } = await openWindow(two());
    fireEvent.click(dialog.getByRole("button", action()));
    await waitFor(() => expect(dialog.queryByText("Start node form")).not.toBeInTheDocument());
    fireEvent.click(dialog.getByRole("button", { name: "Not this issue: pull request #2 in example/web" }));
    await waitFor(() => expect(dialog.queryByText("Keep me")).not.toBeInTheDocument());
    await act(async () => sent[0]());

    // What a live refresh or a reconnect does; the answer is from before both removals.
    const reads = get.mock.calls.length;
    await act(() => client.invalidateQueries({ queryKey: ["issue-development", "issue-1"] }));
    expect(get.mock.calls.length).toBeGreaterThan(reads);
    await act(() => new Promise(resolve => setTimeout(resolve, 10)));
    expect(dialog.queryByText("Start node form")).not.toBeInTheDocument();
    expect(dialog.queryByText("Keep me")).not.toBeInTheDocument();
    expect(dialog.getByRole("button", { name: "Removed (2)" })).toBeInTheDocument();
  });

  it("does not let a read bring an entry back while Show again is on its way", async () => {
    const sent: (() => void)[] = [];
    vi.spyOn(developmentApi, "restore").mockImplementation(() => new Promise(resolve => { sent.push(() => resolve()); }));
    const { dialog, client, get } = await openWindow(development({
      pull_requests: [pull({ number: 2, title: "Keep me" })], removed: [removed(), removed({ item: "10" })],
    }));
    fireEvent.click(dialog.getByRole("button", { name: "Removed (2)" }));
    fireEvent.click(dialog.getByRole("button", { name: "Show again: pull request #9 in example/web" }));
    await waitFor(() => expect(dialog.getByRole("button", { name: "Removed (1)" })).toBeInTheDocument());
    fireEvent.click(dialog.getByRole("button", { name: "Show again: pull request #10 in example/web" }));
    await waitFor(() => expect(dialog.queryByRole("button", { name: /^Removed/ })).not.toBeInTheDocument());
    await act(async () => sent[0]());

    const reads = get.mock.calls.length;
    await act(() => client.invalidateQueries({ queryKey: ["issue-development", "issue-1"] }));
    expect(get.mock.calls.length).toBeGreaterThan(reads);
    await act(() => new Promise(resolve => setTimeout(resolve, 10)));
    expect(dialog.queryByRole("button", { name: /^Removed/ })).not.toBeInTheDocument();
  });

  it("keeps an undone removal shown when a read says it is removed", async () => {
    vi.spyOn(developmentApi, "remove").mockReturnValue(new Promise(() => {}));
    const { dialog, client, serve } = await openWindow(two());
    fireEvent.click(dialog.getByRole("button", action()));
    await waitFor(() => expect(dialog.queryByText("Start node form")).not.toBeInTheDocument());
    fireEvent.click(screen.getByRole("button", { name: "Undo" }));
    serve(development({ pull_requests: [pull({ number: 2, title: "Keep me" })], removed: [removed({ item: "217" })] }));
    await act(() => client.invalidateQueries({ queryKey: ["issue-development", "issue-1"] }));
    await act(() => new Promise(resolve => setTimeout(resolve, 10)));
    expect(dialog.getByText("Start node form")).toBeInTheDocument();
    expect(dialog.queryByRole("button", { name: /^Removed/ })).not.toBeInTheDocument();
  });

  it.each([
    ["the next row", "#2", "#3"],
    ["the previous row at the end", "#3", "#2"],
  ])("moves focus after Not this issue to %s", async (_name, clicked, focused) => {
    vi.spyOn(developmentApi, "remove").mockReturnValue(new Promise(() => {}));
    const { dialog } = await openWindow(development({
      pull_requests: [1, 2, 3].map(number => pull({ number, updated_at: `2026-12-0${9 - number}T00:00:00Z` })),
    }));
    const name = (number: string) => ({ name: `Not this issue: pull request ${number} in example/web` });
    dialog.getByRole("button", name(clicked)).focus();
    fireEvent.click(dialog.getByRole("button", name(clicked)));
    await waitFor(() => expect(dialog.getByRole("button", name(focused))).toHaveFocus());
  });

  it("moves focus to the tab's panel when no row is left", async () => {
    vi.spyOn(developmentApi, "remove").mockReturnValue(new Promise(() => {}));
    const { dialog } = await openWindow(development({ pull_requests: [pull()] }));
    fireEvent.click(dialog.getByRole("button", action()));
    await waitFor(() => expect(dialog.getByRole("tabpanel")).toHaveFocus());
  });

  it("moves focus after Show again to the next entry, then the panel", async () => {
    vi.spyOn(developmentApi, "restore").mockReturnValue(new Promise(() => {}));
    const { dialog } = await openWindow(development({ removed: [removed(), removed({ item: "10" })] }));
    fireEvent.click(dialog.getByRole("button", { name: "Removed (2)" }));
    fireEvent.click(dialog.getByRole("button", { name: "Show again: pull request #9 in example/web" }));
    const next = { name: "Show again: pull request #10 in example/web" };
    await waitFor(() => expect(dialog.getByRole("button", next)).toHaveFocus());
    fireEvent.click(dialog.getByRole("button", next));
    await waitFor(() => expect(dialog.getByRole("tabpanel")).toHaveFocus());
  });

  it("offers no corrections to people who may not edit issues", async () => {
    const { dialog } = await openWindow({ ...two(), branches: [branch()], removed: [removed()] }, { canEditIssues: false });
    fireEvent.click(dialog.getByRole("button", { name: "Removed (1)" }));
    expect(dialog.queryByRole("button", { name: /Not this issue|Show again/ })).not.toBeInTheDocument();
  });
});

/** Opens the Builds tab; its name carries the number of builds that were not skipped. */
async function openBuilds(data: IssueDevelopmentData) {
  // The panel only offers the window when something names the issue.
  const window = await openWindow({ ...data, mentioned: [pull({ place: "description" })] });
  fireEvent.click(window.dialog.getByRole("tab", { name: /^Builds/ }));
  return window;
}

const many = (count: number, overrides: Parameters<typeof build>[0] = {}) =>
  Array.from({ length: count }, (_, index) => build({ id: String(index + 1), number: index + 1, ...overrides }));

describe("builds tab", () => {
  it("comes after Pull requests and lists result, duration and time", async () => {
    const finished = new Date(Date.now() - 3 * 3_600_000).toISOString();
    const started = new Date(Date.parse(finished) - 200_000).toISOString();
    const { dialog } = await openBuilds(development({ builds: [build({ started_at: started, finished_at: finished })] }));
    expect(dialog.getAllByRole("tab").map(tab => tab.textContent))
      .toEqual(["Overview", "Branches 0", "Pull requests 0", "Builds 1"]);
    expect(dialog.getAllByRole("columnheader").map(header => header.textContent))
      .toEqual(["Repository", "Build", "Result", "Duration", "Updated"]);
    const [row] = rows(dialog);
    expect(row).toHaveTextContent("example/web");
    expect(row).toHaveTextContent("#42, pull request #217");
    expect(row).not.toHaveTextContent("after merge");
    expect(row).toHaveTextContent("Passed");
    expect(row).toHaveTextContent("3 min 20 s");
    expect(row).toHaveTextContent("Updated about 3 hours ago");
    expect(dialog.queryByRole("button", { name: /Not this issue/ })).not.toBeInTheDocument();
    const link = dialog.getByRole("link", { name: "CI" });
    expect(link).toHaveAttribute("href", "https://github.com/example/web/actions/runs/900");
    expect(link).toHaveAttribute("target", "_blank");
    expect(link).toHaveAttribute("rel", "noopener noreferrer");
    expect(link).toHaveAttribute("title", "CI");
    expect(link).toHaveClass("truncate");
  });

  it("names the branch of a build without a pull request and says when it ran after the merge", async () => {
    const { dialog } = await openBuilds(development({
      builds: [build({ pull_request: null }), build({ id: "901", workflow: "Deploy", after_merge: true })],
    }));
    expect(rows(dialog)[0]).toHaveTextContent("#42, branch feature/KEY-12-login");
    expect(dialog.getByTitle("branch feature/KEY-12-login")).toHaveClass("truncate");
    expect(rows(dialog)[1]).toHaveTextContent("#42, pull request #217, after merge");
  });

  it.each([
    ["failure", "Failed"], ["running", "Running"], ["queued", "Queued"], ["success", "Passed"],
    ["cancelled", "Cancelled"], ["neutral", "Neutral"], ["action_required", "Needs approval"],
  ] as const)("says the result %s in words", async (state, word) => {
    const { dialog } = await openBuilds(development({ builds: [build({ state })] }));
    expect(within(rows(dialog)[0]).getByText(word)).toHaveClass("rounded-full");
  });

  it("keeps the Result column wide enough for Needs approval", async () => {
    const { dialog } = await openBuilds(development({ builds: [build({ state: "action_required" })] }));
    expect(dialog.getByRole("columnheader", { name: "Result" })).toHaveClass("lg:w-36");
    expect(dialog.getByText("Needs approval")).toHaveClass("whitespace-nowrap");
  });

  it("puts failed and running builds first, else keeps newest first", async () => {
    const { dialog } = await openBuilds(development({
      builds: [
        build({ id: "1", workflow: "a", state: "success" }),
        build({ id: "2", workflow: "b", state: "running" }),
        build({ id: "3", workflow: "c", state: "queued" }),
        build({ id: "4", workflow: "d", state: "failure" }),
      ],
    }));
    expect(rows(dialog).map(row => within(row).getByRole("link").textContent)).toEqual(["b", "d", "a", "c"]);
  });

  it.each([
    ["45 s", "2026-12-01T10:00:00Z", "2026-12-01T10:00:45Z"],
    ["0 s", "2026-12-01T10:00:00Z", "2026-12-01T10:00:00Z"],
    ["3 min 20 s", "2026-12-01T10:00:00Z", "2026-12-01T10:03:20Z"],
    ["2 min", "2026-12-01T10:00:00Z", "2026-12-01T10:02:00Z"],
    ["1 h 5 min", "2026-12-01T10:00:00Z", "2026-12-01T11:05:30Z"],
    ["2 h", "2026-12-01T10:00:00Z", "2026-12-01T12:00:00Z"],
    ["-", null, "2026-12-01T10:00:00Z"],
    ["-", "2026-12-01T10:00:00Z", null],
    ["-", "2026-12-01T10:00:01Z", "2026-12-01T10:00:00Z"],
  ])("shows the duration %s", async (text, started_at, finished_at) => {
    const { dialog } = await openBuilds(development({ builds: [build({ started_at, finished_at })] }));
    expect(within(rows(dialog)[0]).getAllByRole("cell")[3].textContent).toBe(`Duration ${text}`);
  });

  it("says when a running build started", async () => {
    const started_at = new Date(Date.now() - 3 * 60_000).toISOString();
    const { dialog } = await openBuilds(development({
      builds: [build({ state: "running", started_at, finished_at: null })],
    }));
    const cells = within(rows(dialog)[0]).getAllByRole("cell");
    expect(cells[3].textContent).toBe("Duration started 3 minutes ago");
    expect(cells[4].textContent).toBe("Updated 3 minutes ago");
  });

  it("shows no time for a build that waits", async () => {
    const { dialog } = await openBuilds(development({
      builds: [build({ state: "queued", started_at: null, finished_at: null })],
    }));
    const cells = within(rows(dialog)[0]).getAllByRole("cell");
    expect(cells[3].textContent).toBe("Duration -");
    expect(cells[4].textContent).toBe("Updated -");
  });

  it.each([
    "javascript:alert(1)", "http://github.com/example/web/actions/runs/1", "https://github.com.example.test/x", null,
  ])("keeps a build with the address %s as text", async url => {
    const { dialog } = await openBuilds(development({ builds: [build({ url })] }));
    expect(dialog.getByText("CI")).toBeInTheDocument();
    expect(dialog.queryByRole("link")).not.toBeInTheDocument();
  });

  it("shows a Kanbrix build as text", async () => {
    const { dialog } = await openBuilds(development({
      builds: [build({ ...kanbrixRepository, url: null, pull_request: null })],
    }));
    expect(dialog.getByText("CI")).toHaveAttribute("title", "CI");
    expect(dialog.queryByRole("link")).not.toBeInTheDocument();
    expect(dialog.queryByText(/Last heard/)).not.toBeInTheDocument();
  });

  it("puts skipped builds in a closed list below and does not count them", async () => {
    const { dialog } = await openBuilds(development({
      builds: [...many(67, { state: "skipped" }), build({ id: "f", workflow: "Tests", state: "failure" })],
    }));
    expect(dialog.getByRole("tab", { name: "Builds 1" })).toBeInTheDocument();
    expect(rows(dialog)).toHaveLength(1);
    expect(rows(dialog)[0]).toHaveTextContent("Failed");
    const toggle = dialog.getByRole("button", { name: "Skipped (67)" });
    expect(toggle).toHaveAttribute("aria-expanded", "false");
    expect(dialog.queryByText("Skipped", { exact: true })).not.toBeInTheDocument();
    fireEvent.click(toggle);
    expect(dialog.getAllByText("Skipped", { exact: true })).toHaveLength(67);
  });

  it("shows only the closed list when every build was skipped", async () => {
    const { dialog } = await openBuilds(development({ builds: [build({ state: "skipped" })] }));
    expect(dialog.getByRole("tab", { name: "Builds 0" })).toBeInTheDocument();
    expect(dialog.queryByRole("table")).not.toBeInTheDocument();
    expect(dialog.queryByText("No builds for this issue.")).not.toBeInTheDocument();
    expect(dialog.getByRole("button", { name: "Skipped (1)" })).toBeInTheDocument();
  });

  it.each([
    ["permission", "Builds of example/web need read access to Actions."],
    ["loading", "Builds of example/web are still loading."],
    ["failed", "Builds of example/web could not be read."],
    ["not_asked", "Tick 'Workflow runs' in the webhook of example/web to see its builds."],
  ] as const)("says why builds are missing: %s", async (reason, text) => {
    const { dialog } = await openBuilds(development({ builds_missing: [{ repository: "example/web", reason }] }));
    expect(dialog.getByText(text, { exact: true })).toBeInTheDocument();
    expect(dialog.getByText("No builds for this issue.")).toBeInTheDocument();
  });

  it("filters by repository with more than five, the skipped ones too", async () => {
    const { dialog } = await openBuilds(development({
      builds: Array.from({ length: 6 }, (_, index) => build({
        id: String(index), repository: `example/r${index}`, repository_ref: String(index),
        state: index === 5 ? "skipped" : "success",
      })),
    }));
    fireEvent.change(dialog.getByRole("combobox", { name: "Repository" }), { target: { value: "github:2" } });
    expect(rows(dialog)).toHaveLength(1);
    expect(rows(dialog)[0]).toHaveTextContent("example/r2");
    expect(dialog.queryByRole("button", { name: /^Skipped/ })).not.toBeInTheDocument();
  });

  it("stays usable when a live refresh takes the builds away", async () => {
    const { dialog, client, serve } = await openBuilds(development({
      builds: [build(), build({ id: "2", state: "skipped" })],
    }));
    fireEvent.click(dialog.getByRole("button", { name: "Skipped (1)" }));
    serve(development());
    await act(() => client.invalidateQueries({ queryKey: ["issue-development", "issue-1"] }));
    await waitFor(() => expect(dialog.getByText("No builds for this issue.")).toBeInTheDocument());
    expect(dialog.getByRole("tab", { name: "Builds 0" })).toHaveAttribute("aria-selected", "true");
  });

  it("is reached with the arrow keys", async () => {
    const { dialog } = await openWindow(development({ mentioned: [pull({ place: "description" })] }));
    fireEvent.keyDown(dialog.getByRole("tab", { name: "Overview" }), { key: "End" });
    const tab = dialog.getByRole("tab", { name: "Builds 0" });
    expect(tab).toHaveFocus();
    expect(dialog.getByRole("tabpanel", { name: "Builds 0" })).toHaveTextContent("No builds for this issue.");
  });
});

describe("what started a build", () => {
  const texts = async (builds: ReturnType<typeof build>[]) => {
    const { dialog } = await openBuilds(development({ builds }));
    return rows(dialog).map(row => within(row).getAllByRole("cell")[1].textContent);
  };

  it.each([
    ["push", "on push"],
    ["pull_request", "on pull request"],
    ["pull_request_target", "on pull request"],
    ["workflow_dispatch", "by hand"],
    ["schedule", "on a schedule"],
    ["repository_dispatch", "repository dispatch"],
  ])("is said for two builds that look alike: %s", async (event, words) => {
    expect(await texts([build({ event }), build({ id: "2", event: "merge_group" })]))
      .toEqual([`CI#42, pull request #217, ${words}`, "CI#42, pull request #217, merge group"]);
  });

  it("is said for builds of one branch without a pull request", async () => {
    const alike = { pull_request: null, event: "push" };
    expect(await texts([build(alike), build({ ...alike, id: "2", event: "schedule" })])).toEqual([
      "CI#42, branch feature/KEY-12-login, on push", "CI#42, branch feature/KEY-12-login, on a schedule",
    ]);
  });

  it("is not said for builds that differ anyway", async () => {
    const said = await texts([
      build(), build({ id: "2", workflow: "Lint" }), build({ id: "3", pull_request: 5 }),
      build({ id: "4", after_merge: true }), build({ id: "5", repository_ref: "7" }),
      build({ id: "6", pull_request: null }), build({ id: "7", pull_request: null, branch: "other" }),
    ]);
    for (const text of said) expect(text).not.toMatch(/on pull request/);
  });
});

describe("builds in the overview", () => {
  it.each([
    ["failure", "Failed"], ["running", "Running"], ["success", "Passed"],
  ] as const)("shows %s and opens the Builds tab", async (build_state, word) => {
    const { dialog } = await openWindow(development({ pull_requests: [pull({ build_state })], builds: [build()] }));
    const button = dialog.getByRole("button", { name: `${word}: builds of pull request #217 in example/web` });
    expect(button).toHaveTextContent(word);
    fireEvent.click(button);
    const tab = dialog.getByRole("tab", { name: "Builds 1" });
    expect(tab).toHaveAttribute("aria-selected", "true");
    expect(tab).toHaveFocus();
  });

  it("shows the state of a branch, and a dash without one", async () => {
    const { dialog } = await openWindow(development({
      pull_requests: [pull({ build_state: null })], branches: [branch({ build_state: "failure" })],
    }));
    expect(within(rows(dialog)[0]).getAllByRole("cell")[3].textContent).toBe("Builds -");
    expect(within(rows(dialog)[1]).getByRole("button", {
      name: "Failed: builds of branch feature/KEY-12-text in example/web",
    })).toBeInTheDocument();
  });

  it("puts open pull requests with a failed build first", async () => {
    const { dialog } = await openWindow(development({
      pull_requests: [
        pull({ number: 1, title: "Newest", updated_at: "2026-12-09T00:00:00Z" }),
        pull({ number: 2, title: "Failing", state: "draft", build_state: "failure" }),
        pull({ number: 3, title: "Merged failing", state: "merged", build_state: "failure" }),
      ],
    }));
    ["Failing", "Newest", "Merged failing"]
      .forEach((title, index) => { expect(rows(dialog)[index]).toHaveTextContent(title); });
  });

  const failed = (overrides: Parameters<typeof build>[0] = {}) => build({ state: "failure", ...overrides });
  const branchBuild = (overrides: Parameters<typeof build>[0] = {}) =>
    failed({ pull_request: null, branch: "feature/KEY-12-text", ...overrides });
  const failing = (overrides: Parameters<typeof pull>[0] = {}) => pull({ build_state: "failure", ...overrides });

  it.each([
    ["two failed workflows of a pull request", "Not finished: the pull request is open, 2 builds failed",
      development({ pull_requests: [failing()], builds: [failed(), failed({ id: "2", workflow: "Lint" })] })],
    ["those of a draft and of a branch without a pull request",
      "Not finished: the pull request is open, 1 branch has no pull request, 3 builds failed",
      development({
        pull_requests: [failing({ state: "draft" })], branches: [branch({ build_state: "failure" })],
        builds: [failed(), branchBuild({ id: "2" }), branchBuild({ id: "3", workflow: "Lint" })],
      })],
    ["no build after the merge", "Not finished: the pull request is open, 2 builds failed",
      development({
        pull_requests: [failing()],
        builds: [failed(), failed({ id: "2" }), failed({ id: "3", after_merge: true })],
      })],
    ["none of a merged or closed pull request", "Not finished: 1 of 2 pull requests is open, 2 builds failed",
      development({
        pull_requests: [failing(), failing({ number: 2, state: "merged" }), failing({ number: 3, state: "closed" })],
        builds: [
          failed(), failed({ id: "2" }), failed({ id: "3", pull_request: 2 }), failed({ id: "4", pull_request: 3 }),
        ],
      })],
    ["none of the same number or branch name elsewhere",
      "Not finished: the pull request is open, 1 branch has no pull request, 4 builds failed",
      development({
        pull_requests: [failing()], branches: [branch({ build_state: "failure" })],
        builds: [
          failed(), failed({ id: "2" }), failed({ id: "3", repository_ref: "7" }), branchBuild({ id: "4" }),
          branchBuild({ id: "5" }), branchBuild({ id: "6", repository_ref: "7" }),
        ],
      })],
    ["none that passed", "Not finished: the pull request is open, 2 builds failed",
      development({ pull_requests: [failing()], builds: [failed(), failed({ id: "2" }), build({ id: "3" })] })],
    ["none under an item that passed", "Not finished: the pull request is open",
      development({ pull_requests: [pull({ build_state: "success" })], builds: [failed()] })],
    ["one for a failed item without a listed build", "Not finished: 2 of 2 pull requests are open, 3 builds failed",
      development({
        pull_requests: [failing(), failing({ number: 2, source_branch: "feature/KEY-12-other" })],
        builds: [failed(), failed({ id: "2" })],
      })],
    ["one build once for two pull requests of its branch", "Not finished: 2 of 2 pull requests are open, 1 build failed",
      development({ pull_requests: [failing(), failing({ number: 2 })], builds: [failed()] })],
    ["one for a failed item whose branch name fails only elsewhere",
      "Not finished: 2 of 2 pull requests are open, 2 builds failed",
      development({
        pull_requests: [failing(), failing({ number: 2, repository_ref: "7" })], builds: [failed()],
      })],
    ["nothing where all is merged or closed", "The pull request is merged",
      development({
        pull_requests: [failing({ state: "merged" }), failing({ number: 2, state: "closed" })],
        builds: [failed(), failed({ id: "2", pull_request: 2 })],
      })],
  ])("counts failed builds: %s", async (_name, sentence, data) => {
    const { dialog } = await openWindow(data);
    expect(dialog.getByText(sentence, { exact: true })).toBeInTheDocument();
  });

  it("keeps the Builds columns wide enough for their badges from the md breakpoint", async () => {
    const { dialog } = await openWindow(development({ pull_requests: [pull()] }));
    expect(dialog.getByRole("columnheader", { name: "Builds" })).toHaveClass("lg:w-24");
  });

  it("works with an answer without anything about builds", async () => {
    const { dialog } = await openWindow({
      last_heard_at: null, branches: [branch()], pull_requests: [pull()], mentioned: [], removed: [], unread: [],
    });
    expect(rows(dialog).map(row => within(row).getAllByRole("cell")[3].textContent)).toEqual(["Builds -", "Builds -"]);
    fireEvent.click(dialog.getByRole("tab", { name: "Builds 0" }));
    expect(dialog.getByText("No builds for this issue.")).toBeInTheDocument();
  });
});
