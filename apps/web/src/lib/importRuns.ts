import { request } from "./api";
import { PlainError } from "./importWaits";

/** The routes of the import runs and the shapes of their answers, as the server sends them. */

export type RunStatus = "listing" | "scanning" | "ready" | "importing" | "finished" | "cancelled";
export type SprintsState = "none" | "pending" | "done" | "failed" | "skipped";

export type ImportRun = {
  id: string;
  provider: string;
  status: RunStatus;
  source: {
    id: string | null;
    base_url: string | null;
    project_key: string;
    project_name: string;
  };
  /** Whether comments and files are copied by the server (Jira Cloud, API v3). */
  content_copy: boolean;
  /** Who created the run, so who had Jira read. */
  created_by_name: string | null;
  created_at: string;
  /** Who started the import. Null before that, and when nobody knows any more. */
  started_by_name: string | null;
  /** When the run finished or was stopped. Null while it is open; a retry clears it. */
  finished_at: string | null;
  /** Jira's estimate while listing, the exact number after. */
  total: number | null;
  total_is_estimate: boolean;
  scanned: number;
  issues: { pending: number; created: number; updated: number; skipped: number; failed: number };
  unknown_source_count: number;
  comments: {
    pending_issues: number;
    /** The issues whose long thread is copied in the background, done or not. */
    total_issues: number;
    restricted: number;
    /** Copies that were removed because Jira no longer returns the comment. */
    removed: number;
    failed_issues: number;
  };
  files: {
    pending: number;
    copied: number;
    failed: number;
    /** The issues that have a failed file. */
    failed_issues: number;
    left_out: number;
    /** Files copied earlier that were removed because they are now in restricted comments. */
    removed: number;
  };
  /** The Jira status (its name) and the column it goes to. Null before the import is started. */
  mapping: Record<string, string> | null;
  statuses: { name: string; count: number }[];
  attachments: { count: number; bytes: number };
  sample: { external_id: string | null; title: string | null; issue_type: string | null; status: string | null }[];
  /** Null before the import is started. */
  destination: { project_id: string; project_key: string | null } | null;
  /** Null before the import is started. */
  options: { keep_source_ids: boolean; import_attachments: boolean; import_sprints: boolean } | null;
  /** The issues that got another number than the one of their Jira key, which was taken. */
  number_collision_count: number;
  sprints: {
    known: boolean;
    active: number;
    planned: number;
    completed: number;
    unknown_issues: number;
    /** The issues that Jira says are in no sprint at all: importing sprints takes them out of theirs. */
    empty_issues: number;
    state: SprintsState;
    reason: string | null;
    imported: number;
  };
};

export type Credentials = { email?: string; token: string };

export type CreateRunBody = {
  provider: "jira";
  base_url?: string;
  email?: string;
  token: string;
  target: string;
};

export type StepAnswer = {
  status: RunStatus;
  /** `listing`, `scanning`, `issues`, `sprints`, `comments` or `files`; null when nothing was worked on. */
  phase: string | null;
  units: number;
  wait_seconds: number;
  wait_reason: "rate_limited" | "busy" | null;
};

export type PersonMatch = {
  account_id: string;
  display_name: string;
  email: string | null;
  matched: "email" | "name" | "none";
  user_id: string | null;
  member_name: string | null;
};

export type PeoplePage = {
  unmatched_count: number;
  by_name_count: number;
  people: PersonMatch[];
  next: string | null;
};

export type StartBody = {
  target_project_id: string;
  status_mapping: { workflow_revision: number; status_ids: Record<string, string> };
  keep_source_ids?: boolean;
  import_attachments?: boolean;
  import_sprints?: boolean;
};

/** `202` of start: the planning goes on, ask again. */
export type Preparing = { status: "preparing" };

export type ReportSection =
  | "outcomes"
  | "number_collisions"
  | "content_failures"
  | "restricted_comments"
  | "restricted_files"
  | "removed_files"
  | "removed_comments"
  | "empty_comments";

export type ReportPage = { rows: Record<string, unknown>[]; next: string | null };

/** The first part of the query keys of the lists of runs. */
export const IMPORT_RUNS_KEY = "import-runs";

/** Whether nothing more happens to the run: it finished, or it was stopped for good. */
export const hasEnded = (run: ImportRun) => run.status === "finished" || run.status === "cancelled";

/**
 * Whether the run was started with these choices. A start that comes second is answered with the run
 * of the first one, so a mapping of somebody else shows only here. Statuses that the server left out
 * are not compared: it keeps the ones that the run has.
 */
