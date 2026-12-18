import { request } from "./api";
import { abortError, retryRateLimited, runPool, type PoolOptions } from "./importPool";

/** What the preview was fetched with; the copy needs it again for every request. */
export type JiraCredentials = { baseUrl?: string; email?: string; token: string };
export type ContentItem = { issueId: string; issueKey: string };
export type ContentFailure = { issue_key: string; error: string };
export type IssueCount = { issue_key: string; count: number };
export type RestrictedComments = IssueCount;
export type CopyResult = {
  failures: ContentFailure[];
  restricted: IssueCount[];
  /** Copies deleted because Jira no longer returns the comment. */
  removed: IssueCount[];
  /** Comments Jira returns without any content, which are not stored. */
  empty: IssueCount[];
};

export const CONTENT_POOL_SIZE = 4;

type CommentsResponse = { imported: number; updated: number; restricted?: number; removed?: number; empty?: number };

/**
 * Everything copied for one issue after the import. Add further per-issue calls
 * (such as attachments) here so they share the pool, progress and retries. Each
 * request is retried on its own when Jira rate limits it. Returns how many
 * restricted comments were left out, how many copies were removed because Jira
 * no longer returns them and how many comments were empty.
 */
export async function copyOneIssue(
  workspaceId: string,
  credentials: JiraCredentials,
  { issueId, issueKey }: ContentItem,
  pool?: PoolOptions,
): Promise<{ restricted: number; removed: number; empty: number }> {
  const signal = pool?.signal;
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
  return { restricted: comments.restricted ?? 0, removed: comments.removed ?? 0, empty: comments.empty ?? 0 };
}

/**
 * Copies the Jira content of every item, a few issues at a time. One failing
 * issue never stops the rest. `restricted`, `removed` and `empty` list the issues
 * that had comments left out, copies removed or empty comments, in item order.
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
  if (!items.length) return { failures: [], restricted: [], removed: [], empty: [] };
  const options: PoolOptions = { ...pool, signal };
  const outcomes = new Map<ContentItem, { restricted: number; removed: number; empty: number }>();
  const failures = await runPool(
    items,
    CONTENT_POOL_SIZE,
    async item => {
      outcomes.set(item, await copyOneIssue(workspaceId, credentials, item, options));
    },
    onProgress,
    signal,
  );
  if (signal?.aborted) throw abortError();
  const perIssue = (field: "restricted" | "removed" | "empty"): IssueCount[] => items.flatMap(item => {
    const count = outcomes.get(item)?.[field] ?? 0;
    return count > 0 ? [{ issue_key: item.issueKey, count }] : [];
  });
  return {
    failures: failures.map(({ item, error }) => ({ issue_key: item.issueKey, error: error.message })),
    restricted: perIssue("restricted"),
    removed: perIssue("removed"),
    empty: perIssue("empty"),
  };
}
