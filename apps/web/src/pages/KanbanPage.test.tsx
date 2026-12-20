import { fireEvent, render, screen, waitFor } from "@testing-library/react";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { MemoryRouter } from "react-router-dom";
import { beforeEach, describe, expect, it, onTestFinished, vi } from "vitest";
import { KanbanPage } from "./KanbanPage";
import { api } from "../lib/api";
import type { ProjectBoard } from "../types";

let workspaceRole: "Owner" | "Admin" | "Member" | "Viewer" = "Owner";

vi.mock("../context/WorkspaceContext", () => ({
  useWorkspace: () => ({
    currentWorkspace: { id: "ws-1", name: "Workspace", role: workspaceRole },
    currentProject: { id: "proj-1", name: "Kanbrix", project_key: "KBX" },
  }),
}));

vi.mock("../context/AuthContext", () => ({
  useAuth: () => ({ user: { id: "user-1", name: "Owner" } }),
}));

vi.mock("../context/useLiveBoard", () => ({
  useLiveBoard: vi.fn(),
}));

vi.mock("../context/useIssueForm", () => ({
  useIssueForm: () => ({ fields: [], priorities: [], types: [] }),
}));

vi.mock("../context/useConfiguration", () => ({
  useConfiguration: () => ({ data: undefined }),
}));

vi.mock("./PersonalSettings", () => ({
  useCalendar: () => ({ day: () => "2026-12-01" }),
}));

vi.mock("../components/ui/Toast", () => ({
  useToast: () => ({ toast: vi.fn() }),
}));

