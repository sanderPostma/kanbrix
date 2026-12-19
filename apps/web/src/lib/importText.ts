import { formatRelativeTime } from "./utils";
import type { RunnerWait } from "./importRunner";
import type { ImportRun } from "./importRuns";

/** The words and numbers of the Jira import page, so that the components stay about layout. */

const counts = new Intl.NumberFormat("en-US");

/** `12300` as "12,300". */
export const formatCount = (value: number) => counts.format(value);

/** "1 issue", "12,300 issues". */
export const countOf = (value: number, one: string, many: string) =>
  `${formatCount(value)} ${value === 1 ? one : many}`;

/** Megabytes with one decimal below a gigabyte, gigabytes above. */
export function formatSize(bytes: number) {
  return bytes >= 1_000_000_000 ? `${(bytes / 1_000_000_000).toFixed(1)} GB` : `${(bytes / 1_000_000).toFixed(1)} MB`;
}

/** A Jira status as a person reads it; Jira can send an empty one. */
export const statusLabel = (status: string) => status.trim() || "No Jira status";

/** The issues of the run that are in Kanbrix because of it. */
export const importedCount = (run: ImportRun) => run.issues.created + run.issues.updated;

/** Every issue of the run, whatever became of it. */
export const totalCount = (run: ImportRun) =>
  run.total ?? run.issues.pending + importedCount(run) + run.issues.skipped + run.issues.failed;

/** What is left of a run that is working or waiting: nothing is imported before the import starts. */
export const importStarted = (run: ImportRun) => run.status === "importing" || run.destination !== null;

export const sprintTotal = (run: ImportRun) => run.sprints.active + run.sprints.planned + run.sprints.completed;

export function percentOf(done: number, total: number | null) {
  if (!total || total <= 0) return null;
  return Math.max(0, Math.min(100, (done / total) * 100));
}

/** "Reading Jira", or that it is read again: after a retry, for the issues that could not be read before. */
export const readingTitle = (run: ImportRun) => (importStarted(run) ? "Reading Jira again" : "Reading Jira");

/** The text of the bar while Jira is read. "about" only while the total is an estimate. */
export function readingLabel(run: ImportRun) {
  const total = run.total && run.total > 0 ? run.total : null;
  if (total === null) return `${readingTitle(run)}: ${formatCount(run.scanned)} issues`;
  return `${readingTitle(run)}: ${formatCount(run.scanned)} of ${run.total_is_estimate ? "about " : ""}${formatCount(total)} issues`;
}

/** The host of the Jira site. Two sites can have a project with the same key. */
export function siteOf({ source }: ImportRun) {
  return source.base_url ? new URL(source.base_url).host : null;
}

/** `KEY (example.atlassian.net) into "Example project"`. `destinationName` is the Kanbrix project, when known. */
function routeOf(run: ImportRun, destinationName: string | null) {
  const into = run.destination ? ` into "${destinationName ?? run.destination.project_key ?? "a project"}"` : "";
  const site = siteOf(run);
  return `${run.source.project_key}${site ? ` (${site})` : ""}${into}`;
}

/** ", started by Jane Doe". Before a start there is only the person who had Jira read. */
function byWhom(run: ImportRun) {
  const started = importStarted(run);
  const name = (started && run.started_by_name) || run.created_by_name;
  return name ? `, ${started ? "started" : "read"} by ${name}` : "";
}

const importedOf = (run: ImportRun) => `${formatCount(importedCount(run))} of ${formatCount(totalCount(run))} imported`;

/** One line of the list of unfinished imports. */
export function describeOpenRun(run: ImportRun, destinationName: string | null) {
  const reading = run.status === "listing" || run.status === "scanning";
  let state: string;
  if (importStarted(run)) state = `${reading ? "reading Jira again, " : ""}${importedOf(run)}`;
  else state = reading ? "reading Jira" : "not started yet";
  return `${routeOf(run, destinationName)}: ${state}. Opened ${formatRelativeTime(run.created_at)}${byWhom(run)}.`;
}

/** What became of the issues: "240 created, 0 updated, 0 skipped, 10 failed". */
export const outcomeOf = ({ issues }: ImportRun) =>
  `${formatCount(issues.created)} created, ${formatCount(issues.updated)} updated, ${formatCount(issues.skipped)} skipped, ${formatCount(issues.failed)} failed`;

