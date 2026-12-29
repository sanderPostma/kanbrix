import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { act, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { MemoryRouter } from "react-router-dom";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { type GitRepository, gitApi } from "../lib/api/git";
import { CodePage } from "./CodePage";

vi.mock("../context/WorkspaceContext", () => ({
  useWorkspace: () => ({ currentWorkspace: { id: "workspace", role: "Member" }, currentProject: { id: "project", name: "Project" } }),
}));
vi.mock("../components/ui/Toast", () => ({ useToast: () => ({ toast: vi.fn() }) }));
vi.mock("../components/ActionsTab", () => ({ ActionsTab: () => null }));

const first = "11111111-1111-4111-8111-111111111111";
const second = "22222222-2222-4222-8222-222222222222";
const pullId = "33333333-3333-4333-8333-333333333333";
const repository = (id: string, name: string) => ({
  id, name, slug: name, visibility: "workspace", default_branch: "main", size_bytes: 0, clone_path: `/git/${name}`,
}) as GitRepository;

function renderCode(search: string, linkProblem?: string,
  client = new QueryClient({ defaultOptions: { queries: { retry: false } } })) {
  render(
    <MemoryRouter initialEntries={[`/code${search}`]}>
      <QueryClientProvider client={client}>
        <CodePage linkProblem={linkProblem} />
      </QueryClientProvider>
    </MemoryRouter>,
  );
  return client;
}

const choose = (id: string) =>
  fireEvent.change(screen.getByRole("combobox", { name: "Active repository" }), { target: { value: id } });

beforeEach(() => {
  vi.spyOn(gitApi, "listRepositories").mockResolvedValue([repository(first, "first"), repository(second, "second")]);
  vi.spyOn(gitApi, "listBranches").mockResolvedValue([]);
  vi.spyOn(gitApi, "listTags").mockResolvedValue([]);
  vi.spyOn(gitApi, "getTree").mockResolvedValue([]);
  vi.spyOn(gitApi, "listPullRequests").mockResolvedValue([]);
});
afterEach(() => vi.restoreAllMocks());

describe("Code page address", () => {
  it("opens the named repository and pull request", async () => {
    const get = vi.spyOn(gitApi, "getPullRequest").mockResolvedValue({
      pull_request: { id: pullId, number: 7, title: "Linked change", state: "open", source_branch: "a",
        target_branch: "main", created_at: "2026-12-01T00:00:00Z" },
      reviews: [], comments: [], linked_issues: [],
    } as never);
    renderCode(`?project=project&repository=${second}&pull=${pullId}`);
    expect(await screen.findByRole("heading", { name: /Linked change/ })).toBeInTheDocument();
    expect(get).toHaveBeenCalledWith(second, pullId);
    expect(screen.getByRole("combobox", { name: "Active repository" })).toHaveValue(second);
  });

  it("opens as always without parameters", async () => {
    renderCode("");
    expect(await screen.findByRole("tab", { name: "Files" })).toHaveAttribute("aria-selected", "true");
    expect(screen.queryByRole("alert")).not.toBeInTheDocument();
    expect(gitApi.getTree).toHaveBeenCalledWith(first, "main", "");
  });

  it.each([["unknown", "44444444-4444-4444-8444-444444444444"], ["malformed", "../x"]])(
    "falls back with a message for an %s repository", async (_name, id) => {
      const get = vi.spyOn(gitApi, "getPullRequest");
      renderCode(`?repository=${encodeURIComponent(id)}&pull=${pullId}`);
      expect(await screen.findByRole("alert")).toHaveTextContent("That repository is unavailable");
      await waitFor(() => expect(screen.getByRole("tab", { name: "Files" })).toHaveAttribute("aria-selected", "true"));
      expect(get).not.toHaveBeenCalled();
    });

  it.each([["unknown", pullId], ["malformed", "../x"]])(
    "falls back to the list with a message for an %s pull request", async (_name, id) => {
      vi.spyOn(gitApi, "getPullRequest").mockRejectedValue(new Error("Not found"));
      renderCode(`?repository=${second}&pull=${encodeURIComponent(id)}`);
      expect(await screen.findByRole("alert")).toHaveTextContent("That pull request is unavailable");
      expect(screen.getByRole("tab", { name: "Pull requests" })).toHaveAttribute("aria-selected", "true");
      expect(screen.queryByText("Loading pull request…")).not.toBeInTheDocument();
    });

  it("still opens a pull request from the list after a malformed address", async () => {
    vi.spyOn(gitApi, "listPullRequests").mockResolvedValue([{
      id: pullId, number: 7, title: "Listed change", state: "open", source_branch: "a", target_branch: "main",
      created_at: "2026-12-01T00:00:00Z",
    } as never]);
    const get = vi.spyOn(gitApi, "getPullRequest").mockReturnValue(new Promise(() => {}));
    renderCode(`?repository=${second}&pull=nope`);
    fireEvent.click(await screen.findByText("Listed change"));
    expect(await screen.findByText("Loading pull request…")).toBeInTheDocument();
    expect(get).toHaveBeenCalledWith(second, pullId);
  });

  it("does not call the repository missing when it goes away later", async () => {
    const client = renderCode(`?repository=${second}`);
    await screen.findByRole("combobox", { name: "Active repository" });
    vi.mocked(gitApi.listRepositories).mockResolvedValue([repository(first, "first")]);
    await act(() => client.invalidateQueries({ queryKey: ["project-repositories"] }));
    await waitFor(() => expect(screen.getByRole("combobox", { name: "Active repository" })).toHaveValue(first));
    expect(screen.queryByRole("alert")).not.toBeInTheDocument();
  });

  it.each([["an unknown repository", ""], ["a problem with the project", "That project is unavailable."]])(
    "clears the message about %s when another repository is chosen", async (_name, problem) => {
      renderCode("?repository=44444444-4444-4444-8444-444444444444", problem || undefined);
      await screen.findByRole("combobox", { name: "Active repository" });
      expect(await screen.findByRole("alert")).toBeInTheDocument();
      choose(second);
      expect(screen.queryByRole("alert")).not.toBeInTheDocument();
    });

  it("keeps a repository chosen while the list is being read again", async () => {
    const client = new QueryClient({ defaultOptions: { queries: { retry: false } } });
    const list = [repository(first, "first"), repository(second, "second")];
    client.setQueryData(["project-repositories", "project"], list);
    let answer = (_: GitRepository[]) => {};
    vi.mocked(gitApi.listRepositories).mockReturnValue(new Promise(resolve => { answer = resolve; }));
    renderCode("?repository=44444444-4444-4444-8444-444444444444", undefined, client);
    await screen.findByRole("combobox", { name: "Active repository" });
    choose(second);
    await act(async () => answer(list));
    await waitFor(() => expect(client.isFetching()).toBe(0));
    expect(screen.getByRole("combobox", { name: "Active repository" })).toHaveValue(second);
    expect(screen.queryByRole("alert")).not.toBeInTheDocument();
  });

  it("clears the message about an unavailable link when a repository is created", async () => {
    const third = repository("55555555-5555-4555-8555-555555555555", "third");
    renderCode("?repository=44444444-4444-4444-8444-444444444444", "That project is unavailable.");
    await screen.findByRole("combobox", { name: "Active repository" });
    vi.spyOn(gitApi, "createRepository").mockResolvedValue(third);
    vi.mocked(gitApi.listRepositories).mockResolvedValue([repository(first, "first"), third]);
    fireEvent.click(screen.getByRole("button", { name: "New repository" }));
    fireEvent.change(screen.getByLabelText("Repository name"), { target: { value: "third" } });
    fireEvent.click(screen.getByRole("button", { name: "Create repository" }));
    await waitFor(() => expect(screen.getByRole("combobox", { name: "Active repository" })).toHaveValue(third.id));
    expect(screen.queryByRole("alert")).not.toBeInTheDocument();
  });

  it("does not ask another repository for the linked pull request", async () => {
    const get = vi.spyOn(gitApi, "getPullRequest").mockReturnValue(new Promise(() => {}));
    renderCode(`?repository=${second}&pull=${pullId}`);
    await screen.findByText("Loading pull request…");
    choose(first);
    await waitFor(() => expect(gitApi.listPullRequests).toHaveBeenCalledWith(first, "open"));
    expect(get).not.toHaveBeenCalledWith(first, pullId);
  });

  it("shows the given problem and ignores the address", async () => {
    renderCode(`?repository=${second}&pull=${pullId}`, "That project is unavailable or you don’t have access.");
    expect(await screen.findByRole("tab", { name: "Files" })).toHaveAttribute("aria-selected", "true");
    expect(screen.getByRole("alert")).toHaveTextContent("That project is unavailable");
    expect(gitApi.getTree).toHaveBeenCalledWith(first, "main", "");
  });
});
