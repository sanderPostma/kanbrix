import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { fireEvent, render, screen, waitFor } from "@testing-library/react";
import { useState } from "react";
import { Link, MemoryRouter, useLocation, useNavigate } from "react-router-dom";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import ProtectedLayout from "./ProtectedLayout";
import { useWorkspace, WorkspaceProvider } from "./context/WorkspaceContext";
import { api, ApiError } from "./lib/api";
import type { Issue, Project, Workspace } from "./types";

vi.mock("./context/AuthContext", () => {
  const user = { id: "code-link-reader" };
  return { useAuth: () => ({ user, isLoading: false }) };
});
vi.mock("./context/useConfiguration", () => ({ useConfiguration: () => ({}) }));
vi.mock("./context/useWorkflow", () => ({ useWorkflow: () => ({}) }));
vi.mock("./components/layout/Sidebar", () => ({
  Sidebar: () => {
    const { currentProject, currentWorkspace, projects, setCurrentProject } = useWorkspace();
    return (
      <>
        <output aria-label="Sidebar workspace">{currentWorkspace?.name}</output>
        <output aria-label="Sidebar project">{currentProject?.name}</output>
        <button type="button" onClick={() => setCurrentProject(projects[0])}>Choose first in sidebar</button>
      </>
    );
  },
}));
vi.mock("./components/layout/Header", () => ({
  Header: ({ onOpenCreateIssue }: { onOpenCreateIssue: () => void }) => {
    const { currentProject, currentWorkspace } = useWorkspace();
    return (
      <>
        <output aria-label="Header project">{currentWorkspace?.name} / {currentProject?.name}</output>
        <button type="button" onClick={onOpenCreateIssue}>New Issue</button>
      </>
    );
  },
}));
vi.mock("./components/kanban/NewIssueModal", () => ({
  NewIssueModal: ({ onClose }: { onClose: () => void }) => (
    <div role="dialog">
      New issue in {useWorkspace().currentProject?.name}
      <button type="button" onClick={onClose}>Close dialog</button>
    </div>
  ),
}));
vi.mock("./components/layout/CommandPalette", () => ({ CommandPalette: () => null }));
vi.mock("./components/ui/Toast", () => ({ useToast: () => ({ toast: vi.fn() }) }));
vi.mock("./pages/CodePage", () => ({
  // Like the page, this reads the address only when it opens.
  CodePage: ({ linkProblem }: { linkProblem?: string }) => {
    const { search } = useLocation();
    const [pull] = useState(() => new URLSearchParams(search).get("pull"));
    return <p data-pull={pull}>Code of {useWorkspace().currentProject?.name} {linkProblem}</p>;
  },
}));
vi.mock("./pages/DashboardPage", () => ({
  DashboardPage: ({ onSelectIssue }: { onSelectIssue: (issue: Issue) => void }) => (
    <button type="button" onClick={() => onSelectIssue({ id: "issue", project_id: "initial-project" } as Issue)}>
      Open issue
    </button>
  ),
}));
vi.mock("./components/issues/IssueDetailModal", () => ({
  IssueDetailModal: ({ onLeave }: { onLeave: () => void }) => (
    <div role="dialog">
      <Link to="/code" onClick={onLeave}>Leave for the code</Link>
    </div>
  ),
}));

const date = "2026-12-01T00:00:00Z";
const workspace: Workspace = {
  id: "workspace", role: "Owner", name: "Workspace", slug: "w", owner_id: "owner", created_at: date, updated_at: date,
};
const project: Project = {
  id: "initial-project", workspace_id: workspace.id, name: "Initial project",
  project_key: "INI", issue_counter: 0, created_at: date, updated_at: date,
};
const second: Project = { ...project, id: "second-project", name: "Second project" };
const other: Project = { ...project, id: "6a4ef125-65cc-4fea-8e24-9ca01eb5ac71", name: "Linked project" };

/** Stands in for the sidebar's project choice and the browser's address bar and back button. */
function CurrentProject() {
  const { currentProject, setCurrentProject, setCurrentWorkspace } = useWorkspace();
  const { pathname, search } = useLocation();
  const navigate = useNavigate();
  return (
    <>
      <output aria-label="Selected project">{currentProject?.name}</output>
      <output aria-label="Address">{pathname + search}</output>
      <button type="button" onClick={() => setCurrentProject(second)}>Choose second</button>
      <button type="button" onClick={() => setCurrentWorkspace({ ...workspace, id: "empty", name: "Empty" })}>
        Choose an empty workspace
      </button>
      <button type="button" onClick={() => navigate(-1)}>Back</button>
    </>
  );
}

