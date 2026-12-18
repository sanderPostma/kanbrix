import type { useDraggable } from "@dnd-kit/core";
import {
  ArrowRight,
  Calendar,
  Check,
  CheckCircle2,
  Copy,
  Flag,
  GripVertical,
  ListChecks,
  Pencil,
  Plus,
  RotateCcw,
} from "lucide-react";
import { type ReactNode, useState } from "react";
import { IssueTypeBadge } from "../components/issues/IssueTypeIcon";
import { type BoardDensity, formatSlaBadge, type SlaBadgeInfo } from "../components/kanban/IssueCard";
import "../components/kanban/board.css";
import { Avatar } from "../components/ui/Avatar";
import { type Label, LabelBadge } from "../components/ui/LabelBadge";
import { SelectBox } from "../components/ui/SelectBox";
import { cn, copyTextToClipboard, getPriorityColor } from "../lib/utils";
import { type CategoryBucket, categoryColorClass } from "../lib/workflowCategories";
import { BOARD_CARD_BORDER } from "../components/kanban/boardCardClasses";

export type DemoGroupBy = "none" | "priority" | "assignee";

export interface DemoTask {
  key: string;
  title: string;
  tag: string;
  type: "Story" | "Bug" | "Task";
  priority: "Urgent" | "High" | "Medium" | "Low";
  labels: Label[];
  assignee: { id: string; name: string };
  storyPoints: number;
  subtasks?: { done: number; total: number };
  dueDate?: string;
  sla?: SlaBadgeInfo;
  flagged?: boolean;
  flagReason?: string;
}

export const demoMembers = [
  { id: "alex", name: "Alex Chen" },
  { id: "maya", name: "Maya Patel" },
  { id: "sam", name: "Sam Rivera" },
] as const;

export const tasks: DemoTask[] = [
  {
    key: "REL-12",
    title: "Write release notes",
    tag: "Docs",
    type: "Story",
    priority: "High",
    labels: [
      { id: "docs", name: "docs", color: "#3b82f6" },
      { id: "release", name: "release", color: "#8b5cf6" },
    ],
    assignee: demoMembers[0],
    storyPoints: 3,
    subtasks: { done: 2, total: 3 },
    dueDate: "Dec 12",
    sla: { remaining_minutes: 260, state: "on_track" },
  },
  {
    key: "REL-08",
    title: "Test the issue editor",
    tag: "QA",
    type: "Bug",
    priority: "Urgent",
    labels: [
      { id: "qa", name: "qa", color: "#f59e0b" },
      { id: "frontend", name: "frontend", color: "#06b6d4" },
    ],
    assignee: demoMembers[1],
    storyPoints: 2,
    subtasks: { done: 1, total: 2 },
    dueDate: "Today",
    sla: { remaining_minutes: 45, state: "at_risk" },
    flagged: true,
    flagReason: "Waiting on Safari regression check",
  },
  {
    key: "REL-04",
    title: "Design the app icon",
    tag: "Design",
    type: "Task",
    priority: "Medium",
    labels: [
      { id: "design", name: "design", color: "#ec4899" },
      { id: "branding", name: "branding", color: "#10b981" },
    ],
    assignee: demoMembers[2],
    storyPoints: 1,
    subtasks: { done: 2, total: 2 },
  },
];

export const stages = ["To do", "In progress", "Done"];
export const initial = [0, 1, 2];
const stageCategories: CategoryBucket[] = ["Todo", "InProgress", "Done"];
const stageWipLimits: Array<number | null> = [null, 3, null];

export interface CardProps {
  index: number;
  stage: number;
  density: BoardDensity;
  selectable?: boolean;
  selected?: boolean;
  onToggleSelect?: (key: string) => void;
  move: (next?: number) => void;
}
type DragProps = Pick<
  ReturnType<typeof useDraggable>,
  "setNodeRef" | "transform" | "isDragging" | "listeners" | "attributes"
