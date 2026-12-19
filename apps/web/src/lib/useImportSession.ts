import { useEffect, useMemo, useRef, useState, type MutableRefObject } from "react";
import { useQueryClient } from "@tanstack/react-query";
import { ApiError } from "./api";
import {
  IMPORT_RUNS_KEY,
  cancelRun,
  changeMapping,
  createRun,
  getRun,
  hasEnded,
  retryRun,
  startedAs,
  type Credentials,
  type ImportRun,
  type StartBody,
} from "./importRuns";
import { driveRun, startRun, type RunnerStop, type RunnerWait } from "./importRunner";
import { askAgain, isAbort, isUnanswered, reasonOf } from "./importWaits";
import { createPageSession, type Ask } from "./pageSession";
import { useRestingWork } from "./useRestingWork";

/** What stops a run by itself; the user's own stop and the end of the work are not in it. */
export type Stopped = Exclude<RunnerStop, { kind: "done" | "aborted" }>;

export type Phase = "connect" | "gather" | "review" | "import" | "stopped" | "finished" | "cancelled";

/** What a person can set going and wait for. */
export type Action = "connect" | "open" | "start" | "retry" | "repair" | "stop";

/** Between two reloads of the destination project while an import goes on. */
const RELOAD_MS = 30_000;

export function phaseOf(run: ImportRun | null, stopped: Stopped | null, starting: boolean): Phase {
  if (!run) return "connect";
  if (stopped) return "stopped";
  switch (run.status) {
    case "listing":
    case "scanning":
      return "gather";
    case "ready":
      return starting ? "import" : "review";
    case "importing":
      return "import";
    case "finished":
      return "finished";
    default:
      return "cancelled";
  }
}

export type Connection = { baseUrl: string; email: string; token: string; target: string };

export type ImportSession = {
  run: ImportRun | null;
  phase: Phase;
  /** Why the work stopped by itself, with the run as it was. */
  stopped: Stopped | null;
  /** The wait of all lanes, until it ends. */
  wait: RunnerWait | null;
  /** The last threads or files wait for another try, and the numbers do not move. */
  resting: boolean;
  /** The action that is on its way, except a stop: its dialog says so itself. */
  busy: Action | null;
  /** A start got no answer, and the page asks whether it happened. */
  checking: boolean;
  /** Why the last action failed. */
  problem: { at: Action; text: string } | null;
  /** The run was started with other choices than the ones made here. */
  otherChoices: boolean;
  /** Before the retry made here, whether comments had failed; undefined when nobody knows. */
  commentsFailed: boolean | undefined;
  /** True from a user action until the page that follows has been drawn: the heading may take focus. */
  userCaused: MutableRefObject<boolean>;
  /** Whether the page holds a token for the run. */
  hasToken: () => boolean;
  clearProblem: () => void;
  // The actions never reject, except `stop` and `refresh`: those are for the dialog, which says why.
  connect: (connection: Connection) => Promise<unknown>;
  /** Takes up a run that was left, with a token for it. */
  resume: (run: ImportRun, credentials: Credentials) => void;
  /** Shows the result of a run that has ended. */
  open: (run: ImportRun) => Promise<unknown>;
  /** Shows a run that was just stopped from the list. */
  adopt: (run: ImportRun) => void;
  /** Goes on after a stop by itself: with new credentials, or with the ones the page still holds. */
  goOn: (credentials?: Credentials) => void;
  /** Resolves to true when the run can still be started and the choices have to be looked at again. */
  start: (body: StartBody) => Promise<boolean | undefined>;
  /** Stops for good. Rejects with the server's error. */
  stop: () => Promise<void>;
  /** Gives back what failed, then works the run again. */
  retry: (credentials: Credentials) => Promise<unknown>;
  /** Puts columns in the mapping of the run, then goes on. Resolves to true when that worked. */
  repair: (statuses: Record<string, string>) => Promise<boolean | undefined>;
  /** Reads the run again. Rejects with the server's error. */
  refresh: () => Promise<void>;
  /** Back to the start of the page. The run stays as it is. */
  reset: () => void;
};

/**
 * One import at a time: the run, the runner that works it, the token and what the page has to
 * tell. The token lives in a ref only; it is dropped when the page is left and when the run ends,
 * is stopped, or is refused. `take` is the one place that decides what follows from a run; an answer,
 * an error or an end that belongs to an earlier session changes nothing.
 */