/** The page is mounted again while the workspace loads, so look until it stays. */
const shows = (text: RegExp) =>
  waitFor(() => expect(screen.getByText(text)).toBeInTheDocument(), { timeout: 5000 });

function renderAt(...paths: string[]) {
  render(
    <QueryClientProvider client={new QueryClient({ defaultOptions: { queries: { retry: false } } })}>
      <MemoryRouter initialEntries={paths}>
        <WorkspaceProvider>
          <CurrentProject />
          <ProtectedLayout />
        </WorkspaceProvider>
      </MemoryRouter>
    </QueryClientProvider>,
  );
}

beforeEach(() => {
  vi.spyOn(api.workspaces, "list").mockResolvedValue([workspace]);
  vi.spyOn(api.workspaces, "get").mockResolvedValue(workspace);
  vi.spyOn(api.projects, "list").mockResolvedValue([project, second]);
});
afterEach(() => {
  vi.restoreAllMocks();
  localStorage.clear();
});

it("opens the Code page of the project in the address", async () => {
  vi.spyOn(api.projects, "get").mockResolvedValue(other);
  renderAt(`/code?project=${other.id}`);
  await shows(/Code of Linked project/);
});

it("opens each linked pull request of one project", async () => {
  vi.spyOn(api.projects, "get").mockResolvedValue(other);
  renderAt(`/code?project=${other.id}&pull=first`, `/code?project=${other.id}&pull=second`);
  await shows(/Code of Linked project/);
  expect(screen.getByText(/Code of Linked project/)).toHaveAttribute("data-pull", "second");
  fireEvent.click(screen.getByRole("button", { name: "Back" }));
  await waitFor(() => expect(screen.getByText(/Code of Linked project/)).toHaveAttribute("data-pull", "first"));
});

it("names the project of the address and its workspace in the header", async () => {
  const elsewhere: Workspace = { ...workspace, id: "elsewhere", name: "Other workspace" };
  vi.spyOn(api.projects, "get").mockResolvedValue({ ...other, workspace_id: elsewhere.id });
  vi.spyOn(api.workspaces, "get").mockResolvedValue(elsewhere);
  renderAt(`/code?project=${other.id}`);
  await selected("Initial project");
  await waitFor(() => expect(screen.getByLabelText("Header project")).toHaveTextContent(
    "Other workspace / Linked project"));
  // The sidebar lists the projects of the chosen workspace, so it keeps naming that one.
  expect(screen.getByLabelText("Sidebar workspace")).toHaveTextContent(/^Workspace$/);
});

const openers = [
  ["the New Issue button", () => fireEvent.click(screen.getByRole("button", { name: "New Issue" }))],
  ["the c key", () => fireEvent.keyDown(window, { key: "c" })],
] as const;

it.each(openers)("opens a new issue of the address's project with %s", async (_name, open) => {
  vi.spyOn(api.projects, "get").mockResolvedValue(other);
  renderAt(`/code?project=${other.id}`);
  await selected("Initial project");
  await shows(/Code of Linked project/);
  open();
  expect(await screen.findByRole("dialog")).toHaveTextContent("New issue in Linked project");
});

const titled = (name: string) => waitFor(() => expect(document.title).toBe(`Kanbrix | ${name}`), { timeout: 5000 });

it("names the address's project in the tab title, and the chosen one again after leaving", async () => {
  vi.spyOn(api.projects, "get").mockResolvedValue(other);
  renderAt("/dashboard", `/code?project=${other.id}`);
  await titled("Linked project");
  fireEvent.click(screen.getByRole("button", { name: "Back" }));
  await titled("Initial project");
  expect(screen.getByLabelText("Header project")).toHaveTextContent("Workspace / Initial project");
  openers[1][1]();
  expect(await screen.findByRole("dialog")).toHaveTextContent("New issue in Initial project");
}, 15_000);

it("keeps the chosen project everywhere else on a page that names another", async () => {
  vi.spyOn(api.projects, "get").mockResolvedValue(other);
  vi.spyOn(api.projects.docs, "list").mockResolvedValue([]);
  renderAt(`/docs?project=${other.id}`);
  await titled("Initial project");
  expect(screen.getByLabelText("Header project")).toHaveTextContent("Workspace / Initial project");
  openers[1][1]();
  expect(await screen.findByRole("dialog")).toHaveTextContent("New issue in Initial project");
});

