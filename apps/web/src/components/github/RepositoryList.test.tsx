import { act, fireEvent, screen, waitFor, within } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { api, type GitHubConnection, type GitHubRepository } from "../../lib/api";
import { formatDate } from "../../lib/utils";
import { card, connection, press, renderPanel, repository, serve, sync, token, tokenOnly } from "./testSupport";

const toast = vi.fn();
vi.mock("../ui/Toast", () => ({ useToast: () => ({ toast }) }));
vi.mock("../../context/AuthContext", () => ({ useAuth: () => ({ user: { id: "user-1" } }) }));

beforeEach(() => {
  vi.restoreAllMocks();
  toast.mockReset();
});
afterEach(() => {
  vi.useRealTimers();
});

const named = (name: string, enabled = false, fields: Partial<GitHubRepository> = {}) =>
  repository({ id: name, full_name: `example/${name}`, enabled, ...fields });
const many = (count: number) => Array.from({ length: count }, (_, i) => named(`r${String(i).padStart(3, "0")}`));
const names = () => screen.getAllByRole("checkbox", { name: /^example\// })
  .map(box => box.closest("label")!.textContent!.trim());

async function show(stored: GitHubConnection) {
  serve([stored]);
  renderPanel();
  await card();
}

describe("the list of repositories", () => {
  it("counts the ticked ones and shows them first, then by name", async () => {
    await show(tokenOnly({ repositories: [named("web"), named("site", true), named("api"), named("docs", true)] }));
    expect(screen.getByRole("heading", { name: "Repositories (2 of 4)" })).toBeInTheDocument();
    expect(names()).toEqual(["example/docs", "example/site", "example/api", "example/web"]);
  });

  it("does not move a row while the focus is in the list", async () => {
    vi.spyOn(api.github, "chooseRepository").mockResolvedValue(named("web", true));
    await show(tokenOnly({ repositories: [named("api"), named("web")] }));
    const web = screen.getByRole("checkbox", { name: "example/web" });
    act(() => web.focus());
    fireEvent.click(web);
    await waitFor(() => expect(web).not.toHaveAttribute("aria-disabled"));
    expect(screen.getByRole("heading", { name: "Repositories (1 of 2)" })).toBeInTheDocument();
    expect(names()).toEqual(["example/api", "example/web"]);
    expect(web).toHaveFocus();
    act(() => web.blur());
    expect(names()).toEqual(["example/web", "example/api"]);
  });

  it("has a filter from 10 repositories on", async () => {
    await show(tokenOnly({ repositories: many(9) }));
    expect(screen.queryByRole("searchbox")).not.toBeInTheDocument();
  });

  it("filters several hundred repositories in a list that scrolls", async () => {
    await show(tokenOnly({ repositories: many(300) }));
    const list = screen.getByRole("list", { name: "Repositories of Example" });
    expect(list).toHaveClass("max-h-80", "overflow-y-auto");
    const filter = screen.getByRole("searchbox", { name: "Filter repositories of Example" });
    fireEvent.change(filter, { target: { value: " R29 " } });
    expect(names()).toHaveLength(10);
    fireEvent.change(filter, { target: { value: "nothing" } });
    expect(screen.queryByRole("checkbox", { name: /^example\// })).not.toBeInTheDocument();
    expect(screen.getByText("No repository matches.")).toHaveAttribute("role", "status");
    expect(screen.getByRole("heading", { name: "Repositories (0 of 300)" })).toBeInTheDocument();
  });

  const checked = new Date(Date.now() - 3 * 60_000).toISOString();
  const from = "2025-12-30T12:00:00Z";

  it.each([
    ["waiting", sync({ state: "waiting" }), "Waiting to be loaded"],
    ["loading", sync({ state: "loading", loaded: 350 }), "Loading history: 350 pull requests so far"],
    ["ready", sync({ synced_at: checked, history_from: from }),
      `Checked 3 minutes ago, history back to ${formatDate(from)}`],
    ["ready with all history", sync({ synced_at: checked }), "Checked 3 minutes ago, all history"],
    ["denied pull requests", sync({ state: "error", error: "pull_requests" }),
      "The token may not read pull requests. Give it that permission on GitHub."],
    ["denied contents", sync({ state: "error", error: "contents" }),
      "The token may not read contents. Give it that permission on GitHub."],
    ["gone", sync({ state: "error", error: "gone" }),
      "Not found on GitHub: it was deleted, or the token may not read it any more. Give the token access to it on GitHub, or untick it."],
    ["failed", sync({ state: "error", error: "failed" }), "Asking GitHub failed. Kanbrix tries again."],
  ])("says what %s means, as the description of its checkbox", async (_case, state, text) => {
    await show(tokenOnly({ repositories: [named("web", true, { sync: state })] }));
    expect(screen.getByRole("checkbox", { name: "example/web" })).toHaveAccessibleDescription(text);
    expect(screen.getByText(text)).toBeInTheDocument();
  });

  it("asks GitHub for the list again, and keeps the focus on the button", async () => {
    let answer!: (value: GitHubConnection) => void;
    const refresh = vi.spyOn(api.github, "refreshRepositories")
      .mockReturnValue(new Promise(resolve => { answer = resolve; }));
    await show(tokenOnly());
    const button = screen.getByRole("button", { name: "Refresh list for Example" });
    button.focus();
    fireEvent.click(button);
    fireEvent.click(button);
    expect(refresh).toHaveBeenCalledTimes(1);
    expect(refresh).toHaveBeenCalledWith("ws-1", "c-1");
    expect(button).toHaveAttribute("aria-disabled", "true");
    expect(button).toHaveFocus();
    await act(async () => answer(tokenOnly({ repositories: [named("web")] })));
    expect(await screen.findByRole("checkbox", { name: "example/web" })).toBeInTheDocument();
    expect(button).not.toHaveAttribute("aria-disabled");
    expect(button).toHaveFocus();
    expect(toast).toHaveBeenCalledWith("Repository list updated", "success");
  });

  it("says so when the list cannot be asked for", async () => {
    vi.spyOn(api.github, "refreshRepositories").mockRejectedValue(new Error("GitHub did not answer"));
    const list = serve([tokenOnly()]);
    renderPanel();
    await card();
    press("Refresh list for Example");
    await waitFor(() => expect(toast).toHaveBeenCalledWith("GitHub did not answer", "error"));
    await waitFor(() => expect(list).toHaveBeenCalledTimes(2));
  });

  const MISSING = "Do you miss a repository? The owner of the organization may have to approve the token first. Then refresh the list.";

  it("says why a repository may be missing with a token", async () => {
    await show(tokenOnly({ repositories: [named("web")] }));
    expect(screen.getByText(MISSING)).toBeInTheDocument();
    expect(await card()).not.toHaveTextContent("after their first message");
  });

  it("says that the token reads none when the list is empty", async () => {
    await show(tokenOnly());
    expect(await card()).toHaveTextContent("The token reads no repositories.");
    expect(screen.getByText(MISSING)).toBeInTheDocument();
    expect(screen.queryByRole("button", { name: "Refresh Example" })).not.toBeInTheDocument();
  });

  it("does not say it without a token", async () => {
    await show(connection({ repositories: [named("web")] }));
    expect(screen.queryByText(MISSING)).not.toBeInTheDocument();
  });
});

describe("asking for news while repositories are loaded", () => {
  const loaded = (state: "waiting" | "loading" | "ready") =>
    tokenOnly({ token: token(), repositories: [named("web", true, { sync: sync({ state }) })] });

  it.each(["waiting", "loading"] as const)("asks every 5 s while a repository is %s", async state => {
    vi.useFakeTimers({ shouldAdvanceTime: true });
    const list = serve([loaded(state)]);
    renderPanel();
    await card();
    await act(() => vi.advanceTimersByTimeAsync(5_500));
    expect(list).toHaveBeenCalledTimes(2);
    list.mockResolvedValue({ connections: [loaded("ready")], can_connect: true });
    await act(() => vi.advanceTimersByTimeAsync(5_000));
    expect(list).toHaveBeenCalledTimes(3);
    await act(() => vi.advanceTimersByTimeAsync(30_000));
    expect(list).toHaveBeenCalledTimes(3);
  });

  it("does not ask while the page is hidden", async () => {
    vi.useFakeTimers({ shouldAdvanceTime: true });
    const list = serve([loaded("loading")]);
    renderPanel();
    await card();
    vi.spyOn(document, "visibilityState", "get").mockReturnValue("hidden");
    await act(() => vi.advanceTimersByTimeAsync(30_000));
    expect(list).toHaveBeenCalledTimes(1);
  });
});

describe("the order of the rows while unticking", () => {
  const stored = () => tokenOnly({ repositories: [named("api", true), named("web", true)] });

  it("stays while the question is open and after Cancel", async () => {
    await show(stored());
    const web = screen.getByRole("checkbox", { name: "example/web" });
    const api_ = screen.getByRole("checkbox", { name: "example/api" });
    act(() => api_.focus());
    vi.spyOn(api.github, "chooseRepository").mockResolvedValue(named("api", false));
    fireEvent.click(api_);
    press("Remove", within(screen.getByRole("dialog")));
    await screen.findByRole("heading", { name: "Repositories (1 of 2)" });
    expect(names()).toEqual(["example/api", "example/web"]);
    fireEvent.click(web);
    // The dialog takes the focus, as it does in a browser.
    act(() => screen.getByRole("button", { name: "Cancel" }).focus());
    expect(names()).toEqual(["example/api", "example/web"]);
    press("Cancel", within(screen.getByRole("dialog")));
    expect(names()).toEqual(["example/api", "example/web"]);
  });
});

describe("a connection that cannot ask GitHub", () => {
  const stored = () => tokenOnly({
    token: token({ error: "refused" }),
    repositories: [
      named("web", true, { sync: sync({ state: "loading", loaded: 5 }) }),
      named("api", true, { sync: sync({ state: "waiting" }) }),
    ],
  });

  it("does not say that it is loading, and does not ask for news", async () => {
    vi.useFakeTimers({ shouldAdvanceTime: true });
    const list = serve([stored()]);
    renderPanel();
    await card();
    expect(screen.queryByText(/Loading history|Waiting to be loaded/)).not.toBeInTheDocument();
    await act(() => vi.advanceTimersByTimeAsync(30_000));
    expect(list).toHaveBeenCalledTimes(1);
  });

  it("does not claim that the token reads nothing when another connection has the repositories", async () => {
    await show(tokenOnly({ elsewhere: ["example/x"] }));
    expect(await card()).toHaveTextContent("Already connected elsewhere: example/x");
    expect(await card()).not.toHaveTextContent("The token reads no repositories.");
  });
});

describe("the hint about approval", () => {
  it("is not shown when the list cannot be refreshed", async () => {
    await show(tokenOnly({ token: token({ error: "refused" }), repositories: [named("web")] }));
    expect(screen.queryByText(/Do you miss a repository/)).not.toBeInTheDocument();
  });
});

describe("what a classic token changes in the list", () => {
  const classic = (fields: Partial<GitHubConnection> = {}) =>
    tokenOnly({ token: token({ kind: "classic" }), ...fields });

  it("says other reasons for a missing repository", async () => {
    await show(classic({ repositories: [named("web")] }));
    expect(screen.getByText(
      "Do you miss a repository? The organization may not allow classic tokens, or the token has to be authorized for its single sign-on first. Then refresh the list.",
    )).toBeInTheDocument();
    expect(await card()).not.toHaveTextContent("may have to approve the token first");
  });

  it.each(["pull_requests", "contents"] as const)("names the scope when %s may not be read", async error => {
    await show(classic({ repositories: [named("web", true, { sync: sync({ state: "error", error }) })] }));
    expect(screen.getByRole("checkbox", { name: "example/web" }))
      .toHaveAccessibleDescription("The token needs the scope repo.");
  });
});

describe("a ticked repository that the token does not read", () => {
  const BY_WEBHOOK = "The token does not read it. Only the webhook tells of changes.";
  const NO_WAY = "The token does not read it any more. Give the token access to it on GitHub, then refresh the list, or untick it.";
  const box = () => screen.getByRole("checkbox", { name: "example/web" });

  it.each([
    ["with a webhook", connection({ token: token(), repositories: [named("web", true)] }), BY_WEBHOOK],
    ["without a webhook", tokenOnly({ repositories: [named("web", true)] }), NO_WAY],
  ])("says what that means %s", async (_case, stored, text) => {
    await show(stored);
    expect(box()).toHaveAccessibleDescription(text);
  });

  it.each([
    ["is not ticked", tokenOnly({ repositories: [named("web")] })],
    ["has no token", connection({ repositories: [named("web", true)] })],
    ["cannot use its token", tokenOnly({ token: token({ error: "refused" }), repositories: [named("web", true)] })],
  ])("says nothing when the repository %s", async (_case, stored) => {
    await show(stored);
    expect(box()).not.toHaveAccessibleDescription();
    expect(await card()).not.toHaveTextContent("does not read it");
  });
});

describe("a refresh of the list and a tick at the same time", () => {
  const before = () => tokenOnly({ repositories: [named("web")] });
  const after = () => tokenOnly({ repositories: [named("web", true), named("new")] });
  const web = () => screen.getByRole("checkbox", { name: "example/web" });

  async function both() {
    let refreshed!: (value: GitHubConnection) => void;
    let saved!: (value: GitHubRepository) => void;
    vi.spyOn(api.github, "refreshRepositories").mockReturnValue(new Promise(resolve => { refreshed = resolve; }));
    vi.spyOn(api.github, "chooseRepository").mockReturnValue(new Promise(resolve => { saved = resolve; }));
    const list = serve([before()]);
    renderPanel();
    await card();
    list.mockResolvedValue({ connections: [after()], can_connect: true });
    return {
      list,
      // Both answers tell the state of before the other one.
      refresh: () => act(async () => refreshed(before())),
      save: () => act(async () => saved(named("web", true))),
    };
  }

  it("keeps the tick when the older list arrives last, and fetches again", async () => {
    const { list, refresh, save } = await both();
    press("Refresh list for Example");
    fireEvent.click(web());
    await save();
    await waitFor(() => expect(web()).toBeChecked());
    expect(list).toHaveBeenCalledTimes(1);
    await refresh();
    await waitFor(() => expect(list).toHaveBeenCalledTimes(2));
    expect(await screen.findByRole("checkbox", { name: "example/new" })).toBeInTheDocument();
    expect(web()).toBeChecked();
  });

  it("does not take the list that arrives while the tick is being saved", async () => {
    const { list, refresh, save } = await both();
    fireEvent.click(web());
    press("Refresh list for Example");
    await refresh();
    expect(list).toHaveBeenCalledTimes(1);
    await save();
    await waitFor(() => expect(list).toHaveBeenCalledTimes(2));
    expect(await screen.findByRole("checkbox", { name: "example/new" })).toBeInTheDocument();
    expect(web()).toBeChecked();
  });

  it("takes the answer of a refresh that runs alone, without fetching again", async () => {
    const { list, refresh, save } = await both();
    fireEvent.click(web());
    await save();
    // The save has ended only once the checkbox is free again.
    await waitFor(() => expect(web()).not.toHaveAttribute("aria-disabled"));
    vi.spyOn(api.github, "refreshRepositories").mockResolvedValue(after());
    press("Refresh list for Example");
    expect(await screen.findByRole("checkbox", { name: "example/new" })).toBeInTheDocument();
    expect(list).toHaveBeenCalledTimes(1);
    void refresh;
  });
});
