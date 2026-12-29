import { ChevronRight } from "lucide-react";
import { type KeyboardEvent, type MouseEvent, type ReactNode, useId, useLayoutEffect, useRef, useState } from "react";
import { Link } from "react-router-dom";
import type {
  DevelopmentBranch,
  DevelopmentPlace,
  DevelopmentPullRequest,
  DevelopmentSource,
  IssueDevelopmentData,
  PullRequestState,
  ReviewVerdict,
} from "../../lib/api/development";
import { cn, formatRelativeTime } from "../../lib/utils";
import { Avatar } from "../ui/Avatar";
import { Button } from "../ui/Button";
import { Modal } from "../ui/Modal";
import { SelectBox } from "../ui/SelectBox";
import { correctionLabel, useDevelopmentCorrections } from "./developmentCorrections";

const reasons: Record<DevelopmentPlace, string> = {
  branch: "Found in the branch name",
  title: "Found in the title",
  closes: "Closes this issue",
  description: "Named in the description",
};
const verdicts: Record<ReviewVerdict, string> = {
  approved: "approved",
  changes_requested: "changes requested",
  commented: "commented",
  dismissed: "dismissed",
  requested: "review requested",
};
const stateStyles: Record<PullRequestState, string> = {
  draft: "bg-secondary text-muted-foreground",
  open: "bg-emerald-500/15 text-emerald-700 dark:text-emerald-300",
  merged: "bg-purple-500/15 text-purple-700 dark:text-purple-300",
  closed: "bg-rose-500/15 text-rose-700 dark:text-rose-300",
};
const sourceNames: Record<DevelopmentSource, string> = { github: "GitHub", kanbrix: "Kanbrix" };

const isOpenPull = (pull: DevelopmentPullRequest) => pull.state === "open" || pull.state === "draft";

const counted = (number: number, one: string, many: string) => `${number} ${number === 1 ? one : many}`;

/** Says whose branches are missing, so that nobody takes the list for complete. */
export function UnreadBranches({ names = [] }: { names?: string[] }) {
  if (!names.length) return null;
  const shown = names.slice(0, 3).join(", ");
  const rest = names.length > 3 ? ` and ${names.length - 3} more` : "";
  return <p className="text-xs text-muted-foreground">Could not read the branches of {shown}{rest}.</p>;
}

function summarize({ branches, pull_requests: pulls, unread = [] }: IssueDevelopmentData) {
  const open = pulls.filter(isOpenPull).length;
  const merged = pulls.filter(pull => pull.state === "merged").length;
  const waiting = branches.filter(branch => branch.pull_request === null).length;
  if (open || waiting) {
    const total = open + merged;
    const parts: string[] = [];
    if (open) {
      parts.push(total === 1 ? "the pull request is open"
        : `${open} of ${total} pull requests ${open === 1 ? "is" : "are"} open`);
    }
    if (waiting) {
      parts.push(waiting === 1 ? "1 branch has no pull request" : `${waiting} branches have no pull request`);
    }
    return `Not finished: ${parts.join(", ")}`;
  }
  // With branches missing, nothing says that the work is done.
  if (unread.length) {
    return `${counted(branches.length, "branch", "branches")}, ${counted(pulls.length, "pull request", "pull requests")}`;
  }
  if (merged) return merged === 1 ? "The pull request is merged" : `All ${merged} pull requests are merged`;
  return pulls.length || branches.length ? "No open pull requests" : "No branches or pull requests";
}

type OverviewRow = DevelopmentPullRequest | DevelopmentBranch;

function overviewRows({ branches, pull_requests: pulls }: IssueDevelopmentData): OverviewRow[] {
  const rank = (row: OverviewRow) => {
    if (!("state" in row)) return 1;
    return isOpenPull(row) ? 0 : row.state === "merged" ? 2 : 3;
  };
  const time = (row: OverviewRow) =>
    Date.parse(("state" in row ? row.updated_at : row.last_commit?.at) ?? "") || 0;
  return [...pulls, ...branches.filter(branch => branch.pull_request === null)]
    .sort((a, b) => rank(a) - rank(b) || time(b) - time(a));
}

const repositoryKey = (item: { source: DevelopmentSource; repository_ref: string }) =>
  `${item.source}:${item.repository_ref}`;

/** What every table needs to know about the window it is in. */
interface Shared {
  showSource: boolean;
  canEdit: boolean;
  newTab?: boolean;
  onLeave?: () => void;
  remove: (item: OverviewRow, button: HTMLElement) => void;
}

