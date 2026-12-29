import { useEffect, useRef, useState } from "react";
import { useQuery, useQueryClient } from "@tanstack/react-query";
import { useWorkspace } from "../context/WorkspaceContext";
import { ApiError, request } from "../lib/api";
import { downloadExport } from "../lib/issueExport";
import { Button } from "./ui/Button";
import { useToast } from "./ui/Toast";

type RenumberMove = {
  issue_id: string;
  title: string;
  external_id: string | null;
  from: number;
  to: number;
  reason: "jira_id" | "moved_for_jira_id";
};
type RenumberConflict = { issue_id: string; title: string; external_id: string; number: number };
type RenumberPlan = {
  project_key: string;
  plan_id: string;
  moves: RenumberMove[];
  conflicts: RenumberConflict[];
};

const SHOWN_MOVES = 100;
const TITLE_LENGTH = 80;
const UNCONFIRMED = "Could not confirm the renumbering.";
// What to say above the list that was fetched after a POST that did not renumber it.
const FETCHED_AGAIN = {
  changed: {
    list: "The issues changed in the meantime. This is the new list.",
    nothing: "The issues changed in the meantime. No issue needs another number.",
  },
  unconfirmed: {
    list: `${UNCONFIRMED} This is the current state.`,
    nothing: `${UNCONFIRMED} No issue needs another number now.`,
  },
};

function shortTitle(title: string) {
  const characters = Array.from(title);
  return characters.length > TITLE_LENGTH ? `${characters.slice(0, TITLE_LENGTH - 1).join("")}…` : title;
}

function renumberedSentence(count: number) {
  return `${count} ${count === 1 ? "issue was" : "issues were"} renumbered.`;
}

function downloadList(plan: RenumberPlan) {
  downloadExport(JSON.stringify(plan, null, 2), `${plan.project_key}-renumbering.json`, "application/json");
}

type JiraNumbersProps = { workspaceId: string; projectId: string; paused: boolean };

/** Tells which issues of a project are off their Jira number, and renumbers them. */
export function JiraNumbers({ paused, ...project }: JiraNumbersProps) {
  // Unmounted while paused, so that the check starts afresh once the import is done.
  return paused ? null : <NumberCheck {...project} />;
}

