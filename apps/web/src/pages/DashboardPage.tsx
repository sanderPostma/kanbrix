import { lazy, Suspense, useMemo, useState } from "react";
import { useMutation, useQuery } from "@tanstack/react-query";
import { format } from "date-fns";
import {
  Activity,
  ArrowRight,
  ArrowUpRight,
  CalendarClock,
  CheckCircle2,
  Clock,
  FileText,
  Kanban,
  ListTodo,
  Plus,
  RefreshCw,
  SlidersHorizontal,
  UserCheck,
} from "lucide-react";
import { Link, useSearchParams } from "react-router-dom";
import { useAuth } from "../context/AuthContext";
import { useWorkspace } from "../context/WorkspaceContext";
import { api } from "../lib/api";
import { boardPath, sortProjectBoards } from "../lib/boardFilters";
import { cn, formatRelativeTime, getTypeBadge } from "../lib/utils";
import { issueAssigneeIds, issueAssignees } from "../components/issues/AssigneePicker";
import { IssueTypeIcon } from "../components/issues/IssueTypeIcon";
import type { Issue } from "../types";
import { Avatar } from "../components/ui/Avatar";
import { ActivityHeatmap, aggregateDailyCounts } from "../components/ui/ActivityHeatmap";
import { Button } from "../components/ui/Button";
import { SelectBox } from "../components/ui/SelectBox";
import { LabelBadge } from "../components/ui/LabelBadge";
import { ProjectEmptyState } from "../components/ui/ProjectEmptyState";
import { ProjectSpinner } from "../components/ui/ProjectSpinner";
import { DashboardSkeleton } from "../components/ui/Skeleton";
import { useDropdownDisclosure } from "../components/ui/useDropdownDisclosure";
import { ReleasesPanel } from "../components/ReleasesPanel";
import { ComponentsAndFormsPanel } from "../components/ComponentsAndFormsPanel";
import { useToast } from "../components/ui/Toast";
import { useCalendar } from "./PersonalSettings";

const WorkloadChart = lazy(() => import("../components/WorkloadChart"));
const Reports = lazy(() => import("../components/Reports"));

interface DashboardPageProps {
  onOpenCreateIssue: () => void;
  onSelectIssue: (issue: Issue) => void;
}

const panel = "min-w-0 overflow-hidden rounded-xl border border-border bg-card";
const panelHeader = "flex flex-wrap items-center justify-between gap-x-4 gap-y-2 border-b border-border/75 px-4 py-4 sm:px-5";
const panelTitle = "flex min-w-0 items-center gap-2 text-base font-semibold tracking-tight";
const issueRow = "flex min-h-16 w-full items-center justify-between gap-3 px-4 py-3 text-left transition-colors hover:bg-accent/60 focus-visible:outline-offset-[-3px] sm:px-5";
const panelEmpty = "px-4 py-8 text-sm text-muted-foreground sm:px-5";
const priorityTones: Record<string, string> = {
  urgent: "border-destructive/30 bg-destructive/10 text-destructive",
  high: "border-warning/30 bg-warning/10 text-warning",
};

const WIDGET_STORAGE_KEY = "kanbrix-dashboard-widgets";

type DashboardWidgetKey = "reports" | "workload" | "releases" | "components" | "activity";
type WidgetVisibility = Record<DashboardWidgetKey, boolean>;

const DEFAULT_WIDGETS: WidgetVisibility = {
  reports: true,
  workload: true,
  releases: true,
  components: true,
  activity: true,
};

const WIDGET_LABELS: Array<{ key: DashboardWidgetKey; label: string }> = [
  { key: "reports", label: "Reports & charts" },
  { key: "workload", label: "Team workload" },
  { key: "releases", label: "Releases" },
  { key: "components", label: "Components & intake forms" },
  { key: "activity", label: "Workspace activity" },
];

function loadWidgetVisibility(): WidgetVisibility {
  try {
    const raw = localStorage.getItem(WIDGET_STORAGE_KEY);
    if (!raw) return DEFAULT_WIDGETS;
    const parsed = JSON.parse(raw) as Partial<WidgetVisibility>;
    return { ...DEFAULT_WIDGETS, ...parsed };
  } catch {
    return DEFAULT_WIDGETS;
  }
}