>;
export interface BoardProps {
  positions: number[];
  list: boolean;
  density?: BoardDensity;
  groupBy?: DemoGroupBy;
  filterQuery?: string;
  assigneeFilter?: string | null;
  priorityFilter?: string | null;
  flaggedOnly?: boolean;
  bulkMode?: boolean;
  selectedKeys?: ReadonlySet<string>;
  onToggleSelect?: (key: string) => void;
  move: (index: number, next?: number) => void;
}

function priorityAccentClass(priority: DemoTask["priority"]) {
  switch (priority.toLowerCase()) {
    case "urgent":
      return "border-l-[3px] border-l-destructive";
    case "high":
      return "border-l-[3px] border-l-warning";
    case "medium":
      return "border-l-[3px] border-l-primary/65";
    case "low":
      return "border-l-[3px] border-l-muted-foreground/30";
    default:
      return "";
  }
}

export function matchesDemoFilter(
  task: DemoTask,
  stage: number,
  query: string,
  assigneeFilter: string | null,
  priorityFilter: string | null,
  flaggedOnly: boolean,
): boolean {
  if (assigneeFilter && task.assignee.id !== assigneeFilter) return false;
  if (priorityFilter && task.priority.toLowerCase() !== priorityFilter.toLowerCase()) return false;
  if (flaggedOnly && !(task.flagged && stage < 2)) return false;

  const trimmed = query.trim().toLowerCase();
  if (!trimmed) return true;
  if (trimmed === "status:!done") return stage !== 2;
  if (trimmed.startsWith("priority:")) {
    return task.priority.toLowerCase().includes(trimmed.slice("priority:".length));
  }
  if (trimmed.startsWith("type:")) {
    return task.type.toLowerCase().includes(trimmed.slice("type:".length));
  }
  if (trimmed.startsWith("assignee:")) {
    const val = trimmed.slice("assignee:".length);
    return val === "me"
      ? task.assignee.id === "alex"
      : task.assignee.name.toLowerCase().includes(val);
  }
  return (
    task.key.toLowerCase().includes(trimmed) ||
    task.title.toLowerCase().includes(trimmed) ||
    task.priority.toLowerCase().includes(trimmed) ||
    task.type.toLowerCase().includes(trimmed) ||
    task.assignee.name.toLowerCase().includes(trimmed) ||
    task.labels.some((l) => l.name.toLowerCase().includes(trimmed))
  );
}

export function StageColumn({
  stage,
  count,
  children,
  register,
  over,
}: {
  stage: number;
  count: number;
  children: ReactNode;
  register?: (el: HTMLElement | null) => void;
  over?: boolean;
}) {
  const wipLimit = stageWipLimits[stage];
  const overWip = wipLimit !== null && count > wipLimit;

  return (
    <section
      ref={register}
      aria-label={stages[stage]}
      data-drop-active={over || undefined}
      data-wip-overflow={overWip || undefined}
      className={cn(
        "board-column group/col motion-board-column flex min-w-0 flex-col p-3",
        overWip && "ring-2 ring-inset ring-destructive/60 bg-destructive/[0.03]",
      )}
    >
      <div className="flex min-h-6 shrink-0 items-center justify-between gap-1">
        <div className="flex min-w-0 flex-1 items-center gap-2">
          <span
            className={cn("board-status-dot", categoryColorClass(stageCategories[stage]))}
            aria-hidden="true"
          />
          <h3 className="board-column-title truncate">{stages[stage]}</h3>
          <span
            className={cn(
              "flex h-5 shrink-0 items-center justify-center rounded-full px-2 text-xs font-semibold tabular-nums",
              overWip
                ? "bg-destructive/15 text-destructive ring-1 ring-destructive/30"
                : "bg-muted text-muted-foreground",
            )}
            title={wipLimit ? `WIP limit: ${wipLimit}` : undefined}
          >
            {count}
            {wipLimit ? ` / ${wipLimit}` : ""}
          </span>
        </div>
        <span
          aria-hidden="true"
          className="rounded-md p-1 text-muted-foreground opacity-35 transition-opacity group-hover/col:opacity-80"
        >
          <Pencil className="h-3.5 w-3.5" />
        </span>
      </div>

      <div className="flex flex-1 flex-col gap-2.5 pt-2.5 pb-1">{children}</div>

      <div
        aria-hidden="true"
        className="mt-1 inline-flex min-h-8 shrink-0 items-center gap-1.5 rounded-md px-2.5 py-1.5 text-xs font-medium text-muted-foreground/75"
      >
        <Plus size={14} /> Add issue
      </div>
    </section>
  );
}