it.each([["inaccessible", other.id], ["malformed", "nope"]])(
  "shows the normal Code page with a message for an %s project", async (_name, id) => {
    vi.spyOn(api.projects, "get").mockRejectedValue(new ApiError(403, "FORBIDDEN", "No"));
    renderAt(`/code?project=${id}`);
    await shows(/Code of Initial project That project is unavailable/);
  });

const selected = (name: string) =>
  waitFor(() => expect(screen.getByLabelText("Selected project")).toHaveTextContent(name), { timeout: 5000 });

it.each([["linked", () => Promise.resolve(other)], ["unavailable", () => Promise.reject(new ApiError(403, "NO", "No"))]])(
  "follows a project chosen while the %s project is shown, without a new history entry", async (_name, answer) => {
    vi.spyOn(api.projects, "get").mockImplementation(answer);
    renderAt("/dashboard", `/code?project=${other.id}&repository=r&pull=p&view=x`);
    await selected("Initial project");
    await shows(/Code of/);
    expect(screen.getByLabelText("Address")).toHaveTextContent(`project=${other.id}`);

    fireEvent.click(screen.getByRole("button", { name: "Choose second" }));
    await shows(/^Code of Second project$/);
    expect(screen.getByLabelText("Address").textContent).toBe("/code?view=x");
    fireEvent.click(screen.getByRole("button", { name: "Back" }));
    await waitFor(() => expect(screen.getByLabelText("Address").textContent).toBe("/dashboard"));
  }, 15_000);

it.each([
  ["the project that was selected before", "Initial project"],
])("shows the address's project in the sidebar, where choosing %s works", async (_name, chosen) => {
  vi.spyOn(api.projects, "get").mockResolvedValue(other);
  renderAt(`/code?project=${other.id}&repository=r`);
  await selected("Initial project");
  await waitFor(() => expect(screen.getByLabelText("Sidebar project")).toHaveTextContent("Linked project"));
  fireEvent.click(screen.getByRole("button", { name: "Choose first in sidebar" }));
  await shows(new RegExp(`^Code of ${chosen}$`));
  expect(screen.getByLabelText("Address").textContent).toBe("/code");
  expect(screen.getByLabelText("Sidebar project")).toHaveTextContent(chosen);
}, 15_000);

it("leaves the address when a workspace without projects is chosen", async () => {
  vi.spyOn(api.projects, "get").mockResolvedValue(other);
  vi.spyOn(api.projects, "list").mockImplementation(async id => (id === "empty" ? [] : [project, second]));
  renderAt(`/code?project=${other.id}&repository=r&view=x`);
  await selected("Initial project");
  await shows(/Code of Linked project/);

  fireEvent.click(screen.getByRole("button", { name: "Choose an empty workspace" }));

  await waitFor(() => expect(screen.getByLabelText("Address").textContent).toBe("/code?view=x"));
  expect(screen.queryByText(/Code of Linked project/)).not.toBeInTheDocument();
}, 15_000);

it("leaves the address of the docs alone when another project is chosen", async () => {
  vi.spyOn(api.projects, "get").mockResolvedValue(other);
  vi.spyOn(api.projects.docs, "list").mockResolvedValue([]);
  renderAt(`/docs?project=${other.id}`);
  await selected("Initial project");
  fireEvent.click(screen.getByRole("button", { name: "Choose second" }));
  await selected("Second project");
  expect(screen.getByLabelText("Address").textContent).toBe(`/docs?project=${other.id}`);
});

it("closes the issue window when a link in it leaves for the Code page", async () => {
  vi.spyOn(api.projects, "get").mockResolvedValue(project);
  renderAt("/dashboard");
  await waitFor(() => expect(screen.getByLabelText("Selected project")).toHaveTextContent("Initial project"),
    { timeout: 5000 });
  fireEvent.click(await screen.findByRole("button", { name: "Open issue" }, { timeout: 5000 }));
  fireEvent.click(await screen.findByRole("link", { name: "Leave for the code" }));
  await shows(/Code of Initial project/);
  expect(screen.queryByRole("dialog")).not.toBeInTheDocument();
});