describe("KanbanPage column editing permissions", () => {
  beforeEach(() => {
    vi.spyOn(api.projects, "get").mockResolvedValue({
      id: "proj-1",
      workspace_id: "ws-1",
      name: "Kanbrix",
      project_key: "KBX",
      issue_counter: 0,
      created_at: "2026-01-01",
      updated_at: "2026-01-01",
      statuses: [
        { id: "st-1", name: "Todo", category: "Todo", position: 0 },
      ],
    });
    vi.spyOn(api.projects.filters, "list").mockResolvedValue([]);
    vi.spyOn(api.projects.boards, "list").mockResolvedValue([
      {
        id: "board-1",
        project_id: "proj-1",
        name: "Board",
        position: 1000,
        filter_params: {},
        is_default: true,
        created_at: "2026-01-01",
        updated_at: "2026-01-01",
      },
    ]);
    vi.spyOn(api.sprints, "list").mockResolvedValue([]);
    vi.spyOn(api.releases, "list").mockResolvedValue([]);
    vi.spyOn(api.issues, "list").mockResolvedValue([]);
  });

  function renderKanban(entry = "/board?view=board") {
    const client = new QueryClient({
      defaultOptions: { queries: { retry: false } },
    });
    return render(
      <QueryClientProvider client={client}>
        <MemoryRouter initialEntries={[entry]}>
          <KanbanPage
            onIssueClick={vi.fn()}
            onAddIssueToStatus={vi.fn()}
            onIssueCreated={vi.fn()}
          />
        </MemoryRouter>
      </QueryClientProvider>,
    );
  }

  it("allows workspace Owner to edit board columns", async () => {
    workspaceRole = "Owner";
    renderKanban();
    expect(await screen.findByRole("button", { name: "Edit column Todo" })).toBeInTheDocument();
  });

  it.each(["Admin", "Member", "Viewer"] as const)(
    "does not allow %s to edit board columns",
    async (role) => {
      workspaceRole = role;
      renderKanban();
      await screen.findByRole("heading", { name: "Todo" });
      expect(screen.queryByRole("button", { name: "Edit column Todo" })).not.toBeInTheDocument();
    },
  );

  it("switches boards and applies board filter params in the URL", async () => {
    workspaceRole = "Owner";
    vi.spyOn(api.projects.boards, "list").mockResolvedValue([
      {
        id: "board-1",
        project_id: "proj-1",
        name: "Board",
        position: 1000,
        filter_params: {},
        is_default: true,
        created_at: "2026-01-01",
        updated_at: "2026-01-01",
      },
      {
        id: "board-bugs",
        project_id: "proj-1",
        name: "Bugs",
        position: 2000,
        filter_params: { type: "Bug" },
        is_default: false,
        created_at: "2026-01-01",
        updated_at: "2026-01-01",
      },
    ]);

    renderKanban();
    const switcher = await screen.findByRole("combobox", { name: "Project board" });
    fireEvent.change(switcher, { target: { value: "board-bugs" } });

    await waitFor(() => {
      expect(switcher).toHaveValue("board-bugs");
    });
    expect(api.issues.list).toHaveBeenCalledWith(
      "proj-1",
      expect.objectContaining({ board_id: "board-bugs", type: "Bug", status_id: "st-1" }),
    );
  });

  it("opens a board on the running sprint and can show all sprints again", async () => {
    workspaceRole = "Owner";
    vi.spyOn(api.projects.boards, "list").mockResolvedValue([
      {
        id: "board-1",
        project_id: "proj-1",
        name: "Board",
        position: 1000,
        filter_params: { sprint: "active" },
        is_default: true,
        created_at: "2026-01-01",
        updated_at: "2026-01-01",
      },
    ]);

    vi.spyOn(api.sprints, "list").mockResolvedValue([
      { id: "sp-12", project_id: "proj-1", name: "Sprint 12", status: "active", created_at: "2026-01-20" },
      { id: "sp-11", project_id: "proj-1", name: "Sprint 11", status: "completed", created_at: "2026-01-05" },
    ]);

    // The board's saved filter must be applied by the page, so the address does not name it.
    window.history.pushState({}, "", "/kanban");
    onTestFinished(() => window.history.pushState({}, "", "/"));
    renderKanban("/kanban?view=board");
    await waitFor(() => {
      expect(api.issues.list).toHaveBeenLastCalledWith(
        "proj-1",
        expect.objectContaining({ active_sprint: true, sprint_id: undefined, status_id: "st-1" }),
      );
    });

    const sprint = screen.getByRole("combobox", { name: "Filter board by sprint" });
    expect(sprint).toHaveDisplayValue("Active sprint: Sprint 12");
    // The sprint is a filter like any other, so it can be saved and cleared.
    expect(screen.getByRole("button", { name: "Save filter" })).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "Clear filters" })).toBeInTheDocument();
    fireEvent.change(sprint, { target: { value: "" } });
    await waitFor(() => {
      expect(api.issues.list).toHaveBeenLastCalledWith(
        "proj-1",
        expect.objectContaining({ active_sprint: undefined, sprint_id: undefined }),
      );
    });
  });

  it("shows board tabs and allows saving modified filters back to the active board", async () => {
    workspaceRole = "Owner";
    const boards: ProjectBoard[] = [
      {
        id: "board-1",
        project_id: "proj-1",
        name: "Board",
        position: 1000,
        filter_params: {},
        is_default: true,
        created_at: "2026-01-01",
        updated_at: "2026-01-01",
      },
      {
        id: "board-bugs",
        project_id: "proj-1",
        name: "Bugs",
        position: 2000,
        filter_params: { type: "Bug" },
        is_default: false,
        created_at: "2026-01-02",
        updated_at: "2026-01-02",
      },
    ];
    vi.spyOn(api.projects.boards, "list").mockResolvedValue(boards);
    const updateSpy = vi.spyOn(api.projects.boards, "update").mockResolvedValue({
      ...boards[1],
      filter_params: { type: "Bug", q: "urgent" },
    });

    renderKanban();
    const bugsTab = await screen.findByRole("tab", { name: "Bugs" });
    fireEvent.click(bugsTab);

    await waitFor(() => {
      expect(bugsTab).toHaveAttribute("aria-selected", "true");
    });

    fireEvent.change(screen.getByLabelText("Filter issues by text"), {
      target: { value: "urgent" },
    });

    const saveBtn = await screen.findByRole("button", { name: "Save to board" });
    fireEvent.click(saveBtn);

    await waitFor(() => {
      expect(updateSpy).toHaveBeenCalledWith("proj-1", "board-bugs", {
        filter_params: { type: "Bug", q: "urgent" },
      });
    });
  });

  it("still shows New board and Manage boards for Owners when a project has no boards yet", async () => {
    workspaceRole = "Owner";
    vi.spyOn(api.projects.boards, "list").mockResolvedValue([]);
    renderKanban();

    expect(await screen.findByRole("button", { name: "New board" })).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "Manage boards" })).toBeInTheDocument();
  });

  it("allows any user to save their own custom quick filter from active filters", async () => {
    workspaceRole = "Member";
    const createFilterSpy = vi.spyOn(api.projects.filters, "create").mockResolvedValue({
      id: "flt-1",
      name: "Urgent auth",
      query_params: { q: "priority:urgent auth" },
    });

    renderKanban();
    const searchInput = await screen.findByLabelText("Filter issues by text");
    fireEvent.change(searchInput, { target: { value: "priority:urgent auth" } });

    const saveFilterBtn = await screen.findByRole("button", { name: "Save filter" });
    fireEvent.click(saveFilterBtn);

    fireEvent.change(screen.getByLabelText("Save current filters as:"), {
      target: { value: "Urgent auth" },
    });
    fireEvent.click(screen.getByRole("button", { name: "Save" }));

    await waitFor(() => {
      expect(createFilterSpy).toHaveBeenCalledWith("proj-1", {
        name: "Urgent auth",
        query_params: { q: "priority:urgent auth" },
      });
    });
  });

  it("supports Jira-style Releases view and releasing completed Done issues from the board", async () => {
    HTMLDialogElement.prototype.showModal = function () { this.open = true; };
    HTMLDialogElement.prototype.close = function () { this.open = false; };
    workspaceRole = "Member";

    vi.spyOn(api.projects, "get").mockResolvedValue({
      id: "proj-1",
      workspace_id: "ws-1",
      name: "Kanbrix",
      project_key: "KBX",
      issue_counter: 1,
      created_at: "2026-01-01",
      updated_at: "2026-01-01",
      statuses: [
        { id: "st-done", name: "Done", category: "Done", position: 0 },
      ],
    });
    vi.spyOn(api.issues, "list").mockResolvedValue([
      {
        id: "iss-1",
        project_id: "proj-1",
        project_key: "KBX",
        issue_number: 1,
        identifier: "KBX-1",
        title: "Ship checkout flow",
        type: "Task",
        priority: "High",
        status_id: "st-done",
        status_name: "Done",
        status_category: "Done",
        reporter_id: "user-1",
        reporter_name: "Owner",
        position: 1000,
        created_at: "2026-01-01T00:00:00Z",
        updated_at: "2026-01-01T00:00:00Z",
        labels: [],
      },
    ]);
    const createReleaseSpy = vi.spyOn(api.releases, "create").mockResolvedValue({
      id: "rel-1",
      project_id: "proj-1",
      name: "v1.4.0",
      status: "unreleased",
      total_issues: 0,
      completed_issues: 0,
      created_at: "2026-01-01T00:00:00Z",
      updated_at: "2026-01-01T00:00:00Z",
    });
    const bulkUpdateSpy = vi.spyOn(api.issues, "bulkUpdate").mockResolvedValue({ updated_count: 1 });
    const updateReleaseSpy = vi.spyOn(api.releases, "update").mockResolvedValue({
      id: "rel-1",
      project_id: "proj-1",
      name: "v1.4.0",
      status: "released",
      total_issues: 1,
      completed_issues: 1,
      created_at: "2026-01-01T00:00:00Z",
      updated_at: "2026-01-01T00:00:00Z",
    });

    renderKanban();

    const releaseBtn = await screen.findByRole("button", { name: /^Release\s*1$/ });
    fireEvent.click(releaseBtn);

    fireEvent.change(screen.getByLabelText("Version name"), {
      target: { value: "v1.4.0" },
    });
    fireEvent.click(screen.getByRole("button", { name: "Release version" }));

    await waitFor(() => {
      expect(createReleaseSpy).toHaveBeenCalledWith(
        "proj-1",
        expect.objectContaining({ name: "v1.4.0" }),
      );
      expect(bulkUpdateSpy).toHaveBeenCalledWith("proj-1", {
        issue_ids: ["iss-1"],
        release_id: "rel-1",
      });
      expect(updateReleaseSpy).toHaveBeenCalledWith(
        "proj-1",
        "rel-1",
        expect.objectContaining({ status: "released" }),
      );
    });
  });
});