export const startedAs = (run: ImportRun, body: StartBody) =>
  run.destination?.project_id === body.target_project_id &&
  run.options?.keep_source_ids === body.keep_source_ids &&
  run.options?.import_attachments === body.import_attachments &&
  run.options?.import_sprints === body.import_sprints &&
  Object.entries(body.status_mapping.status_ids).every(([status, column]) => (run.mapping?.[status] ?? column) === column);

/** Most rows the server gives for one page of the report. */
export const REPORT_PAGE_SIZE = 1000;

/** The server ends a step after 50 seconds, and answers a start after 20. */
const REQUEST_LIMIT_MS = 60_000;
/** To create a run the server makes up to four requests to Jira, of 15 seconds each at most. */
const CREATE_LIMIT_MS = 90_000;

/** A request that is given up when it never ends, so that the page does not wait for it for ever. */
async function send<T>(path: string, init: RequestInit & { signal?: AbortSignal }, limitMs = REQUEST_LIMIT_MS): Promise<T> {
  const own = new AbortController();
  const abort = () => own.abort();
  if (init.signal?.aborted) abort();
  init.signal?.addEventListener("abort", abort, { once: true });
  let late = false;
  const timer = setTimeout(() => {
    late = true;
    abort();
  }, limitMs);
  try {
    return await request<T>(path, { ...init, signal: own.signal });
  } catch (error) {
    throw late ? new PlainError("The server took too long to answer.") : error;
  } finally {
    clearTimeout(timer);
    init.signal?.removeEventListener("abort", abort);
  }
}

const runs = (workspaceId: string) => `/workspaces/${workspaceId}/sync/runs`;
const one = (workspaceId: string, runId: string) => `${runs(workspaceId)}/${runId}`;
const post = (body?: unknown, signal?: AbortSignal) => ({
  method: "POST",
  ...(body === undefined ? {} : { body: JSON.stringify(body) }),
  signal,
});

export const createRun = (workspaceId: string, body: CreateRunBody, signal?: AbortSignal) =>
  send<ImportRun>(runs(workspaceId), post(body, signal), CREATE_LIMIT_MS);

/** The newest runs of the workspace, in any status; the server gives 50 at most. */
export const listRuns = async (workspaceId: string, signal?: AbortSignal) =>
  (await send<{ runs: ImportRun[] }>(runs(workspaceId), { signal })).runs;

export const listOpenRuns = async (workspaceId: string, signal?: AbortSignal) =>
  (await send<{ runs: ImportRun[] }>(`${runs(workspaceId)}?open=true`, { signal })).runs;

export const getRun = (workspaceId: string, runId: string, signal?: AbortSignal) =>
  send<ImportRun>(one(workspaceId, runId), { signal });

/** Does the next piece of work. The credentials are in this request and nowhere else. */
export const stepRun = (workspaceId: string, runId: string, credentials: Credentials, signal?: AbortSignal) =>
  send<StepAnswer>(`${one(workspaceId, runId)}/step`, post({ email: credentials.email, token: credentials.token }, signal));

export function listPeople(workspaceId: string, runId: string, paging: { after?: string; limit?: number } = {}, signal?: AbortSignal) {
  const query = new URLSearchParams();
  if (paging.after !== undefined) query.set("after", paging.after);
  if (paging.limit !== undefined) query.set("limit", String(paging.limit));
  const text = query.toString();
  return send<PeoplePage>(`${one(workspaceId, runId)}/people${text ? `?${text}` : ""}`, { signal });
}

/** One call of start: the Run once the import is open, or `{status:"preparing"}` (202). */
export const startImport = (workspaceId: string, runId: string, body: StartBody, signal?: AbortSignal) =>
  send<ImportRun | Preparing>(`${one(workspaceId, runId)}/start`, post(body, signal));

export const changeMapping = (workspaceId: string, runId: string, statusIds: Record<string, string>, signal?: AbortSignal) =>
  send<ImportRun>(`${one(workspaceId, runId)}/mapping`, {
    method: "PATCH",
    body: JSON.stringify({ status_ids: statusIds }),
    signal,
  });

export const retryRun = (workspaceId: string, runId: string, signal?: AbortSignal) =>
  send<ImportRun>(`${one(workspaceId, runId)}/retry`, post(undefined, signal));

export const cancelRun = (workspaceId: string, runId: string, signal?: AbortSignal) =>
  send<ImportRun>(`${one(workspaceId, runId)}/cancel`, post(undefined, signal));

export function getReportPage(
  workspaceId: string,
  runId: string,
  section: ReportSection,
  paging: { after?: string; limit?: number } = {},
  signal?: AbortSignal,
) {
  const query = new URLSearchParams({ section });
  if (paging.after !== undefined) query.set("after", paging.after);
  query.set("limit", String(paging.limit ?? REPORT_PAGE_SIZE));
  return send<ReportPage>(`${one(workspaceId, runId)}/report?${query}`, { signal });
}
