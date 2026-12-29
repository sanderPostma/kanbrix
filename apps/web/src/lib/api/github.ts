import { request } from "./client";

export interface GitHubRepository {
  id: string;
  github_id: number;
  full_name: string;
  private: boolean;
  enabled: boolean;
  url: string;
  default_branch: string;
}

export interface GitHubConnection {
  id: string;
  name: string;
  created_at: string;
  last_event_at: string | null;
  /** False when no message of this connection can be checked: the key is missing or has changed. */
  secret_readable: boolean;
  repositories: GitHubRepository[];
}

export interface GitHubConnections {
  connections: GitHubConnection[];
  can_connect: boolean;
}

/** What has to be entered at GitHub. The secret is only ever part of this answer. */
export interface GitHubWebhook {
  connection: GitHubConnection;
  webhook_url: string;
  secret: string;
}

const path = (ws: string, rest = "") => `/workspaces/${ws}/integrations/github${rest}`;

export const githubApi = {
  list: (ws: string) => request<GitHubConnections>(path(ws)),
  connect: (ws: string, name: string) =>
    request<GitHubWebhook>(path(ws), { method: "POST", body: JSON.stringify({ name }) }),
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
