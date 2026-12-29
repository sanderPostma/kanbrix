import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { render, screen, waitFor } from "@testing-library/react";
import { MemoryRouter } from "react-router-dom";
import { afterEach, expect, it, vi } from "vitest";
import ProtectedLayout from "./ProtectedLayout";
import { WorkspaceProvider, useWorkspace } from "./context/WorkspaceContext";
import { api } from "./lib/api";
import { projectDocPath } from "./lib/docLinks";
import type { Project, Workspace } from "./types";

vi.mock("./context/AuthContext", () => {
  const user = { id: "doc-link-recipient" };
  return { useAuth: () => ({ user, isLoading: false }) };
});
vi.mock("./context/useConfiguration", () => ({ useConfiguration: () => ({}) }));
vi.mock("./context/useWorkflow", () => ({ useWorkflow: () => ({}) }));
vi.mock("./components/layout/Sidebar", () => ({ Sidebar: () => null }));
vi.mock("./components/layout/Header", () => ({ Header: () => null }));
vi.mock("./components/layout/CommandPalette", () => ({ CommandPalette: () => null }));
vi.mock("./components/ui/Toast", () => ({ useToast: () => ({ toast: vi.fn() }) }));

const date = "2026-12-01T00:00:00Z";
const selectedWorkspace: Workspace = {
  id: "initial-workspace", role: "Owner", name: "Initial workspace",
  slug: "initial", owner_id: "owner", created_at: date, updated_at: date,
};
const linkedWorkspace: Workspace = {
  ...selectedWorkspace, id: "linked-workspace", name: "Linked workspace", slug: "linked", role: "Viewer",
};
const selectedProject: Project = {
  id: "initial-project", workspace_id: selectedWorkspace.id, name: "Initial project",
  project_key: "INI", issue_counter: 0, created_at: date, updated_at: date,
};
const linkedProject: Project = {
  ...selectedProject, id: "6a4ef125-65cc-4fea-8e24-9ca01eb5ac71",
  workspace_id: linkedWorkspace.id, name: "Linked project", project_key: "LNK",
};
const docId = "0158e6e3-1ad5-4e56-96b6-64b1b8c395d6";

function CurrentProject() {
  return <output aria-label="Selected project">{useWorkspace().currentProject?.name}</output>;
}

afterEach(() => {
  vi.restoreAllMocks();
  localStorage.clear();
});

it("opens a linked doc in another workspace with that workspace's permissions", async () => {
  vi.spyOn(api.workspaces, "list").mockResolvedValue([selectedWorkspace, linkedWorkspace]);
  const getWorkspace = vi.spyOn(api.workspaces, "get").mockResolvedValue(linkedWorkspace);
  vi.spyOn(api.projects, "list").mockResolvedValue([selectedProject]);
  const getProject = vi.spyOn(api.projects, "get").mockResolvedValue(linkedProject);
  const listDocs = vi.spyOn(api.projects.docs, "list").mockResolvedValue([{
    id: docId, project_id: linkedProject.id, title: "Mentioned doc", parent_id: null,
    content: "Linked document text", position: 1000, created_at: date, updated_at: date,
  }]);

  render(
    <QueryClientProvider client={new QueryClient({ defaultOptions: { queries: { retry: false } } })}>
      <MemoryRouter initialEntries={[projectDocPath(linkedProject.id, docId)]}>
        <WorkspaceProvider>
          <CurrentProject />
          <ProtectedLayout />
        </WorkspaceProvider>
      </MemoryRouter>
    </QueryClientProvider>,
  );

  expect(
    await screen.findByRole("heading", { name: "Mentioned doc" }, { timeout: 5000 }),
  ).toBeVisible();
  expect(screen.getByText("Linked document text")).toBeVisible();
  expect(screen.getByRole("button", { name: "New page" })).toBeDisabled();
  await waitFor(() => expect(screen.getByLabelText("Selected project")).toHaveTextContent("Initial project"));
  expect(getProject).toHaveBeenCalledWith(linkedProject.id);
  expect(getWorkspace).toHaveBeenCalledWith(linkedWorkspace.id);
  expect(listDocs).toHaveBeenCalledWith(linkedProject.id);
  expect(listDocs).not.toHaveBeenCalledWith(selectedProject.id);
});
