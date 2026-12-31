import { ChevronRight } from "lucide-react";
import { type ReactNode, useState } from "react";
import type {
  BuildState,
  DevelopmentBranch,
  DevelopmentPullRequest,
  DevelopmentRepository,
  DevelopmentSource,
} from "../../lib/api/development";
import { cn } from "../../lib/utils";
import { Button } from "../ui/Button";
import { SelectBox } from "../ui/SelectBox";

export type OverviewRow = DevelopmentPullRequest | DevelopmentBranch;

/** What every table needs to know about the window it is in. */
export interface Shared {
  showSource: boolean;
  canEdit: boolean;
  newTab?: boolean;
  onLeave?: () => void;
  remove: (item: OverviewRow, button: HTMLElement) => void;
}

export const itemLabel = (item: OverviewRow) => ("number" in item ? `pull request #${item.number}` : `branch ${item.name}`);

export const isGitHubAddress = (url: string | null): url is string => !!url?.startsWith("https://github.com/");

export const linkStyle = "block min-w-0 truncate text-primary hover:underline";

const rose = "bg-rose-500/15 text-rose-700 dark:text-rose-300";
const amber = "bg-amber-500/15 text-amber-700 dark:text-amber-300";
const emerald = "bg-emerald-500/15 text-emerald-700 dark:text-emerald-300";
const plain = "bg-secondary text-muted-foreground";

/** How a result is named and coloured, for a build and for what an item's builds say together. */
export const results: Record<BuildState, { word: string; style: string }> = {
  failure: { word: "Failed", style: rose },
  running: { word: "Running", style: amber },
  queued: { word: "Queued", style: plain },
  success: { word: "Passed", style: emerald },
  cancelled: { word: "Cancelled", style: plain },
  neutral: { word: "Neutral", style: plain },
  action_required: { word: "Needs approval", style: amber },
  skipped: { word: "Skipped", style: plain },
};

export const repositoryKey = (item: { source: DevelopmentSource; repository_ref: string }) =>
  `${item.source}:${item.repository_ref}`;

export const sourceNames: Record<DevelopmentSource, string> = { github: "GitHub", kanbrix: "Kanbrix" };

export const cell = "min-w-0 break-words px-2 py-1 align-top max-lg:block lg:py-2";

export function Table({ columns, actions, children }: { columns: [string, string][]; actions: boolean; children: ReactNode }) {
  return (
    <table className="w-full table-fixed text-left text-sm max-lg:block">
      <thead className="text-xs text-muted-foreground max-lg:sr-only">
        <tr>
          {columns.map(([label, width]) => <th key={label} scope="col" className={cn("px-2 py-1 font-medium", width)}>{label}</th>)}
          {actions && <th scope="col" className="w-32 px-2 py-1"><span className="sr-only">Actions</span></th>}
        </tr>
      </thead>
      <tbody className="max-lg:block">{children}</tbody>
    </table>
  );
}

/** With an item, people who may edit issues can take it off this issue. */
export function Row({ item, children, shared }: { item?: OverviewRow; children: ReactNode; shared: Shared }) {
  return (
    <tr className="border-t border-border/60 max-lg:block max-lg:py-2">
      {children}
      {item && shared.canEdit && (
        <td className={cn(cell, "lg:text-right")}>
          <Button type="button" size="xs" variant="ghost" data-correction
            aria-label={`Not this issue: ${itemLabel(item)} in ${item.repository}`}
            onClick={event => shared.remove(item, event.currentTarget)}>
            Not this issue
          </Button>
        </td>
      )}
    </tr>
  );
}

/** The whole name: the end tells repositories of one owner apart. What does not fit goes below the owner. */
function RepositoryName({ item: { repository, source } }: { item: DevelopmentRepository }) {
  const slash = source === "github" ? repository.indexOf("/") + 1 : 0;
  return (
    <span className="block font-medium">
      {slash > 0 && <span className="text-muted-foreground">{repository.slice(0, slash)}</span>}
      <span className="inline-block max-w-full">{repository.slice(slash)}</span>
    </span>
  );
}

export function RepositoryCell({ item, shared }: { item: DevelopmentRepository; shared: Shared }) {
  return (
    <td className={cell}>
      <RepositoryName item={item} />
      {shared.showSource && (
        <span className="rounded border border-border px-1 text-[11px] text-muted-foreground">{sourceNames[item.source]}</span>
      )}
    </td>
  );
}

/** A list with a repository filter once it spans more than five repositories. */
export function Filtered<T extends DevelopmentRepository>({ items, empty, children }: {
  items: T[];
  empty: string;
  children: (shown: T[]) => ReactNode;
}) {
  const [chosen, setChosen] = useState("");
  if (items.length === 0) return <p className="text-sm text-muted-foreground">{empty}</p>;
  const repositories = new Map(items.map(item => [repositoryKey(item), item]));
  const filter = repositories.size > 5 && repositories.has(chosen) ? chosen : "";
  return (
    <div className="space-y-2">
      {repositories.size > 5 && (
        <SelectBox aria-label="Repository" value={filter} onChange={event => setChosen(event.target.value)}>
          <option value="">All repositories</option>
          {[...repositories].map(([key, item]) => (
            <option key={key} value={key}>{item.repository} ({sourceNames[item.source]})</option>
          ))}
        </SelectBox>
      )}
      {children(filter ? items.filter(item => repositoryKey(item) === filter) : items)}
    </div>
  );
}

export function Disclosure({ label, children }: { label: string; children: ReactNode }) {
  const [open, setOpen] = useState(false);
  return (
    <div className="space-y-2">
      <button type="button" aria-expanded={open} onClick={() => setOpen(!open)}
        className="flex min-h-8 items-center gap-1.5 text-sm font-semibold">
        <ChevronRight className={cn("size-4 text-muted-foreground", open && "rotate-90")} aria-hidden="true" />
        {label}
      </button>
      {open && children}
    </div>
  );
}