function NumberCheck({ workspaceId, projectId }: Omit<JiraNumbersProps, "paused">) {
  const { refreshProjects } = useWorkspace();
  const client = useQueryClient();
  const { toast } = useToast();
  const path = `/workspaces/${workspaceId}/projects/${projectId}/renumber`;
  const queryKey = ["jira-numbers", workspaceId, projectId];
  const check = useQuery({
    queryKey,
    queryFn: ({ signal }) => request<RenumberPlan>(path, { signal }),
    retry: false,
    staleTime: 0,
    refetchOnWindowFocus: false,
    // A list from an earlier visit may have been carried out since.
    gcTime: 0,
    // Fails instead of waiting while the browser is offline.
    networkMode: "always",
  });
  const [open, setOpen] = useState(false);
  // The list being posted. It stays on the screen, whatever the check returns meanwhile.
  const [posted, setPosted] = useState<RenumberPlan | null>(null);
  const [done, setDone] = useState<RenumberPlan | null>(null);
  const [failure, setFailure] = useState<keyof typeof FETCHED_AGAIN | { refused: string } | null>(null);
  const postingRef = useRef(false);
  const showButton = useRef<HTMLButtonElement>(null);
  const resultLine = useRef<HTMLParagraphElement>(null);
  // The button that had the focus is gone with the list.
  useEffect(() => { if (done) resultLine.current?.focus(); }, [done]);
  // A check that runs again has no error until it answers, so the last one is kept.
  const lastError = useRef<unknown>(null);
  if (check.error) lastError.current = check.error;

  async function refreshLists() {
    await refreshProjects();
    await client.invalidateQueries();
  }

  async function renumber(plan: RenumberPlan) {
    if (postingRef.current) return;
    postingRef.current = true;
    setPosted(plan);
    setFailure(null);
    let result: RenumberPlan | null = null;
    let error: unknown = null;
    try {
      result = await request<RenumberPlan>(path, { method: "POST", body: JSON.stringify({ plan_id: plan.plan_id }) });
    } catch (err) {
      error = err;
    }
    // A status below 500 is the server's answer and nothing was written. Anything else
    // (a network failure, a proxy's 502 or 504) may have carried the renumbering out.
    const answer = error instanceof ApiError && error.status < 500 ? error : null;
    if (result) {
      setDone(result);
      toast(renumberedSentence(result.moves.length), "success");
    } else if (answer && answer.status !== 409) {
      setFailure({ refused: answer.message || "Could not renumber issues." });
    } else {
      // The posted list is out of date: drop it, also when fetching the new one fails.
      await client.resetQueries({ queryKey, exact: true });
      setFailure(answer ? "changed" : "unconfirmed");
      setOpen(true);
    }
    postingRef.current = false;
    setPosted(null);
    if (!answer) await refreshLists();
  }

  function close() {
    setOpen(false);
    setFailure(null);
    showButton.current?.focus();
  }

  if (done) {
    return (
      <div className="flex flex-wrap items-center gap-3">
        <p ref={resultLine} tabIndex={-1} role="status" className="text-sm font-medium text-emerald-600 dark:text-emerald-400">
          {renumberedSentence(done.moves.length)}
        </p>
        <Button type="button" size="sm" variant="outline" onClick={() => downloadList(done)}>
          Download list
        </Button>
      </div>
    );
  }

  const plan = posted ?? check.data;
  if (!plan) {
    const unconfirmed = failure === "unconfirmed";
    const forbidden = lastError.current instanceof ApiError && lastError.current.status === 403;
    // Counts the failures since the last reset, so it stays up while the check runs again.
    if (!check.errorUpdateCount || (forbidden && !unconfirmed)) return null;
    return (
      <div className="flex flex-wrap items-center gap-3 text-sm">
        {unconfirmed
          ? <p role="alert" className="text-destructive">{UNCONFIRMED}</p>
          : <p className="text-muted-foreground">Could not check the Jira numbers.</p>}
        <Button type="button" size="sm" variant="outline" disabled={check.isFetching} onClick={() => void check.refetch()}>
          Try again
        </Button>
      </div>
    );
  }

  const { moves, conflicts } = plan;
  const alert = typeof failure === "string"
    ? FETCHED_AGAIN[failure][moves.length ? "list" : "nothing"]
    : failure?.refused;
  if (!moves.length && !alert) return null;

  const offNumber = moves.filter(move => move.reason === "jira_id").length;
  const movesSentence = `${moves.length} ${moves.length === 1 ? "issue" : "issues"} of ${plan.project_key} will get another number.`;
  const conflictsSentence = conflicts.length === 1
    ? "1 issue has the same Jira number as another issue and does not get it."
    : `${conflicts.length} issues have the same Jira number as another issue and do not get it.`;
  const posting = posted !== null;

  return (
    <div className="space-y-4">
      {moves.length > 0 && (
        <div className="flex flex-wrap items-center gap-3">
          <p role="status" className="text-sm font-medium text-foreground">
            {offNumber === 1 ? "1 issue does not have its Jira number." : `${offNumber} issues do not have their Jira number.`}
          </p>
          <Button ref={showButton} type="button" size="sm" variant="outline" disabled={posting} aria-expanded={open}
            onClick={() => open ? close() : setOpen(true)}>
            {open ? "Hide" : "Show"}
          </Button>
        </div>
      )}
      {alert && <p role="alert" className="text-sm text-destructive">{alert}</p>}

      {open && moves.length > 0 && (
        <div className="space-y-4">
          <div className="space-y-1 text-sm font-medium text-foreground">
            <p>{movesSentence}</p>
            {conflicts.length > 0 && <p>{conflictsSentence}</p>}
          </div>

          <div className="overflow-x-auto rounded-lg border border-border/60 bg-card">
            <table aria-label="Issues that will get another number" className="w-full text-left text-xs">
              <thead className="bg-secondary/40 text-muted-foreground">
                <tr>
                  <th scope="col" className="px-3 py-2 font-medium">Current key</th>
                  <th scope="col" className="px-3 py-2 font-medium">New key</th>
                  <th scope="col" className="px-3 py-2 font-medium">Reason</th>
                  <th scope="col" className="px-3 py-2 font-medium">Title</th>
                </tr>
              </thead>
              <tbody className="divide-y divide-border/50">
                {moves.slice(0, SHOWN_MOVES).map(move => (
                  <tr key={move.issue_id}>
                    <td className="whitespace-nowrap px-3 py-2 font-mono">{`${plan.project_key}-${move.from}`}</td>
                    <td className="whitespace-nowrap px-3 py-2 font-mono">{`${plan.project_key}-${move.to}`}</td>
                    <td className="px-3 py-2">{move.reason === "jira_id" ? "Matches Jira" : "Makes room"}</td>
                    <td className="px-3 py-2"><span title={move.title}>{shortTitle(move.title)}</span></td>
                  </tr>
                ))}
              </tbody>
            </table>
            {moves.length > SHOWN_MOVES && (
              <p className="px-3 py-2 text-xs text-muted-foreground">{`and ${moves.length - SHOWN_MOVES} more`}</p>
            )}
          </div>

          <p className="max-w-prose text-sm text-muted-foreground">
            Older references to a key that changed hands will not update its new issue. Emails that mention such a key become new issues. This cannot be undone.
          </p>

          <div className="flex flex-wrap items-center justify-between gap-3">
            <Button type="button" size="sm" variant="outline" disabled={posting} onClick={() => downloadList(plan)}>
              Download list
            </Button>
            <div className="flex flex-wrap gap-2">
              <Button type="button" size="sm" variant="secondary" disabled={posting} onClick={close}>
                Cancel
              </Button>
              <Button type="button" size="sm" variant="destructive" isLoading={posting} onClick={() => void renumber(plan)}>
                {`Renumber ${moves.length} ${moves.length === 1 ? "issue" : "issues"}`}
              </Button>
            </div>
          </div>
        </div>
      )}
    </div>
  );
}