/** Whether comments, files or sprints failed, which the numbers of the issues do not say. */
export const contentFailed = (run: ImportRun) =>
  run.comments.failed_issues > 0 || run.files.failed > 0 || run.sprints.state === "failed";

/** One line of the list of recent imports: finished, or stopped for good. */
export function describeRecentRun(run: ImportRun, destinationName: string | null) {
  const finished = run.status === "finished";
  const started = importStarted(run);
  const outcome = finished ? outcomeOf(run) : started ? importedOf(run) : "nothing imported";
  const content = finished && contentFailed(run) ? " Some comments, files or sprints failed." : "";
  const when = run.finished_at ? ` ${formatRelativeTime(run.finished_at)}` : "";
  return `${routeOf(run, destinationName)}: ${outcome}.${content} ${finished ? "Finished" : "Stopped"}${when}${byWhom(run)}.`;
}

const listOf = (parts: string[], word: "and" | "or" = "and") =>
  parts.length < 2 ? parts.join("") : `${parts.slice(0, -1).join(", ")} ${word} ${parts[parts.length - 1]}`;

/** The threads, files and sprints that are still to be copied, with the verb: "3 files and the sprints are". */
export function contentLeft(run: ImportRun, past = false) {
  const threads = run.comments.pending_issues;
  const files = run.options?.import_attachments === false ? 0 : run.files.pending;
  const parts = [
    ...(threads > 0 ? [countOf(threads, "long comment thread", "long comment threads")] : []),
    ...(files > 0 ? [countOf(files, "file", "files")] : []),
    ...(run.sprints.state === "pending" ? ["the sprints"] : []),
  ];
  if (parts.length === 0) return null;
  const one = parts.length === 1 && threads + files === 1;
  return `${listOf(parts)} ${past ? (one ? "was" : "were") : one ? "is" : "are"}`;
}

/**
 * "Stopped. 12,300 of 80,000 issues are imported and stay in Kanbrix. 67,700 are not imported yet."
 * An import that was stopped for good has no "yet".
 */
export function stoppedSummary(run: ImportRun) {
  const over = run.status === "cancelled";
  if (!importStarted(run)) return over ? "Stopped. Nothing was imported." : "Stopped. Nothing is imported yet.";
  const { pending, skipped, failed } = run.issues;
  const imported = importedCount(run);
  const be = (count: number) => (over ? (count === 1 ? "was" : "were") : count === 1 ? "is" : "are");
  const yet = over ? "" : " yet";
  const left = contentLeft(run, over);
  return [
    "Stopped.",
    imported === 0
      ? `No issues ${be(0)} imported${yet}.`
      : `${formatCount(imported)} of ${countOf(totalCount(run), "issue is", "issues are")} imported and ${imported === 1 ? "stays" : "stay"} in Kanbrix.`,
    ...(pending > 0 ? [`${formatCount(pending)} ${be(pending)} not imported${yet}.`] : []),
    ...(skipped > 0 ? [`${formatCount(skipped)} ${skipped === 1 ? "was" : "were"} skipped.`] : []),
    ...(failed > 0 ? [`${formatCount(failed)} failed.`] : []),
    ...(left ? [`${left} not copied${yet}.`.replace(/^the/, "The")] : []),
  ].join(" ");
}

export type Line = {
  id: "issues" | "sprints" | "threads" | "files";
  label: string;
  done: number;
  total: number;
};

/** The lines of the progress of the import; a line exists only when there is something to show. */
export function importLines(run: ImportRun): Line[] {
  const lines: Line[] = [];
  const total = totalCount(run);
  if (total > 0) {
    const done = total - run.issues.pending;
    const failed = run.issues.failed > 0 ? ` (${formatCount(run.issues.failed)} failed)` : "";
    lines.push({ id: "issues", label: `Issues: ${formatCount(done)} of ${formatCount(total)}${failed}`, done, total });
  }
  const sprints = sprintTotal(run);
  if (run.options?.import_sprints && sprints > 0) {
    if (run.sprints.state === "pending") {
      lines.push({ id: "sprints", label: `Sprints: not imported yet (${formatCount(sprints)} found)`, done: 0, total: 1 });
    } else if (run.sprints.state === "done") {
      lines.push({ id: "sprints", label: `Sprints: ${formatCount(run.sprints.imported)} imported`, done: 1, total: 1 });
    }
  }
  const threads = run.comments.total_issues;
  if (threads > 0) {
    const done = Math.max(0, threads - run.comments.pending_issues);
    lines.push({ id: "threads", label: `Long comment threads: ${formatCount(done)} of ${formatCount(threads)}`, done, total: threads });
  }
  const files = run.files.pending + run.files.copied + run.files.failed;
  if (run.content_copy && run.options?.import_attachments && files > 0) {
    const done = run.files.copied + run.files.failed;
    const failed = run.files.failed > 0 ? ` (${formatCount(run.files.failed)} failed)` : "";
    lines.push({ id: "files", label: `Files: ${formatCount(done)} of ${formatCount(files)}${failed}`, done, total: files });
  }
  return lines;
}