export function TaskCard({
  index,
  stage,
  density,
  selectable = false,
  selected = false,
  onToggleSelect,
  move,
  drag,
}: CardProps & { drag?: DragProps }) {
  const [copiedKey, setCopiedKey] = useState(false);
  const task = tasks[index];
  const compact = density === "compact";
  const transform = drag?.transform;
  const priorityStyle = getPriorityColor(task.priority);
  const priorityAccent = priorityAccentClass(task.priority);
  const slaBadge = stage < 2 && task.sla ? formatSlaBadge(task.sla) : null;

  return (
    <div data-demo-card={task.key}>
      <div
        ref={drag?.setNodeRef}
        {...(drag?.listeners ?? {})}
        data-issue-card
        data-density={density}
        data-dragging={drag?.isDragging || undefined}
        style={
          transform
            ? { transform: `translate3d(${transform.x}px, ${transform.y}px, 0)` }
            : undefined
        }
        className={cn(
          "board-card group relative flex flex-col cursor-grab active:cursor-grabbing",
          BOARD_CARD_BORDER,
          compact ? "gap-1.5 p-2" : "gap-2 p-3",
          priorityAccent,
          task.flagged &&
            stage < 2 &&
            "border-amber-500/60 bg-amber-500/[0.06] ring-1 ring-amber-500/25",
          selected && "border-primary bg-primary/[0.04] ring-2 ring-primary/30",
          drag?.isDragging && "z-20 border-dashed border-primary opacity-75 shadow-lg",
        )}
      >
        <div className="flex items-start gap-1.5">
          {selectable && onToggleSelect && (
            <input
              type="checkbox"
              aria-label={`Select ${task.key}`}
              checked={selected}
              onChange={() => onToggleSelect(task.key)}
              onPointerDown={(e) => e.stopPropagation()}
              onClick={(e) => e.stopPropagation()}
              className="mt-1 h-4 w-4 shrink-0 cursor-pointer accent-primary"
            />
          )}
          <div className={cn("min-w-0 flex-1", compact ? "min-h-8" : "min-h-10")}>
            <span className="board-card-key block">{task.key}</span>
            <strong
              className={cn(
                "board-card-title block break-words text-foreground",
                compact ? "mt-0.5 line-clamp-2 text-[13px]" : "mt-1 line-clamp-3",
              )}
            >
              {task.title}
            </strong>
          </div>
          <button
            type="button"
            aria-label={`Copy key ${task.key}`}
            title={copiedKey ? "Copied!" : `Copy ${task.key}`}
            onPointerDown={(e) => e.stopPropagation()}
            onClick={(e) => {
              e.stopPropagation();
              void copyTextToClipboard(task.key).then((copied) => {
                if (!copied) return;
                setCopiedKey(true);
                setTimeout(() => setCopiedKey(false), 1200);
              });
            }}
            className="grid size-7 shrink-0 place-items-center rounded-md text-muted-foreground opacity-0 transition-opacity hover:bg-muted hover:text-foreground group-hover:opacity-100 focus-visible:opacity-100"
          >
            {copiedKey ? (
              <Check size={13} className="text-emerald-500" aria-hidden="true" />
            ) : (
              <Copy size={13} aria-hidden="true" />
            )}
          </button>
          <span
            {...(drag?.attributes ?? {})}
            {...(drag?.listeners ?? {})}
            aria-hidden="true"
            className="grid size-8 shrink-0 touch-none cursor-grab place-items-center rounded-md text-muted-foreground opacity-40 transition-opacity hover:bg-muted hover:text-foreground group-hover:opacity-100 active:cursor-grabbing"
          >
            <GripVertical size={16} />
          </span>
        </div>

        {!compact && task.labels.length > 0 && (
          <div className="flex flex-wrap items-center gap-1">
            {task.labels.map((label) => (
              <LabelBadge key={label.id} label={label} className="max-w-full truncate text-xs" />
            ))}
          </div>
        )}

        {!compact && task.dueDate && stage < 2 && (
          <span
            className={cn(
              "inline-flex w-fit items-center gap-1 rounded-md px-1.5 py-0.5 text-xs font-medium",
              task.dueDate === "Today"
                ? "bg-warning/15 text-warning ring-1 ring-warning/25"
                : "px-0 py-0 font-normal text-muted-foreground",
            )}
          >
            <Calendar size={12} aria-hidden="true" />
            {task.dueDate === "Today" ? "Due today" : task.dueDate}
          </span>
        )}

        <div
          className={cn(
            "flex flex-wrap items-center gap-1.5 text-xs",
            compact ? "pt-0.5" : "border-t border-border/40 pt-2",
          )}
        >
          <IssueTypeBadge type={task.type} className="py-0" />
          {task.flagged && stage < 2 && (
            <span
              className="inline-flex items-center gap-1 rounded bg-amber-500/15 px-1.5 py-0.5 text-[11px] font-semibold text-amber-700 dark:text-amber-300"
              title={task.flagReason}
            >
              <Flag size={11} className="fill-current" aria-hidden="true" />
              Flagged
            </span>
          )}
          {slaBadge && (
            <span
              className={cn(
                "inline-flex items-center rounded px-1.5 py-0.5 text-[10px] font-semibold tabular-nums",
                slaBadge.className,
              )}
            >
              {slaBadge.label}
            </span>
          )}
          {stage === 2 && (
            <span className="inline-flex items-center gap-1 rounded bg-emerald-500/12 px-1.5 py-0.5 text-[11px] font-medium text-emerald-700 dark:text-emerald-400">
              <CheckCircle2 size={11} aria-hidden="true" />
              Done
            </span>
          )}
          <div className="ml-auto flex items-center gap-1.5">
            {!compact && task.subtasks && (
              <span
                className={cn(
                  "inline-flex items-center gap-1 rounded bg-secondary px-1.5 py-0.5 font-mono text-[11px] font-medium",
                  stage === 2 || task.subtasks.done === task.subtasks.total
                    ? "text-emerald-600 dark:text-emerald-400"
                    : "text-muted-foreground",
                )}
              >
                <ListChecks size={12} aria-hidden="true" />
                {stage === 2 ? task.subtasks.total : task.subtasks.done}/{task.subtasks.total}
              </span>
            )}
            <span className="rounded bg-secondary px-1.5 py-0.5 font-mono text-[11px] font-semibold text-foreground">
              {task.storyPoints} pts
            </span>
            <span className={cn("rounded border px-1.5 font-medium", priorityStyle)}>
              {task.priority}
            </span>
            <Avatar
              name={task.assignee.name}
              size="sm"
              className="h-5 w-5 text-[9px] ring-2 ring-card"
            />
          </div>
        </div>

        <div
          className="flex items-center justify-between gap-2 pt-0.5"
          onPointerDown={(e) => e.stopPropagation()}
        >
          {!compact && (
            <SelectBox
              aria-label={`Move ${task.key} to status`}
              value=""
              onChange={(event) => {
                const next = Number(event.target.value);
                if (!Number.isNaN(next)) move(next);
              }}
              className="max-w-[7rem]"
            >
              <option value="" disabled>
                Move…
              </option>
              {stages.map((label, s) => (
                <option key={label} value={s} disabled={s === stage}>
                  {label}
                </option>
              ))}
            </SelectBox>
          )}
          <button
            type="button"
            data-demo-action
            onClick={() => move()}
            aria-label={`${task.title}: ${stage === 2 ? "reopen" : `advance to ${stages[stage + 1]}`}`}
            className="ml-auto inline-flex items-center gap-1 rounded-md px-2 py-1 text-xs font-semibold text-primary transition-colors hover:bg-primary/10 focus-visible:outline focus-visible:outline-2 focus-visible:outline-primary"
          >
            {stage === 2 ? (
              <RotateCcw size={12} aria-hidden="true" />
            ) : (
              <ArrowRight size={12} aria-hidden="true" />
            )}
            {["Start issue", "Mark done", "Reopen"][stage]}
          </button>
        </div>
      </div>
    </div>
  );
}

