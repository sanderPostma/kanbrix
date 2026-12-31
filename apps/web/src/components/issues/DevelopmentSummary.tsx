import { useQuery, useQueryClient } from "@tanstack/react-query";
import { useEffect, useRef, useState } from "react";
import { useAuth } from "../../context/AuthContext";
import { useLiveDevelopment } from "../../context/useLiveDevelopment";
import {
  type DevelopmentPullRequest,
  developmentQueryKey,
} from "../../lib/api/development";
import { cn } from "../../lib/utils";
import { Button } from "../ui/Button";
import { DevelopmentWindow, UnreadBranches } from "./DevelopmentWindow";
import { readDevelopment } from "./developmentCorrections";

function useDevelopment(issueId: string) {
  const client = useQueryClient();
  return useQuery({ queryKey: developmentQueryKey(issueId), queryFn: () => readDevelopment(client, issueId) });
}

/** "1 open, 1 merged": how many pull requests are in each state. Drafts are open. */
function countStates(pulls: DevelopmentPullRequest[]) {
  // What needs attention comes first.
  return (["open", "merged", "closed"] as const).map(state => {
    const number = pulls.filter(pull => (pull.state === "draft" ? "open" : pull.state) === state).length;
    return number ? `${number} ${state}` : "";
  }).filter(Boolean).join(", ");
}

const countBranches = (number: number) => `${number} ${number === 1 ? "branch" : "branches"}`;

/** What the closed panel says about the issue; nothing without branches or pull requests. */
export function useDevelopmentHeadline(issueId: string) {
  const { data, isError } = useDevelopment(issueId);
  if (!data) return isError ? "Could not load" : undefined;
  if (data.pull_requests.length) {
    const states = countStates(data.pull_requests);
    return <span title={states}><span className="sr-only">Pull requests: </span>{states}</span>;
  }
  return data.branches.length ? countBranches(data.branches.length) : undefined;
}

/** As high as the summary, so that what is below does not move when the answer arrives. */
function Placeholder({ className }: { className?: string }) {
  return (
    <div aria-hidden="true" className={cn("invisible space-y-2 border-b pb-3 text-sm", className)}>
      <div className="space-y-1"><p>&nbsp;</p><p>&nbsp;</p></div>
      <div className="h-7" />
    </div>
  );
}

export function DevelopmentSummary({ issueId, issueKey, canEditIssues, newTab, onLeave }: {
  issueId: string;
  issueKey: string;
  canEditIssues: boolean;
  /** Set while leaving would lose something: links to Kanbrix then open in a new tab. */
  newTab?: boolean;
  /** Called when a link leads away from the issue. */
  onLeave?: () => void;
}) {
  const { user } = useAuth();
  useLiveDevelopment(issueId, user?.id);
  const query = useDevelopment(issueId);
  const [open, setOpen] = useState(false);
  const wasOpen = useRef(false);
  const showAll = useRef<HTMLButtonElement>(null);

  useEffect(() => {
    if (wasOpen.current && !open) showAll.current?.focus();
    wasOpen.current = open;
  }, [open]);

  const data = query.data;
  if (!data) {
    return query.isError ? (
      <div className="grid">
        <Placeholder className="[grid-area:1/1]" />
        <p role="alert" className="text-xs [grid-area:1/1]">Could not load branches and pull requests.{" "}
          <button type="button" className="text-primary underline" onClick={() => void query.refetch()}>Retry</button>
        </p>
      </div>
    ) : <Placeholder />;
  }
  const { branches, pull_requests: pulls, mentioned, removed, unread = [] } = data;
  if (!open && ![branches, pulls, mentioned, removed, unread].some(list => list.length)) return null;

  const states = countStates(pulls);

  return (
    <div className="space-y-2 border-b border-border/70 pb-3 text-sm">
      <div className="space-y-1">
        <p>{countBranches(branches.length)}</p>
        <div className="flex flex-wrap items-center justify-between gap-x-2">
          <p>{pulls.length} {pulls.length === 1 ? "pull request" : "pull requests"}</p>
          {states && <p className="text-xs text-muted-foreground">{states}</p>}
        </div>
        <UnreadBranches names={unread} />
      </div>
      <div className="flex">
        <Button ref={showAll} type="button" size="xs" variant="outline" onClick={() => setOpen(true)}>Show all</Button>
      </div>
      {open && (
        <DevelopmentWindow issueId={issueId} issueKey={issueKey} data={data} canEditIssues={canEditIssues}
          newTab={newTab} onClose={() => setOpen(false)} onLeave={onLeave} />
      )}
    </div>
  );
}
