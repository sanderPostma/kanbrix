import { ApiError } from "./api";
import {
  getRun,
  startImport,
  stepRun,
  type Credentials,
  type ImportRun,
  type StartBody,
} from "./importRuns";
import { MAX_FAILURES, NO_ANSWER, abortError, backoffSeconds, busySeconds, pause, rateLimitSeconds } from "./importWaits";

export type { Credentials };

export type RunnerStop =
  | { kind: "done"; run: ImportRun }
  | { kind: "credentials" | "unavailable" | "forbidden" | "failed" | "aborted"; message: string }
  /** `code` tells the conflicts apart, for example `IMPORT_COLUMN_MISSING` and `IMPORT_PROJECT_ARCHIVED`. */
  | { kind: "conflict"; message: string; code: string };

/** Why the runner waits, for how long, and until when (`Date.now()` scale), so the page can say so. */
export type RunnerWait = {
  /** `rate_limited` is Jira's limit, `kanbrix_busy` the one of Kanbrix itself, `busy` the routine wait of one lane. */
  reason: "rate_limited" | "kanbrix_busy" | "busy" | "unavailable";
  seconds: number;
  until: number;
};

export type DriveOptions = {
  workspaceId: string;
  runId: string;
  credentials: Credentials;
  lanes?: number;
  signal: AbortSignal;
  onRun: (run: ImportRun) => void;
  /** Called when a wait starts or gets longer: the shared ones (rate limit, back-off) and a lane's `busy`. */
  onWait?: (wait: RunnerWait) => void;
  /** Replaceable in tests so waits do not really wait. */
  sleep?: (ms: number) => Promise<void>;
};

const DEFAULT_LANES = 4;
const POLL_MS = 3000;
/** What a lane waits when a step gave no work and no reason to wait. */
const IDLE_SECONDS = 2;

const DONE = new Set(["ready", "finished", "cancelled"]);

type Shared = { until: number; promise: Promise<void> };

/**
 * Works a run until it is `ready`, `finished` or `cancelled`, or something stops it. Lanes call `step`
 * one after the other; the rate limit and the back-off are shared by all lanes because they are about
 * the account and the server, not about a lane. The credentials are in the arguments and the request
 * bodies and nowhere else. It never rejects: an error that is none of the known ones stops it with
 * the kind `failed` and the message of the server.
 */
