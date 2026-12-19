import { useEffect, useState } from "react";
import { useQuery, useQueryClient } from "@tanstack/react-query";
import { ArrowLeft, Bookmark, Filter, Pencil, Play, Plus, Trash2 } from "lucide-react";
import { api } from "../../lib/api";
import { useIssueForm } from "../../context/useIssueForm";
import { ACTIVE_SPRINT, describeBoardFilters, normalizeFilterParams } from "../../lib/boardFilters";
import type { SavedFilter } from "../../types";
import { Button } from "../ui/Button";
import { Input } from "../ui/Input";
import { Modal } from "../ui/Modal";
import { SelectBox } from "../ui/SelectBox";
import { useToast } from "../ui/Toast";

interface ManageFiltersModalProps {
  isOpen: boolean;
  onClose: () => void;
  projectId: string;
  projectName: string;
  workspaceId?: string;
  filters: SavedFilter[];
  currentFilterParams: Record<string, string>;
  onApplyFilter: (filter: SavedFilter) => void;
}

const DEFAULT_TYPES = ["Task", "Bug", "Story", "Epic"];
const DEFAULT_PRIORITIES = ["Lowest", "Low", "Medium", "High", "Urgent"];

function parseLabelIds(params: Record<string, string>): string[] {
  const out = new Set<string>();
  if (params.label) out.add(params.label);
  if (params.labels) {
    for (const id of params.labels.split(",").map((v) => v.trim()).filter(Boolean)) {
      out.add(id);
    }
  }
  return Array.from(out);
}

