import { useEffect, useMemo, useState } from "react";
import { useQuery, useQueryClient } from "@tanstack/react-query";
import {
  ArrowDown,
  ArrowLeft,
  ArrowUp,
  Copy,
  ExternalLink,
  Filter,
  Pencil,
  Plus,
  Star,
  Trash2,
} from "lucide-react";
import { api } from "../../lib/api";
import { useIssueForm } from "../../context/useIssueForm";
import {
  ACTIVE_SPRINT,
  describeBoardFilters,
  extractBoardFilterParams,
  normalizeFilterParams,
  sortProjectBoards,
} from "../../lib/boardFilters";
import type { ProjectBoard } from "../../types";
import { Button } from "../ui/Button";
import { ConfirmModal } from "../ui/ConfirmModal";
import { Input } from "../ui/Input";
import { Modal } from "../ui/Modal";
import { SelectBox } from "../ui/SelectBox";
import { Textarea } from "../ui/Textarea";
import { useToast } from "../ui/Toast";

export type ManageBoardsModalProps = {
  isOpen: boolean;
  onClose: () => void;
  projectId: string;
  projectName: string;
  workspaceId?: string;
  boards?: ProjectBoard[];
  activeBoardId?: string | null;
  currentFilterParams?: Record<string, string>;
  initialMode?: "list" | "create" | "edit";
  initialEditBoardId?: string | null;
  onSelectBoard?: (board: ProjectBoard) => void;
};

type FormMode = "list" | "create" | "edit";

const DEFAULT_TYPES = ["Task", "Bug", "Story", "Epic"];
const DEFAULT_PRIORITIES = ["Lowest", "Low", "Medium", "High", "Urgent"];

function parseLabelIds(filterParams: Record<string, string>): string[] {
  const out = new Set<string>();
  if (filterParams.label) out.add(filterParams.label);
  if (filterParams.labels) {
    for (const id of filterParams.labels.split(",").map((v) => v.trim()).filter(Boolean)) {
      out.add(id);
    }
  }
  return Array.from(out);
}

