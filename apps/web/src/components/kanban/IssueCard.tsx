import { memo, useState } from "react";
import { useSortable } from "@dnd-kit/sortable";
import { CSS } from "@dnd-kit/utilities";
import type { Issue, IssueStatus } from "../../types";
import { Avatar } from "../ui/Avatar";
import { LabelBadge } from "../ui/LabelBadge";
import { issueAssignees } from "../issues/AssigneePicker";
import { SelectBox } from "../ui/SelectBox";
import { cn, copyTextToClipboard, formatDate, getPriorityColor } from "../../lib/utils";
import { IssueTypeBadge } from "../issues/IssueTypeIcon";
import { BOARD_CARD_BORDER } from "./boardCardClasses";
import { Calendar, Check, CheckCircle2, Clock, Copy, Flag, GripVertical, ListChecks, UserRound } from "lucide-react";

export type BoardDensity = "comfortable" | "compact";

export type SlaBadgeInfo = {
  remaining_minutes: number;
  state: "on_track" | "at_risk" | "breached";
};

export function formatSlaBadge(sla: SlaBadgeInfo): { label: string; className: string } {
  if (sla.state === "breached") {
    return {
      label: "SLA Breached",
      className: "bg-destructive/15 text-destructive",
    };
  }
  const mins = Math.max(1, sla.remaining_minutes);
  const label =
    mins >= 1440
      ? `SLA ${Math.floor(mins / 1440)}d left`
      : mins >= 60
        ? `SLA ${Math.floor(mins / 60)}h ${mins % 60}m`
        : `SLA ${mins}m left`;
  return {
    label,
    className:
      sla.state === "at_risk"
        ? "bg-amber-500/15 text-amber-700 dark:text-amber-300"
        : "bg-secondary text-muted-foreground",
  };
}

interface IssueCardProps {
  issue: Issue;
  onClick?: (issue: Issue) => void;
  statuses?: IssueStatus[];
  onMove?: (issue: Issue, statusId: string) => void;
  moving?: boolean;
  isOverlay?: boolean;
  selectable?: boolean;
  selected?: boolean;
  onToggleSelect?: (issueId: string) => void;
  density?: BoardDensity;
  dimmed?: boolean;
  sla?: SlaBadgeInfo;
}

export function IssueStatusSelect({ issue, statuses, onMove, moving, compact = false }: {
  issue: Issue;
  statuses: IssueStatus[];
  onMove: (issue: Issue, statusId: string) => void;
  moving?: boolean;
  compact?: boolean;
}) {
  return (
    <SelectBox
      aria-label={`Move ${issue.identifier} to status`}
      value={compact || moving ? "" : issue.status_id}
      unavailableLabel={issue.status_name}
      disabled={moving || statuses.length < 2}
      onChange={event => onMove(issue, event.target.value)}
      className="max-w-full"
    >
      <option value="" disabled>{moving ? "Moving…" : "Move…"}</option>
      {statuses.map(status => <option key={status.id} value={status.id} disabled={compact && status.id === issue.status_id}>{status.name}</option>)}
    </SelectBox>
  );
}

