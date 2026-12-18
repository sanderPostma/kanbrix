import { request } from "./api";
import { abortError, retryRateLimited, runPool, type PoolOptions } from "./importPool";
import type { SourceAttachment } from "./syncParsers";

/** What the preview was fetched with; the copy needs it again for every request. */
export type JiraCredentials = { baseUrl?: string; email?: string; token: string };
export type ContentItem = { issueId: string; issueKey: string; attachments?: SourceAttachment[] };
export type ContentFailure = { issue_key: string; error: string };
export type IssueCount = { issue_key: string; count: number };
export type RestrictedComments = IssueCount;
export type RestrictedFiles = { issue_key: string; files: string[] };
export type CopyResult = {
  failures: ContentFailure[];
  restricted: IssueCount[];
  restrictedFiles: RestrictedFiles[];
  /** Files copied earlier that were removed because they are now in restricted comments. */
  removedFiles: RestrictedFiles[];
  /** Copies deleted because Jira no longer returns the comment. */
  removed: IssueCount[];
  /** Comments Jira returns without any content, which are not stored. */
  empty: IssueCount[];
};

export const CONTENT_POOL_SIZE = 4;

type CommentsResponse = {
  imported: number;
  updated: number;
  restricted?: number;
  removed?: number;
  empty?: number;
  restricted_files?: string[];
  restricted_files_also_public?: string[];
  restricted_unnamed?: boolean;
  public_files?: string[];
  removed_files?: string[];
};
type AttachmentsResponse = {
  imported: number;
  skipped: number;
  failed?: { filename: string; reason: string }[];
  left_out?: string[];
};

export const FILES_SKIPPED_MESSAGE = "Files were not copied because the comments or the attachment list could not be read. Run the import again.";

const message = (err: unknown) => (err instanceof Error ? err.message : String(err));

/**
 * Everything copied for one issue after the import. Add further per-issue calls
 * here so they share the pool and progress. The comments request and each file
 * request are retried on their own when Jira rate limits them, so a retry never
 * repeats a request that succeeded. Returns how many restricted comments were
 * left out, how many copies were removed because Jira no longer returns them, how
 * many comments were empty, the files the server left out or removed because of restricted comments,
 * and what failed: one failing file never stops the other requests, and every
 * failure is reported, rate limits included. One request per file keeps each
 * call well under a proxy timeout; files already copied are skipped by the
 * server on a repeat.
 *
 * The files follow the comments because the server decides from what the
 * comments reported which files may be copied. When reading the comments does not
 * finish, none of the issue's files are copied and one failure says so.
 */
export async function copyOneIssue(
  workspaceId: string,
  credentials: JiraCredentials,
  { issueId, issueKey, attachments = [] }: ContentItem,
  pool?: PoolOptions,
): Promise<{ restricted: number; removed: number; empty: number; leftOut: string[]; removedFiles: string[]; failures: string[] }> {
  const signal = pool?.signal;
  const failures: string[] = [];
  const leftOut: string[] = [];
  let removedFiles: string[] = [];
  let restricted = 0;
  let removed = 0;
  let empty = 0;
  let commentFiles = { restricted: [] as string[], also_public: [] as string[], restricted_unnamed: false, public: [] as string[] };
  let commentsRead = true;
  try {
    const comments = await retryRateLimited(() => request<CommentsResponse>(`/workspaces/${workspaceId}/sync/jira/comments`, {
      method: "POST",
      signal,
      body: JSON.stringify({
        base_url: credentials.baseUrl,
        email: credentials.email,
        token: credentials.token,
        issue_id: issueId,
        issue_key: issueKey,
      }),
    }), pool);
    restricted = comments.restricted ?? 0;
    removed = comments.removed ?? 0;
    empty = comments.empty ?? 0;
    removedFiles = comments.removed_files ?? [];
    commentFiles = {
      restricted: comments.restricted_files ?? [],
      also_public: comments.restricted_files_also_public ?? [],
      restricted_unnamed: comments.restricted_unnamed ?? false,
      public: comments.public_files ?? [],
    };
  } catch (err) {
    if (signal?.aborted) throw abortError();
    commentsRead = false;
    failures.push(message(err));
  }
  if (!commentsRead && attachments.length) failures.push(FILES_SKIPPED_MESSAGE);
  for (const file of commentsRead ? attachments : []) {
    if (signal?.aborted) throw abortError();
    try {
      const result = await retryRateLimited(() => request<AttachmentsResponse>(`/workspaces/${workspaceId}/sync/jira/attachments`, {
        method: "POST",
        signal,
        body: JSON.stringify({
          base_url: credentials.baseUrl,
          email: credentials.email,
          token: credentials.token,
          issue_id: issueId,
          attachments: [{ id: file.id }],
          comment_files: commentFiles,
        }),
      }), pool);
      // The server names a file it does not find on the issue by its id.
      for (const failed of result.failed ?? []) {
        failures.push(`${failed.filename === file.id ? file.filename : failed.filename}: ${failed.reason}`);
      }
      leftOut.push(...(result.left_out ?? []));
    } catch (err) {
      if (signal?.aborted) throw abortError();
      failures.push(`${file.filename}: ${message(err)}`);
    }
  }
  return { restricted, removed, empty, leftOut, removedFiles, failures };
}

