import type {
  DevelopmentBranch,
  DevelopmentBuild,
  DevelopmentPullRequest,
  IssueDevelopmentData,
  RemovedDevelopment,
} from "../../lib/api/development";

export const githubRepository = {
  source: "github" as const,
  repository: "example/web",
  repository_ref: "123456",
  project_id: null,
};

export const kanbrixRepository = {
  source: "kanbrix" as const,
  repository: "example/api",
  repository_ref: "11111111-1111-4111-8111-111111111111",
  project_id: "22222222-2222-4222-8222-222222222222",
};

export const kanbrixPullId = "33333333-3333-4333-8333-333333333333";

export function pull(overrides: Partial<DevelopmentPullRequest> = {}): DevelopmentPullRequest {
  return {
    ...githubRepository,
    id: null,
    number: 217,
    title: "Start node form",
    state: "open",
    source_branch: "feature/KEY-12-login",
    target_branch: "main",
    url: "https://github.com/example/web/pull/217",
    author: "Jane Doe",
    reviewers: [],
    place: "branch",
    updated_at: "2026-12-01T10:00:00Z",
    ...overrides,
  };
}

export function branch(overrides: Partial<DevelopmentBranch> = {}): DevelopmentBranch {
  return {
    ...githubRepository,
    name: "feature/KEY-12-text",
    url: "https://github.com/example/web/tree/feature/KEY-12-text",
    place: "branch",
    last_commit: { title: "Add text", at: "2026-12-02T10:00:00Z", author: "Jane Doe" },
    pull_request: null,
    ...overrides,
  };
}

export function build(overrides: Partial<DevelopmentBuild> = {}): DevelopmentBuild {
  return {
    ...githubRepository,
    id: "900",
    workflow: "CI",
    title: "Start node form",
    number: 42,
    event: "pull_request",
    branch: "feature/KEY-12-login",
    commit: "0123456789abcdef0123456789abcdef01234567",
    state: "success",
    after_merge: false,
    pull_request: 217,
    started_at: "2026-12-01T10:00:00Z",
    finished_at: "2026-12-01T10:03:20Z",
    url: "https://github.com/example/web/actions/runs/900",
    ...overrides,
  };
}

export function removed(overrides: Partial<RemovedDevelopment> = {}): RemovedDevelopment {
  return {
    source: "github",
    repository: "example/web",
    repository_ref: "123456",
    kind: "pull_request",
    item: "9",
    title: "Unrelated work",
    ...overrides,
  };
}

export function development(overrides: Partial<IssueDevelopmentData> = {}): IssueDevelopmentData {
  return { last_heard_at: null, branches: [], pull_requests: [], mentioned: [], removed: [], unread: [], ...overrides };
}