export const IssueCard = memo(function IssueCard({
  issue,
  onClick,
  statuses,
  onMove,
  moving,
  isOverlay = false,
  selectable = false,
  selected = false,
  onToggleSelect,
  density = "comfortable",
  dimmed = false,
  sla,
}: IssueCardProps) {
  const [copiedKey, setCopiedKey] = useState(false);
  const compact = density === "compact";
  const {
    attributes,
    listeners,
    setNodeRef,
    transform,
    transition,
    isDragging,
  } = useSortable({
    id: issue.id,
    data: { issue },
    disabled: isOverlay || !onMove || moving,
  });
  const canDrag = Boolean(onMove && !isOverlay && !moving);

  const style = {
    transform: CSS.Transform.toString(transform),
    transition,
  };

  const priorityStyle = getPriorityColor(issue.priority);
  const priorityAccent = (() => {
    switch (issue.priority.toLowerCase()) {
      case "urgent":
        return "border-l-[3px] border-l-destructive";
      case "high":
        return "border-l-[3px] border-l-warning";
      case "medium":
        return "border-l-[3px] border-l-primary/65";
      case "low":
      case "lowest":
        return "border-l-[3px] border-l-muted-foreground/30";
      default:
        return "";
    }
  })();

  const dueState = (() => {
    if (!issue.due_date || issue.status_category === "Done") return "normal" as const;
    const due = new Date(issue.due_date);
    if (Number.isNaN(due.getTime())) return "normal" as const;
    const now = new Date();
    const todayStart = new Date(now.getFullYear(), now.getMonth(), now.getDate()).getTime();
    const dueDay = new Date(due.getFullYear(), due.getMonth(), due.getDate()).getTime();
    if (dueDay < todayStart) return "overdue" as const;
    if (dueDay === todayStart) return "today" as const;
    return "normal" as const;
  })();

  const agingDays = (() => {
    if (issue.status_category !== "Active" || !issue.updated_at) return 0;
    const updated = new Date(issue.updated_at).getTime();
    if (Number.isNaN(updated)) return 0;
    return Math.floor((Date.now() - updated) / 86_400_000);
  })();

  const issueSummary = <>
    <span className="board-card-key block">{issue.identifier}</span>
    <span className={cn("board-card-title break-words text-foreground", compact ? "mt-0.5 line-clamp-2 text-[13px]" : "mt-1 line-clamp-3")}>{issue.title}</span>
  </>;

  return (
    <div
      ref={setNodeRef}
      style={style}
      {...(canDrag ? listeners : {})}
      data-issue-card
      data-density={density}
      aria-hidden={isOverlay || undefined}
      className={cn(
        "board-card group relative flex flex-col",
        BOARD_CARD_BORDER,
        compact ? "gap-1.5 p-2" : "gap-2 p-3",
        priorityAccent,
        issue.flagged && "border-amber-500/60 bg-amber-500/[0.06] ring-1 ring-amber-500/25",
        canDrag && "cursor-grab active:cursor-grabbing",
        selected && "border-primary ring-2 ring-primary/30 bg-primary/[0.03]",
        dimmed && !isOverlay && "opacity-30 transition-opacity",
        isDragging && "opacity-30 border-dashed border-primary",
        isOverlay && "rotate-2 scale-105 shadow-2xl border-primary ring-2 ring-primary/20 z-50"
      )}
    >
      <div className="flex items-start gap-1.5">
        {selectable && !isOverlay && onToggleSelect && (
          <input
            type="checkbox"
            aria-label={`Select ${issue.identifier}`}
            checked={selected}
            onChange={() => onToggleSelect(issue.id)}
            onPointerDown={(e) => e.stopPropagation()}
            onClick={(e) => e.stopPropagation()}
            className="mt-1 h-4 w-4 shrink-0 cursor-pointer accent-primary"
          />
        )}
        {onClick && !isOverlay ? (
          <button
            type="button"
            onClick={() => onClick(issue)}
            className={cn(
              "min-w-0 flex-1 rounded text-left hover:underline focus-visible:outline focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-primary",
              compact ? "min-h-8" : "min-h-10",
            )}
          >
            {issueSummary}
          </button>
        ) : <div className="min-w-0 flex-1">{issueSummary}</div>}
        {!isOverlay && (
          <button
            type="button"
            aria-label={`Copy key ${issue.identifier}`}
            title={copiedKey ? "Copied!" : `Copy ${issue.identifier}`}
            onPointerDown={(e) => e.stopPropagation()}
            onClick={(e) => {
              e.stopPropagation();
              void copyTextToClipboard(issue.identifier).then((copied) => {
                if (!copied) return;
                setCopiedKey(true);
                setTimeout(() => setCopiedKey(false), 1200);
              });
            }}
            className="grid size-7 shrink-0 place-items-center rounded-md text-muted-foreground opacity-0 transition-opacity hover:bg-muted hover:text-foreground group-hover:opacity-100 focus-visible:opacity-100 focus-visible:outline focus-visible:outline-2 focus-visible:outline-primary"
          >
            {copiedKey ? <Check size={13} className="text-emerald-500" aria-hidden="true" /> : <Copy size={13} aria-hidden="true" />}
          </button>
        )}
        {onMove && !isOverlay && (
          <button
            type="button"
            {...attributes}
            {...listeners}
            aria-label={`Drag issue ${issue.identifier}`}
            disabled={moving}
            className="grid size-8 shrink-0 touch-none cursor-grab place-items-center rounded-md text-muted-foreground opacity-40 transition-opacity hover:bg-muted hover:text-foreground group-hover:opacity-100 focus-visible:opacity-100 focus-visible:outline focus-visible:outline-2 focus-visible:outline-primary active:cursor-grabbing"
          >
            <GripVertical size={16} aria-hidden="true" />
          </button>
        )}
      </div>

      {!compact && !!issue.labels?.length && (
        <div className="flex flex-wrap items-center gap-1">
          {issue.labels.slice(0, 3).map(label => (
            <LabelBadge key={label.id} label={label} className="max-w-full truncate text-xs" />
          ))}
          {issue.labels.length > 3 && (
            <span className="text-xs text-muted-foreground">+{issue.labels.length - 3}</span>
          )}
        </div>
      )}

      {!compact && issue.due_date && (
        <span
          className={cn(
            "inline-flex w-fit items-center gap-1 rounded-md px-1.5 py-0.5 text-xs font-medium",
            dueState === "overdue"
              ? "bg-destructive/12 text-destructive ring-1 ring-destructive/25"
              : dueState === "today"
                ? "bg-warning/15 text-warning ring-1 ring-warning/25"
                : "text-muted-foreground px-0 py-0 font-normal",
          )}
          title={dueState === "overdue" ? "Overdue" : dueState === "today" ? "Due today" : undefined}
        >
          <Calendar size={12} aria-hidden="true" />
          {formatDate(issue.due_date)}
          {dueState === "overdue" ? " · Overdue" : dueState === "today" ? " · Today" : ""}
        </span>
      )}

      <div className={cn("flex flex-wrap items-center gap-1.5 text-xs", compact ? "pt-0.5" : "border-t border-border/40 pt-2")}>
        <IssueTypeBadge type={issue.type} className="py-0" />
        {issue.flagged && (
          <span
            className="inline-flex items-center gap-1 rounded bg-amber-500/15 px-1.5 py-0.5 text-[11px] font-semibold text-amber-700 dark:text-amber-300"
            title={issue.flag_reason ? `Flagged: ${issue.flag_reason}` : "Flagged"}
          >
            <Flag size={11} className="fill-current" aria-hidden="true" />
            Flagged
            {issue.flag_reason && <span className="sr-only">: {issue.flag_reason}</span>}
          </span>
        )}
        {sla && (() => {
          const badge = formatSlaBadge(sla);
          return (
            <span
              className={cn(
                "inline-flex items-center rounded px-1.5 py-0.5 text-[10px] font-semibold tabular-nums",
                badge.className,
              )}
              title={badge.label}
            >
              {badge.label}
            </span>
          );
        })()}
        {issue.resolution && (
          <span
            className="inline-flex items-center gap-1 rounded bg-emerald-500/12 px-1.5 py-0.5 text-[11px] font-medium text-emerald-700 dark:text-emerald-400"
            title={`Resolution: ${issue.resolution}`}
          >
            <CheckCircle2 size={11} aria-hidden="true" />
            {issue.resolution}
          </span>
        )}
        <div className="ml-auto flex items-center gap-1.5">
          {agingDays >= 4 && (
            <span
              data-aging-wip={agingDays >= 8 ? "critical" : "warning"}
              className={cn(
                "inline-flex items-center gap-0.5 rounded px-1.5 py-0.5 font-mono text-[11px] font-semibold",
                agingDays >= 8
                  ? "bg-destructive/12 text-destructive ring-1 ring-destructive/25"
                  : "bg-warning/15 text-warning ring-1 ring-warning/25",
              )}
              title={`Aging WIP: no updates for ${agingDays} days`}
            >
              <Clock size={11} aria-hidden="true" />
              {agingDays}d
            </span>
          )}
          {!compact && (issue.subtask_count ?? 0) > 0 && (
            <span
              className={cn(
                "inline-flex items-center gap-1 rounded bg-secondary px-1.5 py-0.5 font-mono text-[11px] font-medium",
                (issue.subtask_done_count ?? 0) === issue.subtask_count
                  ? "text-emerald-600 dark:text-emerald-400"
                  : "text-muted-foreground",
              )}
              title={`Subtasks: ${issue.subtask_done_count ?? 0} of ${issue.subtask_count} done`}
            >
              <ListChecks size={12} aria-hidden="true" />
              {issue.subtask_done_count ?? 0}/{issue.subtask_count}
            </span>
          )}
          {issue.story_points != null && (
            <span className="rounded bg-secondary px-1.5 py-0.5 font-mono text-[11px] font-semibold text-foreground" title="Story points">
              {issue.story_points} pts
            </span>
          )}
          <span className={cn("rounded border px-1.5 font-medium", priorityStyle)}>{issue.priority}</span>
          {(() => {
            const assignees = issueAssignees(issue);
            if (assignees.length === 0) {
              return (
                <span className="grid h-5 w-5 place-items-center rounded-full bg-secondary text-muted-foreground" title="Unassigned">
                  <UserRound size={12} aria-label="Unassigned" />
                </span>
              );
            }
            return (
              <div
                className="flex items-center -space-x-1.5"
                title={assignees.map((a) => a.name).join(", ")}
              >
                <span className="sr-only">Assigned to {assignees.map((a) => a.name).join(", ")}</span>
                {assignees.slice(0, 3).map((assignee) => (
                  <Avatar
                    key={assignee.user_id}
                    name={assignee.name}
                    src={assignee.avatar_url}
                    size="sm"
                    className="h-5 w-5 text-[9px] ring-2 ring-card"
                  />
                ))}
                {assignees.length > 3 && (
                  <span className="grid h-5 min-w-5 place-items-center rounded-full bg-secondary px-1 text-[10px] font-semibold text-foreground ring-2 ring-card">
                    +{assignees.length - 3}
                  </span>
                )}
              </div>
            );
          })()}
        </div>
      </div>
      {!compact && onMove && statuses && !isOverlay && (
        <div onPointerDown={(e) => e.stopPropagation()}>
          <IssueStatusSelect issue={issue} statuses={statuses} onMove={onMove} moving={moving} compact />
        </div>
      )}
    </div>
  );
});