function ItemLink({ item, pullId, text, shared: { newTab, onLeave } }: {
  item: OverviewRow;
  pullId?: string | null;
  text: string;
  shared: Shared;
}) {
  const className = "block min-w-0 truncate";
  const linkClassName = cn(className, "text-primary hover:underline");
  if (item.source === "github" && item.url?.startsWith("https://github.com/")) {
    return <a className={linkClassName} title={text} href={item.url} target="_blank" rel="noopener noreferrer">{text}</a>;
  }
  if (item.source === "kanbrix" && item.project_id) {
    const search = new URLSearchParams({ project: item.project_id, repository: item.repository_ref });
    if (pullId) search.set("pull", pullId);
    const leave = (event: MouseEvent) => {
      // With a modifier the page opens elsewhere and the issue stays.
      if (!event.ctrlKey && !event.metaKey && !event.shiftKey && !event.altKey) onLeave?.();
    };
    return (
      <Link className={linkClassName} title={text} to={`/code?${search}`}
        {...(newTab ? { target: "_blank", rel: "noopener noreferrer" } : { onClick: leave })}>
        {text}
      </Link>
    );
  }
  return <span className={className} title={text}>{text}</span>;
}

const cell = "min-w-0 break-words px-2 py-1 align-top max-md:block md:py-2";

function Table({ columns, actions, children }: { columns: [string, string][]; actions: boolean; children: ReactNode }) {
  return (
    <table className="w-full table-fixed text-left text-sm max-md:block">
      <thead className="text-xs text-muted-foreground max-md:sr-only">
        <tr>
          {columns.map(([label, width]) => <th key={label} scope="col" className={cn("px-2 py-1 font-medium", width)}>{label}</th>)}
          {actions && <th scope="col" className="w-32 px-2 py-1"><span className="sr-only">Actions</span></th>}
        </tr>
      </thead>
      <tbody className="max-md:block">{children}</tbody>
    </table>
  );
}

function Row({ item, children, shared }: { item: OverviewRow; children: ReactNode; shared: Shared }) {
  const label = "number" in item ? `pull request #${item.number}` : `branch ${item.name}`;
  return (
    <tr className="border-t border-border/60 max-md:block max-md:py-2">
      {children}
      {shared.canEdit && (
        <td className={cn(cell, "md:text-right")}>
          <Button type="button" size="xs" variant="ghost" data-correction
            aria-label={`Not this issue: ${label} in ${item.repository}`}
            onClick={event => shared.remove(item, event.currentTarget)}>
            Not this issue
          </Button>
        </td>
      )}
    </tr>
  );
}

function RepositoryCell({ item, shared }: { item: OverviewRow; shared: Shared }) {
  return (
    <td className={cell}>
      <span className="block truncate font-medium" title={item.repository}>{item.repository}</span>
      {shared.showSource && (
        <span className="rounded border border-border px-1 text-[11px] text-muted-foreground">{sourceNames[item.source]}</span>
      )}
    </td>
  );
}

function Reason({ place }: { place: DevelopmentPlace }) {
  return <span className="block text-xs text-muted-foreground">{reasons[place]}</span>;
}

