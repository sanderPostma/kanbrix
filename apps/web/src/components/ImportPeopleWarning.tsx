import { Link } from "react-router-dom";
import type { PersonMatch } from "../lib/importRuns";
import { formatCount } from "../lib/importText";
import { Button } from "./ui/Button";

function Group({ title, children }: { title: string; children: React.ReactNode }) {
  return (
    <fieldset className="min-w-0 space-y-1">
      <legend className="text-xs font-semibold text-foreground">{title}</legend>
      <ul className="space-y-0.5 text-xs text-muted-foreground">{children}</ul>
    </fieldset>
  );
}

type Props = {
  /** The people loaded so far: the ones that are not matched by email. */
  people: PersonMatch[];
  /** How many there are in all, whatever is loaded. */
  unmatchedCount: number;
  byNameCount: number;
  hasMore?: boolean;
  loadingMore?: boolean;
  onLoadMore?: () => void;
  onCheckAgain?: () => void;
};

export function ImportPeopleWarning({
  people,
  unmatchedCount,
  byNameCount,
  hasMore,
  loadingMore,
  onLoadMore,
  onCheckAgain,
}: Props) {
  const withEmail = people.filter(p => p.matched === "none" && p.email);
  const emailHidden = people.filter(p => p.matched === "none" && !p.email);
  const byName = people.filter(p => p.matched === "name");
  if (!unmatchedCount && !byNameCount) return null;

  return (
    <div
      role="status"
      className="space-y-3 rounded-lg border border-amber-500/40 bg-amber-500/10 p-3 text-sm text-amber-700 dark:text-amber-300"
    >
      {unmatchedCount > 0 && (
        <>
          <p className="font-semibold">
            {formatCount(unmatchedCount)} {unmatchedCount === 1 ? "person" : "people"} from Jira could not be matched to a workspace member
          </p>
          <p className="text-xs">
            Reporters and comment authors fall back to you, with a note naming the original person. Assignees are left unassigned. Two members with the same name count as no match.
          </p>
        </>
      )}
      {withEmail.length > 0 && (
        <Group title="No matching member">
          {withEmail.map(p => (
            <li key={p.account_id}>{p.display_name} ({p.email})</li>
          ))}
        </Group>
      )}
      {emailHidden.length > 0 && (
        <Group title="Email hidden by Jira">
          {emailHidden.map(p => <li key={p.account_id}>{p.display_name}</li>)}
        </Group>
      )}
      {byName.length > 0 && (
        <Group title="Matched by name">
          {byName.map(p => (
            <li key={p.account_id}>{p.display_name} matched {p.member_name ?? "a member"}</li>
          ))}
        </Group>
      )}
      {hasMore && (
        <Button type="button" size="xs" variant="outline" disabled={loadingMore} onClick={onLoadMore}>
          Show more people
        </Button>
      )}
      {unmatchedCount > 0 && (
        <div className="space-y-1">
          <p className="text-xs">
            People who have joined before you start the import are matched.
          </p>
          <div className="flex flex-wrap items-center gap-3">
            <Link
              to="/members"
              target="_blank"
              rel="noopener noreferrer"
              aria-describedby="import-people-invite-hint"
              className="inline-block text-sm font-medium text-primary underline underline-offset-2"
            >
              Invite people
            </Link>
            {onCheckAgain && (
              <button type="button" onClick={onCheckAgain} className="text-sm font-medium text-primary underline underline-offset-2">
                Check again
              </button>
            )}
          </div>
          <span id="import-people-invite-hint" className="sr-only">Opens in a new tab</span>
        </div>
      )}
    </div>
  );
}