export function useImportSession(
  workspaceId: string,
  hooks: { refreshProjects: () => Promise<void>; onError: (message: string) => void; onFinished: (run: ImportRun) => void },
): ImportSession {
  const client = useQueryClient();
  const [run, setRun] = useState<ImportRun | null>(null);
  const [stopped, setStopped] = useState<Stopped | null>(null);
  const [wait, setWait] = useState<RunnerWait | null>(null);
  const [busy, setBusy] = useState<Action | null>(null);
  const [checking, setChecking] = useState(false);
  const [problem, setProblem] = useState<ImportSession["problem"]>(null);
  const [otherChoices, setOtherChoices] = useState(false);
  const [commentsFailed, setCommentsFailed] = useState<boolean | undefined>();
  const userCaused = useRef(false);
  const callbacks = useRef(hooks);
  callbacks.current = hooks;
  const { resting, noteRun, noteBusy, forget } = useRestingWork();

  const actions = useMemo(() => {
    let token: Credentials | null = null;
    let driver: AbortController | null = null;
    /** The run as it is shown, and the status that `take` saw last. */
    let current: ImportRun | null = null;
    let taken: ImportRun["status"] | null = null;
    let lastReload = 0;
    let expiry: ReturnType<typeof setTimeout> | undefined;
    // A stop has a dialog of its own that says that it is on its way.
    const session = createPageSession<Action>(underway => setBusy(underway.find(action => action !== "stop") ?? null));

    function halt() {
      driver?.abort();
      driver = null;
      clearTimeout(expiry);
      setWait(null);
      forget();
    }

    /** A new session, at the start of the page. */
    function renew() {
      session.next();
      halt();
      token = null;
      current = null;
      taken = null;
      setRun(null);
      setStopped(null);
      setProblem(null);
      setOtherChoices(false);
      setCommentsFailed(undefined);
    }

    function show(next: ImportRun) {
      current = next;
      setRun(next);
      noteRun(next);
    }

    function complain(at: Action, text: string) {
      setProblem({ at, text });
      callbacks.current.onError(text);
    }

    /** The lists of runs are not what they were: the ones on the page are loaded again, the others forgotten. */
    function forgetLists() {
      const queryKey = [IMPORT_RUNS_KEY, workspaceId];
      client.removeQueries({ queryKey, type: "inactive" });
      void client.invalidateQueries({ queryKey });
    }

    /** Reloads what is shown of the destination project, and its counters. */
    function reload(of: ImportRun | null) {
      lastReload = Date.now();
      const project = of?.destination?.project_id;
      if (project) void client.invalidateQueries({ predicate: query => query.queryKey.includes(project) });
      void callbacks.current.refreshProjects().catch(() => undefined);
    }

    /** Decides which screen follows from a run, and what is cleaned up with it. */
    function take(next: ImportRun) {
      const before = taken;
      const moved = before !== next.status;
      const ended = hasEnded(next);
      taken = next.status;
      setStopped(null);
      setProblem(null);
      show(next);
      if (moved) forgetLists();
      if (before && moved && (ended || next.status === "importing")) reload(next);
      if (!ended && next.status !== "ready") return drive(next);
      halt();
      if (!ended) return;
      token = null;
      if (before && moved && next.status === "finished") callbacks.current.onFinished(next);
    }

    function drive(target: ImportRun) {
      halt();
      setStopped(null);
      if (!token) return;
      const controller = new AbortController();
      driver = controller;
      const mine = () => driver === controller;
      void driveRun({
        workspaceId,
        runId: target.id,
        credentials: token,
        signal: controller.signal,
        onRun: next => {
          if (!mine()) return;
          show(next);
          if (next.status === "importing" && Date.now() - lastReload >= RELOAD_MS) reload(next);
        },
        onWait: next => {
          if (!mine()) return;
          // The routine wait of one lane says nothing about the wait that all of them are in.
          if (next.reason === "busy") return noteBusy();
          setWait(next);
          clearTimeout(expiry);
          expiry = setTimeout(() => setWait(null), Math.max(0, next.until - Date.now()));
        },
      }).then(result => {
        if (!mine()) return;
        if (result.kind === "done") return take(result.run);
        halt();
        if (result.kind === "aborted") return;
        if (result.kind === "credentials" || result.kind === "forbidden") token = null;
        setStopped(result);
        reload(current);
        // The server answers: what it says now may be newer than the last poll, or the end of the run.
        if (result.kind !== "unavailable" && result.kind !== "forbidden") void refresh().catch(() => undefined);
      });
    }

    /** An action of a person. It never rejects: the page says why it failed. */
    async function act<T>(action: Action, work: (ask: Ask) => Promise<T>): Promise<T | undefined> {
      setProblem(null);
      try {
        return await session.once(action, work);
      } catch (error) {
        if (!isAbort(error)) complain(action, reasonOf(error));
        return undefined;
      }
    }

    /**
     * Makes a call that changes the run. When there is no answer, a conflict or a 429, the run itself says
     * what became of it. Rejects with the error when the run is `still` what it was.
     */
    async function change(
      ask: Ask,
      id: string,
      call: (signal: AbortSignal) => Promise<ImportRun>,
      still: (now: ImportRun) => boolean,
    ) {
      try {
        return await ask(call);
      } catch (error) {
        const unsure = isUnanswered(error) || (error instanceof ApiError && (error.status === 409 || error.status === 429));
        if (!unsure) throw error;
        setChecking(isUnanswered(error));
        const now = await ask(signal => askAgain(() => getRun(workspaceId, id, signal), signal));
        if (!still(now)) return now;
        show(now);
        throw error;
      }
    }

    async function refresh() {
      if (!current) return;
      const { id } = current;
      const now = await session.asking()(signal => getRun(workspaceId, id, signal));
      if (hasEnded(now)) take(now);
      else show(now);
    }

    return {
      refresh,
      reset() {
        userCaused.current = true;
        renew();
      },
      connect({ baseUrl, email, token: secret, target }: Connection) {
        if (session.underway("connect")) return Promise.resolve();
        renew();
        const login = { email: email.trim() || undefined, token: secret.trim() };
        const body = { provider: "jira" as const, base_url: baseUrl.trim() || undefined, target: target.trim(), ...login };
        return act("connect", async ask => {
          const created = await ask(signal => createRun(workspaceId, body, signal)).catch((error: unknown) => {
            // Without an answer the run may be there all the same.
            if (isUnanswered(error)) forgetLists();
            throw error;
          });
          token = login;
          userCaused.current = true;
          take(created);
        });
      },
      resume(open: ImportRun, credentials: Credentials) {
        renew();
        token = credentials;
        taken = open.status;
        userCaused.current = true;
        show(open);
        drive(open);
      },
      open(ended: ImportRun) {
        if (session.underway("open")) return Promise.resolve();
        renew();
        return act("open", async ask => {
          const now = await ask(signal => getRun(workspaceId, ended.id, signal));
          if (!hasEnded(now)) {
            forgetLists();
            return complain("open", "This import is at work again. Continue it from the unfinished imports.");
          }
          userCaused.current = true;
          take(now);
        });
      },
      adopt(ended: ImportRun) {
        renew();
        userCaused.current = true;
        take(ended);
      },
      goOn(credentials?: Credentials) {
        if (credentials) token = credentials;
        if (!current) return;
        userCaused.current = true;
        drive(current);
      },
      start(body: StartBody) {
        return act("start", async ask => {
          if (!current) return false;
          const { id } = current;
          userCaused.current = true;
          setChecking(false);
          try {
            const starting = (signal: AbortSignal) => startRun({ workspaceId, runId: id, body, signal });
            const now = await change(ask, id, starting, run => run.status === "ready");
            setOtherChoices((now.status === "importing" || now.status === "finished") && !startedAs(now, body));
            take(now);
            return false;
          } catch (error) {
            if (isAbort(error)) throw error;
            const status = error instanceof ApiError ? error.status : 0;
            if (status === 403 || status === 404) {
              renew();
              void callbacks.current.refreshProjects().catch(() => undefined);
              complain("connect", `The import could not be started. ${reasonOf(error)}`);
              return false;
            }
            complain(
              "start",
              isUnanswered(error)
                ? `The import has not started. ${reasonOf(error)} Try again.`
                : `Could not start the import. ${reasonOf(error)}`,
            );
            return status === 409;
          }
        });
      },
      async stop() {
        await session.once("stop", async ask => {
          if (!current) return;
          const { id } = current;
          const now = await change(ask, id, signal => cancelRun(workspaceId, id, signal), run => !hasEnded(run));
          session.next();
          userCaused.current = true;
          take(now);
        });
      },
      retry(credentials: Credentials) {
        return act("retry", async ask => {
          if (!current) return;
          const { id, comments } = current;
          const now = await change(ask, id, signal => retryRun(workspaceId, id, signal), run => run.status === "finished");
          setCommentsFailed(comments.failed_issues > 0);
          setOtherChoices(false);
          token = credentials;
          userCaused.current = true;
          take(now);
        });
      },
      repair(statuses: Record<string, string>) {
        return act("repair", async ask => {
          if (!current) return false;
          const { id } = current;
          const repairing = (signal: AbortSignal) => changeMapping(workspaceId, id, statuses, signal);
          const now = await change(ask, id, repairing, run => run.status === "importing");
          userCaused.current = true;
          take(now);
          return true;
        });
      },
      hasToken: () => token !== null,
      clearProblem: () => setProblem(null),
    };
  }, [client, forget, noteBusy, noteRun, workspaceId]);

  // Leaving the page ends the session: the runner, the requests and the token with it.
  useEffect(() => actions.reset, [actions]);

  return {
    run,
    phase: phaseOf(run, stopped, busy === "start"),
    stopped,
    wait,
    resting,
    busy,
    checking,
    problem,
    otherChoices,
    commentsFailed,
    userCaused,
    ...actions,
  };
}
