import { useCallback, useRef, useState } from "react";
import type { ImportRun } from "./importRuns";

/** The numbers must stand still for longer than this before the page says that the work is resting. */
const STILL_MS = 10_000;
/** A busy answer of a step counts for this long: longer than a lane waits before it asks again. */
const BUSY_MS = 10_000;

/** What a person sees move on the page while the import runs. */
function signatureOf(run: ImportRun) {
  return JSON.stringify([run.status, run.issues, run.comments, run.files, run.sprints.state, run.sprints.imported]);
}

/** Nothing but long threads or files is left, so that is what a rest is about. */
function onlyContentIsLeft(run: ImportRun) {
  return (
    run.status === "importing" &&
    run.issues.pending === 0 &&
    run.sprints.state !== "pending" &&
    (run.comments.pending_issues > 0 || run.files.pending > 0)
  );
}

const fresh = () => ({ run: null as ImportRun | null, signature: "", movedAt: 0, busyAt: Number.NEGATIVE_INFINITY });

/**
 * Whether the last threads or files wait for another try: the steps answer `busy` and the numbers have
 * not moved for more than 10 seconds. It is true again only after the numbers stood still again.
 */
export function useRestingWork() {
  const [resting, setResting] = useState(false);
  const seen = useRef(fresh());

  const evaluate = useCallback(() => {
    const { run, movedAt, busyAt } = seen.current;
    const now = Date.now();
    setResting(run !== null && onlyContentIsLeft(run) && now - movedAt > STILL_MS && now - busyAt <= BUSY_MS);
  }, []);

  const noteRun = useCallback(
    (run: ImportRun) => {
      const signature = signatureOf(run);
      if (signature !== seen.current.signature) {
        seen.current.signature = signature;
        seen.current.movedAt = Date.now();
      }
      seen.current.run = run;
      evaluate();
    },
    [evaluate],
  );

  const noteBusy = useCallback(() => {
    seen.current.busyAt = Date.now();
    evaluate();
  }, [evaluate]);

  const forget = useCallback(() => {
    seen.current = fresh();
    setResting(false);
  }, []);

  return { resting, noteRun, noteBusy, forget };
}
