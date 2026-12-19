import { ProjectEmptyState } from "../components/ui/ProjectEmptyState";
import { SelectBox } from "../components/ui/SelectBox";
import { useDropdownDisclosure } from "../components/ui/useDropdownDisclosure";
import { TransitionPromptModal } from "../components/issues/TransitionPromptModal";
import {useLiveBoard} from "../context/useLiveBoard";
import { useIssueForm } from "../context/useIssueForm";
import { useConfiguration } from "../context/useConfiguration";
import { useEffect, useMemo, useRef, useState } from "react";
import { Link, useLocation, useSearchParams } from "react-router-dom";
import { keepPreviousData, useQueries, useQuery, useQueryClient } from "@tanstack/react-query";
import { useCalendar } from "./PersonalSettings";
import { useAuth } from "../context/AuthContext";
import { useWorkspace } from "../context/WorkspaceContext";
import { api } from "../lib/api";
import type { Issue, ProjectBoard } from "../types";
import { KanbanBoard } from "../components/kanban/KanbanBoard";
import { buildStandupParticipants, StandupBar } from "../components/kanban/StandupBar";
import { BoardSummary } from "../components/kanban/BoardSummary";
import { BoardSwitcher } from "../components/kanban/BoardSwitcher";
import { IssueList } from "../components/kanban/IssueList";
import { TimelineView } from "../components/kanban/TimelineView";
import { CalendarView } from "../components/kanban/CalendarView";
import { useKanbanPreferences } from "../components/kanban/useKanbanPreferences";
import { FilterBar } from "../components/issues/FilterBar";
import { ManageFiltersModal } from "../components/issues/ManageFiltersModal";
import { ReleasesPanel } from "../components/ReleasesPanel";
import { ReleaseBoardModal } from "../components/kanban/ReleaseBoardModal";
import { MemberAvatarFilter } from "../components/issues/MemberAvatarFilter";
import { issueAssigneeIds } from "../components/issues/AssigneePicker";
import { Button } from "../components/ui/Button";
import { Avatar } from "../components/ui/Avatar";
import { BoardSkeleton } from "../components/ui/Skeleton";
import { useToast } from "../components/ui/Toast";
import { Plus, Kanban as KanbanIcon, List, ListTree, LayoutDashboard, Bookmark, X, BarChart3, FileText, CheckSquare, Archive, Calendar, CalendarRange, Download, Rows3, SlidersHorizontal, Users, Share2, Star, Save, RotateCcw, Rocket } from "lucide-react";
import { editBoardColumn } from "../lib/publishProjectWorkflow";
import { matchesIssueQuery, parseIssueQuery, removeQueryToken } from "../lib/queryFilter";
import { downloadExport, issuesToCsv, issuesToJson } from "../lib/issueExport";
import { copyTextToClipboard } from "../lib/utils";
import {
  BOARD_FILTER_KEYS,
  applyBoardToSearchParams,
  areFilterParamsEqual,
  extractBoardFilterParams,
  extractUrlFilterParams,
  sortProjectBoards,
  ACTIVE_SPRINT,
} from "../lib/boardFilters";

interface KanbanPageProps {
  onIssueClick: (issue: Issue) => void;
  onAddIssueToStatus: (statusId?: string) => void;
  onIssueCreated: () => void;
}

const filterKeys: readonly string[] = BOARD_FILTER_KEYS;
const pageSize = 50;

