import { request } from "./client";

export type DevelopmentSource = "github" | "kanbrix";
export type PullRequestState = "draft" | "open" | "merged" | "closed";
export type DevelopmentPlace = "branch" | "title" | "description" | "closes";
export type ReviewVerdict = "approved" | "changes_requested" | "commented" | "dismissed" | "requested";

export type BuildState =
  | "queued" | "running" | "success" | "failure" | "cancelled" | "skipped" | "neutral" | "action_required";
/** What the builds of a branch or pull request say together. */
export type ItemBuildState = "failure" | "running" | "success";

export interface DevelopmentRepository {
  source: DevelopmentSource;
  repository: string;
  /** GitHub's numeric id as text, or the id of a Kanbrix repository. */
  repository_ref: string;
  /** Set for Kanbrix repositories only. */
  project_id: string | null;
}

export interface DevelopmentBranch extends DevelopmentRepository {
  name: string;
  url: string | null;
  place: DevelopmentPlace;
  last_commit: { title: string; at: string; author: string | null } | null;
  /** Number of the newest pull request from this branch, linked or not. */
  pull_request: number | null;
  build_state?: ItemBuildState | null;
}

export interface DevelopmentPullRequest extends DevelopmentRepository {
  /** Kanbrix's own pull request. */
  id: string | null;
  number: number;
  title: string;
  state: PullRequestState;
  source_branch: string;
  target_branch: string;
  url: string | null;
  author: string | null;
  reviewers: { name: string; verdict: ReviewVerdict }[];
  place: DevelopmentPlace;
  updated_at: string;
  build_state?: ItemBuildState | null;
}

export interface DevelopmentBuild extends DevelopmentRepository {
  /** GitHub's run id as text, or the id of the Kanbrix run. */
  id: string;
  workflow: string;
  title: string | null;
  number: number;
  event: string;
  branch: string | null;
  commit: string;
  state: BuildState;
  after_merge: boolean;
  pull_request: number | null;
  started_at: string | null;
  finished_at: string | null;
  /** Set for GitHub only. */
  url: string | null;
}

export interface MissingBuilds {
  repository: string;
  reason: "permission" | "loading" | "failed" | "not_asked";
}

export interface DevelopmentCorrection {
  source: DevelopmentSource;
  repository_ref: string;
  kind: "pull_request" | "branch";
  item: string;
}

export interface RemovedDevelopment extends DevelopmentCorrection {
  repository: string;
  /** Null when the repository is not connected any more. */
  title: string | null;
}

export interface IssueDevelopmentData {
  last_heard_at: string | null;
  branches: DevelopmentBranch[];
  pull_requests: DevelopmentPullRequest[];
  mentioned: DevelopmentPullRequest[];
  removed: RemovedDevelopment[];
  /** Names of the Kanbrix repositories whose branches could not be read. */
  unread: string[];
  /** Newest first. An API that is older than this page sends neither this nor `builds_missing`. */
  builds?: DevelopmentBuild[];
  builds_missing?: MissingBuilds[];
}

export const developmentQueryKey = (issueId: string) => ["issue-development", issueId] as const;

export const developmentApi = {
  get: (issueId: string) => request<IssueDevelopmentData>(`/issues/${issueId}/development`),
  remove: (issueId: string, correction: DevelopmentCorrection) =>
    request<void>(`/issues/${issueId}/development/corrections`, { method: "PUT", body: JSON.stringify(correction) }),
  restore: (issueId: string, correction: DevelopmentCorrection) =>
    request<void>(`/issues/${issueId}/development/corrections`, { method: "DELETE", body: JSON.stringify(correction) }),
};
