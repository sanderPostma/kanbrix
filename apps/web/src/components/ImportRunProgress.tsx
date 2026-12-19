import { useEffect, useState, type MutableRefObject } from "react";
import type { RunnerWait } from "../lib/importRunner";
import type { ImportRun } from "../lib/importRuns";
import { RESTING_SENTENCE, countOf, importLines, importStarted, importedCount, readingLabel, readingTitle, waitSentence } from "../lib/importText";
import { Button } from "./ui/Button";
import { ImportPhaseHeading } from "./ImportPhaseHeading";
import { ImportProgressBar } from "./ImportProgressBar";
import { ImportStopDialog } from "./ImportStopDialog";

/** What the runner waits for, counted down. Not a live region: it would speak every second. */
function WaitNotice({ wait }: { wait: RunnerWait }) {
  const [now, setNow] = useState(() => Date.now());
  useEffect(() => {
    const timer = setInterval(() => setNow(Date.now()), 1000);
    return () => clearInterval(timer);
  }, []);
  const seconds = Math.ceil((wait.until - now) / 1000);
  const sentence = seconds > 0 ? waitSentence(wait.reason, seconds) : null;
  if (!sentence) return null;
  return <p className="rounded-lg border border-amber-500/40 bg-amber-500/10 p-3 text-sm text-amber-700 dark:text-amber-300">{sentence}</p>;
}

/** Reading Jira, and then the import itself, while the page works the run. */
export function ImportRunProgress({
  run,
  phase,
  preparing,
  checking,
  wait,
  resting,
  userCaused,
  onRefresh,
  onStop,
}: {
  run: ImportRun;
  phase: "gather" | "import";
  /** The server is numbering the issues; nothing has been imported yet. */
  preparing: boolean;
  /** The start got no answer, and the page asks whether it happened. */
  checking: boolean;
  wait: RunnerWait | null;
  /** The last threads or files wait for another try. */
  resting: boolean;
  userCaused: MutableRefObject<boolean>;
  onRefresh: () => Promise<void>;
  onStop: () => Promise<void>;
}) {
  const [asking, setAsking] = useState(false);
  const gathering = phase === "gather";
  const again = importStarted(run);
  const lines = importLines(run);

  return (
    <div className="space-y-4 rounded-xl border border-border bg-secondary/20 p-4">
      <ImportPhaseHeading userCaused={userCaused}>{gathering ? readingTitle(run) : "Importing"}</ImportPhaseHeading>
      {gathering ? (
        <>
          <ImportProgressBar
            label={readingLabel(run)}
            done={run.scanned}
            total={run.total && run.total > 0 ? run.total : null}
          />
          <p className="text-sm text-muted-foreground">
            {again
              ? `Reading again what could not be read before. ${countOf(importedCount(run), "issue is", "issues are")} imported already.`
              : run.status === "listing"
                ? "Making a list of the issues first."
                : "Reading the issues one by one."}
          </p>
          <p className="text-sm text-muted-foreground">
            {again ? "" : "Nothing is imported yet. "}You can close this page and continue later.
          </p>
        </>
      ) : preparing ? (
        <p className="text-sm text-foreground">
          {checking ? "The server did not answer. Looking whether the import has started." : "Preparing: numbering the issues"}
        </p>
      ) : (
        <div className="space-y-3">
          {lines.map(line => (
            <ImportProgressBar key={line.id} label={line.label} done={line.done} total={line.total} />
          ))}
        </div>
      )}
      {wait && <WaitNotice key={wait.until} wait={wait} />}
      {resting && !preparing && <p className="text-sm text-muted-foreground">{RESTING_SENTENCE}</p>}
      {!gathering && (
        <p className="text-sm text-muted-foreground">
          Keep this page open until the import is done. If you close it, you can continue later.
        </p>
      )}
      <Button type="button" size="sm" variant="outline" disabled={preparing} onClick={() => setAsking(true)}>
        Stop import
      </Button>
      {asking && <ImportStopDialog run={run} onRefresh={onRefresh} onStop={onStop} onClose={() => setAsking(false)} />}
    </div>
  );
}