export function ManageFiltersModal({
  isOpen,
  onClose,
  projectId,
  projectName,
  workspaceId,
  filters,
  currentFilterParams,
  onApplyFilter,
}: ManageFiltersModalProps) {
  const client = useQueryClient();
  const { toast } = useToast();
  const cfg = useIssueForm();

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

  const [mode, setMode] = useState<"list" | "create" | "edit">("list");
  const [editingId, setEditingId] = useState<string | null>(null);
  const [draftName, setDraftName] = useState("");
  const [draftParams, setDraftParams] = useState<Record<string, string>>({});
  const [busy, setBusy] = useState(false);

  const issueTypes = cfg?.types.length ? cfg.types : DEFAULT_TYPES;
  const issuePriorities = cfg?.priorities.length ? cfg.priorities : DEFAULT_PRIORITIES;
  const sprints = sprintsQuery.data ?? [];
  const labels = labelsQuery.data ?? [];
  const normalizedCurrent = normalizeFilterParams(currentFilterParams);
  const hasCurrentFilters = Object.keys(normalizedCurrent).length > 0;

  useEffect(() => {
    if (!isOpen) return;
    setMode("list");
    setEditingId(null);
  }, [isOpen]);

  function openCreate(prefill?: Record<string, string>) {
    setMode("create");
    setEditingId(null);
    setDraftName("");
    setDraftParams(normalizeFilterParams(prefill ?? {}));
  }

  function openEdit(filter: SavedFilter) {
    setMode("edit");
    setEditingId(filter.id);
    setDraftName(filter.name);
    setDraftParams(normalizeFilterParams(filter.query_params));
  }

  function setParam(key: string, value: string | undefined) {
    setDraftParams((prev) => {
      const next = { ...prev };
      if (value?.trim()) next[key] = value;
      else delete next[key];
      return next;
    });
  }

  const draftLabelIds = parseLabelIds(draftParams);
  function toggleLabel(labelId: string) {
    const nextIds = draftLabelIds.includes(labelId)
      ? draftLabelIds.filter((id) => id !== labelId)
      : [...draftLabelIds, labelId];
    setDraftParams((prev) => {
      const next = { ...prev };
      delete next.label;
      if (nextIds.length > 0) next.labels = nextIds.join(",");
      else delete next.labels;
      return next;
    });
  }

  const normalizedDraft = normalizeFilterParams(draftParams);
  const canSubmit = Boolean(draftName.trim() && Object.keys(normalizedDraft).length > 0 && !busy);

  async function handleSubmit(event: React.FormEvent) {
    event.preventDefault();
    if (!canSubmit) return;
    const name = draftName.trim();
    setBusy(true);
    try {
      if (mode === "create") {
        const created = await api.projects.filters.create(projectId, {
          name,
          query_params: normalizedDraft,
        });
        await client.invalidateQueries({ queryKey: ["saved-filters", projectId] });
        toast(`Saved filter "${created.name}"`, "success");
        setMode("list");
      } else if (mode === "edit" && editingId) {
        const updated = await api.projects.filters.update(projectId, editingId, {
          name,
          query_params: normalizedDraft,
        });
        await client.invalidateQueries({ queryKey: ["saved-filters", projectId] });
        toast(`Updated filter "${updated.name}"`, "success");
        setMode("list");
      }
    } catch (error) {
      toast(
        error instanceof Error
          ? error.message
          : mode === "create"
            ? "Could not save filter"
            : "Could not update filter",
        "error",
      );
    } finally {
      setBusy(false);
    }
  }

  async function handleDelete(filter: SavedFilter) {
    if (busy) return;
    setBusy(true);
    try {
      await api.projects.filters.delete(projectId, filter.id);
      await client.invalidateQueries({ queryKey: ["saved-filters", projectId] });
      toast(`Deleted filter "${filter.name}"`, "success");
    } catch (error) {
      toast(error instanceof Error ? error.message : "Could not delete filter", "error");
    } finally {
      setBusy(false);
    }
  }

  return (
    <Modal
      isOpen={isOpen}
      onClose={onClose}
      title={
        mode === "create"
          ? `New custom filter — ${projectName}`
          : mode === "edit"
            ? "Edit custom filter"
            : `Custom filters — ${projectName}`
      }
      description="Create and manage your personal quick filters for this project."
      maxWidth="2xl"
    >
      {mode === "list" ? (
        <div className="space-y-4">
          <div className="flex flex-wrap items-center justify-between gap-2">
            <p className="text-xs font-medium text-muted-foreground">
              {filters.length} custom {filters.length === 1 ? "filter" : "filters"}
            </p>
            <Button
              type="button"
              size="sm"
              disabled={busy}
              onClick={() => openCreate(hasCurrentFilters ? normalizedCurrent : {})}
              className="gap-1.5"
            >
              <Plus className="h-3.5 w-3.5" aria-hidden="true" />
              New custom filter
            </Button>
          </div>

          {filters.length === 0 ? (
            <div className="space-y-3 rounded-xl border border-dashed border-border p-6 text-center">
              <p className="text-sm font-medium text-foreground">No custom filters yet</p>
              <p className="text-xs text-muted-foreground">
                Save your favorite filter combinations (bugs, urgent items, flagged work, or custom queries) for one-click access.
              </p>
              <Button
                type="button"
                size="sm"
                onClick={() => openCreate(hasCurrentFilters ? normalizedCurrent : {})}
                className="gap-1.5"
              >
                <Plus className="h-3.5 w-3.5" aria-hidden="true" />
                Create custom filter
              </Button>
            </div>
          ) : (
            <ul className="divide-y divide-border/70 overflow-hidden rounded-xl border border-border/75 bg-background/40">
              {filters.map((filter) => {
                const chips = describeBoardFilters(filter.query_params, { sprints, labels });
                return (
                  <li
                    key={filter.id}
                    className="flex flex-col gap-2.5 p-3.5 sm:flex-row sm:items-center sm:justify-between"
                  >
                    <div className="min-w-0 flex-1 space-y-1.5">
                      <div className="flex items-center gap-1.5">
                        <Bookmark className="h-3.5 w-3.5 shrink-0 text-primary" aria-hidden="true" />
                        <span className="truncate text-sm font-semibold text-foreground">
                          {filter.name}
                        </span>
                      </div>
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
                          <span className="text-[11px] text-muted-foreground">No filter criteria</span>
                        )}
                      </div>
                    </div>

                    <div className="flex flex-wrap items-center gap-1 sm:shrink-0">
                      <Button
                        type="button"
                        size="xs"
                        variant="outline"
                        disabled={busy}
                        aria-label={`Apply filter ${filter.name}`}
                        onClick={() => {
                          onApplyFilter(filter);
                          onClose();
                        }}
                        className="gap-1"
                      >
                        <Play className="h-3 w-3" aria-hidden="true" />
                        Apply
                      </Button>
                      <Button
                        type="button"
                        size="xs"
                        variant="ghost"
                        disabled={busy}
                        aria-label={`Edit filter ${filter.name}`}
                        onClick={() => openEdit(filter)}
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
                        aria-label={`Delete filter ${filter.name}`}
                        onClick={() => void handleDelete(filter)}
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
        <form onSubmit={handleSubmit} className="space-y-4">
          <button
            type="button"
            onClick={() => setMode("list")}
            className="inline-flex items-center gap-1.5 text-xs font-medium text-muted-foreground hover:text-foreground"
          >
            <ArrowLeft className="h-3.5 w-3.5" aria-hidden="true" />
            Back to custom filters
          </button>

          <Input
            label="Filter name"
            placeholder="e.g. My urgent bugs, Flagged items, Sprint blockers"
            maxLength={80}
            value={draftName}
            onChange={(event) => setDraftName(event.target.value)}
            required
          />

          <div className="space-y-3 rounded-xl border border-border/75 bg-secondary/20 p-3.5">
            <div className="flex flex-wrap items-center justify-between gap-2">
              <h3 className="text-xs font-semibold uppercase tracking-wider text-foreground">
                Filter criteria
              </h3>
              <div className="flex flex-wrap items-center gap-1.5">
                {hasCurrentFilters && (
                  <Button
                    type="button"
                    size="xs"
                    variant="outline"
                    onClick={() => setDraftParams(normalizedCurrent)}
                  >
                    Use current filters
                  </Button>
                )}
                {Object.keys(normalizedDraft).length > 0 && (
                  <Button
                    type="button"
                    size="xs"
                    variant="ghost"
                    onClick={() => setDraftParams({})}
                  >
                    Clear
                  </Button>
                )}
              </div>
            </div>

            <div className="grid grid-cols-1 gap-3 sm:grid-cols-2">
              <label className="space-y-1 text-xs font-medium text-foreground">
                <span>Issue type</span>
                <SelectBox
                  fullWidth
                  aria-label="Custom filter issue type"
                  value={draftParams.type ?? ""}
                  onChange={(event) => setParam("type", event.target.value || undefined)}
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
                  aria-label="Custom filter priority"
                  value={draftParams.priority ?? ""}
                  onChange={(event) => setParam("priority", event.target.value || undefined)}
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
                  aria-label="Custom filter assignment"
                  value={draftParams.assignment ?? ""}
                  onChange={(event) => setParam("assignment", event.target.value || undefined)}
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
                  aria-label="Custom filter sprint"
                  value={draftParams.sprint ?? ""}
                  onChange={(event) => setParam("sprint", event.target.value || undefined)}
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
                aria-pressed={draftParams.updated === "recent"}
                onClick={() =>
                  setParam("updated", draftParams.updated === "recent" ? undefined : "recent")
                }
                className="rounded-md border border-input bg-card px-2.5 py-1 text-xs font-medium text-foreground hover:bg-accent aria-pressed:border-primary aria-pressed:bg-primary/10 aria-pressed:text-primary"
              >
                Recently updated (24h)
              </button>
              <button
                type="button"
                aria-pressed={draftParams.due === "overdue"}
                onClick={() =>
                  setParam("due", draftParams.due === "overdue" ? undefined : "overdue")
                }
                className="rounded-md border border-input bg-card px-2.5 py-1 text-xs font-medium text-foreground hover:bg-accent aria-pressed:border-primary aria-pressed:bg-primary/10 aria-pressed:text-primary"
              >
                Overdue only
              </button>
              <button
                type="button"
                aria-pressed={draftParams.flagged === "true"}
                onClick={() =>
                  setParam("flagged", draftParams.flagged === "true" ? undefined : "true")
                }
                className="rounded-md border border-input bg-card px-2.5 py-1 text-xs font-medium text-foreground hover:bg-accent aria-pressed:border-amber-500 aria-pressed:bg-amber-500/10 aria-pressed:text-amber-700 dark:aria-pressed:text-amber-300"
              >
                Flagged only
              </button>
            </div>

            {labels.length > 0 && (
              <div className="space-y-1.5">
                <span className="block text-xs font-medium text-foreground">Labels</span>
                <fieldset className="m-0 flex flex-wrap gap-1.5 border-0 p-0" aria-label="Custom filter labels">
                  {labels.map((label) => {
                    const selected = draftLabelIds.includes(label.id);
                    return (
                      <button
                        key={label.id}
                        type="button"
                        aria-pressed={selected}
                        onClick={() => toggleLabel(label.id)}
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
              value={draftParams.q ?? ""}
              onChange={(event) => setParam("q", event.target.value || undefined)}
            />
          </div>

          {Object.keys(normalizedDraft).length === 0 && (
            <p className="text-xs text-muted-foreground">
              Choose at least one filter criterion above to save this custom filter.
            </p>
          )}

          <div className="flex justify-end gap-2 border-t border-border/70 pt-3">
            <Button type="button" size="sm" variant="outline" disabled={busy} onClick={() => setMode("list")}>
              Cancel
            </Button>
            <Button type="submit" size="sm" isLoading={busy} disabled={!canSubmit}>
              {mode === "create" ? "Create filter" : "Save changes"}
            </Button>
          </div>
        </form>
      )}
    </Modal>
  );
}