function PullTable({ rows, shared, withAuthor }: { rows: OverviewRow[]; shared: Shared; withAuthor?: boolean }) {
  return (
    <Table actions={shared.canEdit}
      columns={[["Repository", "w-[18%]"], ["Pull request", ""], ["Review", "w-[18%]"], ["Updated", "w-[13%]"]]}>
      {rows.map(item => {
        const updated = "state" in item ? item.updated_at : item.last_commit?.at;
        return (
          <Row key={`${repositoryKey(item)}:${"state" in item ? `#${item.number}` : `branch ${item.name}`}`} item={item} shared={shared}>
            <RepositoryCell item={item} shared={shared} />
            <td className={cell}>
              {"state" in item ? (
                <>
                  <div className="flex min-w-0 items-center gap-2">
                    <span className="shrink-0 font-mono text-xs">#{item.number}</span>
                    <span className={cn("shrink-0 rounded-full px-2 text-[11px] font-semibold uppercase", stateStyles[item.state])}>
                      {item.state}
                    </span>
                    <ItemLink item={item} pullId={item.id} text={item.title} shared={shared} />
                  </div>
                  <span className="block truncate text-xs text-muted-foreground"
                    title={`${item.source_branch} → ${item.target_branch}`}>
                    {item.source_branch} → {item.target_branch}
                  </span>
                  <Reason place={item.place} />
                  {withAuthor && (
                    <span className="mt-1 flex min-w-0 items-center gap-1.5 text-xs">
                      {item.author && <span aria-hidden="true"><Avatar name={item.author} size="xs" /></span>}
                      <span className="truncate" title={item.author ?? undefined}>{item.author ?? "Unknown author"}</span>
                    </span>
                  )}
                </>
              ) : (
                <>
                  <div className="flex min-w-0 gap-1">
                    branch <ItemLink item={item} text={item.name} shared={shared} />
                  </div>
                  <span className="sr-only">, </span>
                  <span className="block text-xs text-muted-foreground">no pull request yet</span>
                  <Reason place={item.place} />
                </>
              )}
            </td>
            <td className={cn(cell, "text-xs")}>
              {"state" in item && item.reviewers.length > 0 ? item.reviewers.map(reviewer => (
                <span key={reviewer.name} className="block">
                  {reviewer.name}: {verdicts[reviewer.verdict]}
                </span>
              )) : <span className="text-muted-foreground">{"state" in item ? "No reviewers" : "-"}</span>}
            </td>
            <td className={cn(cell, "text-xs text-muted-foreground")}>
              <span className="md:hidden">Updated </span>
              {updated ? <time dateTime={updated}>{formatRelativeTime(updated)}</time> : "-"}
            </td>
          </Row>
        );
      })}
    </Table>
  );
}

function BranchTable({ branches, pulls, shared }: {
  branches: DevelopmentBranch[];
  pulls: DevelopmentPullRequest[];
  shared: Shared;
}) {
  return (
    <Table actions={shared.canEdit}
      columns={[["Repository", "w-[18%]"], ["Branch", ""], ["Last commit", "w-[28%]"], ["Pull request", "w-[13%]"]]}>
      {branches.map(branch => {
        const pull = pulls.find(other => other.number === branch.pull_request && repositoryKey(other) === repositoryKey(branch));
        const commit = branch.last_commit;
        return (
          <Row key={`${repositoryKey(branch)}:${branch.name}`} item={branch} shared={shared}>
            <RepositoryCell item={branch} shared={shared} />
            <td className={cell}>
              <ItemLink item={branch} text={branch.name} shared={shared} />
              <Reason place={branch.place} />
            </td>
            <td className={cn(cell, "text-xs")}>
              {commit ? (
                <>
                  <span className="block truncate" title={commit.title}>{commit.title}</span>
                  <span className="block truncate text-muted-foreground">
                    {commit.author && <>{commit.author}, </>}
                    <time dateTime={commit.at}>{formatRelativeTime(commit.at)}</time>
                  </span>
                </>
              ) : "-"}
            </td>
            <td className={cn(cell, "text-xs")}>
              {pull ? <ItemLink item={pull} pullId={pull.id} text={`#${pull.number}`} shared={shared} />
                : branch.pull_request !== null ? `#${branch.pull_request}` : "No pull request yet"}
            </td>
          </Row>
        );
      })}
    </Table>
  );
}

/** A list with a repository filter once it spans more than five repositories. */
function Filtered<T extends OverviewRow>({ items, empty, children }: {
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

function Disclosure({ label, children }: { label: string; children: ReactNode }) {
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

type Tab = "overview" | "branches" | "pulls";

export function DevelopmentWindow({ issueId, issueKey, data, canEditIssues, newTab, onClose, onLeave }: {
  issueId: string;
  issueKey: string;
  data: IssueDevelopmentData;
  canEditIssues: boolean;
  newTab?: boolean;
  onClose: () => void;
  onLeave?: () => void;
}) {
  const id = useId();
  const [tab, setTab] = useState<Tab>("overview");
  const { remove, showAgain } = useDevelopmentCorrections(issueId);
  const panel = useRef<HTMLDivElement>(null);
  const focusAfter = useRef<HTMLElement[]>([]);

  /** The button pressed goes away: focus goes on to the next one, else the previous one, else the panel. */
  function keepFocus(button: HTMLElement) {
    const buttons = [...button.closest("table, ul")!.querySelectorAll<HTMLElement>("[data-correction]")];
    const index = buttons.indexOf(button);
    focusAfter.current = [buttons[index + 1], buttons[index - 1], panel.current!].filter(Boolean);
  }

  useLayoutEffect(() => {
    void data;
    if (!focusAfter.current.length) return;
    focusAfter.current.find(element => element.isConnected)?.focus();
    focusAfter.current = [];
  }, [data]);
  const { branches, pull_requests: pulls, mentioned, removed, last_heard_at: heard } = data;
  const sources = new Set([...branches, ...pulls, ...mentioned, ...removed].map(item => item.source));
  const shared: Shared = {
    showSource: sources.size > 1,
    canEdit: canEditIssues,
    newTab,
    onLeave,
    remove: (item, button) => {
      keepFocus(button);
      void remove(item);
    },
  };
  const rows = overviewRows(data);
  const tabs: { key: Tab; label: string; count?: number }[] = [
    { key: "overview", label: "Overview" },
    { key: "branches", label: "Branches", count: branches.length },
    { key: "pulls", label: "Pull requests", count: pulls.length },
  ];

  function moveTab(event: KeyboardEvent<HTMLButtonElement>, index: number) {
    const target = {
      ArrowLeft: (index + tabs.length - 1) % tabs.length,
      ArrowRight: (index + 1) % tabs.length,
      Home: 0,
      End: tabs.length - 1,
    }[event.key];
    if (target === undefined) return;
    event.preventDefault();
    setTab(tabs[target].key);
    document.getElementById(`${id}-${tabs[target].key}`)?.focus();
  }

  return (
    <Modal isOpen onClose={onClose} title={`Development ${issueKey}`} maxWidth="issue">
      <div className="space-y-4">
        <div role="tablist" aria-label="Development" className="flex flex-wrap gap-1 border-b border-border pb-2">
          {tabs.map(({ key, label, count }, index) => (
            <button key={key} id={`${id}-${key}`} type="button" role="tab" aria-selected={tab === key}
              aria-controls={`${id}-panel`} tabIndex={tab === key ? 0 : -1}
              onClick={() => setTab(key)} onKeyDown={event => moveTab(event, index)}
              className={cn("rounded-lg px-3 py-1.5 text-sm font-medium",
                tab === key ? "bg-primary/10 text-primary" : "text-muted-foreground hover:bg-secondary/70")}>
              {label}{count !== undefined && <> <span className="tabular-nums">{count}</span></>}
            </button>
          ))}
        </div>

        <div ref={panel} tabIndex={-1} id={`${id}-panel`} role="tabpanel" aria-labelledby={`${id}-${tab}`} className="space-y-4">
          {tab === "overview" && (
            <>
              <p className="text-sm font-medium">{summarize(data)}</p>
              <UnreadBranches names={data.unread} />
              {rows.length > 0 && <PullTable rows={rows} shared={shared} />}
              {mentioned.length > 0 && (
                <Disclosure label={`Mentioned in (${mentioned.length})`}>
                  <PullTable rows={mentioned} shared={shared} />
                </Disclosure>
              )}
            </>
          )}
          {tab === "branches" && (
            <Filtered key="branches" items={branches} empty="No branch names this issue.">
              {shown => <BranchTable branches={shown} pulls={[...pulls, ...mentioned]} shared={shared} />}
            </Filtered>
          )}
          {tab === "pulls" && (
            <Filtered key="pulls" items={pulls} empty="No pull request names this issue in its branch or title.">
              {shown => <PullTable rows={shown} shared={shared} withAuthor />}
            </Filtered>
          )}
        </div>

        {removed.length > 0 && (
          <Disclosure label={`Removed (${removed.length})`}>
            <ul className="divide-y divide-border/60 text-sm">
              {removed.map(entry => (
                <li key={`${repositoryKey(entry)}:${entry.kind}:${entry.item}`}
                  className="flex flex-wrap items-center justify-between gap-2 py-2">
                  <div className="min-w-0 flex-1">
                    <p className="break-all">
                      <span className="font-medium">{entry.repository}</span>{" "}
                      {entry.kind === "pull_request" ? <span>#{entry.item}</span> : <>branch <span>{entry.item}</span></>}
                      {shared.showSource && <span className="text-xs text-muted-foreground"> ({sourceNames[entry.source]})</span>}
                    </p>
                    {entry.title !== null && <p className="truncate text-muted-foreground" title={entry.title}>{entry.title}</p>}
                  </div>
                  {canEditIssues && (
                    <Button type="button" size="xs" variant="outline" data-correction
                      aria-label={`Show again: ${correctionLabel(entry)} in ${entry.repository}`}
                      onClick={event => {
                        keepFocus(event.currentTarget);
                        void showAgain(entry);
                      }}>
                      Show again
                    </Button>
                  )}
                </li>
              ))}
            </ul>
          </Disclosure>
        )}

        {heard && sources.has("github") && (
          <p className="text-xs text-muted-foreground">Last heard from GitHub {formatRelativeTime(heard)}</p>
        )}
      </div>
    </Modal>
  );
}
