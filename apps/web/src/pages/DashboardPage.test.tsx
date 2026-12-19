import { fireEvent, render, screen, waitFor } from "@testing-library/react";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { MemoryRouter } from "react-router-dom";
import { expect, it, vi } from "vitest";
import { DashboardPage } from "./DashboardPage";
import { api } from "../lib/api";

vi.mock("./PersonalSettings", () => ({
  useCalendar: () => ({ day: () => "2026-11-25" }),
}));
vi.mock("../components/Reports", () => ({
  default: () => <div data-testid="reports-stub" />,
}));
vi.mock("../components/ui/Toast", () => ({
  useToast: () => ({ toast: vi.fn() }),
}));
vi.mock("../context/WorkspaceContext", () => ({
  useWorkspace: () => ({
    currentWorkspace: { id: "ws-1", name: "Acme Corp" },
    currentProject: { id: "proj-1", name: "Core API", project_key: "CORE" },
  }),
}));
vi.mock("../context/AuthContext", () => ({
  useAuth: () => ({ user: { id: "user-1", name: "Ada Lovelace" } }),
}));
vi.mock("../lib/api", () => ({
  api: {
    issues: {
      counts: vi.fn().mockResolvedValue({
        total: 10,
        assigned: 2,
        in_progress: 3,
        completed: 5,
      }),
      deadlines: vi.fn().mockResolvedValue({
        overdue_count: 25,
        items: [{
          id: "iss-1",
          identifier: "CORE-12",
          title: "Fix webhook retry backoff",
          due_date: "2026-11-20T00:00:00Z",
        }],
      }),
      get: vi.fn().mockResolvedValue({ id: "iss-1", identifier: "CORE-12" }),
      list: vi.fn().mockResolvedValue([
          {
            id: "iss-2",
            identifier: "CORE-15",
            title: "Optimize dashboard layout",
            priority: "medium",
            type: "feature",
            labels: [],
          },
      ]),
    },
    projects: {
      boards: {
        list: vi.fn().mockResolvedValue([
          {
            id: "board-default",
            project_id: "proj-1",
            name: "Board",
            position: 1000,
            filter_params: {},
            is_default: true,
            created_at: "2026-01-01T00:00:00Z",
            updated_at: "2026-01-01T00:00:00Z",
          },
          {
            id: "board-rvlbo",
            project_id: "proj-1",
            name: "RVLBO",
            position: 2000,
            filter_params: { sprint: "active" },
            is_default: false,
            created_at: "2026-01-02T00:00:00Z",
            updated_at: "2026-01-02T00:00:00Z",
          },
        ]),
      },
    },
    workspaces: {
      activity: vi.fn().mockResolvedValue([
        {
          id: "act-1",
          actor_name: "Ada Lovelace",
          action: "updated",
          entity_type: "issue",
          metadata: { title: "CORE-15" },
          created_at: "2026-11-25T00:00:00Z",
        },
      ]),
    },
  },
}));

it("renders the project overview, overdue deadlines, assigned issues, and triggers callbacks", async () => {
  const onOpenCreateIssue = vi.fn();
  const onSelectIssue = vi.fn();

  render(
    <MemoryRouter>
      <QueryClientProvider client={new QueryClient()}>
        <DashboardPage
          onOpenCreateIssue={onOpenCreateIssue}
          onSelectIssue={onSelectIssue}
        />
      </QueryClientProvider>
    </MemoryRouter>,
  );

  expect(screen.getByRole("heading", { name: "Core API", level: 1 })).toBeInTheDocument();
  expect(screen.getByText("Acme Corp")).toBeInTheDocument();

  await waitFor(() => expect(screen.getByText("50%")).toBeInTheDocument());
  expect(screen.getByRole("progressbar", { name: "Completion progress" })).toHaveAttribute(
    "aria-valuenow",
    "50",
  );
  expect(await screen.findByText("25 overdue")).toBeInTheDocument();
  expect(screen.getByText("Nov 20")).toHaveAttribute("datetime", "2026-11-20");
  expect(screen.getByText("Overdue")).toBeInTheDocument();

  fireEvent.click(screen.getByRole("button", { name: /New Issue/ }));
  expect(onOpenCreateIssue).toHaveBeenCalledOnce();

  fireEvent.click(screen.getByRole("button", { name: /Optimize dashboard layout/ }));
  expect(onSelectIssue).toHaveBeenCalledWith(
    expect.objectContaining({ id: "iss-2", identifier: "CORE-15" }),
  );

  fireEvent.click(screen.getByRole("button", { name: /Fix webhook retry backoff/ }));
  await waitFor(() => expect(onSelectIssue).toHaveBeenCalledWith(
    expect.objectContaining({ id: "iss-1", identifier: "CORE-12" }),
  ));
  fireEvent.click(screen.getByRole("checkbox", { name: "Only my issues" }));
  expect(screen.getByRole("progressbar", { name: "Completion progress" })).toBeInTheDocument();
  await waitFor(() => expect(api.issues.deadlines).toHaveBeenCalledWith("proj-1", "2026-11-25", true));
  expect(api.issues.counts).toHaveBeenCalledOnce();
});

it("scopes metrics, deadlines, and board links to the selected board when ?board= is present", async () => {
  vi.mocked(api.issues.list).mockResolvedValueOnce([
    {
      id: "iss-b1",
      project_id: "proj-1",
      project_key: "CORE",
      issue_number: 101,
      identifier: "CORE-101",
      title: "RVLBO launch checklist",
      priority: "High",
      type: "Task",
      status_id: "st-done",
      status_name: "Done",
      status_category: "Done",
      board_id: "board-rvlbo",
      assignee_id: "user-1",
      reporter_id: "user-1",
      reporter_name: "Ada Lovelace",
      position: 1000,
      created_at: "2026-11-01T00:00:00Z",
      updated_at: "2026-11-01T00:00:00Z",
      labels: [],
    },
    {
      id: "iss-b2",
      project_id: "proj-1",
      project_key: "CORE",
      issue_number: 102,
      identifier: "CORE-102",
      title: "RVLBO QA signoff",
      priority: "Urgent",
      type: "Bug",
      status_id: "st-active",
      status_name: "In Progress",
      status_category: "Active",
      board_id: "board-rvlbo",
      assignee_id: "user-1",
      reporter_id: "user-1",
      reporter_name: "Ada Lovelace",
      due_date: "2026-11-20T00:00:00Z",
      position: 2000,
      created_at: "2026-11-01T00:00:00Z",
      updated_at: "2026-11-01T00:00:00Z",
      labels: [],
    },
  ]);

  render(
    <MemoryRouter initialEntries={["/dashboard?board=board-rvlbo"]}>
      <QueryClientProvider client={new QueryClient({ defaultOptions: { queries: { retry: false } } })}>
        <DashboardPage onOpenCreateIssue={vi.fn()} onSelectIssue={vi.fn()} />
      </QueryClientProvider>
    </MemoryRouter>,
  );

  expect(await screen.findByRole("link", { name: "Open RVLBO" })).toHaveAttribute(
    "href",
    "/kanban?board=board-rvlbo&sprint=active",
  );
  expect(api.issues.list).toHaveBeenCalledWith("proj-1", {
    board_id: "board-rvlbo",
    limit: 101,
  });
  expect(await screen.findByText("RVLBO deadlines")).toBeInTheDocument();
  expect(screen.getByText("1 overdue")).toBeInTheDocument();
  expect(screen.getByRole("progressbar", { name: "Completion progress" })).toHaveAttribute(
    "aria-valuenow",
    "50",
  );
});