/** Why all lanes wait. The limit of Kanbrix itself is not called Jira's. */
export const WAITING: Record<Exclude<RunnerWait["reason"], "busy">, string> = {
  rate_limited: "Jira asks us to slow down.",
  kanbrix_busy: "Kanbrix gets too many requests.",
  unavailable: "The server does not answer.",
};

/** What the runner waits for, said to a person; `null` for the waits that are routine. */
export function waitSentence(reason: RunnerWait["reason"], seconds: number) {
  if (reason === "busy") return null;
  return `${WAITING[reason]} ${reason === "unavailable" ? "Trying again" : "Continuing"} in ${countOf(seconds, "second", "seconds")}.`;
}

/** Said when the run was started with other choices than the ones made here. */
export const alreadyStarted = (run: ImportRun) =>
  `This import was already started${run.started_by_name ? ` by ${run.started_by_name}` : ""}. Your choices were not used.`;

/** Said while the last threads or files wait for another try. */
export const RESTING_SENTENCE = "Trying again what Jira could not deliver. This can take a few minutes.";

/** What the review of a run says about the tickets. After a retry (a destination) only the rest is imported. */
export function reviewHeading(run: ImportRun) {
  const total = totalCount(run);
  const tickets = total === 1 ? "ticket" : "tickets";
  if (!run.destination) return `${formatCount(total)} Jira ${tickets} in preview`;
  const left = run.issues.pending;
  if (left > 0) return `${formatCount(left)} of ${formatCount(total)} Jira ${tickets} left to import`;
  return "No Jira tickets are left to import";
}

/** The label of the button that starts the import, or starts the retry. */
export function startLabel(run: ImportRun) {
  if (!run.destination) return `Sync ${countOf(run.issues.pending, "Ticket", "Tickets")} to Kanbrix`;
  const left = run.issues.pending;
  return left > 0 ? `Import ${countOf(left, "ticket", "tickets")}` : "Try again";
}

/** In the review: the issues that the import leaves alone, which the number of tickets does not tell. */
export function leftAlone(run: ImportRun) {
  const { failed } = run.issues;
  // After a retry the skipped ones are those of the whole run; they were told before.
  const skipped = run.destination ? 0 : run.issues.skipped;
  if (failed + skipped === 0) return null;
  const parts = [
    ...(failed > 0 ? [`${countOf(failed, "issue", "issues")} could not be read from Jira`] : []),
    ...(skipped > 0 ? [countOf(skipped, "issue is skipped", "issues are skipped")] : []),
  ];
  const one = failed + skipped === 1;
  return `${listOf(parts)}. ${one ? "It is" : "They are"} not imported; the report gives the ${one ? "reason" : "reasons"}.`;
}

/**
 * After a retry with no issue left: what is tried again. `null` when not that case. A thread is also
 * read again for a file in it, and the run does not tell the two apart: without `commentsFailed`, what
 * the result said before the retry, comments and files are named with "or".
 */
export function retryScope(run: ImportRun, commentsFailed?: boolean) {
  if (!run.destination || run.issues.pending > 0) return null;
  const threads = run.comments.pending_issues > 0;
  const files = run.files.pending > 0;
  const parts = [
    ...(threads && (!files || commentsFailed !== false) ? ["comments"] : []),
    ...(files ? ["files"] : []),
    ...(run.sprints.state === "failed" ? ["sprints"] : []),
  ];
  if (parts.length === 0) return null;
  const unsure = threads && files && commentsFailed === undefined;
  return `Only ${listOf(parts, unsure ? "or" : "and")} that failed are tried again.`;
}