export function DemoBoard({
  positions,
  list,
  density = "comfortable",
  groupBy = "none",
  filterQuery = "",
  assigneeFilter = null,
  priorityFilter = null,
  flaggedOnly = false,
  bulkMode = false,
  selectedKeys,
  onToggleSelect,
  move,
  Column = StageColumn,
  Card = TaskCard,
}: BoardProps & {
  Column?: typeof StageColumn;
  Card?: typeof TaskCard;
}) {
  const visibleIndices = tasks
    .map((task, idx) =>
      matchesDemoFilter(task, positions[idx], filterQuery, assigneeFilter, priorityFilter, flaggedOnly)
        ? idx
        : -1,
    )
    .filter((idx) => idx >= 0);

  if (list) {
    return (
      <div className="space-y-3">
        {stages.map((stageName, s) => {
          const stageTaskIndices = visibleIndices.filter((i) => positions[i] === s);
          return (
            <section
              key={stageName}
              aria-label={stageName}
              className="overflow-hidden rounded-xl border border-border bg-card"
            >
              <div className="flex items-center gap-2 border-b border-border/70 bg-secondary/40 px-3 py-2">
                <span
                  className={cn("board-status-dot", categoryColorClass(stageCategories[s]))}
                  aria-hidden="true"
                />
                <h3 className="board-column-title">{stageName}</h3>
                <span className="flex h-5 items-center justify-center rounded-full bg-muted px-2 text-xs font-semibold tabular-nums text-muted-foreground">
                  {stageTaskIndices.length}
                </span>
              </div>
              {stageTaskIndices.length === 0 ? (
                <p className="px-3 py-3 text-xs text-muted-foreground">No issues in this column</p>
              ) : (
                <ul className="divide-y divide-border/60">
                  {stageTaskIndices.map((i) => {
                    const task = tasks[i];
                    const slaBadge = s < 2 && task.sla ? formatSlaBadge(task.sla) : null;
                    return (
                      <li
                        key={task.key}
                        data-demo-card={task.key}
                        className="grid min-w-0 gap-2 px-3 py-2.5 sm:grid-cols-[minmax(0,1fr)_auto] sm:items-center sm:gap-3"
                      >
                        <div className="min-w-0">
                          <span className="block break-words text-sm font-semibold leading-snug text-foreground">
                            {task.title}
                          </span>
                          <span className="mt-0.5 inline-flex items-center gap-2 font-mono text-xs text-muted-foreground">
                            {task.key}
                            <IssueTypeBadge type={task.type} className="py-0" />
                          </span>
                        </div>
                        <div className="flex min-w-0 flex-wrap items-center gap-2 text-xs sm:justify-end">
                          {slaBadge && (
                            <span
                              className={cn(
                                "rounded px-1.5 py-0.5 text-[10px] font-semibold tabular-nums",
                                slaBadge.className,
                              )}
                            >
                              {slaBadge.label}
                            </span>
                          )}
                          <span
                            className={cn(
                              "rounded border px-1.5 py-0.5 font-medium",
                              getPriorityColor(task.priority),
                            )}
                          >
                            {task.priority}
                          </span>
                          <span className="inline-flex items-center gap-1.5 text-muted-foreground">
                            <Avatar
                              name={task.assignee.name}
                              size="xs"
                              className="h-4 w-4 text-[8px]"
                            />
                            {task.assignee.name}
                          </span>
                          <button
                            type="button"
                            data-demo-action
                            onClick={() => move(i)}
                            aria-label={`${task.title}: ${s === 2 ? "reopen" : `advance to ${stages[s + 1]}`}`}
                            className="inline-flex items-center gap-1 rounded-md border border-border px-2 py-1 text-xs font-semibold text-primary hover:bg-accent"
                          >
                            {s === 2 ? (
                              <RotateCcw size={12} aria-hidden="true" />
                            ) : (
                              <ArrowRight size={12} aria-hidden="true" />
                            )}
                            {["Start issue", "Mark done", "Reopen"][s]}
                          </button>
                        </div>
                      </li>
                    );
                  })}
                </ul>
              )}
            </section>
          );
        })}
      </div>
    );
  }

  if (groupBy !== "none") {
    const lanes =
      groupBy === "priority"
        ? (["Urgent", "High", "Medium"] as const).map((p) => ({
            id: p,
            label: p,
            indices: visibleIndices.filter((i) => tasks[i].priority === p),
          }))
        : demoMembers.map((m) => ({
            id: m.id,
            label: m.name,
            indices: visibleIndices.filter((i) => tasks[i].assignee.id === m.id),
          }));

    return (
      <div className="space-y-3">
        {lanes.map((lane) => (
          <div
            key={lane.id}
            className="overflow-hidden rounded-xl border border-border/75 bg-card/70 p-3"
          >
            <div className="mb-2.5 flex items-center gap-2 text-xs font-semibold text-foreground">
              {groupBy === "assignee" ? (
                <Avatar name={lane.label} size="xs" className="h-5 w-5 text-[9px]" />
              ) : (
                <span
                  className={cn(
                    "rounded border px-1.5 py-0.5 text-[11px]",
                    getPriorityColor(lane.label),
                  )}
                >
                  {lane.label}
                </span>
              )}
              {groupBy === "assignee" && <span>{lane.label}</span>}
              <span className="rounded-full bg-muted px-2 py-0.5 text-[11px] font-semibold tabular-nums text-muted-foreground">
                {lane.indices.length}
              </span>
            </div>
            <div className="grid grid-cols-1 gap-3 md:grid-cols-3">
              {stages.map((stageName, s) => {
                const laneStageIndices = lane.indices.filter((i) => positions[i] === s);
                return (
                  <div
                    key={stageName}
                    className="board-column flex min-w-0 flex-col gap-2 p-2.5"
                  >
                    <div className="flex items-center gap-1.5">
                      <span
                        className={cn("board-status-dot", categoryColorClass(stageCategories[s]))}
                        aria-hidden="true"
                      />
                      <span className="board-column-title">{stageName}</span>
                    </div>
                    {laneStageIndices.map((i) => (
                      <Card
                        key={tasks[i].key}
                        stage={s}
                        index={i}
                        density={density}
                        selectable={bulkMode}
                        selected={selectedKeys?.has(tasks[i].key)}
                        onToggleSelect={onToggleSelect}
                        move={(next) => move(i, next)}
                      />
                    ))}
                    {laneStageIndices.length === 0 && (
                      <div className="rounded-lg border border-dashed border-border/60 py-3 text-center text-[11px] text-muted-foreground/75">
                        Empty
                      </div>
                    )}
                  </div>
                );
              })}
            </div>
          </div>
        ))}
      </div>
    );
  }

  return (
    <div className="grid grid-cols-1 gap-3 md:grid-cols-3">
      {stages.map((stageName, s) => {
        const stageTaskIndices = visibleIndices.filter((i) => positions[i] === s);
        return (
          <Column key={stageName} stage={s} count={stageTaskIndices.length}>
            {stageTaskIndices.map((i) => (
              <Card
                key={tasks[i].key}
                stage={s}
                index={i}
                density={density}
                selectable={bulkMode}
                selected={selectedKeys?.has(tasks[i].key)}
                onToggleSelect={onToggleSelect}
                move={(next) => move(i, next)}
              />
            ))}
            {stageTaskIndices.length === 0 && (
              <div className="flex min-h-20 items-center justify-center rounded-lg border border-dashed border-border/70 px-3 py-4 text-center text-xs text-muted-foreground/80">
                No issues in this column
              </div>
            )}
          </Column>
        );
      })}
    </div>
  );
}
