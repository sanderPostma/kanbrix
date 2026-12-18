import { fireEvent, render, screen, waitFor } from "@testing-library/react";
import { beforeAll, describe, expect, it, vi } from "vitest";
import { SprintPlanning } from "./SprintPlanning";
import { api } from "../../lib/api";
import type { Issue, Sprint } from "../../types";

let workspaceRole: "Owner" | "Admin" | "Member" | "Viewer" = "Member";
let restrictions: Record<string, string[]> = {};

vi.mock("../../context/WorkspaceContext", () => ({
  useWorkspace: () => ({
    currentWorkspace: { id: "ws-1", name: "Workspace", role: workspaceRole },
  }),
}));

vi.mock("../../context/useConfiguration", () => ({
  useConfiguration: () => ({
    data: { configuration: { restrictions } },
  }),
}));

vi.mock("../ui/Toast", () => ({
  useToast: () => ({ toast: vi.fn() }),
}));

const sprints: Sprint[] = [
  {
    id: "sp-1",
    project_id: "proj-1",
    name: "Sprint 1",
    status: "active",
    created_at: "2026-01-01",
  },
  {
    id: "sp-2",
    project_id: "proj-1",
    name: "Sprint 2",
    status: "planned",
    created_at: "2026-01-01",
  },
];

const backlogIssues: Issue[] = [
  {
    id: "iss-1",
    project_id: "proj-1",
    project_key: "KBX",
    issue_number: 1,
    identifier: "KBX-1",
    title: "Backlog item",
    type: "Task",
    priority: "Medium",
    status_id: "st-1",
    status_name: "Todo",
    status_category: "Todo",
    reporter_id: "user-1",
    reporter_name: "Owner",
    labels: [],
    position: 1000,
    created_at: "2026-01-01",
    updated_at: "2026-01-01",
  },
];

describe("SprintPlanning permission disabling", () => {
  it("disables sprint and issue controls when member lacks permissions", () => {
    workspaceRole = "Member";
    restrictions = { Member: ["manage_sprints", "edit_issues"] };

    render(
      <SprintPlanning
        sprints={sprints}
        issues={backlogIssues}
        onIssueClick={vi.fn()}
        onRefresh={vi.fn()}
        onOpenNewSprint={vi.fn()}
        onOpenNewIssue={vi.fn()}
      />,
    );

    expect(screen.getByRole("button", { name: "New Sprint" })).toBeDisabled();
    expect(screen.getByRole("button", { name: "New Issue" })).toBeDisabled();
    expect(screen.getByRole("button", { name: "Complete Sprint" })).toBeDisabled();
    expect(screen.getByRole("button", { name: "Start Sprint" })).toBeDisabled();
    expect(screen.getByRole("combobox", { name: "Move Backlog item to sprint" })).toBeDisabled();
  });

  it("enables sprint and issue controls for Owner even if restrictions exist", () => {
    workspaceRole = "Owner";
    restrictions = { Member: ["manage_sprints", "edit_issues"] };

    render(
      <SprintPlanning
        sprints={sprints}
        issues={backlogIssues}
        onIssueClick={vi.fn()}
        onRefresh={vi.fn()}
        onOpenNewSprint={vi.fn()}
        onOpenNewIssue={vi.fn()}
      />,
    );

    expect(screen.getByRole("button", { name: "New Sprint" })).toBeEnabled();
    expect(screen.getByRole("button", { name: "New Issue" })).toBeEnabled();
    expect(screen.getByRole("button", { name: "Complete Sprint" })).toBeEnabled();
    expect(screen.getByRole("button", { name: "Start Sprint" })).toBeEnabled();
    expect(screen.getByRole("combobox", { name: "Move Backlog item to sprint" })).toBeEnabled();
  });
});

describe("SprintPlanning completion rollover modal", () => {
  beforeAll(() => {
    HTMLDialogElement.prototype.showModal = function () { this.open = true; };
    HTMLDialogElement.prototype.close = function () { this.open = false; };
  });

  it("opens rollover modal and submits selected destination", async () => {
    workspaceRole = "Owner";
    restrictions = {};
    const completeSpy = vi.spyOn(api.sprints, "complete").mockResolvedValue(undefined);
    const onRefresh = vi.fn();

    const activeIssues: Issue[] = [
      { ...backlogIssues[0], id: "iss-active", sprint_id: "sp-1", status_category: "Active" },
    ];

    render(
      <SprintPlanning
        sprints={sprints}
        issues={activeIssues}
        onIssueClick={vi.fn()}
        onRefresh={onRefresh}
        onOpenNewSprint={vi.fn()}
        onOpenNewIssue={vi.fn()}
      />,
    );

    fireEvent.click(screen.getByRole("button", { name: "Complete Sprint" }));
    expect(screen.getByRole("heading", { name: "Complete Sprint 1" })).toBeInTheDocument();

    fireEvent.click(screen.getByRole("radio", { name: /Create new sprint/i }));
    fireEvent.change(screen.getByLabelText("New sprint name"), { target: { value: "Sprint 3" } });
    fireEvent.click(screen.getByRole("button", { name: "Complete sprint" }));

    await waitFor(() =>
      expect(completeSpy).toHaveBeenCalledWith("sp-1", {
        move_incomplete_to: "new_sprint",
        new_sprint_name: "Sprint 3",
      }),
    );
    expect(onRefresh).toHaveBeenCalledOnce();
  });

  it("offers the sprint that starts first as the next one", () => {
    workspaceRole = "Owner";
    restrictions = {};
    const planned = (id: string, start_date: string | null): Sprint => ({
      id, project_id: "proj-1", name: id, status: "planned", start_date, created_at: "2026-01-01",
    });
    render(
      <SprintPlanning
        sprints={[sprints[0], planned("undated", null), planned("march", "2026-03-01"), planned("february", "2026-02-01")]}
        issues={[{ ...backlogIssues[0], sprint_id: "sp-1", status_category: "Active" }]}
        onIssueClick={vi.fn()}
        onRefresh={vi.fn()}
        onOpenNewSprint={vi.fn()}
        onOpenNewIssue={vi.fn()}
      />,
    );
    fireEvent.click(screen.getByRole("button", { name: "Complete Sprint" }));
    expect(screen.getByRole("combobox", { name: "Target planned sprint" })).toHaveValue("february");
  });
});
