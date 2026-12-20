import { useMemo, useState } from "react";
import { SelectBox } from "../ui/SelectBox";
import type { Sprint, Issue } from "../../types";
import { Button } from "../ui/Button";
import { Input } from "../ui/Input";
import { Modal } from "../ui/Modal";
import { Avatar } from "../ui/Avatar";
import { api } from "../../lib/api";
import { useToast } from "../ui/Toast";
import { useWorkspace } from "../../context/WorkspaceContext";
import { useConfiguration } from "../../context/useConfiguration";
import { cn, formatDate, getPriorityColor } from "../../lib/utils";
import { IssueTypeBadge } from "../issues/IssueTypeIcon";
import {
  Calendar,
  CheckCircle2,
  ChevronDown,
  ChevronRight,
  Layers,
  Play,
  Plus,
  Search,
  Undo2,
  X,
} from "lucide-react";
import { LabelBadge } from "../ui/LabelBadge";

interface SprintPlanningProps {
  sprints: Sprint[];
  issues: Issue[];
  onIssueClick: (issue: Issue) => void;
  onRefresh: () => void;
  onOpenNewSprint: () => void;
  onOpenNewIssue: () => void;
}

export function SprintPlanning({
  sprints,
  issues,
  onIssueClick,
  onRefresh,
  onOpenNewSprint,
  onOpenNewIssue,
}: SprintPlanningProps) {
  const { toast } = useToast();
  const { currentWorkspace } = useWorkspace();
  const restrictions = useConfiguration().data?.configuration?.restrictions;
  const role = currentWorkspace?.role;
  const canManageSprints =
    !!role && role !== "Viewer" && (role === "Owner" || !restrictions?.[role]?.includes("manage_sprints"));
  const canEditIssues =
    !!role && role !== "Viewer" && (role === "Owner" || !restrictions?.[role]?.includes("edit_issues"));

  const [search, setSearch] = useState("");
  const [priorityFilter, setPriorityFilter] = useState("");
  const [collapsed, setCollapsed] = useState<Record<string, boolean>>({});
  const [completingSprint, setCompletingSprint] = useState<Sprint | null>(null);
  const [rolloverTarget, setRolloverTarget] = useState<"backlog" | "next_sprint" | "new_sprint">("backlog");
  const [targetSprintId, setTargetSprintId] = useState("");
  const [newSprintName, setNewSprintName] = useState("");
  const [completeBusy, setCompleteBusy] = useState(false);

  const toggleSection = (id: string) =>
    setCollapsed((prev) => ({ ...prev, [id]: !prev[id] }));

  const handleStartSprint = async (sprintId: string) => {
    try {
      await api.sprints.start(sprintId);
      toast("Sprint started!", "success");
      onRefresh();
    } catch (e: any) {
      toast(e.message || "Failed to start sprint", "error");
    }
  };

  const openCompleteModal = (sprint: Sprint) => {
    const firstPlanned = plannedSprints[0];
    setCompletingSprint(sprint);
    setRolloverTarget(firstPlanned ? "next_sprint" : "backlog");
    setTargetSprintId(firstPlanned?.id ?? "");
    setNewSprintName(`${sprint.name} (Next)`);
  };

  const handleConfirmCompleteSprint = async (e: React.FormEvent) => {
    e.preventDefault();
    if (!completingSprint || completeBusy) return;
    if (rolloverTarget === "new_sprint" && !newSprintName.trim()) {
      toast("Enter a name for the new sprint", "error");
      return;
    }
    setCompleteBusy(true);
    try {
      await api.sprints.complete(completingSprint.id, {
        move_incomplete_to: rolloverTarget,
        ...(rolloverTarget === "next_sprint" && targetSprintId ? { target_sprint_id: targetSprintId } : {}),
        ...(rolloverTarget === "new_sprint" ? { new_sprint_name: newSprintName.trim() } : {}),
      });
      const destMsg =
        rolloverTarget === "next_sprint"
          ? "unfinished items moved to the selected sprint."
          : rolloverTarget === "new_sprint"
            ? `unfinished items moved to "${newSprintName.trim()}".`
            : "unfinished items moved to backlog.";
      toast(`Sprint completed! ${destMsg}`, "success");
      setCompletingSprint(null);
      onRefresh();
    } catch (err: any) {
      toast(err.message || "Failed to complete sprint", "error");
    } finally {
      setCompleteBusy(false);
    }
  };

  const handleAssignToSprint = async (issueId: string, sprintId: string | null) => {
    try {
      await api.issues.update(issueId, { sprint_id: sprintId });
      toast("Issue updated", "success");
      onRefresh();
    } catch (e: any) {
      toast(e.message || "Failed to assign issue", "error");
    }
  };

  const activeSprints = useMemo(() => sprints.filter((s) => s.status === "active"), [sprints]);
  const plannedSprints = useMemo(
    () => sprints
      .filter((s) => s.status === "planned")
      .sort((a, b) =>
        (a.start_date ?? "9999").localeCompare(b.start_date ?? "9999") || a.created_at.localeCompare(b.created_at)),
    [sprints],
  );
  const assignableSprints = useMemo(
    () => sprints.filter((s) => s.status === "active" || s.status === "planned"),
    [sprints],
  );

  const filteredIssues = useMemo(() => {
    const q = search.trim().toLowerCase();
    return issues.filter((issue) => {
      if (priorityFilter && issue.priority.toLowerCase() !== priorityFilter.toLowerCase()) {
        return false;
      }
      if (!q) return true;
      return (
        issue.title.toLowerCase().includes(q)
        || issue.identifier.toLowerCase().includes(q)
        || (issue.assignee_name?.toLowerCase().includes(q) ?? false)
        || issue.labels?.some((l) => l.name.toLowerCase().includes(q))
      );
    });
  }, [issues, search, priorityFilter]);

  const bySprint = useMemo(() => {
    const map = new Map<string, Issue[]>();
    for (const issue of filteredIssues) {
      const key = issue.sprint_id ?? "";
      const group = map.get(key);
      if (group) group.push(issue);
      else map.set(key, [issue]);
    }
    return map;
  }, [filteredIssues]);

  const allBySprint = useMemo(() => {
    const map = new Map<string, Issue[]>();
    for (const issue of issues) {
      const key = issue.sprint_id ?? "";
      const group = map.get(key);
      if (group) group.push(issue);
      else map.set(key, [issue]);
    }
    return map;
  }, [issues]);

  const backlogIssues = bySprint.get("") ?? [];
  const backlogPoints = backlogIssues.reduce((sum, i) => sum + (i.story_points ?? 0), 0);
  const hasFilters = Boolean(search.trim() || priorityFilter);

  const renderIssueRow = (issue: Issue, mode: "active" | "planned" | "backlog") => {
    const priorityStyle = getPriorityColor(issue.priority);
    return (
      // biome-ignore lint/a11y/useSemanticElements: sprint row contains nested action button and sprint selector
      <div
        key={issue.id}
        role="button"
        tabIndex={0}
        onClick={() => onIssueClick(issue)}
        onKeyDown={(e) => {
          if (e.key === "Enter" || e.key === " ") {
            e.preventDefault();
            onIssueClick(issue);
          }
        }}
        className="motion-issue-row group flex flex-wrap items-center justify-between gap-3 rounded-xl border border-border/70 bg-background/60 px-3.5 py-2.5 text-xs transition-all hover:border-primary/45 hover:bg-accent/35 cursor-pointer"
      >
        <div className="min-w-0 flex-1 space-y-1">
          <div className="flex min-w-0 items-center gap-2">
            <IssueTypeBadge type={issue.type} className="shrink-0 py-0" />
            <span className="shrink-0 font-mono font-semibold text-primary">{issue.identifier}</span>
            <span className="min-w-0 truncate text-sm font-medium text-foreground group-hover:text-primary transition-colors">
              {issue.title}
            </span>
          </div>
          {!!issue.labels?.length && (
            <div className="flex flex-wrap items-center gap-1 pl-0.5">
              {issue.labels.slice(0, 4).map((label) => (
                <LabelBadge key={label.id} label={label} />
              ))}
              {issue.labels.length > 4 && (
                <span className="text-[11px] text-muted-foreground">+{issue.labels.length - 4}</span>
              )}
            </div>
          )}
        </div>

        <div className="flex shrink-0 flex-wrap items-center gap-2">
          {issue.story_points != null && (
            <span
              className="rounded-md bg-secondary px-1.5 py-0.5 font-mono text-[11px] font-semibold text-muted-foreground tabular-nums"
              title="Story points"
            >
              {issue.story_points} pt{issue.story_points === 1 ? "" : "s"}
            </span>
          )}
          <span className={cn("rounded-md border px-2 py-0.5 text-[11px] font-semibold uppercase tracking-wide", priorityStyle)}>
            {issue.priority}
          </span>
          <span className="rounded-md bg-muted px-2 py-0.5 text-[11px] font-medium text-muted-foreground">
            {issue.status_name}
          </span>

          {mode !== "backlog" && canEditIssues && (
            <Button
              type="button"
              size="xs"
              variant="ghost"
              onClick={(e) => {
                e.stopPropagation();
                void handleAssignToSprint(issue.id, null);
              }}
              className="gap-1 text-muted-foreground hover:text-destructive"
              title="Move to Backlog"
            >
              <Undo2 className="h-3 w-3" aria-hidden="true" />
              <span className="hidden sm:inline">Move to Backlog</span>
            </Button>
          )}

          {mode === "backlog" && assignableSprints.length > 0 && (
            // biome-ignore lint/a11y/noStaticElementInteractions: stops click and key events from triggering parent row open
            <div onClick={(e) => e.stopPropagation()} onKeyDown={(e) => e.stopPropagation()} className="w-44 max-w-full">
              <SelectBox
                fullWidth
                aria-label={`Move ${issue.title} to sprint`}
                disabled={!canEditIssues}
                onChange={(e) => {
                  const target = e.target.value || null;
                  void handleAssignToSprint(issue.id, target);
                }}
                value=""
              >
                <option value="" disabled>
                  Move to Sprint…
                </option>
                {assignableSprints.map((s) => (
                  <option key={s.id} value={s.id}>
                    {s.name} ({s.status})
                  </option>
                ))}
              </SelectBox>
            </div>
          )}

          {issue.assignee_name ? (
            <Avatar name={issue.assignee_name} src={issue.assignee_avatar_url} size="sm" />
          ) : (
            <span className="grid h-6 w-6 place-items-center rounded-full border border-dashed border-border text-[10px] text-muted-foreground/70" title="Unassigned">
              —
            </span>
          )}
        </div>
      </div>
    );
  };

  return (
    <div className="space-y-5">
      {/* Top Action Bar */}
      <div className="page-header">
        <div>
          <h1 className="page-heading">Sprint Planning &amp; Backlog</h1>
          <p className="mt-1 text-xs text-muted-foreground">
            Organize upcoming work into iteration cycles and manage your project backlog.
          </p>
        </div>
        <div className="flex flex-wrap items-center gap-2">
          <Button
            variant="outline"
            size="sm"
            onClick={onOpenNewSprint}
            disabled={!canManageSprints}
            title={!canManageSprints ? "You do not have permission to manage sprints" : undefined}
            className="gap-1.5"
          >
            <Plus className="h-3.5 w-3.5" aria-hidden="true" />
            <span>New Sprint</span>
          </Button>
          <Button
            size="sm"
            onClick={onOpenNewIssue}
            disabled={!canEditIssues}
            title={!canEditIssues ? "You do not have permission to create issues" : undefined}
            className="gap-1.5"
          >
            <Plus className="h-3.5 w-3.5" aria-hidden="true" />
            <span>New Issue</span>
          </Button>
        </div>
      </div>

      {/* Filter Bar */}
      <div className="flex flex-wrap items-center gap-2.5 rounded-xl border border-border/75 bg-card px-3.5 py-2.5 shadow-[var(--shadow-sm)]">
        <div className="relative min-w-[14rem] flex-1">
          <Search className="pointer-events-none absolute left-3 top-1/2 h-3.5 w-3.5 -translate-y-1/2 text-muted-foreground" aria-hidden="true" />
          <input
            type="search"
            value={search}
            onChange={(e) => setSearch(e.target.value)}
            placeholder="Filter backlog & sprints by key, title, assignee, or label…"
            aria-label="Filter backlog and sprints"
            className="w-full rounded-[var(--input-radius)] border border-input bg-card pl-8 pr-3 text-sm text-foreground placeholder:text-muted-foreground/75"
          />
        </div>
        <SelectBox
          aria-label="Filter by priority"
          value={priorityFilter}
          onChange={(e) => setPriorityFilter(e.target.value)}
        >
          <option value="">All priorities</option>
          <option value="Urgent">Urgent</option>
          <option value="High">High</option>
          <option value="Medium">Medium</option>
          <option value="Low">Low</option>
          <option value="Lowest">Lowest</option>
        </SelectBox>
        {hasFilters && (
          <Button
            type="button"
            size="sm"
            variant="ghost"
            onClick={() => {
              setSearch("");
              setPriorityFilter("");
            }}
            className="gap-1 text-muted-foreground"
          >
            <X className="h-3.5 w-3.5" aria-hidden="true" />
            Clear
          </Button>
        )}
      </div>

      {/* Active Sprint Sections */}
      {activeSprints.map((activeSprint) => {
        const sprintIssues = bySprint.get(activeSprint.id) ?? [];
        const allSprintIssues = allBySprint.get(activeSprint.id) ?? [];
        const doneCount = allSprintIssues.filter((i) => i.status_category.toLowerCase() === "done").length;
        const pct = allSprintIssues.length > 0 ? Math.round((doneCount * 100) / allSprintIssues.length) : 0;
        const sprintPoints = allSprintIssues.reduce((sum, i) => sum + (i.story_points ?? 0), 0);
        const isCollapsed = Boolean(collapsed[activeSprint.id]);

        return (
          <section
            key={activeSprint.id}
            className="rounded-2xl border border-l-4 border-primary/30 border-l-primary bg-card p-4 sm:p-5 space-y-3 shadow-[var(--shadow-sm)]"
          >
            <div className="flex flex-wrap items-center justify-between gap-3">
              <div className="flex min-w-0 flex-wrap items-center gap-2">
                <button
                  type="button"
                  onClick={() => toggleSection(activeSprint.id)}
                  aria-expanded={!isCollapsed}
                  className="grid h-7 w-7 place-items-center rounded-md text-muted-foreground hover:bg-secondary hover:text-foreground"
                  aria-label={isCollapsed ? `Expand ${activeSprint.name}` : `Collapse ${activeSprint.name}`}
                >
                  {isCollapsed ? <ChevronRight className="h-4 w-4" /> : <ChevronDown className="h-4 w-4" />}
                </button>
                <span className="flex h-2 w-2 rounded-full bg-emerald-500" aria-hidden="true" />
                <h3 className="text-sm font-bold text-foreground">{activeSprint.name}</h3>
                <span className="rounded-full bg-primary/15 px-2 py-0.5 text-[11px] font-semibold uppercase tracking-wider text-primary">
                  Active Sprint
                </span>
                <span className="rounded-full bg-muted px-2 py-0.5 text-xs font-semibold text-muted-foreground tabular-nums">
                  {allSprintIssues.length} {allSprintIssues.length === 1 ? "issue" : "issues"}
                </span>
                {sprintPoints > 0 && (
                  <span className="rounded-full bg-primary/10 px-2 py-0.5 text-xs font-semibold text-primary tabular-nums">
                    {sprintPoints} pts
                  </span>
                )}
                {(activeSprint.start_date || activeSprint.end_date) && (
                  <span className="inline-flex items-center gap-1 text-xs text-muted-foreground">
                    <Calendar className="h-3 w-3" aria-hidden="true" />
                    {activeSprint.start_date ? formatDate(activeSprint.start_date) : "—"}
                    {" → "}
                    {activeSprint.end_date ? formatDate(activeSprint.end_date) : "—"}
                  </span>
                )}
              </div>
              <Button
                size="sm"
                variant="outline"
                disabled={!canManageSprints}
                title={!canManageSprints ? "You do not have permission to manage sprints" : undefined}
                onClick={() => openCompleteModal(activeSprint)}
                className="gap-1.5 text-xs border-primary/40 hover:bg-primary/10 hover:border-primary/50"
              >
                <CheckCircle2 className="h-3.5 w-3.5 text-emerald-500" aria-hidden="true" />
                <span>Complete Sprint</span>
              </Button>
            </div>

            {activeSprint.goal && (
              <p className="pl-9 text-xs text-muted-foreground italic">Goal: “{activeSprint.goal}”</p>
            )}

            {allSprintIssues.length > 0 && (
              <div className="flex items-center gap-2.5 pl-9">
                <div className="h-1.5 flex-1 overflow-hidden rounded-full bg-muted">
                  <div
                    className="h-full rounded-full bg-emerald-500 transition-[width] duration-300"
                    style={{ width: `${pct}%` }}
                  />
                </div>
                <span className="text-xs font-medium text-muted-foreground tabular-nums">
                  {doneCount}/{allSprintIssues.length} done ({pct}%)
                </span>
              </div>
            )}

            {!isCollapsed && (
              <div className="space-y-1.5 pt-1">
                {sprintIssues.map((issue) => renderIssueRow(issue, "active"))}
                {sprintIssues.length === 0 && (
                  <div className="rounded-xl border border-dashed border-border/70 py-5 text-center text-xs text-muted-foreground">
                    {hasFilters
                      ? "No issues in this sprint match your current filter."
                      : "No issues in this active sprint yet. Move issues from the backlog below."}
                  </div>
                )}
              </div>
            )}
          </section>
        );
      })}

      {/* Planned Sprints */}
      {plannedSprints.map((sprint) => {
        const sprintIssues = bySprint.get(sprint.id) ?? [];
        const allSprintIssues = allBySprint.get(sprint.id) ?? [];
        const sprintPoints = allSprintIssues.reduce((sum, i) => sum + (i.story_points ?? 0), 0);
        const isCollapsed = Boolean(collapsed[sprint.id]);

        return (
          <section key={sprint.id} className="rounded-2xl border border-border/75 bg-card p-4 sm:p-5 space-y-3 shadow-[var(--shadow-sm)]">
            <div className="flex flex-wrap items-center justify-between gap-3">
              <div className="flex min-w-0 flex-wrap items-center gap-2">
                <button
                  type="button"
                  onClick={() => toggleSection(sprint.id)}
                  aria-expanded={!isCollapsed}
                  className="grid h-7 w-7 place-items-center rounded-md text-muted-foreground hover:bg-secondary hover:text-foreground"
                  aria-label={isCollapsed ? `Expand ${sprint.name}` : `Collapse ${sprint.name}`}
                >
                  {isCollapsed ? <ChevronRight className="h-4 w-4" /> : <ChevronDown className="h-4 w-4" />}
                </button>
                <Layers className="h-4 w-4 text-muted-foreground" aria-hidden="true" />
                <h3 className="text-sm font-semibold text-foreground">{sprint.name}</h3>
                <span className="rounded-full bg-muted px-2 py-0.5 text-xs font-semibold text-muted-foreground tabular-nums">
                  {allSprintIssues.length} {allSprintIssues.length === 1 ? "issue" : "issues"}
                </span>
                {sprintPoints > 0 && (
                  <span className="rounded-full bg-primary/10 px-2 py-0.5 text-xs font-semibold text-primary tabular-nums">
                    {sprintPoints} pts
                  </span>
                )}
                {(sprint.start_date || sprint.end_date) && (
                  <span className="inline-flex items-center gap-1 text-xs text-muted-foreground">
                    <Calendar className="h-3 w-3" aria-hidden="true" />
                    {sprint.start_date ? formatDate(sprint.start_date) : "—"}
                    {" → "}
                    {sprint.end_date ? formatDate(sprint.end_date) : "—"}
                  </span>
                )}
              </div>
              <Button
                size="sm"
                variant="outline"
                disabled={!canManageSprints}
                title={!canManageSprints ? "You do not have permission to manage sprints" : undefined}
                onClick={() => handleStartSprint(sprint.id)}
                className="gap-1.5 text-xs"
              >
                <Play className="h-3.5 w-3.5 text-primary" aria-hidden="true" />
                <span>Start Sprint</span>
              </Button>
            </div>

            {sprint.goal && (
              <p className="pl-9 text-xs text-muted-foreground italic">Goal: “{sprint.goal}”</p>
            )}

            {!isCollapsed && (
              <div className="space-y-1.5 pt-1">
                {sprintIssues.map((issue) => renderIssueRow(issue, "planned"))}
                {sprintIssues.length === 0 && (
                  <div className="rounded-xl border border-dashed border-border/70 py-5 text-center text-xs text-muted-foreground">
                    {hasFilters
                      ? "No issues in this sprint match your current filter."
                      : "No issues in this sprint. Move issues here from the backlog below."}
                  </div>
                )}
              </div>
            )}
          </section>
        );
      })}

      {/* Product Backlog Section */}
      <section className="rounded-2xl border border-border/75 bg-card p-4 sm:p-5 space-y-3 shadow-[var(--shadow-sm)]">
        <div className="flex flex-wrap items-center justify-between gap-2">
          <div className="flex items-center gap-2">
            <button
              type="button"
              onClick={() => toggleSection("__backlog__")}
              aria-expanded={!collapsed.__backlog__}
              className="grid h-7 w-7 place-items-center rounded-md text-muted-foreground hover:bg-secondary hover:text-foreground"
              aria-label={collapsed.__backlog__ ? "Expand Backlog" : "Collapse Backlog"}
            >
              {collapsed.__backlog__ ? <ChevronRight className="h-4 w-4" /> : <ChevronDown className="h-4 w-4" />}
            </button>
            <h3 className="text-sm font-semibold text-foreground">Backlog</h3>
            <span className="rounded-full bg-muted px-2 py-0.5 text-xs font-semibold text-muted-foreground tabular-nums">
              {backlogIssues.length} {backlogIssues.length === 1 ? "issue" : "issues"}
            </span>
            {backlogPoints > 0 && (
              <span className="rounded-full bg-primary/10 px-2 py-0.5 text-xs font-semibold text-primary tabular-nums">
                {backlogPoints} pts
              </span>
            )}
          </div>
        </div>

        {!collapsed.__backlog__ && (
          <div className="space-y-1.5">
            {backlogIssues.map((issue) => renderIssueRow(issue, "backlog"))}

            {backlogIssues.length === 0 && (
              <div className="flex flex-col items-center justify-center gap-2 rounded-xl border border-dashed border-border/70 py-8 text-center">
                <p className="text-sm font-medium text-foreground">
                  {hasFilters ? "No matching backlog issues" : "Your backlog is clear"}
                </p>
                <p className="text-xs text-muted-foreground">
                  {hasFilters
                    ? "Try clearing or adjusting your filter above."
                    : "Create an issue to plan your next sprint."}
                </p>
                {!hasFilters && canEditIssues && (
                  <Button type="button" size="sm" variant="outline" onClick={onOpenNewIssue} className="mt-1 gap-1.5">
                    <Plus className="h-3.5 w-3.5" aria-hidden="true" />
                    Create issue
                  </Button>
                )}
              </div>
            )}
          </div>
        )}
      </section>

      {completingSprint && (() => {
        const sprintIssues = allBySprint.get(completingSprint.id) ?? [];
        const completedCount = sprintIssues.filter((i) => i.status_category.toLowerCase() === "done").length;
        const incompleteCount = sprintIssues.length - completedCount;

        return (
          <Modal
            isOpen={Boolean(completingSprint)}
            onClose={() => !completeBusy && setCompletingSprint(null)}
            title={`Complete ${completingSprint.name}`}
            description={`${completedCount} completed · ${incompleteCount} unfinished`}
            maxWidth="md"
          >
            <form onSubmit={(e) => void handleConfirmCompleteSprint(e)} className="space-y-4">
              <p className="text-sm text-muted-foreground">
                {incompleteCount > 0
                  ? `Choose where to move ${incompleteCount} unfinished ${incompleteCount === 1 ? "issue" : "issues"}:`
                  : "All issues in this sprint are done! Confirm to close this sprint."}
              </p>

              {incompleteCount > 0 && (
                <fieldset className="space-y-2.5" disabled={completeBusy}>
                  <legend className="sr-only">Move unfinished issues to</legend>

                  <label className="flex cursor-pointer items-start gap-2.5 rounded-lg border border-border/75 bg-secondary/20 p-3 text-sm hover:border-primary/40">
                    <input
                      type="radio"
                      name="rolloverTarget"
                      value="backlog"
                      checked={rolloverTarget === "backlog"}
                      onChange={() => setRolloverTarget("backlog")}
                      className="mt-0.5 accent-primary"
                    />
                    <span>
                      <span className="block font-medium text-foreground">Backlog</span>
                      <span className="text-xs text-muted-foreground">Return incomplete issues to the project backlog.</span>
                    </span>
                  </label>

                  <label
                    className={`flex items-start gap-2.5 rounded-lg border border-border/75 bg-secondary/20 p-3 text-sm ${
                      plannedSprints.length === 0 ? "cursor-not-allowed opacity-60" : "cursor-pointer hover:border-primary/40"
                    }`}
                  >
                    <input
                      type="radio"
                      name="rolloverTarget"
                      value="next_sprint"
                      disabled={plannedSprints.length === 0}
                      checked={rolloverTarget === "next_sprint"}
                      onChange={() => {
                        setRolloverTarget("next_sprint");
                        if (!targetSprintId && plannedSprints[0]) setTargetSprintId(plannedSprints[0].id);
                      }}
                      className="mt-0.5 accent-primary"
                    />
                    <span className="min-w-0 flex-1 space-y-2">
                      <span className="block font-medium text-foreground">Next planned sprint</span>
                      {plannedSprints.length > 0 ? (
                        <SelectBox
                          fullWidth
                          aria-label="Target planned sprint"
                          value={targetSprintId}
                          disabled={rolloverTarget !== "next_sprint" || completeBusy}
                          onChange={(e) => setTargetSprintId(e.target.value)}
                        >
                          {plannedSprints.map((s) => (
                            <option key={s.id} value={s.id}>{s.name}</option>
                          ))}
                        </SelectBox>
                      ) : (
                        <span className="block text-xs text-muted-foreground">No planned sprints available.</span>
                      )}
                    </span>
                  </label>

                  <label className="flex cursor-pointer items-start gap-2.5 rounded-lg border border-border/75 bg-secondary/20 p-3 text-sm hover:border-primary/40">
                    <input
                      type="radio"
                      name="rolloverTarget"
                      value="new_sprint"
                      checked={rolloverTarget === "new_sprint"}
                      onChange={() => setRolloverTarget("new_sprint")}
                      className="mt-0.5 accent-primary"
                    />
                    <span className="min-w-0 flex-1 space-y-2">
                      <span className="block font-medium text-foreground">Create new sprint</span>
                      {rolloverTarget === "new_sprint" && (
                        <Input
                          label="New sprint name"
                          value={newSprintName}
                          onChange={(e) => setNewSprintName(e.target.value)}
                          placeholder="e.g. Sprint 14"
                          maxLength={80}
                          required
                        />
                      )}
                    </span>
                  </label>
                </fieldset>
              )}

              <div className="flex justify-end gap-2 pt-2">
                <Button type="button" variant="outline" size="sm" disabled={completeBusy} onClick={() => setCompletingSprint(null)}>
                  Cancel
                </Button>
                <Button type="submit" size="sm" isLoading={completeBusy}>
                  Complete sprint
                </Button>
              </div>
            </form>
          </Modal>
        );
      })()}
    </div>
  );
}
