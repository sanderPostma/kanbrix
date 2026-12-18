import { describe, expect, it } from "vitest";
import {
  ACTIVE_SPRINT,
  boardPath,
  applyBoardToSearchParams,
  areFilterParamsEqual,
  describeBoardFilters,
  extractBoardFilterParams,
  extractUrlFilterParams,
  sortProjectBoards,
} from "./boardFilters";
import type { ProjectBoard } from "../types";

function makeBoard(overrides: Partial<ProjectBoard> = {}): ProjectBoard {
  return {
    id: "board-1",
    project_id: "proj-1",
    name: "Board",
    position: 1000,
    filter_params: {},
    is_default: true,
    created_at: "2026-01-01T00:00:00Z",
    updated_at: "2026-01-01T00:00:00Z",
    ...overrides,
  };
}

describe("boardFilters", () => {
  it("extracts and compares only supported filter keys", () => {
    const board = makeBoard({
      filter_params: { type: "Bug", priority: "High", unknown: "ignored", q: "  " } as Record<string, string>,
    });
    expect(extractBoardFilterParams(board)).toEqual({ type: "Bug", priority: "High" });

    const params = new URLSearchParams("board=board-1&view=board&type=Bug&priority=High");
    expect(extractUrlFilterParams(params)).toEqual({ type: "Bug", priority: "High" });
    expect(areFilterParamsEqual(extractBoardFilterParams(board), extractUrlFilterParams(params))).toBe(true);
    expect(areFilterParamsEqual({ type: "Bug" }, { type: "Story" })).toBe(false);
  });

  it("applies board filters while preserving non-filter params like view", () => {
    const board = makeBoard({ id: "board-2", filter_params: { type: "Bug", due: "overdue" } });
    const next = applyBoardToSearchParams(
      board,
      new URLSearchParams("view=list&priority=Low&board=board-1"),
    );
    expect(next.get("view")).toBe("list");
    expect(next.get("board")).toBe("board-2");
    expect(next.get("type")).toBe("Bug");
    expect(next.get("due")).toBe("overdue");
    expect(next.get("priority")).toBeNull();
  });

  it("sorts boards by position then created_at", () => {
    const sorted = sortProjectBoards([
      makeBoard({ id: "b3", position: 2000, created_at: "2026-01-01T00:00:00Z" }),
      makeBoard({ id: "b2", position: 1000, created_at: "2026-01-02T00:00:00Z" }),
      makeBoard({ id: "b1", position: 1000, created_at: "2026-01-01T00:00:00Z" }),
    ]);
    expect(sorted.map((b) => b.id)).toEqual(["b1", "b2", "b3"]);
  });

  it("describes saved filters with resolved sprint and label names", () => {
    const chips = describeBoardFilters(
      { type: "Bug", priority: "Urgent", sprint: "sp-1", labels: "lb-1", updated: "recent", q: "auth" },
      {
        sprints: [{ id: "sp-1", project_id: "proj-1", name: "Sprint 1", status: "active", created_at: "2026-01-01" }],
        labels: [{ id: "lb-1", name: "Backend", color: "#2563eb" }],
      },
    );
    expect(chips).toEqual([
      "Type: Bug",
      "Priority: Urgent",
      "Sprint: Sprint 1",
      "Labels: Backend",
      "Recently updated",
      "Query: auth",
    ]);
  });

  it("links to a board with its saved filters", () => {
    expect(boardPath(makeBoard({ id: "b1", filter_params: { sprint: ACTIVE_SPRINT } }))).toBe("/kanban?board=b1&sprint=active");
  });

  it("describes the filter that follows the running sprint", () => {
    expect(describeBoardFilters({ sprint: ACTIVE_SPRINT }, { sprints: [] })).toEqual(["Sprint: Active sprint"]);
  });
});
