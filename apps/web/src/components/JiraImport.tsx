import { useEffect, useState } from "react";
import { useWorkspace } from "../context/WorkspaceContext";
import type { RunnerWait } from "../lib/importRunner";
import type { ImportRun } from "../lib/importRuns";
import { WAITING, alreadyStarted, countOf, formatCount, importLines, importedCount, percentOf, readingLabel, reviewHeading, stoppedSummary } from "../lib/importText";
import { useImportAnnouncement } from "../lib/useImportAnnouncement";
import { useImportSession, type Action } from "../lib/useImportSession";
import { useToast } from "./ui/Toast";
import { ImportConnectForm } from "./ImportConnectForm";
import { ImportOpenRuns } from "./ImportOpenRuns";
import { ImportRunProgress } from "./ImportRunProgress";
import { ImportRecentRuns } from "./ImportRecentRuns";
import { ImportRunCancelled, ImportRunResult } from "./ImportRunResult";
import { ImportRunReview } from "./ImportRunReview";
import { ImportRunStopped } from "./ImportRunStopped";

/** What a screen reader hears for the page as it is: the phase, and its progress in tenths. */
function announcement(run: ImportRun | null, phase: string, waiting: RunnerWait["reason"] | undefined) {
  if (waiting && waiting !== "busy") return { key: `${phase}:${waiting}`, percent: null, message: WAITING[waiting] };
  if (!run) return { key: phase, percent: null, message: "" };
  switch (phase) {
    case "gather":
      return { key: phase, percent: percentOf(run.scanned, run.total), message: readingLabel(run) };
    case "review":
      return { key: phase, percent: null, message: run.destination ? `${reviewHeading(run)}.` : `${countOf(run.total ?? 0, "Jira ticket is", "Jira tickets are")} ready to review.` };
    case "import": {
      // What is being worked on: the issues first, then what is left of the sprints, threads and files.
      const lines = importLines(run);
      const line = lines.find(item => item.done < item.total) ?? lines[lines.length - 1];
      return { key: `${phase}:${line?.id}`, percent: line ? percentOf(line.done, line.total) : null, message: line?.label ?? "Importing." };
    }
    case "finished":
      return { key: phase, percent: null, message: "The import has finished." };
    case "stopped":
    case "cancelled":
      return { key: phase, percent: null, message: stoppedSummary(run) };
    default:
      return { key: phase, percent: null, message: "" };
  }
}

/**
 * The import of a Jira project in steps: connect, read, review, start, import, and what comes after.
 * The run is saved on the server, so the page can be closed and the run continued later.
 */
export function JiraImport({ workspaceId, onWorking }: { workspaceId: string; onWorking?: (working: boolean) => void }) {
  const { refreshProjects } = useWorkspace();
  const { toast } = useToast();
  const [email, setEmail] = useState("");
  const session = useImportSession(workspaceId, {
    refreshProjects,
    onError: message => toast(message, "error"),
    onFinished: run =>
      toast(`Synced ${formatCount(importedCount(run))} tickets into ${run.destination?.project_key ?? run.source.project_key}`, "success"),
  });
  const { run, phase, stopped, wait, busy, problem, userCaused } = session;
  const problemOf = (...actions: Action[]) => (problem && actions.includes(problem.at) ? problem.text : "");
  const preparing = phase === "import" && run?.status === "ready";
  // After every render the phase that the user asked for has been drawn: the next one comes by itself.
  useEffect(() => {
    userCaused.current = false;
  });

  const working = phase === "gather" || phase === "import";
  useEffect(() => onWorking?.(working), [working, onWorking]);
  useEffect(() => {
    if (phase !== "import") return;
    const warn = (event: BeforeUnloadEvent) => {
      event.preventDefault();
      event.returnValue = "";
    };
    window.addEventListener("beforeunload", warn);
    return () => window.removeEventListener("beforeunload", warn);
  }, [phase]);

  const heard = announcement(run, phase, wait?.reason);
  const spoken = useImportAnnouncement(heard.key, heard.percent, heard.message);

  return (
    <div className="space-y-4">
      <p data-testid="import-announcer" aria-live="polite" role="status" className="sr-only">{spoken}</p>
      {phase === "connect" && (
        <>
          <ImportConnectForm email={email} onEmailChange={setEmail} busy={busy === "connect"} error={problemOf("connect")} onConnect={connection => void session.connect(connection)} />
          <ImportOpenRuns
            workspaceId={workspaceId}
            email={email}
            onEmailChange={setEmail}
            onContinue={(open, credentials) => {
              setEmail(credentials.email ?? "");
              session.resume(open, credentials);
            }}
            onStopped={session.adopt}
          />
          <ImportRecentRuns
            workspaceId={workspaceId}
            opening={busy === "open"}
            problem={problemOf("open")}
            onShow={ended => void session.open(ended)}
          />
        </>
      )}
      {run && session.otherChoices && (
        <p role="status" className="rounded-lg border border-amber-500/40 bg-amber-500/10 p-3 text-sm text-amber-700 dark:text-amber-300">
          {alreadyStarted(run)}
        </p>
      )}
      {run && (phase === "gather" || phase === "import") && (
        <ImportRunProgress
          run={run}
          phase={phase}
          preparing={preparing}
          checking={session.checking}
          wait={wait}
          resting={session.resting}
          userCaused={userCaused}
          onRefresh={session.refresh}
          onStop={session.stop}
        />
      )}
      {run?.status === "ready" && !stopped && (
        <ImportRunReview
          run={run}
          workspaceId={workspaceId}
          userCaused={userCaused}
          hidden={preparing}
          error={problemOf("start")}
          commentsFailed={session.commentsFailed}
          onChange={session.clearProblem}
          onStart={session.start}
          onBack={session.reset}
        />
      )}
      {run && phase === "stopped" && stopped && (
        <ImportRunStopped
          run={run}
          stopped={stopped}
          workspaceId={workspaceId}
          email={email}
          onEmailChange={setEmail}
          busy={busy === "repair"}
          hasToken={session.hasToken()}
          userCaused={userCaused}
          onGoOn={session.goOn}
          onRepair={session.repair}
          problem={problemOf("repair")}
          onRefresh={session.refresh}
          onStop={session.stop}
          onBack={session.reset}
        />
      )}
      {run && phase === "finished" && (
        <ImportRunResult
          run={run}
          workspaceId={workspaceId}
          email={email}
          onEmailChange={setEmail}
          busy={busy === "retry"}
          problem={problemOf("retry")}
          userCaused={userCaused}
          onRetry={credentials => void session.retry(credentials)}
          onAnother={session.reset}
        />
      )}
      {run && phase === "cancelled" && <ImportRunCancelled run={run} workspaceId={workspaceId} userCaused={userCaused} onAnother={session.reset} />}
    </div>
  );
}