/**
 * Copies the Jira content of every item, a few issues at a time. One failing
 * issue never stops the rest. `restricted` lists the issues that had restricted
 * comments left out, `restrictedFiles` the files left out because of them and
 * `removedFiles` the files copied earlier that were removed for that reason,
 * all in item order.
 */
export async function copyIssueContent({ workspaceId, credentials, items, onProgress, pool, signal }: {
  workspaceId: string;
  credentials: JiraCredentials;
  items: ContentItem[];
  onProgress: (done: number, total: number) => void;
  pool?: PoolOptions;
  /** Stops the copy: nothing new is requested and the call rejects with an AbortError. */
  signal?: AbortSignal;
}): Promise<CopyResult> {
  if (!items.length) return { failures: [], restricted: [], restrictedFiles: [], removedFiles: [], removed: [], empty: [] };
  const options: PoolOptions = { ...pool, signal };
  const outcomeByItem = new Map<ContentItem, { restricted: number; removed: number; empty: number; leftOut: string[]; removedFiles: string[]; failures: string[] }>();
  const poolFailures = await runPool(
    items,
    CONTENT_POOL_SIZE,
    async item => {
      outcomeByItem.set(item, await copyOneIssue(workspaceId, credentials, item, options));
    },
    onProgress,
    signal,
  );
  if (signal?.aborted) throw abortError();
  // Completion order depends on concurrency: order the report by the issue's
  // position in the import, then by message (which starts with the filename).
  const failures: ContentFailure[] = items.flatMap(item => {
    const messages = [
      ...(outcomeByItem.get(item)?.failures ?? []),
      ...poolFailures.filter(failure => failure.item === item).map(failure => failure.error.message),
    ].sort((a, b) => a.localeCompare(b));
    return messages.map(error => ({ issue_key: item.issueKey, error }));
  });
  const perIssue = (field: "restricted" | "removed" | "empty"): IssueCount[] => items.flatMap(item => {
    const count = outcomeByItem.get(item)?.[field] ?? 0;
    return count > 0 ? [{ issue_key: item.issueKey, count }] : [];
  });
  const filesPerIssue = (field: "leftOut" | "removedFiles"): RestrictedFiles[] => items.flatMap(item => {
    const files = outcomeByItem.get(item)?.[field] ?? [];
    return files.length > 0 ? [{ issue_key: item.issueKey, files }] : [];
  });
  return {
    failures,
    restricted: perIssue("restricted"),
    removed: perIssue("removed"),
    empty: perIssue("empty"),
    restrictedFiles: filesPerIssue("leftOut"),
    removedFiles: filesPerIssue("removedFiles"),
  };
}