export function KanbanPage({ onIssueClick, onAddIssueToStatus, onIssueCreated }: KanbanPageProps) {
  const { currentProject, currentWorkspace } = useWorkspace();
  const { user } = useAuth();
  const location = useLocation();
  const [params, setParams] = useSearchParams();
  const search = params.get("q") ?? "";
  const priority = params.get("priority") ?? undefined;
  const type = params.get("type") ?? undefined;
  const assignment = params.get("assignment") ?? "";
  const assigneesParam = params.get("assignees");
  const selectedAssignees = assigneesParam ? assigneesParam.split(",").filter(id => id.trim()) : [];
  const includeUnassigned = assignment === "unassigned";
  const recentlyUpdated = params.get("updated") === "recent";
  const overdue = params.get("due") === "overdue";
  const flaggedOnly = params.get("flagged") === "true";
  const labelFilter = params.get("label") ?? undefined;
  const labelIdsParam = params.get("labels");
  const projectId = currentProject?.id;
  const sprintId = params.get("sprint") ?? "";
  const releaseId = params.get("release") ?? "";
  const { narrowScreen, density, toggleDensity, promptOnDone, togglePromptOnDone } =
    useKanbanPreferences();
  const selectedView = params.get("view");
  const view =
    selectedView === "board" || selectedView === "list" || selectedView === "timeline" || selectedView === "calendar" || selectedView === "summary" || selectedView === "releases"
      ? selectedView
      : narrowScreen
        ? "list"
        : "board";
  const group = params.get("group");
  const groupBy = group === "assignee" || group === "priority" || group === "type" ? group : "none";
  const useSwimlanes = view === "board" && groupBy !== "none";
  const [movingIssueIds, setMovingIssueIds] = useState<Set<string>>(new Set());
  const [columnBusy, setColumnBusy] = useState(false);
  const [bulkMode, setBulkMode] = useState(false);
  const [selectedIssueIds, setSelectedIssueIds] = useState<Set<string>>(new Set());
  const [standupMode, setStandupMode] = useState(false);
  const [standupAssigneeId, setStandupAssigneeId] = useState<string | null>(null);
  const [displayOpen, setDisplayOpen] = useState(false);
  const displayMenu = useDropdownDisclosure(displayOpen, setDisplayOpen);
  const [presenceOpen, setPresenceOpen] = useState(false);
  const presenceMenu = useDropdownDisclosure(presenceOpen, setPresenceOpen);
  const [pendingTransition, setPendingTransition] = useState<{
    issue: Issue;
    statusId: string;
    statusName: string;
  } | null>(null);
  const [transitionBusy, setTransitionBusy] = useState(false);
  const [bulkBusy, setBulkBusy] = useState(false);
  const [savingBoardFilters, setSavingBoardFilters] = useState(false);
  const [saveFilterOpen, setSaveFilterOpen] = useState(false);
  const [saveFilterName, setSaveFilterName] = useState("");
  const [savingQuickFilter, setSavingQuickFilter] = useState(false);
  const [manageFiltersOpen, setManageFiltersOpen] = useState(false);
  const [releaseModalOpen, setReleaseModalOpen] = useState(false);
  const client = useQueryClient();
  const { toast } = useToast();
  const parsedQuery = useMemo(() => parseIssueQuery(search), [search]);
  const savedFilters = useQuery({
    queryKey: ["saved-filters", projectId],
    queryFn: () => api.projects.filters.list(projectId!),
    enabled: !!projectId,
  });
  const boardsQuery = useQuery({
    queryKey: ["project-boards", projectId],
    queryFn: () => api.projects.boards.list(projectId!),
    enabled: !!projectId,
  });
  const sprints = useQuery({
    queryKey: ["project-sprints", projectId],
    queryFn: () => api.sprints.list(projectId!),
    enabled: !!projectId,
  });
  const runningSprints = sprints.data?.filter(sprint => sprint.status === "active") ?? [];
  const activeSprintLabel = runningSprints.length === 1
    ? `Active sprint: ${runningSprints[0].name}`
    : runningSprints.length > 1 ? `Active sprints (${runningSprints.length})` : "Active sprint";
  const slaSummaryQuery = useQuery({
    queryKey: ["project-sla-summary", projectId],
    queryFn: () => api.projects.sla.summary(projectId!),
    enabled: !!projectId,
    staleTime: 30_000,
  });
  const slaByIssueId = useMemo(() => {
    const map = new Map<string, { remaining_minutes: number; state: "on_track" | "at_risk" | "breached" }>();
    for (const item of slaSummaryQuery.data?.items ?? []) {
      map.set(item.issue_id, { remaining_minutes: item.remaining_minutes, state: item.state });
    }
    return map;
  }, [slaSummaryQuery.data]);
  const releases = useQuery({
    queryKey: ["project-releases", projectId],
    queryFn: () => api.releases.list(projectId!),
    enabled: Boolean(projectId && api.releases?.list),
  });
  const workspaceMembers = useQuery({
    queryKey: ["workspace-members", currentWorkspace?.id],
    queryFn: () => api.workspaces.members(currentWorkspace!.id),
    enabled: bulkMode && !!currentWorkspace?.id,
  });
  const rawPresenceUsers = useLiveBoard(projectId, user?.id) ?? [];
  const presenceUsers = useMemo(() => {
    const byId = new Map<string, (typeof rawPresenceUsers)[number]>();
    for (const u of rawPresenceUsers) {
      byId.set(u.id, u);
    }
    return Array.from(byId.values()).sort((a, b) => {
      if (a.id === user?.id) return -1;
      if (b.id === user?.id) return 1;
      return a.name.localeCompare(b.name);
    });
  }, [rawPresenceUsers, user?.id]);
  const workflow = useQuery({
    queryKey: ["project-workflow", projectId],
    queryFn: () => api.projects.get(projectId!),
    enabled: !!projectId,
  });
  const today = useCalendar().day();
  const cfg=useIssueForm();
  const orgConfiguration = useConfiguration().data?.configuration;
  const permissions = orgConfiguration?.restrictions;
  const fieldId = params.get("field") ?? "";
  const fieldValue = params.get("value") ?? "";
  const hasFilters = filterKeys.some(key => Boolean(params.get(key)));
  const role = currentWorkspace?.role;
  const canEdit = !!role && role !== "Viewer" && (role === "Owner" || !permissions?.[role]?.includes("edit_issues"));
  const canManageWorkflow = role === "Owner";
  const canManageBoards = role === "Owner" || role === "Admin";
  const boards = useMemo(() => sortProjectBoards(boardsQuery.data ?? []), [boardsQuery.data]);
  const boardParam = params.get("board");
  const activeBoard =
    boards.find((board) => board.id === boardParam) ??
    boards.find((board) => board.is_default) ??
    boards[0] ??
    null;
  const urlFilterParams = useMemo(() => extractUrlFilterParams(params), [params]);
  const activeBoardFilters = useMemo(() => extractBoardFilterParams(activeBoard), [activeBoard]);
  const boardFiltersModified = Boolean(
    activeBoard &&
    boardParam === activeBoard.id &&
    !areFilterParamsEqual(urlFilterParams, activeBoardFilters),
  );

  useEffect(() => {
    if (location.pathname !== "/kanban" || window.location.pathname !== "/kanban") return;
    if (!activeBoard || activeBoard.project_id !== projectId || boardsQuery.isFetching) return;
    if (boardParam === activeBoard.id) return;
    setParams((prev) => {
      // Preserve explicit deep-link filter params (e.g. from Dashboard cards) when no board was specified yet.
      const prevHasFilters = filterKeys.some((key) => Boolean(prev.get(key)));
      if (!prev.get("board") && prevHasFilters) {
        const next = new URLSearchParams(prev);
        next.set("board", activeBoard.id);
        return next;
      }
      return applyBoardToSearchParams(activeBoard, prev);
    }, { replace: true });
  }, [activeBoard, boardParam, boardsQuery.isFetching, location.pathname, projectId, setParams]);

  async function refreshWorkflowQueries() {
    await Promise.all([
      client.invalidateQueries({ queryKey: ["project-workflow", projectId] }),
      client.invalidateQueries({ queryKey: ["board-issues", user?.id, projectId] }),
      client.invalidateQueries({ queryKey: ["workflow-settings"] }),
    ]);
  }

  async function handleEditColumn(statusId: string, patch: { name: string; category: string }) {
    if (!projectId || role !== "Owner") return;
    setColumnBusy(true);
    try {
      await editBoardColumn(projectId, statusId, patch);
      await refreshWorkflowQueries();
      toast("Column updated", "success");
    } catch (error) {
      toast(error instanceof Error ? error.message : "Could not update column", "error");
      throw error;
    } finally {
      setColumnBusy(false);
    }
  }

  // Parse label_ids from URL parameter (comma-separated)
  const urlLabelIds = labelIdsParam ? labelIdsParam.split(',').filter(id => id.trim()) : [];
  const allActiveLabelIds = labelFilter ? [labelFilter, ...urlLabelIds.filter(id => id !== labelFilter)] : urlLabelIds;

  const needsClientAssigneeFilter =
    selectedAssignees.length > 1 || (selectedAssignees.length > 0 && includeUnassigned);

  const [debouncedFreeText, setDebouncedFreeText] = useState(parsedQuery.freeText);
  useEffect(() => {
    if (!parsedQuery.freeText) {
      setDebouncedFreeText("");
      return;
    }
    const timer = window.setTimeout(() => {
      setDebouncedFreeText(parsedQuery.freeText);
    }, 180);
    return () => window.clearTimeout(timer);
  }, [parsedQuery.freeText]);

  const filters = {
    board_id: activeBoard?.id,
    recently_updated: recentlyUpdated || undefined,
    field_id: fieldId || undefined,
    field_value: fieldValue || undefined,
    search: debouncedFreeText || undefined,
    priority,
    type,
    assignee_id: !needsClientAssigneeFilter
      ? (selectedAssignees.length === 1 ? selectedAssignees[0] : assignment === "mine" ? user?.id : undefined)
      : undefined,
    unassigned: !needsClientAssigneeFilter && includeUnassigned,
    due_before: overdue ? `${today}T00:00:00Z` : undefined,
    flagged: flaggedOnly ? true : undefined,
    label_id: labelFilter,
    label_ids: allActiveLabelIds.length > 0 ? allActiveLabelIds : undefined,
    active_sprint: sprintId === ACTIVE_SPRINT || undefined,
    sprint_id: sprints.data?.some(sprint => sprint.id === sprintId) ? sprintId : undefined,
  };
  const [extraPages, setExtraPages] = useState<Record<string, number>>({});
  const statuses = workflow.data?.statuses ?? [];
  const pageKey = (id: string) => JSON.stringify([projectId, filters, id]);
  const pages = statuses.flatMap(status => Array.from(
    { length: 1 + (extraPages[pageKey(status.id)] ?? 0) }, (_, page) => ({ statusId: status.id, page })
  ));
  const boardReady = !boardsQuery.isPending || boards.length > 0 || boardsQuery.isError;
  const queries = useQueries({ queries: pages.map(({ statusId, page }) => ({
    enabled: Boolean(projectId) && boardReady,
    refetchOnMount: "always" as const,
    placeholderData: keepPreviousData,
    queryKey: ["board-issues", user?.id, projectId, statusId, filters, page],
    queryFn: () => api.issues.list(projectId!, { ...filters, status_id: statusId, limit: pageSize + 1, offset: page * pageSize }),
  })) });
  const queryDataList = queries.map(q => q.data);
  const prevQueryDataRef = useRef(queryDataList);
  if (
    prevQueryDataRef.current.length !== queryDataList.length ||
    prevQueryDataRef.current.some((data, index) => data !== queryDataList[index])
  ) {
    prevQueryDataRef.current = queryDataList;
  }
  const stableQueryData = prevQueryDataRef.current;

  const issues = useMemo(() => {
    const rawIssues = Array.from(
      new Map(stableQueryData.flatMap(data => (data ?? []).slice(0, pageSize)).map(i => [i.id, i])).values(),
    );
    const assigneeFiltered = needsClientAssigneeFilter
      ? rawIssues.filter((issue) => {
          const ids = issueAssigneeIds(issue);
          if (ids.length === 0) return includeUnassigned;
          const activeIds = (assigneesParam ?? "").split(",").filter(Boolean);
          return ids.some((id) => activeIds.includes(id));
        })
      : rawIssues;
    const releaseFiltered = releaseId
      ? assigneeFiltered.filter((issue) =>
          releaseId === "unreleased" ? !issue.release_id : issue.release_id === releaseId,
        )
      : assigneeFiltered;
    if (!parsedQuery.hasStructuredTokens) return releaseFiltered;
    return releaseFiltered.filter((issue) =>
      matchesIssueQuery(issue, parsedQuery, { currentUserId: user?.id }),
    );
  }, [stableQueryData, needsClientAssigneeFilter, assigneesParam, includeUnassigned, releaseId, parsedQuery, user?.id]);

  const unreleasedDoneIssues = useMemo(
    () =>
      issues.filter(
        (issue) =>
          !issue.release_id &&
          (issue.status_category.toLowerCase() === "done" ||
            issue.status_name.toLowerCase() === "done"),
      ),
    [issues],
  );
  const nextPositions = new Map<string, number>();
  const loadingMore = new Set<string>();
  pages.forEach(({ statusId, page }, index) => {
    const query = queries[index];
    if (page > 0 && query.isFetching && !query.data) loadingMore.add(statusId);
    if (!query.data) return;
    const next = query.data[pageSize];
    if (next) nextPositions.set(statusId, next.position);
    else nextPositions.delete(statusId);
  });
  const initialQueries = queries.filter((_, index) => pages[index].page === 0);
  const hasPageError = queries.some((query, index) => pages[index].page > 0 && query.isError && !query.data);
  const refresh = () => queries.forEach(q => { void q.refetch(); });

  function loadMore(statusId: string) {
    const key = pageKey(statusId);
    const latest = queries[pages.findIndex(page => page.statusId === statusId && page.page === (extraPages[key] ?? 0))];
    if (latest?.isFetching && !latest.data) return;
    if (latest?.isError && !latest.data) {
      void latest.refetch();
      return;
    }
    setExtraPages(previous => ({ ...previous, [key]: (previous[key] ?? 0) + 1 }));
  }

  async function commitIssueMove(
    issue: Issue,
    statusId: string,
    extra?: { resolution?: string; comment?: string },
  ) {
    const previousStatusId = issue.status_id;
    setMovingIssueIds(previous => new Set(previous).add(issue.id));
    try {
      await api.issues.update(issue.id, {
        status_id: statusId,
        ...(extra?.resolution ? { resolution: extra.resolution } : {}),
      });
      if (extra?.comment) {
        await api.comments.create(issue.id, { body: extra.comment });
      }
      await client.invalidateQueries({ queryKey: ["board-issues", user?.id, projectId] });
      toast(
        `${issue.identifier} moved to ${statuses.find(status => status.id === statusId)?.name ?? "the selected status"}`,
        "success",
        {
          actionLabel: "Undo",
          onAction: () => {
            void api.issues
              .update(issue.id, { status_id: previousStatusId })
              .then(() => client.invalidateQueries({ queryKey: ["board-issues", user?.id, projectId] }))
              .catch(() => toast("Could not undo move.", "error"));
          },
        },
      );
    } catch (error) {
      toast(error instanceof Error ? error.message : "Could not move issue.", "error");
    } finally {
      setMovingIssueIds(previous => {
        const next = new Set(previous);
        next.delete(issue.id);
        return next;
      });
    }
  }

  async function moveIssue(issue: Issue, statusId: string) {
    if (!statusId || statusId === issue.status_id || movingIssueIds.has(issue.id)) return;
    const targetStatus = statuses.find(status => status.id === statusId);
    const isDoneTarget =
      targetStatus &&
      (targetStatus.category.toLowerCase() === "done" || targetStatus.name.toLowerCase() === "done");
    if (promptOnDone && isDoneTarget && !issue.resolution) {
      setPendingTransition({ issue, statusId, statusName: targetStatus.name });
      return;
    }
    await commitIssueMove(issue, statusId);
  }

  const updateFilter = (key: string, value?: string) => {
    const next = new URLSearchParams(params);
    if (value) next.set(key, value);
    else next.delete(key);
    setParams(next, { replace: true });
  };

  async function handleCreateSavedFilter(event: React.FormEvent) {
    event.preventDefault();
    const name = saveFilterName.trim();
    if (!projectId || !name || savingQuickFilter || Object.keys(urlFilterParams).length === 0) return;
    setSavingQuickFilter(true);
    try {
      await api.projects.filters.create(projectId, {
        name,
        query_params: urlFilterParams,
      });
      await client.invalidateQueries({ queryKey: ["saved-filters", projectId] });
      setSaveFilterName("");
      setSaveFilterOpen(false);
      toast(`Saved filter "${name}"`, "success");
    } catch (error) {
      toast(error instanceof Error ? error.message : "Could not save filter.", "error");
    } finally {
      setSavingQuickFilter(false);
    }
  }

  function clearFilters() {
    const next = new URLSearchParams(params);
    filterKeys.forEach(key => { next.delete(key); });
    return next;
  }

  function resetToBoardFilters() {
    if (!activeBoard) return;
    setParams(applyBoardToSearchParams(activeBoard, params), { replace: true });
  }

  function selectBoard(board: ProjectBoard) {
    setParams(applyBoardToSearchParams(board, params), { replace: true });
  }

  async function saveCurrentFiltersToActiveBoard() {
    if (!projectId || !activeBoard || !canManageBoards || savingBoardFilters) return;
    setSavingBoardFilters(true);
    try {
      const updated = await api.projects.boards.update(projectId, activeBoard.id, {
        filter_params: urlFilterParams,
      });
      client.setQueryData<ProjectBoard[]>(["project-boards", projectId], (prev = []) =>
        sortProjectBoards(prev.map((b) => (b.id === updated.id ? updated : b))),
      );
      void client.invalidateQueries({ queryKey: ["project-boards", projectId] });
      toast(`Saved filters to "${updated.name}"`, "success");
    } catch (error) {
      toast(error instanceof Error ? error.message : "Could not save board filters", "error");
    } finally {
      setSavingBoardFilters(false);
    }
  }

  const handleSelectedLabelsChange = (labelIds: string[]) => {
    const next = new URLSearchParams(params);
    if (labelIds.length > 0) {
      next.set("labels", labelIds.join(','));
      if (labelFilter) next.delete("label");
    } else {
      next.delete("labels");
      if (labelFilter) next.delete("label");
    }
    setParams(next, { replace: true });
  };

  const toggleAssignee = (userId: string) => {
    const next = new URLSearchParams(params);
    if (next.get("assignment") === "mine") next.delete("assignment");
    const updated = selectedAssignees.includes(userId)
      ? selectedAssignees.filter((id) => id !== userId)
      : [...selectedAssignees, userId];
    if (updated.length > 0) next.set("assignees", updated.join(","));
    else next.delete("assignees");
    setParams(next, { replace: true });
  };

  const toggleUnassigned = () => {
    updateFilter("assignment", includeUnassigned ? undefined : "unassigned");
  };

  const toggleSelectIssue = (issueId: string) => {
    setSelectedIssueIds((prev) => {
      const next = new Set(prev);
      if (next.has(issueId)) next.delete(issueId);
      else next.add(issueId);
      return next;
    });
  };

  async function runBulkAction(patch: {
    status_id?: string;
    priority?: string;
    assignee_id?: string | null;
    board_id?: string | null;
    archive?: boolean;
  }, label: string) {
    if (!projectId || selectedIssueIds.size === 0 || bulkBusy) return;
    setBulkBusy(true);
    try {
      const res = await api.issues.bulkUpdate(projectId, {
        issue_ids: Array.from(selectedIssueIds),
        ...patch,
      });
      await client.invalidateQueries({ queryKey: ["board-issues", user?.id, projectId] });
      toast(`${label} (${res.updated_count ?? selectedIssueIds.size} updated)`, "success");
      setSelectedIssueIds(new Set());
    } catch (error) {
      toast(error instanceof Error ? error.message : "Bulk update failed.", "error");
    } finally {
      setBulkBusy(false);
    }
  }

  useEffect(() => {
    const viewByKey: Record<string, string> = {
      "1": "board",
      "2": "list",
      "3": "timeline",
      "4": "calendar",
      "5": "summary",
    };
    const onKeyDown = (event: KeyboardEvent) => {
      if (
        event.defaultPrevented ||
        event.ctrlKey ||
        event.metaKey ||
        event.altKey ||
        document.querySelector("dialog[open]")
      ) {
        return;
      }
      const target = event.target as HTMLElement | null;
      if (target && (target.closest("input,textarea,select,[contenteditable=true]") || target.isContentEditable)) {
        return;
      }
      const nextView = viewByKey[event.key];
      if (nextView) {
        event.preventDefault();
        const next = new URLSearchParams(params);
        next.set("view", nextView);
        setParams(next, { replace: true });
      }
    };
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, [params, setParams]);

  if (!currentProject) return <ProjectEmptyState/>;

  return (
    <div className="mx-auto flex min-h-full w-full min-w-0 max-w-[112rem] flex-col gap-3">
      {/* Top Controls Bar */}
      <div className="page-header">
        <div>
          <p className="text-xs font-medium text-muted-foreground">{currentProject.project_key}</p>
          <h1 className="page-heading">{currentProject.name}</h1>
        </div>

        <div className="flex flex-wrap items-center gap-2">
          {presenceUsers.length > 0 && (
            <div {...presenceMenu.container} className="relative">
              <button
                {...presenceMenu.trigger}
                type="button"
                onClick={() => setPresenceOpen((open) => !open)}
                className="inline-flex h-[var(--control-height)] items-center gap-2 rounded-full border border-border/75 bg-card px-2.5 text-xs text-muted-foreground transition-colors hover:border-foreground/30 hover:text-foreground"
                aria-label={`${presenceUsers.length} active on board`}
                title={presenceUsers.map((u) => u.name).join(", ")}
              >
                <span className="h-2 w-2 shrink-0 rounded-full bg-emerald-500" aria-hidden="true" />
                <div className="flex items-center -space-x-2">
                  {presenceUsers.slice(0, 4).map((u) => (
                    <Avatar
                      key={u.id}
                      name={u.name}
                      src={u.avatar_url}
                      size="sm"
                      className="h-6 w-6 text-[10px] ring-2 ring-card"
                    />
                  ))}
                  {presenceUsers.length > 4 && (
                    <span className="grid h-6 min-w-6 shrink-0 place-items-center rounded-full border border-border bg-secondary px-1 text-[10px] font-semibold text-foreground ring-2 ring-card">
                      +{presenceUsers.length - 4}
                    </span>
                  )}
                </div>
                {presenceUsers.length > 1 && (
                  <span className="hidden font-medium text-foreground sm:inline">
                    {presenceUsers.length} online
                  </span>
                )}
              </button>
              {presenceOpen && (
                <div
                  {...presenceMenu.panel}
                  className="absolute right-0 top-full z-40 mt-2 w-60 rounded-xl border border-border bg-card p-2 shadow-[var(--shadow-xl)]"
                >
                  <p className="px-2 py-1 text-[11px] font-semibold uppercase tracking-wider text-muted-foreground">
                    Active on board ({presenceUsers.length})
                  </p>
                  <ul className="mt-1 max-h-56 space-y-0.5 overflow-y-auto">
                    {presenceUsers.map((u) => (
                      <li key={u.id} className="flex items-center gap-2 rounded-lg px-2 py-1.5 text-xs">
                        <Avatar
                          name={u.name}
                          src={u.avatar_url}
                          size="sm"
                          className="h-6 w-6 text-[10px]"
                        />
                        <span className="min-w-0 flex-1 truncate font-medium text-foreground">
                          {u.name}
                        </span>
                        {u.id === user?.id && (
                          <span className="shrink-0 rounded bg-primary/10 px-1.5 py-0.5 text-[10px] font-semibold text-primary">
                            You
                          </span>
                        )}
                      </li>
                    ))}
                  </ul>
                </div>
              )}
            </div>
          )}
          {boardsQuery.isError ? (
            <button type="button" className="text-sm text-primary underline" onClick={() => void boardsQuery.refetch()}>
              Retry boards
            </button>
          ) : !boardsQuery.isPending && (boards.length > 0 || canManageBoards) ? (
            <BoardSwitcher
              projectId={projectId!}
              projectName={currentProject.name}
              workspaceId={currentWorkspace?.id}
              boards={boards}
              activeBoard={activeBoard}
              canManage={canManageBoards}
              currentFilterParams={urlFilterParams}
              onSelectBoard={selectBoard}
            />
          ) : null}
          {canEdit && view === "board" && (
            <Button
              type="button"
              size="sm"
              variant={bulkMode ? "secondary" : "outline"}
              onClick={() => {
                setBulkMode((active) => {
                  if (active) setSelectedIssueIds(new Set());
                  return !active;
                });
              }}
              className="gap-1.5"
              aria-pressed={bulkMode}
            >
              <CheckSquare className="h-3.5 w-3.5" aria-hidden="true" />
              <span>{bulkMode ? "Done selecting" : "Select"}</span>
            </Button>
          )}
          {canEdit && <Button size="sm" onClick={() => onAddIssueToStatus()} className="gap-1.5">
            <Plus className="h-3.5 w-3.5" aria-hidden="true" />
            <span>{"New Issue"}</span>
          </Button>}
        </div>
      </div>
      {(boards.length > 1 || activeBoard?.description || boardFiltersModified) && (
        <div className="flex flex-wrap items-center justify-between gap-2 rounded-xl border border-border/70 bg-card/80 px-3 py-2">
          <div className="flex min-w-0 flex-wrap items-center gap-1.5">
            {boards.length > 1 && (
              <div className="flex min-w-0 flex-wrap items-center gap-1.5" role="tablist" aria-label="Project boards">
                {boards.map((board) => {
                  const selected = board.id === activeBoard?.id;
                  return (
                    <button
                      key={board.id}
                      type="button"
                      role="tab"
                      aria-selected={selected}
                      title={board.description ?? undefined}
                      onClick={() => selectBoard(board)}
                      className={`inline-flex items-center gap-1.5 rounded-lg border px-2.5 py-1 text-xs font-medium transition-colors ${
                        selected
                          ? "border-primary/40 bg-primary/10 text-primary shadow-sm"
                          : "border-transparent bg-secondary/50 text-muted-foreground hover:border-border hover:text-foreground"
                      }`}
                    >
                      {board.is_default && <Star className="h-3 w-3 shrink-0 fill-current opacity-80" aria-hidden="true" />}
                      <span className="max-w-[14rem] truncate">{board.name}</span>
                    </button>
                  );
                })}
              </div>
            )}
            {activeBoard?.description && (
              <span className="truncate px-1 text-xs text-muted-foreground">
                {activeBoard.description}
              </span>
            )}
          </div>
          {boardFiltersModified && (
            <div className="flex flex-wrap items-center gap-1.5 text-xs">
              <span className="rounded-full border border-amber-500/30 bg-amber-500/10 px-2 py-0.5 font-medium text-amber-700 dark:text-amber-300">
                Filters modified
              </span>
              <Button
                type="button"
                size="xs"
                variant="ghost"
                onClick={resetToBoardFilters}
                className="gap-1"
              >
                <RotateCcw className="h-3 w-3" aria-hidden="true" />
                Reset to board
              </Button>
              {canManageBoards && (
                <Button
                  type="button"
                  size="xs"
                  variant="secondary"
                  isLoading={savingBoardFilters}
                  onClick={() => void saveCurrentFiltersToActiveBoard()}
                  className="gap-1"
                >
                  <Save className="h-3 w-3" aria-hidden="true" />
                  Save to board
                </Button>
              )}
            </div>
          )}
        </div>
      )}
      <nav aria-label="Project views" className="flex flex-wrap items-center gap-2 text-sm">
        <fieldset aria-label="Issue view" className="m-0 inline-flex max-w-full flex-wrap rounded-lg border border-border bg-secondary/40 p-0.5">
          <button type="button" aria-label="Board view" aria-pressed={view === "board"} onClick={() => updateFilter("view", "board")}
            className="inline-flex min-h-9 items-center gap-1.5 rounded-md px-2.5 font-medium text-muted-foreground hover:text-foreground aria-pressed:bg-card aria-pressed:text-primary aria-pressed:shadow-sm">
            <KanbanIcon size={15} aria-hidden="true" />
            <span className="hidden sm:inline">Board</span>
          </button>
          <button type="button" aria-label="List view" aria-pressed={view === "list"} onClick={() => updateFilter("view", "list")}
            className="inline-flex min-h-9 items-center gap-1.5 rounded-md px-2.5 font-medium text-muted-foreground hover:text-foreground aria-pressed:bg-card aria-pressed:text-primary aria-pressed:shadow-sm">
            <List size={15} aria-hidden="true" />
            <span className="hidden sm:inline">List</span>
          </button>
          <button type="button" aria-label="Timeline view" aria-pressed={view === "timeline"} onClick={() => updateFilter("view", "timeline")}
            className="inline-flex min-h-9 items-center gap-1.5 rounded-md px-2.5 font-medium text-muted-foreground hover:text-foreground aria-pressed:bg-card aria-pressed:text-primary aria-pressed:shadow-sm">
            <CalendarRange size={15} aria-hidden="true" />
            <span className="hidden sm:inline">Timeline</span>
          </button>
          <button type="button" aria-label="Calendar view" aria-pressed={view === "calendar"} onClick={() => updateFilter("view", "calendar")}
            className="inline-flex min-h-9 items-center gap-1.5 rounded-md px-2.5 font-medium text-muted-foreground hover:text-foreground aria-pressed:bg-card aria-pressed:text-primary aria-pressed:shadow-sm">
            <Calendar size={15} aria-hidden="true" />
            <span className="hidden sm:inline">Calendar</span>
          </button>
          <button type="button" aria-label="Summary view" aria-pressed={view === "summary"} onClick={() => updateFilter("view", "summary")}
            className="inline-flex min-h-9 items-center gap-1.5 rounded-md px-2.5 font-medium text-muted-foreground hover:text-foreground aria-pressed:bg-card aria-pressed:text-primary aria-pressed:shadow-sm">
            <BarChart3 size={15} aria-hidden="true" />
            <span className="hidden sm:inline">Summary</span>
          </button>
          <button type="button" aria-label="Releases view" aria-pressed={view === "releases"} onClick={() => updateFilter("view", "releases")}
            className="inline-flex min-h-9 items-center gap-1.5 rounded-md px-2.5 font-medium text-muted-foreground hover:text-foreground aria-pressed:bg-card aria-pressed:text-primary aria-pressed:shadow-sm">
            <Rocket size={15} aria-hidden="true" />
            <span className="hidden sm:inline">Releases</span>
          </button>
        </fieldset>
        <Link to="/backlog" className="inline-flex items-center gap-1.5 rounded-md px-3 py-1.5 hover:bg-accent">
          <ListTree size={15} aria-hidden="true" /> Backlog
        </Link>
        <Link
          to={activeBoard ? `/dashboard?board=${encodeURIComponent(activeBoard.id)}` : "/dashboard"}
          className="inline-flex items-center gap-1.5 rounded-md px-3 py-1.5 hover:bg-accent"
        >
          <LayoutDashboard size={15} aria-hidden="true" /> Dashboard
        </Link>
        <Link to="/docs" className="inline-flex items-center gap-1.5 rounded-md px-3 py-1.5 hover:bg-accent">
          <FileText size={15} aria-hidden="true" /> Docs
        </Link>
        <div className="flex items-center gap-2 sm:ml-auto">
          {view === "board" && canEdit && (
            <Button
              type="button"
              size="sm"
              variant="outline"
              onClick={() => setReleaseModalOpen(true)}
              className="gap-1.5"
              title="Bundle completed Done issues into a version release"
            >
              <Rocket className="h-3.5 w-3.5" aria-hidden="true" />
              <span>Release</span>
              {unreleasedDoneIssues.length > 0 && (
                <span className="rounded-full bg-primary/15 px-1.5 py-0.5 text-[10px] font-semibold tabular-nums text-primary">
                  {unreleasedDoneIssues.length}
                </span>
              )}
            </Button>
          )}
          {view === "board" && (
            <Button
              type="button"
              size="sm"
              variant={standupMode ? "secondary" : "outline"}
              aria-pressed={standupMode}
              onClick={() => {
                setStandupMode((on) => {
                  const next = !on;
                  if (!next) setStandupAssigneeId(null);
                  return next;
                });
              }}
              className="gap-1.5"
            >
              <Users className="h-3.5 w-3.5" aria-hidden="true" />
              <span>Standup</span>
            </Button>
          )}
        <div {...displayMenu.container} className="relative">
          <Button
            {...displayMenu.trigger}
            type="button"
            size="sm"
            variant={displayOpen ? "secondary" : "outline"}
            onClick={() => setDisplayOpen((o) => !o)}
            className="gap-1.5"
          >
            <SlidersHorizontal className="h-3.5 w-3.5" aria-hidden="true" />
            <span>Display</span>
          </Button>
          {displayOpen && (
            <div
              {...displayMenu.panel}
              className="absolute right-0 z-40 mt-2 w-72 space-y-3 rounded-xl border border-border bg-card p-3.5 shadow-[var(--shadow-xl)]"
            >
              {view === "board" && (
                <>
                  <div className="flex items-center justify-between gap-2">
                    <span className="text-xs font-medium text-foreground">Card density</span>
                    <Button
                      type="button"
                      size="sm"
                      variant="outline"
                      onClick={toggleDensity}
                      aria-pressed={density === "compact"}
                      aria-label="Toggle board card density"
                      className="h-7 gap-1.5 px-2.5 text-xs"
                    >
                      <Rows3 className="h-3.5 w-3.5" aria-hidden="true" />
                      <span>{density === "compact" ? "Compact" : "Comfortable"}</span>
                    </Button>
                  </div>
                  <div className="space-y-1">
                    <label htmlFor="board-swimlane-select" className="block text-xs font-medium text-foreground">
                      Swimlanes
                    </label>
                    <SelectBox
                      id="board-swimlane-select"
                      fullWidth
                      aria-label="Group board by swimlane"
                      value={groupBy}
                      onChange={event => updateFilter("group", event.target.value === "none" ? undefined : event.target.value)}
                    >
                      <option value="none">No swimlanes</option>
                      <option value="assignee">Swimlanes: Assignee</option>
                      <option value="priority">Swimlanes: Priority</option>
                      <option value="type">Swimlanes: Type</option>
                    </SelectBox>
                  </div>
                </>
              )}
              {canEdit && (
                <label className="flex cursor-pointer items-center justify-between gap-2 text-xs text-foreground">
                  <span>Prompt for resolution on Done</span>
                  <input
                    type="checkbox"
                    checked={promptOnDone}
                    onChange={togglePromptOnDone}
                    className="h-4 w-4 accent-primary"
                  />
                </label>
              )}
              <div className="border-t border-border/70 pt-2.5">
                <Button
                  type="button"
                  size="sm"
                  variant="outline"
                  className="h-8 w-full justify-center gap-1.5 text-xs"
                  onClick={async () => {
                    if (await copyTextToClipboard(window.location.href)) {
                      toast("Shareable view link copied", "success");
                    } else {
                      toast("Could not copy view link", "error");
                    }
                    setDisplayOpen(false);
                  }}
                >
                  <Share2 className="h-3.5 w-3.5" aria-hidden="true" />
                  Copy shareable view link
                </Button>
              </div>
              {issues.length > 0 && (
                <div className="border-t border-border/70 pt-2.5">
                  <p className="mb-1.5 text-[11px] font-semibold uppercase tracking-wider text-muted-foreground">
                    Export filtered ({issues.length})
                  </p>
                  <div className="grid grid-cols-2 gap-1.5">
                    <Button
                      type="button"
                      size="sm"
                      variant="outline"
                      className="h-8 gap-1.5 text-xs"
                      onClick={() => {
                        const key = (currentProject?.project_key || "issues").toLowerCase();
                        downloadExport(issuesToCsv(issues), `${key}-issues.csv`, "text/csv;charset=utf-8");
                        setDisplayOpen(false);
                      }}
                    >
                      <Download className="h-3.5 w-3.5" aria-hidden="true" />
                      CSV
                    </Button>
                    <Button
                      type="button"
                      size="sm"
                      variant="outline"
                      className="h-8 gap-1.5 text-xs"
                      onClick={() => {
                        const key = (currentProject?.project_key || "issues").toLowerCase();
                        downloadExport(issuesToJson(issues), `${key}-issues.json`, "application/json;charset=utf-8");
                        setDisplayOpen(false);
                      }}
                    >
                      <Download className="h-3.5 w-3.5" aria-hidden="true" />
                      JSON
                    </Button>
                  </div>
                </div>
              )}
            </div>
          )}
        </div>
        </div>
      </nav>

      {/* Filter Bar */}
      <FilterBar
        search={search}
        onSearchChange={value => updateFilter("q", value)}
        priority={priority}
        onPriorityChange={value => updateFilter("priority", value)}
        type={type}
        onTypeChange={value => updateFilter("type", value)}
        assignment={assignment}
        onAssignmentChange={value => updateFilter("assignment", value)}
        recentlyUpdated={recentlyUpdated}
        onRecentlyUpdatedChange={() => updateFilter("updated", recentlyUpdated ? undefined : "recent")}
        overdue={overdue}
        onOverdueChange={() => updateFilter("due", overdue ? undefined : "overdue")}
        flagged={flaggedOnly}
        onFlaggedChange={() => updateFilter("flagged", flaggedOnly ? undefined : "true")}
        selectedLabels={allActiveLabelIds}
        onSelectedLabelsChange={handleSelectedLabelsChange}
        hasQuickFilters={selectedAssignees.length > 0 || !!sprintId}
        quickFilters={<>
          <MemberAvatarFilter
            selectedIds={selectedAssignees}
            includeUnassigned={includeUnassigned}
            onToggleMember={toggleAssignee}
            onToggleUnassigned={toggleUnassigned}
          />
          {(!!sprintId || !!sprints.data?.length) && (
            <SelectBox aria-label="Filter board by sprint" value={sprintId} data-filter-active={!!sprintId}
              unavailableLabel={sprints.isPending ? "Loading sprints…" : "Sprint unavailable"}
              onChange={event => updateFilter("sprint", event.target.value)}>
              <option value="">All sprints</option>
              <option value={ACTIVE_SPRINT}>{activeSprintLabel}</option>
              {sprints.data?.map(sprint => <option key={sprint.id} value={sprint.id}>{sprint.name}</option>)}
            </SelectBox>
          )}
          {sprints.isError && <button type="button" className="text-sm text-primary underline" onClick={() => void sprints.refetch()}>Retry sprints</button>}
        </>}
        manageFiltersAction={
          <button
            type="button"
            onClick={() => setManageFiltersOpen(true)}
            className="inline-flex min-h-[var(--control-height)] items-center gap-1.5 rounded-md border border-input px-2.5 text-sm font-medium hover:bg-accent"
          >
            <Bookmark size={14} aria-hidden="true" />
            Custom filters{savedFilters.data?.length ? ` (${savedFilters.data.length})` : ""}
          </button>
        }
        saveAction={
          <button
            type="button"
            onClick={() => setSaveFilterOpen((open) => !open)}
            aria-expanded={saveFilterOpen}
            className="inline-flex min-h-[var(--control-height)] items-center gap-1.5 rounded-md border border-primary/35 bg-primary/10 px-2.5 text-sm font-medium text-primary hover:bg-primary/15"
          >
            <Bookmark size={14} aria-hidden="true" /> Save filter
          </button>
        }
        onClear={() => {
          setSaveFilterOpen(false);
          setParams(clearFilters(), { replace: true });
        }}
        additionalActiveFilters={Number(Boolean(releaseId)) + Number(Boolean(fieldId))}
        additionalFilters={<>
          <SelectBox aria-label="Filter board by release" value={releaseId} data-filter-active={!!releaseId}
            unavailableLabel={releases.isPending ? "Loading releases…" : "Release unavailable"}
            onChange={event => updateFilter("release", event.target.value)}>
            <option value="">All releases</option>
            <option value="unreleased">No release</option>
            {releases.data?.map(release => (
              <option key={release.id} value={release.id}>
                {release.name}{release.status.toLowerCase() === "released" ? " (Released)" : ""}
              </option>
            ))}
          </SelectBox>
          {!!cfg?.fields.length && (
            <SelectBox aria-label="Filter by custom field" data-filter-active={Boolean(fieldId)} value={fieldId} onChange={event => {
              const next = new URLSearchParams(params);
              next.delete("value");
              if (event.target.value) next.set("field", event.target.value);
              else next.delete("field");
              setParams(next, { replace: true });
            }}>
              <option value="">All custom fields</option>
              {cfg.fields.map(field => <option key={field.id} value={field.id}>{field.label}</option>)}
            </SelectBox>
          )}
          {fieldId && <input aria-label="Custom field value" className="min-w-0 max-w-full rounded-md border border-input bg-card p-2 text-sm"
            placeholder="Exact value" value={fieldValue} onChange={event => updateFilter("value", event.target.value)} />}
        </>}
      />

      {/* Structured query token chips */}
      {parsedQuery.hasStructuredTokens && (
        <section className="flex flex-wrap items-center gap-1.5 text-xs" aria-label="Active query filters">
          <span className="text-muted-foreground">Query:</span>
          {parsedQuery.tokens.map((token) => (
            <span
              key={token.raw}
              className="inline-flex items-center gap-1 rounded-full border border-primary/30 bg-primary/10 px-2.5 py-0.5 font-mono text-primary"
            >
              <span>
                {token.key}:{token.negated ? "!" : ""}
                {token.value}
              </span>
              <button
                type="button"
                aria-label={`Remove filter ${token.raw}`}
                onClick={() => updateFilter("q", removeQueryToken(search, token.raw) || undefined)}
                className="rounded-full p-0.5 hover:bg-primary/20"
              >
                <X className="h-3 w-3" aria-hidden="true" />
              </button>
            </span>
          ))}
        </section>
      )}

      {/* Save Quick Filter Form */}
      {saveFilterOpen && hasFilters && (
        <form
          onSubmit={handleCreateSavedFilter}
          className="flex flex-wrap items-center gap-2 rounded-xl border border-primary/30 bg-card px-3 py-2 text-xs shadow-sm"
        >
          <Bookmark className="h-3.5 w-3.5 shrink-0 text-primary" aria-hidden="true" />
          <label htmlFor="save-quick-filter-name" className="font-medium text-foreground">
            Save current filters as:
          </label>
          <input
            id="save-quick-filter-name"
            type="text"
            maxLength={80}
            required
            placeholder="e.g. My urgent bugs"
            value={saveFilterName}
            onChange={(event) => setSaveFilterName(event.target.value)}
            className="h-8 min-w-[12rem] flex-1 rounded-md border border-input bg-background px-2.5 text-xs text-foreground sm:max-w-xs"
          />
          <Button type="submit" size="xs" isLoading={savingQuickFilter} disabled={!saveFilterName.trim()}>
            Save
          </Button>
          <Button
            type="button"
            size="xs"
            variant="ghost"
            disabled={savingQuickFilter}
            onClick={() => {
              setSaveFilterOpen(false);
              setSaveFilterName("");
            }}
          >
            Cancel
          </Button>
        </form>
      )}

      {/* Saved Quick Filters */}
      {(!!savedFilters.data?.length || savedFilters.isError) && <div className="flex flex-wrap items-center gap-2 text-xs">
        {savedFilters.isError && <button type="button" className="text-sm text-primary underline" onClick={() => void savedFilters.refetch()}>Retry saved filters</button>}
        {savedFilters.data?.map((f) => {
          const isActiveFilter = areFilterParamsEqual(urlFilterParams, f.query_params);
          return (
            <span
              key={f.id}
              className={`inline-flex items-center gap-1 rounded-full border px-2.5 py-1 shadow-sm transition-colors ${
                isActiveFilter
                  ? "border-primary/50 bg-primary/10 text-primary"
                  : "border-border bg-card"
              }`}
            >
              <button
                type="button"
                aria-pressed={isActiveFilter}
                onClick={() => {
                  if (isActiveFilter) {
                    setParams(clearFilters(), { replace: true });
                    return;
                  }
                  const next = clearFilters();
                  Object.entries(f.query_params).forEach(([k, v]) => {
                    if (v && filterKeys.includes(k)) next.set(k, v);
                  });
                  setParams(next, { replace: true });
                }}
                className={`inline-flex items-center gap-1 font-medium ${
                  isActiveFilter ? "text-primary" : "text-foreground hover:text-primary"
                }`}
              >
                <Bookmark className="h-3 w-3 text-primary" aria-hidden="true" />
                {f.name}
              </button>
              <button
                type="button"
                aria-label={`Remove saved filter ${f.name}`}
                onClick={async () => {
                  try {
                    await api.projects.filters.delete(projectId!, f.id);
                    await client.invalidateQueries({ queryKey: ["saved-filters", projectId] });
                  } catch (error) {
                    toast(error instanceof Error ? error.message : "Could not remove filter.", "error");
                  }
                }}
                className="text-muted-foreground hover:text-destructive"
              >
                <X className="h-3 w-3" aria-hidden="true" />
              </button>
            </span>
          );
        })}
      </div>}
      {standupMode && view === "board" && (
        <StandupBar
          participants={buildStandupParticipants(issues)}
          activeId={standupAssigneeId}
          onSelect={setStandupAssigneeId}
          onClose={() => {
            setStandupMode(false);
            setStandupAssigneeId(null);
          }}
        />
      )}
      {/* Kanban Board Canvas */}
      <div className="relative min-w-0">
        {queries.some(q => q.isFetching && !q.isPending) && (
          <div className="absolute top-2 right-4 z-20 pointer-events-none flex items-center gap-2 rounded-full border border-primary/30 bg-card/95 px-3 py-1 shadow-md backdrop-blur-md text-xs font-medium text-foreground animate-fade-in">
            <span className="relative flex h-2 w-2">
              <span className="animate-ping absolute inline-flex h-full w-full rounded-full bg-primary opacity-75"></span>
              <span className="relative inline-flex rounded-full h-2 w-2 bg-primary"></span>
            </span>
            Syncing project…
          </div>
        )}
        {view === "releases" && projectId ? (
          <ReleasesPanel
            projectId={projectId}
            onFilterByRelease={(id) => {
              const next = new URLSearchParams(params);
              next.set("view", "board");
              next.set("release", id);
              setParams(next, { replace: true });
            }}
          />
        ) : initialQueries.some(query => query.isError && !query.data) || (workflow.isError && !workflow.data) ? (
          <div className="flex h-96 flex-col items-center justify-center text-center space-y-3">
            <p className="text-sm text-destructive font-medium">Could not load board.</p>
            <button type="button" className="text-sm font-semibold text-primary underline" onClick={() => { refresh(); workflow.refetch(); }}>Retry</button>
          </div>
        ) : initialQueries.some(query => query.isPending) || workflow.isPending ? (
          <BoardSkeleton />
        ) : issues.length === 0 && (hasFilters || view === "list" || useSwimlanes) ? (
          <div className="rounded-xl border border-dashed border-border bg-card p-6 text-center">
            <p className="font-semibold">{hasFilters ? "No issues match your filters" : "No issues yet"}</p>
            <p className="mt-1 text-sm text-muted-foreground">{hasFilters ? "Try clearing or changing the filters above." : "Issues will appear here once they’re added to the project."}</p>
            {!hasFilters && canEdit && statuses.length > 0 && (
              <div className="mt-3 flex flex-wrap items-center justify-center gap-2">
                <Button type="button" size="sm" onClick={() => onAddIssueToStatus()}>Create issue</Button>
                <Link
                  to="/settings?view=integrations#jira-import"
                  className="inline-flex h-8 items-center rounded-md border border-border bg-background px-3 text-xs font-medium text-foreground transition-colors hover:bg-accent"
                >
                  Import from Jira / CSV
                </Link>
              </div>
            )}
          </div>
        ) : view === "summary" ? (
          <BoardSummary issues={issues} statuses={statuses} onIssueClick={onIssueClick} />
        ) : view === "timeline" ? (
          <TimelineView
            issues={issues}
            sprints={sprints.data ?? []}
            releases={releases.data ?? []}
            onIssueClick={onIssueClick}
          />
        ) : view === "calendar" ? (
          <CalendarView issues={issues} onIssueClick={onIssueClick} />
        ) : view === "list" ? (
          <IssueList
            issues={issues}
            statuses={statuses}
            movingIssueIds={movingIssueIds}
            onIssueClick={onIssueClick}
            onMoveIssue={canEdit ? moveIssue : undefined}
            slaByIssueId={slaByIssueId}
            onQuickUpdate={
              canEdit
                ? async (targetIssue, patch) => {
                    try {
                      await api.issues.update(targetIssue.id, patch);
                      await client.invalidateQueries({ queryKey: ["issues", projectId] });
                      toast(`Updated ${targetIssue.identifier}`, "success");
                    } catch (err) {
                      toast(err instanceof Error ? err.message : "Could not update issue", "error");
                    }
                  }
                : undefined
            }
          />
        ) : !useSwimlanes ? <KanbanBoard
          key={projectId}
          statuses={statuses}
          issues={issues}
          nextPositions={nextPositions}
          loadMore={loadMore}
          loadingMore={loadingMore}
          movingIssueIds={movingIssueIds}
          onMoveIssue={canEdit ? moveIssue : undefined}
          onIssueClick={onIssueClick}
          onAddIssueToStatus={canEdit ? onAddIssueToStatus : undefined}
          onIssueCreated={onIssueCreated}
          onRefresh={refresh}
          canManageWorkflow={canManageWorkflow}
          onEditColumn={canManageWorkflow ? handleEditColumn : undefined}
          columnBusy={columnBusy}
          selectable={bulkMode}
          selectedIssueIds={selectedIssueIds}
          onToggleSelect={toggleSelectIssue}
          density={density}
          highlightAssigneeId={standupMode ? standupAssigneeId : null}
          slaByIssueId={slaByIssueId}
        /> : (
          <div className="space-y-6">
            {Array.from(
              issues.reduce((acc, issue) => {
                const key = groupBy === "assignee"
                  ? (issue.assignee_name || "Unassigned")
                  : groupBy === "type"
                    ? (issue.type || "Task")
                    : (issue.priority || "Medium");
                const list = acc.get(key) ?? [];
                list.push(issue);
                acc.set(key, list);
                return acc;
              }, new Map<string, Issue[]>()),
            ).map(([lane, laneIssues]) => (
              <div key={lane} className="space-y-2">
                <div className="flex items-center gap-2 px-1">
                  <h2 className="text-sm font-semibold capitalize text-foreground">{lane}</h2>
                  <span className="rounded-full bg-secondary px-2 py-0.5 text-xs font-semibold text-muted-foreground">
                    {laneIssues.length}
                  </span>
                </div>
                <KanbanBoard
                  key={`${projectId}-${lane}`}
                  statuses={statuses}
                  issues={laneIssues}
                  nextPositions={nextPositions}
                  movingIssueIds={movingIssueIds}
                  onMoveIssue={canEdit ? moveIssue : undefined}
                  onIssueClick={onIssueClick}
                  onAddIssueToStatus={canEdit ? onAddIssueToStatus : undefined}
                  onIssueCreated={onIssueCreated}
                  groupBy={groupBy}
                  onRefresh={refresh}
                  canManageWorkflow={canManageWorkflow}
                  onEditColumn={canManageWorkflow ? handleEditColumn : undefined}
                  columnBusy={columnBusy}
                  selectable={bulkMode}
                  selectedIssueIds={selectedIssueIds}
                  onToggleSelect={toggleSelectIssue}
                  density={density}
                  highlightAssigneeId={standupMode ? standupAssigneeId : null}
                  slaByIssueId={slaByIssueId}
                />
              </div>
            ))}
          </div>
        )}
        {hasPageError && <p role="status" className="mt-3 text-sm text-destructive">Could not load more issues. Use Load more to retry.</p>}
        {(view === "list" || useSwimlanes) && nextPositions.size > 0 && (
          <div className="mt-4 flex flex-wrap items-center gap-2 rounded-lg border border-border bg-card p-3">
            <p className="mr-1 text-sm text-muted-foreground">More issues are available.</p>
            {statuses.filter(status => nextPositions.has(status.id)).map(status => (
              <Button key={status.id} type="button" size="sm" variant="outline" disabled={loadingMore.has(status.id)}
                aria-label={`Load more ${status.name} issues`} onClick={() => loadMore(status.id)}>
                {loadingMore.has(status.id) ? "Loading issues…" : `Load more ${status.name} issues`}
              </Button>
            ))}
          </div>
        )}
      </div>

      {/* Floating Bulk Actions Toolbar */}
      {bulkMode && selectedIssueIds.size > 0 && (
        <section
          aria-label="Bulk actions"
          className="sticky bottom-4 z-30 mx-auto flex w-fit max-w-full flex-wrap items-center gap-2 rounded-xl border border-primary/35 bg-card/90 px-3.5 py-2.5 shadow-[var(--shadow-xl)] backdrop-blur-md"
        >
          <span className="inline-flex shrink-0 items-center rounded-full bg-primary/15 px-2.5 py-1 text-xs font-semibold text-primary tabular-nums">
            {selectedIssueIds.size} selected
          </span>
          <Button
            type="button"
            size="sm"
            variant="ghost"
            disabled={bulkBusy}
            onClick={() => setSelectedIssueIds(new Set(issues.map((i) => i.id)))}
            className="shrink-0"
          >
            Select all ({issues.length})
          </Button>
          <span aria-hidden="true" className="hidden h-5 w-px bg-border/80 sm:block" />
          <SelectBox
            aria-label="Bulk set status"
            value=""
            disabled={bulkBusy}
            onChange={(e) => {
              if (e.target.value) void runBulkAction({ status_id: e.target.value }, "Status updated");
            }}
          >
            <option value="">Status</option>
            {statuses.map((s) => (
              <option key={s.id} value={s.id}>{s.name}</option>
            ))}
          </SelectBox>
          <SelectBox
            aria-label="Bulk set priority"
            value=""
            disabled={bulkBusy}
            onChange={(e) => {
              if (e.target.value) void runBulkAction({ priority: e.target.value }, "Priority updated");
            }}
          >
            <option value="">Priority</option>
            {(cfg?.priorities.length ? cfg.priorities : ["Lowest", "Low", "Medium", "High", "Urgent"]).map((p) => (
              <option key={p} value={p}>{p}</option>
            ))}
          </SelectBox>
          <SelectBox
            aria-label="Bulk set assignee"
            value=""
            disabled={bulkBusy}
            onChange={(e) => {
              if (!e.target.value) return;
              const assigneeId = e.target.value === "__unassigned__" ? null : e.target.value;
              void runBulkAction({ assignee_id: assigneeId }, "Assignee updated");
            }}
          >
            <option value="">Assignee</option>
            <option value="__unassigned__">Unassigned</option>
            {workspaceMembers.data?.map((m) => (
              <option key={m.user_id} value={m.user_id}>{m.name}</option>
            ))}
          </SelectBox>
          {boards.length > 1 && (
            <SelectBox
              aria-label="Bulk move to board"
              value=""
              disabled={bulkBusy}
              onChange={(e) => {
                if (!e.target.value) return;
                const target = boards.find((b) => b.id === e.target.value);
                void runBulkAction(
                  { board_id: e.target.value },
                  target ? `Moved to ${target.name}` : "Board updated",
                );
              }}
            >
              <option value="">Move to board</option>
              {boards.map((b) => (
                <option key={b.id} value={b.id}>
                  {b.name}
                  {b.is_default ? " (default)" : ""}
                </option>
              ))}
            </SelectBox>
          )}
          <span aria-hidden="true" className="hidden h-5 w-px bg-border/80 sm:block" />
          {currentWorkspace?.role === "Owner" && (
            <Button
              type="button"
              size="sm"
              variant="outline"
              disabled={bulkBusy}
              onClick={() => void runBulkAction({ archive: true }, "Issues archived")}
              className="shrink-0 gap-1.5 text-destructive hover:text-destructive"
            >
              <Archive className="h-3.5 w-3.5" aria-hidden="true" />
              Archive
            </Button>
          )}
          <Button
            type="button"
            size="sm"
            variant="ghost"
            disabled={bulkBusy}
            onClick={() => setSelectedIssueIds(new Set())}
            className="shrink-0"
          >
            Clear
          </Button>
        </section>
      )}
      {projectId && (
        <ReleaseBoardModal
          isOpen={releaseModalOpen}
          onClose={() => setReleaseModalOpen(false)}
          projectId={projectId}
          releases={releases.data ?? []}
          doneIssues={unreleasedDoneIssues}
          onReleased={() => {
            void Promise.all([
              client.invalidateQueries({ queryKey: ["project-releases", projectId] }),
              client.invalidateQueries({ queryKey: ["board-issues", user?.id, projectId] }),
            ]);
          }}
        />
      )}
      {projectId && (
        <ManageFiltersModal
          isOpen={manageFiltersOpen}
          onClose={() => setManageFiltersOpen(false)}
          projectId={projectId}
          projectName={currentProject.name}
          workspaceId={currentWorkspace?.id}
          filters={savedFilters.data ?? []}
          currentFilterParams={urlFilterParams}
          onApplyFilter={(filter) => {
            const next = clearFilters();
            Object.entries(filter.query_params).forEach(([k, v]) => {
              if (v && filterKeys.includes(k)) next.set(k, v);
            });
            setParams(next, { replace: true });
          }}
        />
      )}
      {pendingTransition && (
        <TransitionPromptModal
          isOpen={true}
          issue={pendingTransition.issue}
          targetStatusName={pendingTransition.statusName}
          busy={transitionBusy}
          onCancel={() => setPendingTransition(null)}
          onConfirm={async ({ resolution, comment }) => {
            setTransitionBusy(true);
            try {
              await commitIssueMove(pendingTransition.issue, pendingTransition.statusId, {
                resolution,
                comment: comment || undefined,
              });
              setPendingTransition(null);
            } finally {
              setTransitionBusy(false);
            }
          }}
        />
      )}
    </div>
  );
}
