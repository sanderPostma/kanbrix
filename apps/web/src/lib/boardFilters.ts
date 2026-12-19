import type { Label, ProjectBoard, Release, Sprint } from "../types";

export const BOARD_FILTER_KEYS = [
  "q",
  "priority",
  "type",
  "assignment",
  "assignees",
  "due",
  "updated",
  "flagged",
  "field",
  "value",
  "label",
  "labels",
  "sprint",
  "release",
] as const;

/** Value of the `sprint` filter that follows the running sprints instead of naming one. */
export const ACTIVE_SPRINT = "active";

export function extractBoardFilterParams(
  board: Pick<ProjectBoard, "filter_params"> | null | undefined,
): Record<string, string> {
  const raw = board?.filter_params ?? {};
  const out: Record<string, string> = {};
  for (const key of BOARD_FILTER_KEYS) {
    const value = raw[key];
    if (typeof value === "string" && value.trim()) {
      out[key] = value;
    }
  }
  return out;
}

export function extractUrlFilterParams(params: URLSearchParams): Record<string, string> {
  const out: Record<string, string> = {};
  for (const key of BOARD_FILTER_KEYS) {
    const value = params.get(key);
    if (value?.trim()) {
      out[key] = value;
    }
  }
  return out;
}

export function normalizeFilterParams(raw: Record<string, string>): Record<string, string> {
  const out: Record<string, string> = {};
  for (const key of BOARD_FILTER_KEYS) {
    const value = raw[key];
    if (typeof value === "string" && value.trim()) {
      out[key] = value.trim();
    }
  }
  return out;
}

export function applyBoardToSearchParams(
  board: ProjectBoard,
  params: URLSearchParams,
): URLSearchParams {
  const next = new URLSearchParams(params);
  next.set("board", board.id);
  for (const key of BOARD_FILTER_KEYS) {
    next.delete(key);
  }
  for (const [key, value] of Object.entries(extractBoardFilterParams(board))) {
    next.set(key, value);
  }
  return next;
}

/** Address of a board with its saved filters; the board page does not add them to a link. */
export function boardPath(board: ProjectBoard): string {
  return `/kanban?${applyBoardToSearchParams(board, new URLSearchParams())}`;
}

export function areFilterParamsEqual(
  a: Record<string, string>,
  b: Record<string, string>,
): boolean {
  const normA = normalizeFilterParams(a);
  const normB = normalizeFilterParams(b);
  const keysA = Object.keys(normA);
  const keysB = Object.keys(normB);
  if (keysA.length !== keysB.length) return false;
  return keysA.every((key) => normA[key] === normB[key]);
}

export function sortProjectBoards(boards: ProjectBoard[]): ProjectBoard[] {
  return [...boards].sort((a, b) => {
    if (a.position !== b.position) return a.position - b.position;
    return a.created_at.localeCompare(b.created_at);
  });
}

export function describeBoardFilters(
  filterParams: Record<string, string>,
  options?: { sprints?: Sprint[]; labels?: Label[]; releases?: Release[] },
): string[] {
  const norm = normalizeFilterParams(filterParams);
  const chips: string[] = [];

  if (norm.type) chips.push(`Type: ${norm.type}`);
  if (norm.priority) chips.push(`Priority: ${norm.priority}`);
  if (norm.assignment === "mine") chips.push("Assigned to me");
  else if (norm.assignment === "unassigned") chips.push("Unassigned");
  else if (norm.assignment) chips.push(`Assignment: ${norm.assignment}`);

  if (norm.assignees) {
    const count = norm.assignees.split(",").filter(Boolean).length;
    if (count > 0) chips.push(`${count} assignee${count === 1 ? "" : "s"}`);
  }

  if (norm.sprint === ACTIVE_SPRINT) {
    chips.push("Sprint: Active sprint");
  } else if (norm.sprint) {
    const sprintName = options?.sprints?.find((s) => s.id === norm.sprint)?.name;
    chips.push(`Sprint: ${sprintName ?? "Selected sprint"}`);
  }

  if (norm.release) {
    if (norm.release === "unreleased") {
      chips.push("Release: Unassigned");
    } else {
      const releaseName = options?.releases?.find((r) => r.id === norm.release)?.name;
      chips.push(`Release: ${releaseName ?? "Selected release"}`);
    }
  }

  const labelIds = new Set<string>();
  if (norm.label) labelIds.add(norm.label);
  if (norm.labels) {
    for (const id of norm.labels.split(",").filter(Boolean)) {
      labelIds.add(id);
    }
  }
  if (labelIds.size > 0) {
    const names = Array.from(labelIds).map(
      (id) => options?.labels?.find((l) => l.id === id)?.name ?? "Label",
    );
    chips.push(`Labels: ${names.join(", ")}`);
  }

  if (norm.updated === "recent") chips.push("Recently updated");
  if (norm.due === "overdue") chips.push("Overdue");
  if (norm.flagged === "true") chips.push("Flagged");
  if (norm.field) {
    chips.push(norm.value ? `Field: ${norm.value}` : "Custom field");
  }
  if (norm.q) chips.push(`Query: ${norm.q}`);

  return chips;
}
