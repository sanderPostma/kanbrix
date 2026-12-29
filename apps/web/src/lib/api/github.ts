import { request } from "./client";

export interface GitHubRepository {
  id: string;
  github_id: number;
  full_name: string;
  private: boolean;
  enabled: boolean;
  url: string;
  default_branch: string;
  /** Null for a repository that the token does not read or that is not ticked. */
  sync: GitHubSync | null;
}

/** How far Kanbrix has got with asking GitHub about a repository. */
export interface GitHubSync {
  state: "waiting" | "loading" | "ready" | "error";
  error: null | "pull_requests" | "contents" | "gone" | "failed";
  /** Pull requests of the history that are loaded. */
  loaded: number;
  synced_at: string | null;
  history_from: string | null;
}

export interface GitHubToken {
  login: string;
  /** Null when the server cannot open the token. A classic one can also write to GitHub. */
  kind: null | "fine_grained" | "classic";
  expires_at: string | null;
  /** False when the stored token cannot be opened: the key is missing or has changed. */
  readable: boolean;
  error: null | "refused";
  /** Up to when GitHub asked Kanbrix to wait. */
  paused_until: string | null;
}

/** Months of history to load; null is everything. */
export type GitHubHistory = 3 | 12 | null;

export interface GitHubConnection {
  id: string;
  name: string;
  created_at: string;
  last_event_at: string | null;
  /** False when no message of this connection can be checked: the key is missing or has changed. */
  secret_readable: boolean;
  repositories: GitHubRepository[];
  /** Whether GitHub sends changes to this connection. */
  webhook: boolean;
  history_months: GitHubHistory;
  /** Repositories that the token reads but another connection has. */
  elsewhere: string[];
  token: GitHubToken | null;
}

export interface GitHubConnections {
  connections: GitHubConnection[];
  can_connect: boolean;
}

/**
 * What has to be entered at GitHub, both null for a connection without a webhook. The secret is only ever part of this
 * answer.
 */
export interface GitHubWebhook {
  connection: GitHubConnection;
  webhook_url: string | null;
  secret: string | null;
}

export interface GitHubConnectOptions {
  webhook?: boolean;
  token?: string;
  history_months?: GitHubHistory;
}

const path = (ws: string, rest = "") => `/workspaces/${ws}/integrations/github${rest}`;

export const githubApi = {
  list: (ws: string) => request<GitHubConnections>(path(ws)),
  connect: (ws: string, name: string, options?: GitHubConnectOptions) =>
    request<GitHubWebhook>(path(ws), { method: "POST", body: JSON.stringify({ name, ...options }) }),
  setToken: (ws: string, id: string, token: string) =>
    request<GitHubConnection>(path(ws, `/${id}/token`), { method: "PUT", body: JSON.stringify({ token }) }),
  removeToken: (ws: string, id: string) =>
    request<GitHubConnection>(path(ws, `/${id}/token`), { method: "DELETE" }),
  removeWebhook: (ws: string, id: string) =>
    request<GitHubConnection>(path(ws, `/${id}/webhook`), { method: "DELETE" }),
  refreshRepositories: (ws: string, id: string) =>
    request<GitHubConnection>(path(ws, `/${id}/repositories`), { method: "POST" }),
  loadHistory: (ws: string, id: string, history_months: GitHubHistory) =>
    request<GitHubConnection>(path(ws, `/${id}/load`), { method: "POST", body: JSON.stringify({ history_months }) }),
  renewSecret: (ws: string, id: string) =>
    request<GitHubWebhook>(path(ws, `/${id}/secret`), { method: "POST" }),
  disconnect: (ws: string, id: string) =>
    request<boolean>(path(ws, `/${id}`), { method: "DELETE" }),
  chooseRepository: (ws: string, id: string, repository: string, enabled: boolean) =>
    request<GitHubRepository>(path(ws, `/${id}/repositories/${repository}`), {
      method: "PUT",
      body: JSON.stringify({ enabled }),
    }),
};
