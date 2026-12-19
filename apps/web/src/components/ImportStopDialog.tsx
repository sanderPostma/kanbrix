import { useCallback, useEffect, useRef, useState } from "react";
import { contentLeft, countOf, importStarted, importedCount } from "../lib/importText";
import { hasEnded, type ImportRun } from "../lib/importRuns";
import { isAbort, reasonOf } from "../lib/importWaits";
import { Button } from "./ui/Button";
import { Modal } from "./ui/Modal";

/** What stays and what is left out when the run is stopped now. */
function Consequences({ run }: { run: ImportRun }) {
  if (!importStarted(run)) return <p>Nothing is imported yet.</p>;
  const imported = importedCount(run);
  const left = contentLeft(run);
  return (
    <>
      <p>
        {imported === 0 ? "No issues are imported yet." : `${countOf(imported, "issue stays", "issues stay")} in Kanbrix.`}
      </p>
      {run.issues.pending > 0 && <p>{`${countOf(run.issues.pending, "issue", "issues")} will not be imported.`}</p>}
      {left && <p className="first-letter:uppercase">{`${left} not copied yet, and will be left out.`}</p>}
      <p>Numbers that were reserved for issues stay as gaps, and issues that were moved keep their new number.</p>
    </>
  );
}

/** Says what stopping does, before it does it, with numbers that were read just now. */
export function ImportStopDialog({
  run,
  onRefresh,
  onStop,
  onClose,
}: {
  run: ImportRun;
  /** Reads the run again and gives it back in `run`; rejects with the server's error. */
  onRefresh: () => Promise<void>;
  /** Stops the run; rejects with the server's error. */
  onStop: () => Promise<void>;
  onClose: () => void;
}) {
  const [state, setState] = useState<"reading" | "unread" | "read" | "stopping">("reading");
  const [error, setError] = useState("");
  const refresh = useRef(onRefresh);
  refresh.current = onRefresh;
  const ended = state === "read" && hasEnded(run);
  const busy = state === "stopping";

  const read = useCallback(async () => {
    setState("reading");
    setError("");
    try {
      await refresh.current();
      setState("read");
    } catch (failure) {
      if (isAbort(failure)) return;
      setError(reasonOf(failure));
      setState("unread");
    }
  }, []);
  useEffect(() => void read(), [read]);

  async function stop() {
    setState("stopping");
    setError("");
    try {
      await onStop();
    } catch (failure) {
      if (!isAbort(failure)) setError(reasonOf(failure));
      setState("read");
    }
  }

  return (
    <Modal isOpen title="Stop this import?" onClose={busy ? () => undefined : onClose} maxWidth="md">
      <div className="space-y-3 text-sm text-foreground">
        {state === "reading" && <p role="status">Looking how far the import is…</p>}
        {ended && <p>This import has ended already. There is nothing to stop.</p>}
        {(state === "read" || busy) && !ended && <Consequences run={run} />}
        {!ended && (
          <>
            <p>A stopped import cannot be continued.</p>
            <p className="rounded-lg bg-secondary/60 p-3 text-muted-foreground">
              Want to pause instead? <strong className="font-semibold text-foreground">Just close the page.</strong> The
              import stays as it is, and you can continue it later from this page with your token.
            </p>
          </>
        )}
        {error && (
          <p role="alert" className="text-destructive">
            {error}{" "}
            {state === "unread" && (
              <button type="button" className="underline" onClick={() => void read()}>Try again</button>
            )}
          </p>
        )}
        <div className="flex flex-wrap justify-end gap-3">
          <Button type="button" variant="outline" disabled={busy} onClick={onClose}>
            {ended ? "Close" : "Keep importing"}
          </Button>
          {!ended && (
            <Button type="button" variant="destructive" isLoading={busy} disabled={state !== "read"} onClick={() => void stop()}>
              Stop import
            </Button>
          )}
        </div>
      </div>
    </Modal>
  );
}