export async function driveRun(o: DriveOptions): Promise<RunnerStop> {
  if (o.signal.aborted) return { kind: "aborted", message: "The import was stopped." };
  const own = new AbortController();
  const laneCount = Math.max(1, Math.floor(o.lanes ?? DEFAULT_LANES));
  let result: RunnerStop | undefined;
  /** The last read of the run while it goes on; no lane begins a step meanwhile. */
  let ending: Promise<void> | null = null;
  /** The run's status as last seen, `""` before anything was seen. */
  let status = "";
  /** Counts answers of steps, so that a poll that began before one does not overwrite its status. */
  let answers = 0;
  /** Counts events that all lanes wait for; lanes that were in flight during one join it, not repeat it. */
  let epoch = 0;
  let rateLimits = 0;
  let failures = 0;
  /** For each lane, how often in a row it heard `busy`. */
  const busyInRow = Array.from({ length: laneCount }, () => 0);
  let shared: Shared | null = null;
  const waiters = new Set<() => void>();

  const changed = () => new Promise<void>(resolve => void waiters.add(resolve));
  const notify = () => {
    const all = [...waiters];
    waiters.clear();
    for (const resolve of all) resolve();
  };
  const setStatus = (next: string) => {
    if (next === status) return;
    status = next;
    notify();
  };
  const stop = (stopped: RunnerStop) => {
    if (result) return;
    result = stopped;
    own.abort();
    notify();
  };
  const onAbort = () => stop({ kind: "aborted", message: "The import was stopped." });
  o.signal.addEventListener("abort", onAbort, { once: true });

  /** Every lane waits for this, and says so. A longer wait replaces a shorter one, never the reverse. */
  function shareWait(seconds: number, reason: RunnerWait["reason"]) {
    const until = Date.now() + seconds * 1000;
    if (shared && shared.until >= until) return;
    const mine: Shared = { until, promise: Promise.resolve() };
    mine.promise = pause(seconds * 1000, own.signal, o.sleep).then(() => {
      if (shared === mine) shared = null;
    });
    shared = mine;
    o.onWait?.({ reason, seconds, until });
  }

  const laneWait = (seconds: number) => pause(seconds * 1000, own.signal, o.sleep);

  async function busyWait(index: number, asked: number) {
    busyInRow[index] += 1;
    const seconds = busySeconds(busyInRow[index], asked);
    o.onWait?.({ reason: "busy", seconds, until: Date.now() + seconds * 1000 });
    await laneWait(seconds);
  }

  async function gate() {
    while (shared && !result) await shared.promise;
  }

  function rateLimited(sent: number, seconds: number | undefined, reason: "rate_limited" | "kanbrix_busy") {
    if (sent === epoch) {
      epoch += 1;
      rateLimits += 1;
    }
    shareWait(rateLimitSeconds(rateLimits, seconds), reason);
  }

  function failed(sent: number) {
    if (sent === epoch) {
      epoch += 1;
      failures += 1;
    }
    if (failures >= MAX_FAILURES) {
      stop({ kind: "unavailable", message: NO_ANSWER });
      return;
    }
    shareWait(backoffSeconds(failures), "unavailable");
  }

  /** What an error of a request to Kanbrix means for all lanes. */
  function handle(error: unknown, sent: number) {
    if (!(error instanceof ApiError)) return failed(sent);
    if (error.code === "SOURCE_CREDENTIALS") return stop({ kind: "credentials", message: error.message });
    if (error.code === "SOURCE_UNAVAILABLE" || error.status >= 500 || error.status === 408) return failed(sent);
    if (error.status === 409) return stop({ kind: "conflict", message: error.message, code: error.code });
    if (error.status === 401 || error.status === 403 || error.status === 404) {
      return stop({ kind: "forbidden", message: error.message });
    }
    // A limit of Jira is in the answer of a step; a 429 is Kanbrix itself.
    if (error.status === 429) return rateLimited(sent, error.retryAfterSeconds, "kanbrix_busy");
    stop({ kind: "failed", message: error.message });
  }

  /**
   * A step says that the work is over: the run is read once more. When somebody has set it to work
   * again meanwhile, the lanes go on.
   */
  async function lastRead() {
    // A poll that is still on its way is not repeated by the last read.
    await polling;
    while (!result) {
      await gate();
      if (result) return;
      const sent = epoch;
      try {
        const run = await getRun(o.workspaceId, o.runId, own.signal);
        if (result) return;
        o.onRun(run);
        if (DONE.has(run.status)) return stop({ kind: "done", run });
        return setStatus(run.status);
      } catch (error) {
        if (result) return;
        handle(error, sent);
      }
    }
  }
  function finish() {
    ending ??= lastRead().finally(() => {
      ending = null;
    });
    return ending;
  }

  async function lane(index: number) {
    while (!result) {
      if (ending) {
        await ending;
        continue;
      }
      // Only one lane lists: the server allows one. Until the status is known the others wait too.
      if (index > 0 && (status === "" || status === "listing")) {
        await changed();
        continue;
      }
      await gate();
      if (result) break;
      if (ending) continue;
      const sent = epoch;
      let answer: Awaited<ReturnType<typeof stepRun>>;
      try {
        answer = await stepRun(o.workspaceId, o.runId, o.credentials, own.signal);
      } catch (error) {
        if (result) break;
        // While the run is read for the last time, that read decides.
        if (!ending) handle(error, sent);
        continue;
      }
      if (result) break;
      answers += 1;
      setStatus(answer.status);
      if (DONE.has(answer.status)) {
        await finish();
        // At work after all: a moment for the server, so that two answers that differ are no race.
        if (!result) await laneWait(IDLE_SECONDS);
        continue;
      }
      if (answer.units > 0) {
        rateLimits = 0;
        failures = 0;
        busyInRow.fill(0);
      }
      if (answer.wait_seconds > 0) {
        if (answer.wait_reason === "rate_limited") rateLimited(sent, answer.wait_seconds, "rate_limited");
        else await busyWait(index, answer.wait_seconds);
      } else if (answer.units === 0) {
        // A step that gives neither work nor a wait must not make the lane spin.
        await laneWait(IDLE_SECONDS);
      }
    }
  }

  let polling: Promise<void> | undefined;
  async function poll() {
    const stamp = answers;
    try {
      const run = await getRun(o.workspaceId, o.runId, own.signal);
      if (result || ending) return;
      o.onRun(run);
      if (stamp === answers) setStatus(run.status);
      if (DONE.has(run.status)) stop({ kind: "done", run });
    } catch (error) {
      if (result) return;
      if (error instanceof ApiError && (error.status === 401 || error.status === 403 || error.status === 404)) {
        stop({ kind: "forbidden", message: error.message });
      }
    }
  }
  const tick = () => {
    if (polling || result || ending) return;
    polling = poll().finally(() => {
      polling = undefined;
    });
  };

  tick();
  const timer = setInterval(tick, POLL_MS);
  try {
    // The status decides how many lanes work, so it is read before the first step.
    await polling;
    await Promise.all(Array.from({ length: laneCount }, (_, index) => lane(index)));
    await polling;
  } catch (error) {
    // Nothing above should throw; if it does, the caller still gets an answer, not a rejection.
    stop({ kind: "failed", message: error instanceof Error ? error.message : "The import stopped unexpectedly." });
  } finally {
    clearInterval(timer);
    o.signal.removeEventListener("abort", onAbort);
  }
  return result ?? { kind: "aborted", message: "The import was stopped." };
}

/**
 * Starts the import and repeats the call every 3 seconds while the server is still planning (202).
 * Resolves with the Run once it is importing. Rejects with the error of the server (409 and the
 * rest), or with an `AbortError` when the signal aborts; no call is made after that.
 */
export async function startRun(o: {
  workspaceId: string;
  runId: string;
  body: StartBody;
  signal: AbortSignal;
  sleep?: (ms: number) => Promise<void>;
}): Promise<ImportRun> {
  for (;;) {
    if (o.signal.aborted) throw abortError();
    const answer = await startImport(o.workspaceId, o.runId, o.body, o.signal);
    if (answer.status !== "preparing") return answer as ImportRun;
    await pause(POLL_MS, o.signal, o.sleep);
  }
}