export function DashboardPage({ onOpenCreateIssue, onSelectIssue }: DashboardPageProps) {
  const { currentWorkspace, currentProject } = useWorkspace();
  const { user } = useAuth();
  const [params, setParams] = useSearchParams();
  const projectId = currentProject?.id;
  const workspaceId = currentWorkspace?.id;
  const userId = user?.id;
  const boardId = params.get("board") ?? "";
  const [onlyMine, setOnlyMine] = useState(false);
  const [assignedFilter, setAssignedFilter] = useState<"all" | "urgent" | "active">("all");
  const [activityScope, setActivityScope] = useState<"all" | "mine">("all");
  const [customizeOpen, setCustomizeOpen] = useState(false);
  const customizeMenu = useDropdownDisclosure(customizeOpen, setCustomizeOpen);
  const [widgets, setWidgets] = useState<WidgetVisibility>(() => loadWidgetVisibility());
  const today = useCalendar().day();
  const { toast } = useToast();
  const openIssue = useMutation({ mutationFn: api.issues.get });

  const toggleWidget = (key: DashboardWidgetKey) => {
    setWidgets((prev) => {
      const next = { ...prev, [key]: !prev[key] };
      try {
        localStorage.setItem(WIDGET_STORAGE_KEY, JSON.stringify(next));
      } catch {
        // Ignore storage errors in restricted browsing sessions.
      }
      return next;
    });
  };

  const boardsQuery = useQuery({
    queryKey: ["project-boards", projectId],
    queryFn: () => api.projects.boards.list(projectId!),
    enabled: Boolean(projectId && api.projects?.boards?.list),
  });
  const boards = useMemo(() => sortProjectBoards(boardsQuery.data ?? []), [boardsQuery.data]);
  const activeBoard = useMemo(
    () => (boardId ? boards.find((b) => b.id === boardId) ?? null : null),
    [boards, boardId],
  );
  const selectedBoardId = boardId || undefined;

  const setSelectedBoard = (nextBoardId: string) => {
    const next = new URLSearchParams(params);
    if (nextBoardId) next.set("board", nextBoardId);
    else next.delete("board");
    setParams(next, { replace: true });
  };

  const issueQuery = useQuery({
    refetchOnMount: "always",
    queryKey: ["dashboard-issues", userId, projectId, selectedBoardId ?? "all"],
    enabled: !!projectId && !!userId,
    queryFn: async () => {
      if (selectedBoardId) {
        const boardIssues = await api.issues.list(projectId!, {
          board_id: selectedBoardId,
          limit: 101,
        });
        const assignedToMe = boardIssues.filter((item) =>
          issueAssigneeIds(item).includes(userId!),
        );
        const inProgress = boardIssues.filter((item) => {
          const cat = (item.status_category ?? "").toLowerCase();
          return cat === "active" || cat === "in_progress";
        }).length;
        const completed = boardIssues.filter(
          (item) => (item.status_category ?? "").toLowerCase() === "done",
        ).length;
        const workloadMap = new Map<
          string,
          { id: string | null; name: string; count: number; points: number; unestimated: number }
        >();
        for (const item of boardIssues) {
          if ((item.status_category ?? "").toLowerCase() === "done") continue;
          const assignees = issueAssignees(item);
          const targets =
            assignees.length > 0
              ? assignees.map((a) => ({ id: a.user_id, name: a.name }))
              : [{ id: null, name: "Unassigned" }];
          for (const target of targets) {
            const key = target.id ?? "__unassigned__";
            const row = workloadMap.get(key) ?? {
              id: target.id,
              name: target.name,
              count: 0,
              points: 0,
              unestimated: 0,
            };
            row.count += 1;
            if (typeof item.story_points === "number") row.points += item.story_points;
            else row.unestimated += 1;
            workloadMap.set(key, row);
          }
        }
        const workload = Array.from(workloadMap.values()).sort((a, b) => b.count - a.count);
        return {
          total: boardIssues.length,
          assigned: assignedToMe.length,
          in_progress: inProgress,
          completed,
          workload,
          assignedToMe: assignedToMe.slice(0, 20),
          boardIssues,
        };
      }
      const [counts, assignedToMe] = await Promise.all([
        api.issues.counts(projectId!),
        api.issues.list(projectId!, { assignee_id: userId, limit: 20 }),
      ]);
      return { ...counts, assignedToMe, boardIssues: undefined as Issue[] | undefined };
    },
  });

  const deadlineQuery = useQuery({
    refetchOnMount: "always",
    queryKey: ["dashboard-issues", "deadlines", userId, projectId, today, onlyMine],
    enabled: !!projectId && !!userId && !selectedBoardId,
    queryFn: () => api.issues.deadlines(projectId!, today, onlyMine),
  });

  const activityQuery = useQuery({
    queryKey: ["workspace-activity", userId, workspaceId],
    queryFn: () => api.workspaces.activity(workspaceId!),
    enabled: !!workspaceId && !!projectId,
  });

  const { total = 0, assigned = 0, in_progress: inProgress = 0, completed = 0, assignedToMe = [], boardIssues } =
    issueQuery.data ?? {};
  const completionPct = total ? Math.round((completed * 100) / total) : 0;
  const boardDeadlines = useMemo(() => {
    if (!selectedBoardId || !boardIssues) return null;
    const withDue = boardIssues
      .filter((item) => {
        if (!item.due_date) return false;
        if ((item.status_category ?? "").toLowerCase() === "done") return false;
        if (onlyMine && userId && !issueAssigneeIds(item).includes(userId)) return false;
        return true;
      })
      .sort((a, b) => (a.due_date ?? "").localeCompare(b.due_date ?? ""));
    const overdueCount = withDue.filter((item) => (item.due_date ?? "").slice(0, 10) < today).length;
    return {
      overdue_count: overdueCount,
      items: withDue.slice(0, 20).map((item) => ({
        id: item.id,
        identifier: item.identifier,
        title: item.title,
        due_date: item.due_date!,
      })),
    };
  }, [selectedBoardId, boardIssues, onlyMine, userId, today]);
  const { items: deadlines = [], overdue_count: overdueCount = 0 } =
    (selectedBoardId ? boardDeadlines : deadlineQuery.data) ?? {};
  const isRefreshing = issueQuery.isFetching || (!selectedBoardId && deadlineQuery.isFetching) || activityQuery.isFetching;

  const filteredAssigned = useMemo(() => {
    if (assignedFilter === "urgent") {
      return assignedToMe.filter((item) => {
        const p = item.priority.toLowerCase();
        return p === "urgent" || p === "high";
      });
    }
    if (assignedFilter === "active") {
      return assignedToMe.filter((item) => item.status_category === "Active");
    }
    return assignedToMe;
  }, [assignedToMe, assignedFilter]);

  const filteredActivity = useMemo(() => {
    const entries = activityQuery.data ?? [];
    if (activityScope === "mine" && user) {
      return entries.filter(
        (entry) => entry.actor_id === user.id || (user.name && entry.actor_name === user.name),
      );
    }
    return entries;
  }, [activityQuery.data, activityScope, user]);

  const activityCounts = useMemo(
    () => aggregateDailyCounts(filteredActivity.map((entry) => entry.created_at)),
    [filteredActivity],
  );

  const handleRefreshAll = () => {
    void Promise.all([
      issueQuery.refetch(),
      deadlineQuery.refetch(),
      activityQuery.refetch(),
    ]);
  };

  const boardParam = selectedBoardId ? `board=${encodeURIComponent(selectedBoardId)}` : "";
  const boardLink = (extra?: string) => {
    const query = [boardParam, extra].filter(Boolean).join("&");
    return query ? `/kanban?${query}` : "/kanban";
  };

  const metrics = [
    { label: "Total Issues", value: total, icon: Kanban, to: boardLink() },
    { label: "Assigned to You", value: assigned, icon: UserCheck, to: boardLink("assignment=mine") },
    { label: "In Progress", value: inProgress, icon: Clock, to: boardLink("q=status%3Aactive") },
    { label: "Completed", value: completed, icon: CheckCircle2, to: boardLink("q=status%3Adone") },
  ];

  return (
    <div className="project-dashboard mx-auto w-full min-w-0 max-w-[112rem] space-y-6">
      <header className="flex flex-wrap items-end justify-between gap-4 border-b border-border pb-5">
        <div className="min-w-0">
          {currentProject && currentWorkspace && (
            <p className="mb-1 break-words text-sm text-muted-foreground">{currentWorkspace.name}</p>
          )}
          <div className="flex flex-wrap items-center gap-2.5">
            <h1 className="page-heading text-foreground">
              {currentProject?.name ?? "Dashboard"}
            </h1>
            {activeBoard && (
              <span className="inline-flex items-center gap-1.5 rounded-full border border-primary/30 bg-primary/10 px-2.5 py-0.5 text-xs font-semibold text-primary">
                <Kanban className="h-3.5 w-3.5" aria-hidden="true" />
                {activeBoard.name}
              </span>
            )}
          </div>
        </div>
        {currentProject && (
          <div className="flex flex-wrap items-center gap-2">
            {boards.length > 0 && (
              <SelectBox
                aria-label="Dashboard board"
                value={boardId}
                onChange={(event) => setSelectedBoard(event.target.value)}
              >
                <option value="">All boards</option>
                {boards.map((board) => (
                  <option key={board.id} value={board.id}>
                    {board.name}{board.is_default ? " (default)" : ""}
                  </option>
                ))}
              </SelectBox>
            )}
            <Link
              to={activeBoard ? boardPath(activeBoard) : boardLink()}
              className="inline-flex h-9 items-center gap-2 rounded-[var(--button-radius)] border border-border bg-card px-3 text-sm font-medium transition-colors hover:bg-accent"
            >
              <Kanban className="h-4 w-4 text-muted-foreground" aria-hidden="true" />
              {activeBoard ? `Open ${activeBoard.name}` : "Open Board"}
            </Link>
            <Link
              to="/backlog"
              className="hidden h-9 items-center gap-1.5 rounded-[var(--button-radius)] border border-border bg-card px-3 text-sm font-medium transition-colors hover:bg-accent sm:inline-flex"
            >
              <ListTodo className="h-4 w-4 text-muted-foreground" aria-hidden="true" />
              Backlog
            </Link>
            <Link
              to="/docs"
              className="hidden h-9 items-center gap-1.5 rounded-[var(--button-radius)] border border-border bg-card px-3 text-sm font-medium transition-colors hover:bg-accent md:inline-flex"
            >
              <FileText className="h-4 w-4 text-muted-foreground" aria-hidden="true" />
              Docs
            </Link>
            <Button
              type="button"
              size="sm"
              variant="outline"
              aria-label="Refresh dashboard"
              title="Refresh dashboard"
              onClick={handleRefreshAll}
              disabled={isRefreshing}
              className="h-9 w-9 p-0"
            >
              <RefreshCw className={cn("h-4 w-4", isRefreshing && "animate-spin")} aria-hidden="true" />
            </Button>
            <div {...customizeMenu.container} className="relative">
              <Button
                {...customizeMenu.trigger}
                type="button"
                size="sm"
                variant={customizeOpen ? "secondary" : "outline"}
                onClick={() => setCustomizeOpen((open) => !open)}
                className="h-9 gap-1.5"
              >
                <SlidersHorizontal className="h-3.5 w-3.5" aria-hidden="true" />
                <span className="hidden sm:inline">Customize</span>
              </Button>
              {customizeOpen && (
                <div
                  {...customizeMenu.panel}
                  className="dropdown-surface absolute right-0 z-40 mt-2 w-60 space-y-1 p-2"
                >
                  <p className="px-2 py-1 text-[11px] font-semibold uppercase tracking-wider text-muted-foreground">
                    Dashboard widgets
                  </p>
                  {WIDGET_LABELS.map(({ key, label }) => (
                    <label
                      key={key}
                      className="flex cursor-pointer items-center justify-between gap-2 rounded-md px-2 py-1.5 text-xs font-medium text-foreground hover:bg-accent"
                    >
                      <span>{label}</span>
                      <input
                        type="checkbox"
                        checked={widgets[key]}
                        onChange={() => toggleWidget(key)}
                        className="h-4 w-4 accent-primary"
                      />
                    </label>
                  ))}
                </div>
              )}
            </div>
            <Button onClick={onOpenCreateIssue} size="sm" className="gap-2">
              <Plus className="h-4 w-4" aria-hidden="true" />
              {"New Issue"}
            </Button>
          </div>
        )}
      </header>

      {!currentProject && <ProjectEmptyState />}

      {projectId && (
        <>
          {issueQuery.isPending && <DashboardSkeleton />}
          {issueQuery.isError && (
            <div role="alert" className="rounded-xl border border-destructive/30 bg-destructive/5 p-4 text-sm">
              Could not load project issues.{" "}
              <button type="button" className="font-medium text-primary underline" onClick={() => void issueQuery.refetch()}>
                Retry
              </button>
            </div>
          )}
          {issueQuery.data && (
            <dl aria-label="Project overview" className="grid grid-cols-2 gap-3 sm:grid-cols-4">
              {metrics.map(({ label, value, icon: Icon, to }, index) => (
                <Link
                  to={to}
                  className="saas-card saas-card-interactive group block min-w-0 p-4 lg:px-5 focus-visible:outline-offset-2"
                  key={label}
                >
                  <dt className="flex items-center justify-between gap-2 text-xs font-medium text-muted-foreground sm:text-sm">
                    <span className="flex min-w-0 items-center gap-2.5">
                      <span className="grid h-7 w-7 shrink-0 place-items-center rounded-lg bg-primary/10 text-primary">
                        <Icon className="h-4 w-4" aria-hidden="true" />
                      </span>
                      <span className="truncate">{label}</span>
                    </span>
                    <ArrowUpRight className="h-3.5 w-3.5 shrink-0 text-muted-foreground/60 transition-transform group-hover:-translate-y-0.5 group-hover:translate-x-0.5 group-hover:text-primary" aria-hidden="true" />
                  </dt>
                  <dd className="mt-3 text-3xl font-semibold leading-none tracking-tight tabular-nums">{value}</dd>
                  {index === metrics.length - 1 && (
                    <dd className="mt-3 flex items-center gap-2">
                      <div
                        className="h-1.5 min-w-0 flex-1 overflow-hidden rounded-full bg-muted"
                        role="progressbar"
                        aria-label="Completion progress"
                        aria-valuenow={completionPct}
                        aria-valuemin={0}
                        aria-valuemax={100}
                      >
                        <div
                          className="h-full rounded-full bg-primary transition-[width] duration-300 ease-out"
                          style={{ width: `${completionPct}%` }}
                        />
                      </div>
                      <span className="text-xs font-semibold tabular-nums text-muted-foreground">{completionPct}%</span>
                    </dd>
                  )}
                </Link>
              ))}
            </dl>
          )}

          <div className="dashboard-columns grid gap-5">
            <section className={panel} aria-labelledby="dashboard-assigned">
              <div className={panelHeader}>
                <div className="flex flex-wrap items-center gap-3">
                  <h2 id="dashboard-assigned" className={panelTitle}>
                    <UserCheck className="h-4 w-4 shrink-0 text-primary" aria-hidden="true" />
                    {"Assigned to You"}
                  </h2>
                  {assignedToMe.length > 0 && (
                    <fieldset className="m-0 inline-flex rounded-lg border-0 bg-secondary/70 p-0.5 text-xs" aria-label="Filter assigned issues">
                      {([
                        { id: "all", label: "All" },
                        { id: "urgent", label: "High/Urgent" },
                        { id: "active", label: "Active" },
                      ] as const).map((tab) => (
                        <button
                          key={tab.id}
                          type="button"
                          aria-pressed={assignedFilter === tab.id}
                          onClick={() => setAssignedFilter(tab.id)}
                          className={cn(
                            "rounded-md px-2 py-0.5 font-medium transition-colors",
                            assignedFilter === tab.id
                              ? "bg-card text-foreground shadow-sm"
                              : "text-muted-foreground hover:text-foreground",
                          )}
                        >
                          {tab.label}
                        </button>
                      ))}
                    </fieldset>
                  )}
                </div>
                <Link to={boardLink("assignment=mine")} className="inline-flex items-center gap-1.5 text-sm font-medium text-primary hover:underline">
                  View board <ArrowRight className="h-3.5 w-3.5" aria-hidden="true" />
                </Link>
              </div>
              {filteredAssigned.length > 0 ? (
                <ul className="max-h-80 divide-y divide-border/75 overflow-y-auto">
                  {filteredAssigned.map(issue => {
                    const typeBadge = getTypeBadge(issue.type);
                    const due = issue.due_date?.slice(0, 10);
                    const isOverdue = Boolean(due && due < today && issue.status_category !== "Done");
                    return (
                      <li key={issue.id}>
                        <button type="button" onClick={() => onSelectIssue(issue)} className={issueRow}>
                          <span className="min-w-0">
                            <span className="block break-words text-sm font-medium">{issue.title}</span>
                            <span className="mt-1 flex flex-wrap items-center gap-x-2 gap-y-1 text-xs text-muted-foreground">
                              <span className="font-mono">{issue.identifier}</span>
                              {issue.status_name && (
                                <span className="rounded bg-secondary px-1.5 py-0.5 text-[11px] font-medium text-secondary-foreground">
                                  {issue.status_name}
                                </span>
                              )}
                              <span className="inline-flex items-center gap-1">
                                <IssueTypeIcon type={issue.type} className="h-3 w-3" />
                                <span>{typeBadge.label}</span>
                              </span>
                              {due && (
                                <span className={cn("tabular-nums", isOverdue && "font-medium text-destructive")}>
                                  Due {format(new Date(`${due}T12:00:00`), "MMM d")}
                                </span>
                              )}
                              {issue.labels?.map(label => <LabelBadge key={label.id} label={label} className="max-w-full break-all" />)}
                            </span>
                          </span>
                          <span className={`shrink-0 rounded-md border px-2 py-0.5 text-xs font-medium capitalize ${priorityTones[issue.priority.toLowerCase()] ?? "border-border bg-muted text-muted-foreground"}`}>
                            {issue.priority}
                          </span>
                        </button>
                      </li>
                    );
                  })}
                </ul>
              ) : issueQuery.isSuccess && (
                <p className={panelEmpty}>
                  {assignedToMe.length > 0
                    ? "No assigned issues match this filter."
                    : "No issues currently assigned to you."}
                </p>
              )}
            </section>

            <section className={panel} aria-labelledby="dashboard-deadlines">
              <div className={panelHeader}>
                <div>
                  <h2 id="dashboard-deadlines" className={panelTitle}>
                    <CalendarClock className="h-4 w-4 shrink-0 text-primary" aria-hidden="true" />
                    {activeBoard ? `${activeBoard.name} deadlines` : "Project deadlines"}
                  </h2>
                  <p className="mt-1 flex flex-wrap items-center gap-x-2 text-xs text-muted-foreground">
                    <span>Next 7 days</span>
                    {overdueCount > 0 && <span className="font-medium text-destructive">{overdueCount} overdue</span>}
                  </p>
                </div>
                <label className="inline-flex cursor-pointer items-center gap-2 text-xs font-medium text-muted-foreground">
                  <input type="checkbox" className="accent-primary" checked={onlyMine} onChange={e => setOnlyMine(e.target.checked)} />
                  Only my issues
                </label>
              </div>
              {(selectedBoardId ? issueQuery.isPending : deadlineQuery.isPending) && (
                <ProjectSpinner size="sm" message="Loading deadlines." className="p-4" />
              )}
              {!selectedBoardId && deadlineQuery.isError && (
                <p role="alert" className={panelEmpty}>
                  Could not load deadlines.{" "}
                  <button type="button" className="text-primary underline" onClick={() => void deadlineQuery.refetch()}>Retry</button>
                </p>
              )}
              {deadlines.length > 0 ? (
                <ul className="max-h-80 divide-y divide-border/75 overflow-y-auto">
                  {deadlines.map(issue => {
                    const date = issue.due_date!.slice(0, 10);
                    return <li key={issue.id}>
                      <button type="button"
                        onClick={() => openIssue.mutate(issue.id, {
                          onSuccess: selected => onSelectIssue(selected),
                          onError: () => toast("Could not open the issue.", "error"),
                        })}
                        disabled={openIssue.isPending && openIssue.variables === issue.id}
                        className={issueRow}>
                        <span className="min-w-0">
                          <span className="block break-words text-sm font-medium">{issue.title}</span>
                          <span className="mt-1 block font-mono text-xs text-muted-foreground">{issue.identifier}</span>
                        </span>
                        <span className="shrink-0 text-right text-xs">
                          <time dateTime={date} className="block font-medium tabular-nums">
                            {format(new Date(`${date}T12:00:00`), "MMM d")}
                          </time>
                          {date <= today && (
                            <span className={date < today ? "text-destructive" : "text-warning"}>
                              {date < today ? "Overdue" : "Today"}
                            </span>
                          )}
                        </span>
                      </button>
                    </li>
                  })}
                </ul>
              ) : (selectedBoardId ? issueQuery.isSuccess : deadlineQuery.isSuccess) && <p className={panelEmpty}>No open issues due in this period.</p>}
            </section>
          </div>

          {(widgets.reports || widgets.workload) && (
            <div className="dashboard-columns grid items-start gap-5">
              {widgets.reports && (
                <Suspense fallback={<ProjectSpinner size="sm" message="Loading reports." />}>
                  <Reports key={projectId} project={projectId} />
                </Suspense>
              )}
              {widgets.workload && (
                <Suspense fallback={<ProjectSpinner size="sm" message="Loading workload chart." />}>
                  {issueQuery.data && <WorkloadChart key={projectId} project={projectId} onSelectIssue={onSelectIssue} rows={issueQuery.data.workload} />}
                </Suspense>
              )}
            </div>
          )}

          {widgets.releases && <ReleasesPanel projectId={projectId} />}
          {widgets.components && <ComponentsAndFormsPanel projectId={projectId} workspaceId={workspaceId} />}
        </>
      )}

      {workspaceId && projectId && widgets.activity && (
        <section className={panel} aria-labelledby="dashboard-activity">
          <div className={panelHeader}>
            <h2 id="dashboard-activity" className={panelTitle}>
              <Activity className="h-4 w-4 shrink-0 text-primary" aria-hidden="true" />
              Workspace Activity
            </h2>
            <fieldset className="m-0 inline-flex rounded-lg border-0 bg-secondary/70 p-0.5 text-xs" aria-label="Filter workspace activity">
              {([
                { id: "all", label: "All" },
                { id: "mine", label: "My activity" },
              ] as const).map((tab) => (
                <button
                  key={tab.id}
                  type="button"
                  aria-pressed={activityScope === tab.id}
                  onClick={() => setActivityScope(tab.id)}
                  className={cn(
                    "rounded-md px-2 py-0.5 font-medium transition-colors",
                    activityScope === tab.id
                      ? "bg-card text-foreground shadow-sm"
                      : "text-muted-foreground hover:text-foreground",
                  )}
                >
                  {tab.label}
                </button>
              ))}
            </fieldset>
          </div>
          {filteredActivity.length > 0 && (
            <div className="border-b border-border/75 px-4 py-3.5 sm:px-5">
              <ActivityHeatmap counts={activityCounts} unitLabel="activities" />
            </div>
          )}
          <ul className="max-h-72 divide-y divide-border/75 overflow-y-auto">
            {filteredActivity.map(entry => {
              const clickableIssue = entry.entity_type === "issue" && Boolean(entry.entity_id);
              const content = (
                <>
                  <Avatar name={entry.actor_name || "System"} src={entry.actor_avatar_url} size="sm" className="shrink-0" />
                  <p className="min-w-0 flex-1 break-words">
                    <span className="font-medium">{entry.actor_name || "User"}</span>{" "}
                    <span className="text-muted-foreground">{entry.action}</span>{" "}
                    <span className={clickableIssue ? "font-medium text-primary" : undefined}>
                      {entry.metadata?.title || entry.entity_type}
                    </span>
                  </p>
                  <time dateTime={entry.created_at} className="shrink-0 text-xs text-muted-foreground">
                    {formatRelativeTime(entry.created_at)}
                  </time>
                </>
              );
              return (
                <li key={entry.id}>
                  {clickableIssue ? (
                    <button
                      type="button"
                      onClick={() =>
                        openIssue.mutate(entry.entity_id, {
                          onSuccess: (selected) => onSelectIssue(selected),
                          onError: () => toast("Could not open the issue.", "error"),
                        })
                      }
                      className="flex w-full items-center gap-3 px-4 py-3 text-left text-sm transition-colors hover:bg-accent/60 sm:px-5"
                    >
                      {content}
                    </button>
                  ) : (
                    <div className="flex items-center gap-3 px-4 py-3 text-sm sm:px-5">
                      {content}
                    </div>
                  )}
                </li>
              );
            })}
          </ul>
          {activityQuery.isPending && <ProjectSpinner size="sm" message="Loading activity." className="p-4" />}
          {activityQuery.isError && (
            <p role="alert" className={panelEmpty}>
              Could not load activity.{" "}
              <button type="button" className="text-primary underline" onClick={() => void activityQuery.refetch()}>Retry</button>
            </p>
          )}
          {activityQuery.isSuccess && filteredActivity.length === 0 && (
            <p className={panelEmpty}>
              {activityScope === "mine" ? "No recent activity from you." : "No recent activity recorded."}
            </p>
          )}
        </section>
      )}
    </div>
  );
}