export function ManageBoardsModal({
  isOpen,
  onClose,
  projectId,
  projectName,
  workspaceId,
  boards: providedBoards,
  activeBoardId,
  currentFilterParams,
  initialMode = "list",
  initialEditBoardId = null,
  onSelectBoard,
}: ManageBoardsModalProps) {
  const client = useQueryClient();
  const { toast } = useToast();
  const cfg = useIssueForm();

  const boardsQuery = useQuery({
    queryKey: ["project-boards", projectId],
    queryFn: () => api.projects.boards.list(projectId),
    enabled: isOpen && !!projectId && providedBoards === undefined,
  });

  const sprintsQuery = useQuery({
    queryKey: ["project-sprints", projectId],
    queryFn: () => api.sprints.list(projectId),
    enabled: isOpen && !!projectId,
  });

  const labelsQuery = useQuery({
    queryKey: ["project-labels", workspaceId, projectId],
    queryFn: () => api.labels.list(workspaceId!, projectId),
    enabled: isOpen && !!workspaceId && !!projectId,
  });

  const boards = useMemo(
    () => sortProjectBoards(providedBoards ?? boardsQuery.data ?? []),
    [providedBoards, boardsQuery.data],
  );

  const [mode, setMode] = useState<FormMode>(initialMode);
  const [editingBoardId, setEditingBoardId] = useState<string | null>(initialEditBoardId);
  const [draftName, setDraftName] = useState("");
  const [draftDescription, setDraftDescription] = useState("");
  const [draftFilters, setDraftFilters] = useState<Record<string, string>>({});
  const [draftDefault, setDraftDefault] = useState(false);
  const [busy, setBusy] = useState(false);
  const [deletingBoard, setDeletingBoard] = useState<ProjectBoard | null>(null);

  const issueTypes = cfg?.types.length ? cfg.types : DEFAULT_TYPES;
  const issuePriorities = cfg?.priorities.length ? cfg.priorities : DEFAULT_PRIORITIES;
  const sprints = sprintsQuery.data ?? [];
  const labels = labelsQuery.data ?? [];
  const hasCurrentFilters = Boolean(
    currentFilterParams && Object.keys(normalizeFilterParams(currentFilterParams)).length > 0,
  );

  function openCreateForm(prefillFilters?: Record<string, string>) {
    setMode("create");
    setEditingBoardId(null);
    setDraftName("");
    setDraftDescription("");
    setDraftFilters(normalizeFilterParams(prefillFilters ?? {}));
    setDraftDefault(boards.length === 0);
  }

  function openEditForm(board: ProjectBoard) {
    setMode("edit");
    setEditingBoardId(board.id);
    setDraftName(board.name);
    setDraftDescription(board.description ?? "");
    setDraftFilters(extractBoardFilterParams(board));
    setDraftDefault(board.is_default);
  }

  // biome-ignore lint/correctness/useExhaustiveDependencies: reset form state only when modal opens or initial target changes
  useEffect(() => {
    if (!isOpen) return;
    if (initialMode === "create") {
      openCreateForm(currentFilterParams);
    } else if (initialMode === "edit") {
      const target = boards.find((b) => b.id === (initialEditBoardId ?? activeBoardId)) ?? boards[0];
      if (target) {
        openEditForm(target);
      } else {
        setMode("list");
      }
    } else {
      setMode("list");
      setEditingBoardId(null);
    }
  }, [isOpen, initialMode, initialEditBoardId]);

  const editingBoard = editingBoardId
    ? boards.find((b) => b.id === editingBoardId) ?? null
    : null;

  function syncBoardCache(updater: (prev: ProjectBoard[]) => ProjectBoard[]) {
    client.setQueryData<ProjectBoard[]>(["project-boards", projectId], (prev) =>
      sortProjectBoards(updater(prev ?? boards)),
    );
    void client.invalidateQueries({ queryKey: ["project-boards", projectId] });
  }

  function setFilterKey(key: string, value: string | undefined) {
    setDraftFilters((prev) => {
      const next = { ...prev };
      if (value?.trim()) next[key] = value;
      else delete next[key];
      return next;
    });
  }

  const draftLabelIds = parseLabelIds(draftFilters);
  function toggleDraftLabel(labelId: string) {
    const nextIds = draftLabelIds.includes(labelId)
      ? draftLabelIds.filter((id) => id !== labelId)
      : [...draftLabelIds, labelId];
    setDraftFilters((prev) => {
      const next = { ...prev };
      delete next.label;
      if (nextIds.length > 0) next.labels = nextIds.join(",");
      else delete next.labels;
      return next;
    });
  }

  async function handleSubmitForm(event: React.FormEvent) {
    event.preventDefault();
    const name = draftName.trim();
    if (!name || busy) return;

    const normalizedFilters = normalizeFilterParams(draftFilters);
    const trimmedDescription = draftDescription.trim();

    setBusy(true);
    try {
      if (mode === "create") {
        const created = await api.projects.boards.create(projectId, {
          name,
          description: trimmedDescription || undefined,
          filter_params: normalizedFilters,
          is_default: draftDefault || undefined,
        });
        syncBoardCache((prev) => {
          const base = created.is_default
            ? prev.map((b) => ({ ...b, is_default: false }))
            : prev;
          return [...base.filter((b) => b.id !== created.id), created];
        });
        toast(`Board "${created.name}" created`, "success");
        onSelectBoard?.(created);
        setMode("list");
        if (initialMode === "create") {
          onClose();
        }
      } else if (mode === "edit" && editingBoard) {
        const updated = await api.projects.boards.update(projectId, editingBoard.id, {
          name,
          description: trimmedDescription || null,
          filter_params: normalizedFilters,
          ...(draftDefault && !editingBoard.is_default ? { is_default: true } : {}),
        });
        syncBoardCache((prev) =>
          prev.map((b) => {
            if (b.id === updated.id) return updated;
            if (updated.is_default) return { ...b, is_default: false };
            return b;
          }),
        );
        toast(`Board "${updated.name}" updated`, "success");
        if (activeBoardId === updated.id) {
          onSelectBoard?.(updated);
        }
        setMode("list");
      }
    } catch (error) {
      toast(
        error instanceof Error
          ? error.message
          : mode === "create"
            ? "Could not create board"
            : "Could not update board",
        "error",
      );
    } finally {
      setBusy(false);
    }
  }

  async function handleDuplicate(board: ProjectBoard) {
    if (busy) return;
    setBusy(true);
    try {
      const baseName = board.name.length > 110 ? board.name.slice(0, 110).trim() : board.name;
      const created = await api.projects.boards.create(projectId, {
        name: `${baseName} (Copy)`,
        description: board.description ?? undefined,
        filter_params: extractBoardFilterParams(board),
      });
      syncBoardCache((prev) => [...prev.filter((b) => b.id !== created.id), created]);
      toast(`Duplicated as "${created.name}"`, "success");
    } catch (error) {
      toast(error instanceof Error ? error.message : "Could not duplicate board", "error");
    } finally {
      setBusy(false);
    }
  }

  async function handleSetDefault(board: ProjectBoard) {
    if (busy || board.is_default) return;
    setBusy(true);
    try {
      const updated = await api.projects.boards.update(projectId, board.id, {
        is_default: true,
      });
      syncBoardCache((prev) =>
        prev.map((b) => (b.id === updated.id ? updated : { ...b, is_default: false })),
      );
      toast(`"${updated.name}" is now the default board`, "success");
    } catch (error) {
      toast(error instanceof Error ? error.message : "Could not set default board", "error");
    } finally {
      setBusy(false);
    }
  }

  async function handleMove(index: number, direction: -1 | 1) {
    const targetIndex = index + direction;
    if (busy || targetIndex < 0 || targetIndex >= boards.length) return;
    setBusy(true);
    try {
      const reordered = [...boards];
      const [moved] = reordered.splice(index, 1);
      reordered.splice(targetIndex, 0, moved);

      // Assign distinct sequential positions so tied positions always reorder cleanly.
      const updates: Array<{ board: ProjectBoard; position: number }> = [];
      reordered.forEach((board, idx) => {
        const nextPos = (idx + 1) * 1000;
        if (board.position !== nextPos) {
          updates.push({ board, position: nextPos });
        }
      });

      const results = await Promise.all(
        updates.map(({ board, position }) =>
          api.projects.boards.update(projectId, board.id, { position }),
        ),
      );
      const resultById = new Map(results.map((b) => [b.id, b]));
      syncBoardCache((prev) => prev.map((b) => resultById.get(b.id) ?? b));
      toast("Board order updated", "success");
    } catch (error) {
      toast(error instanceof Error ? error.message : "Could not reorder boards", "error");
    } finally {
      setBusy(false);
    }
  }

  async function handleDeleteConfirmed() {
    if (!deletingBoard || busy) return;
    const deleted = deletingBoard;
    setBusy(true);
    try {
      await api.projects.boards.delete(projectId, deleted.id);
      const remaining = boards.filter((b) => b.id !== deleted.id);
      const nextDefault = deleted.is_default ? remaining[0] : undefined;
      syncBoardCache((prev) =>
        prev
          .filter((b) => b.id !== deleted.id)
          .map((b) => (nextDefault && b.id === nextDefault.id ? { ...b, is_default: true } : b)),
      );
      setDeletingBoard(null);
      toast(`Board "${deleted.name}" deleted`, "success");
      if (activeBoardId === deleted.id && remaining[0]) {
        onSelectBoard?.(
          nextDefault ? { ...remaining[0], is_default: true } : remaining[0],
        );
      }
    } catch (error) {
      toast(error instanceof Error ? error.message : "Could not delete board", "error");
    } finally {
      setBusy(false);
    }
  }

  const title =
    mode === "create"
      ? `Create board — ${projectName}`
      : mode === "edit"
        ? `Edit board — ${editingBoard?.name ?? projectName}`
        : `Project boards — ${projectName}`;

  const description =
    mode === "list"
      ? "Create, organize, and manage separate boards inside this project. Each board holds its own tickets."
      : "New tickets created on this board belong to it, and tickets can be moved between boards anytime.";

  return (
    <>
      <Modal
        isOpen={isOpen}
        onClose={onClose}
        title={title}
        description={description}
        maxWidth="2xl"
      >
        {mode === "list" ? (
          <div className="space-y-4">
            <div className="flex flex-wrap items-center justify-between gap-2">
              <p className="text-xs font-medium text-muted-foreground">
                {boards.length} {boards.length === 1 ? "board" : "boards"} in this project
              </p>
              <Button
                type="button"
                size="sm"
                disabled={busy}
                onClick={() => openCreateForm(hasCurrentFilters ? currentFilterParams : {})}
                className="gap-1.5"
              >
                <Plus className="h-3.5 w-3.5" aria-hidden="true" />
                New board
              </Button>
            </div>

            {boardsQuery.isPending && providedBoards === undefined ? (
              <p className="py-6 text-center text-sm text-muted-foreground">Loading boards…</p>
            ) : boardsQuery.isError && providedBoards === undefined ? (
              <div className="rounded-lg border border-destructive/40 bg-destructive/10 p-3 text-sm text-destructive">
                Could not load project boards.{" "}
                <button
                  type="button"
                  className="font-semibold underline"
                  onClick={() => void boardsQuery.refetch()}
                >
                  Retry
                </button>
              </div>
            ) : boards.length === 0 ? (
              <div className="rounded-xl border border-dashed border-border p-6 text-center space-y-3">
                <p className="text-sm font-medium text-foreground">No boards yet</p>
                <p className="text-xs text-muted-foreground">
                  Create your first board to start organizing work in {projectName}.
                </p>
                <Button
                  type="button"
                  size="sm"
                  onClick={() => openCreateForm(currentFilterParams)}
                  className="gap-1.5"
                >
                  <Plus className="h-3.5 w-3.5" aria-hidden="true" />
                  Create board
                </Button>
              </div>
            ) : (
              <ul className="divide-y divide-border/70 overflow-hidden rounded-xl border border-border/75 bg-background/40">
                {boards.map((board, index) => {
                  const chips = describeBoardFilters(extractBoardFilterParams(board), {
                    sprints,
                    labels,
                  });
                  const isActive = board.id === activeBoardId;
                  return (
                    <li
                      key={board.id}
                      className="flex flex-col gap-3 p-3.5 sm:flex-row sm:items-start sm:justify-between"
                    >
                      <div className="min-w-0 flex-1 space-y-1.5">
                        <div className="flex flex-wrap items-center gap-1.5">
                          <span className="text-sm font-semibold text-foreground [overflow-wrap:anywhere]">
                            {board.name}
                          </span>
                          {board.is_default && (
                            <span className="inline-flex items-center gap-1 rounded-full border border-primary/25 bg-primary/10 px-2 py-0.5 text-[11px] font-semibold text-primary">
                              <Star className="h-3 w-3 fill-current" aria-hidden="true" />
                              Default
                            </span>
                          )}
                          {isActive && (
                            <span className="rounded-full bg-secondary px-2 py-0.5 text-[11px] font-medium text-foreground">
                              Active
                            </span>
                          )}
                        </div>
                        {board.description && (
                          <p className="text-xs text-muted-foreground [overflow-wrap:anywhere]">
                            {board.description}
                          </p>
                        )}
                        <div className="flex flex-wrap items-center gap-1.5">
                          {chips.length > 0 ? (
                            chips.map((chip) => (
                              <span
                                key={chip}
                                className="inline-flex items-center gap-1 rounded-md border border-border/75 bg-card px-2 py-0.5 text-[11px] text-muted-foreground"
                              >
                                <Filter className="h-2.5 w-2.5 opacity-70" aria-hidden="true" />
                                {chip}
                              </span>
                            ))
                          ) : (
                            <span className="text-[11px] text-muted-foreground">
                              All project issues (no saved filters)
                            </span>
                          )}
                        </div>
                      </div>

                      <div className="flex flex-wrap items-center gap-1 sm:shrink-0">
                        {onSelectBoard && (
                          <Button
                            type="button"
                            size="xs"
                            variant={isActive ? "secondary" : "outline"}
                            disabled={busy}
                            onClick={() => {
                              onSelectBoard(board);
                              onClose();
                            }}
                            aria-label={`Open board ${board.name}`}
                            className="gap-1"
                          >
                            <ExternalLink className="h-3 w-3" aria-hidden="true" />
                            {isActive ? "Viewing" : "Open"}
                          </Button>
                        )}
                        {boards.length > 1 && (
                          <>
                            <Button
                              type="button"
                              size="xs"
                              variant="ghost"
                              disabled={busy || index === 0}
                              aria-label={`Move ${board.name} up`}
                              title="Move up"
                              onClick={() => void handleMove(index, -1)}
                              className="px-1.5"
                            >
                              <ArrowUp className="h-3.5 w-3.5" aria-hidden="true" />
                            </Button>
                            <Button
                              type="button"
                              size="xs"
                              variant="ghost"
                              disabled={busy || index === boards.length - 1}
                              aria-label={`Move ${board.name} down`}
                              title="Move down"
                              onClick={() => void handleMove(index, 1)}
                              className="px-1.5"
                            >
                              <ArrowDown className="h-3.5 w-3.5" aria-hidden="true" />
                            </Button>
                          </>
                        )}
                        <Button
                          type="button"
                          size="xs"
                          variant="ghost"
                          disabled={busy}
                          aria-label={`Edit board ${board.name}`}
                          title="Edit board"
                          onClick={() => openEditForm(board)}
                          className="gap-1"
                        >
                          <Pencil className="h-3 w-3" aria-hidden="true" />
                          Edit
                        </Button>
                        <Button
                          type="button"
                          size="xs"
                          variant="ghost"
                          disabled={busy}
                          aria-label={`Duplicate board ${board.name}`}
                          title="Duplicate board"
                          onClick={() => void handleDuplicate(board)}
                          className="px-1.5"
                        >
                          <Copy className="h-3.5 w-3.5" aria-hidden="true" />
                        </Button>
                        {!board.is_default && (
                          <Button
                            type="button"
                            size="xs"
                            variant="ghost"
                            disabled={busy}
                            aria-label={`Set ${board.name} as default`}
                            title="Set as default"
                            onClick={() => void handleSetDefault(board)}
                            className="px-1.5"
                          >
                            <Star className="h-3.5 w-3.5" aria-hidden="true" />
                          </Button>
                        )}
                        <Button
                          type="button"
                          size="xs"
                          variant="ghost"
                          disabled={busy || boards.length <= 1}
                          aria-label={`Delete board ${board.name}`}
                          title={
                            boards.length <= 1
                              ? "A project must keep at least one board"
                              : "Delete board"
                          }
                          onClick={() => setDeletingBoard(board)}
                          className="px-1.5 text-destructive hover:bg-destructive/10 hover:text-destructive"
                        >
                          <Trash2 className="h-3.5 w-3.5" aria-hidden="true" />
                        </Button>
                      </div>
                    </li>
                  );
                })}
              </ul>
            )}

            <div className="flex justify-end border-t border-border/70 pt-3">
              <Button type="button" size="sm" variant="outline" onClick={onClose}>
                Done
              </Button>
            </div>
          </div>
        ) : (
          <form onSubmit={handleSubmitForm} className="space-y-4">
            {boards.length > 0 && (
              <button
                type="button"
                onClick={() => setMode("list")}
                className="inline-flex items-center gap-1.5 text-xs font-medium text-muted-foreground hover:text-foreground"
              >
                <ArrowLeft className="h-3.5 w-3.5" aria-hidden="true" />
                Back to all boards
              </button>
            )}

            <div className="space-y-3">
              <Input
                label="Board name"
                placeholder="e.g. Bug Triage, Frontend, Release Queue"
                maxLength={120}
                value={draftName}
                onChange={(event) => setDraftName(event.target.value)}
                autoFocus
                required
              />
              <Textarea
                label="Description (optional)"
                placeholder="Describe what issues or team focus this board tracks"
                rows={2}
                value={draftDescription}
                onChange={(event) => setDraftDescription(event.target.value)}
              />
            </div>

            <div className="space-y-3 rounded-xl border border-border/75 bg-secondary/20 p-3.5">
              <div className="flex flex-wrap items-center justify-between gap-2">
                <div>
                  <h3 className="text-xs font-semibold uppercase tracking-wider text-foreground">
                    Board filter scope
                  </h3>
                  <p className="text-[11px] text-muted-foreground">
                    Leave empty to show all issues in {projectName}, or narrow this board to specific issues.
                  </p>
                </div>
                <div className="flex flex-wrap items-center gap-1.5">
                  {hasCurrentFilters && (
                    <Button
                      type="button"
                      size="xs"
                      variant="outline"
                      onClick={() =>
                        setDraftFilters(normalizeFilterParams(currentFilterParams ?? {}))
                      }
                    >
                      Use current filters
                    </Button>
                  )}
                  {Object.keys(normalizeFilterParams(draftFilters)).length > 0 && (
                    <Button
                      type="button"
                      size="xs"
                      variant="ghost"
                      onClick={() => setDraftFilters({})}
                    >
                      Clear filters
                    </Button>
                  )}
                </div>
              </div>

              <div className="grid grid-cols-1 gap-3 sm:grid-cols-2">
                <label className="space-y-1 text-xs font-medium text-foreground">
                  <span>Issue type</span>
                  <SelectBox
                    fullWidth
                    aria-label="Board filter issue type"
                    value={draftFilters.type ?? ""}
                    onChange={(event) => setFilterKey("type", event.target.value || undefined)}
                  >
                    <option value="">All types</option>
                    {issueTypes.map((value) => (
                      <option key={value} value={value}>
                        {value}
                      </option>
                    ))}
                  </SelectBox>
                </label>

                <label className="space-y-1 text-xs font-medium text-foreground">
                  <span>Priority</span>
                  <SelectBox
                    fullWidth
                    aria-label="Board filter priority"
                    value={draftFilters.priority ?? ""}
                    onChange={(event) => setFilterKey("priority", event.target.value || undefined)}
                  >
                    <option value="">All priorities</option>
                    {issuePriorities.map((value) => (
                      <option key={value} value={value}>
                        {value}
                      </option>
                    ))}
                  </SelectBox>
                </label>

                <label className="space-y-1 text-xs font-medium text-foreground">
                  <span>Assignment</span>
                  <SelectBox
                    fullWidth
                    aria-label="Board filter assignment"
                    value={draftFilters.assignment ?? ""}
                    onChange={(event) =>
                      setFilterKey("assignment", event.target.value || undefined)
                    }
                  >
                    <option value="">All assignees</option>
                    <option value="mine">Assigned to me</option>
                    <option value="unassigned">Unassigned</option>
                  </SelectBox>
                </label>

                <label className="space-y-1 text-xs font-medium text-foreground">
                  <span>Sprint</span>
                  <SelectBox
                    fullWidth
                    aria-label="Board filter sprint"
                    value={draftFilters.sprint ?? ""}
                    onChange={(event) => setFilterKey("sprint", event.target.value || undefined)}
                  >
                    <option value="">All sprints</option>
                    <option value={ACTIVE_SPRINT}>Active sprint</option>
                    {sprints.map((sprint) => (
                      <option key={sprint.id} value={sprint.id}>
                        {sprint.name}
                      </option>
                    ))}
                  </SelectBox>
                </label>
              </div>

              <div className="flex flex-wrap items-center gap-2">
                <button
                  type="button"
                  aria-pressed={draftFilters.updated === "recent"}
                  onClick={() =>
                    setFilterKey("updated", draftFilters.updated === "recent" ? undefined : "recent")
                  }
                  className="rounded-md border border-input bg-card px-2.5 py-1 text-xs font-medium text-foreground hover:bg-accent aria-pressed:border-primary aria-pressed:bg-primary/10 aria-pressed:text-primary"
                >
                  Recently updated (24h)
                </button>
                <button
                  type="button"
                  aria-pressed={draftFilters.due === "overdue"}
                  onClick={() =>
                    setFilterKey("due", draftFilters.due === "overdue" ? undefined : "overdue")
                  }
                  className="rounded-md border border-input bg-card px-2.5 py-1 text-xs font-medium text-foreground hover:bg-accent aria-pressed:border-primary aria-pressed:bg-primary/10 aria-pressed:text-primary"
                >
                  Overdue only
                </button>
                <button
                  type="button"
                  aria-pressed={draftFilters.flagged === "true"}
                  onClick={() =>
                    setFilterKey("flagged", draftFilters.flagged === "true" ? undefined : "true")
                  }
                  className="rounded-md border border-input bg-card px-2.5 py-1 text-xs font-medium text-foreground hover:bg-accent aria-pressed:border-amber-500 aria-pressed:bg-amber-500/10 aria-pressed:text-amber-700 dark:aria-pressed:text-amber-300"
                >
                  Flagged only
                </button>
              </div>

              {labels.length > 0 && (
                <div className="space-y-1.5">
                  <span className="block text-xs font-medium text-foreground">Labels</span>
                  <fieldset className="m-0 flex flex-wrap gap-1.5 border-0 p-0" aria-label="Board filter labels">
                    {labels.map((label) => {
                      const selected = draftLabelIds.includes(label.id);
                      return (
                        <button
                          key={label.id}
                          type="button"
                          aria-pressed={selected}
                          onClick={() => toggleDraftLabel(label.id)}
                          className="inline-flex items-center gap-1.5 rounded-md border border-border bg-card px-2 py-1 text-xs text-foreground hover:bg-accent aria-pressed:border-primary aria-pressed:bg-primary/10 aria-pressed:font-semibold"
                        >
                          <span
                            aria-hidden="true"
                            className="h-2 w-2 rounded-full"
                            style={{ backgroundColor: label.color }}
                          />
                          {label.name}
                        </button>
                      );
                    })}
                  </fieldset>
                </div>
              )}

              <Input
                label="Query / search expression (optional)"
                placeholder="e.g. status:!done priority:high,urgent"
                value={draftFilters.q ?? ""}
                onChange={(event) => setFilterKey("q", event.target.value || undefined)}
              />
            </div>

            <label className="flex cursor-pointer items-center gap-2 text-xs font-medium text-foreground">
              <input
                type="checkbox"
                checked={draftDefault}
                disabled={boards.length === 0 || Boolean(mode === "edit" && editingBoard?.is_default)}
                onChange={(event) => setDraftDefault(event.target.checked)}
                className="h-4 w-4 accent-primary"
              />
              <span>
                Set as default board
                {mode === "edit" && editingBoard?.is_default
                  ? " (already default — promote another board to change)"
                  : ""}
              </span>
            </label>

            <div className="flex justify-end gap-2 border-t border-border/70 pt-3">
              <Button
                type="button"
                size="sm"
                variant="outline"
                disabled={busy}
                onClick={() => (boards.length > 0 && initialMode === "list" ? setMode("list") : onClose())}
              >
                Cancel
              </Button>
              <Button type="submit" size="sm" isLoading={busy} disabled={!draftName.trim()}>
                {mode === "create" ? "Create board" : "Save changes"}
              </Button>
            </div>
          </form>
        )}
      </Modal>

      <ConfirmModal
        isOpen={Boolean(deletingBoard)}
        title="Delete board?"
        description={
          deletingBoard
            ? `Delete "${deletingBoard.name}"? Tickets on this board will be moved to the project's default board.`
            : "Delete this board?"
        }
        confirmText="Delete board"
        variant="destructive"
        isLoading={busy}
        onClose={() => setDeletingBoard(null)}
        onConfirm={() => void handleDeleteConfirmed()}
      />
    </>
  );
}
