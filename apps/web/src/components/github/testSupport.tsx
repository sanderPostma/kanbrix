import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { fireEvent, render, screen } from "@testing-library/react";
import { vi } from "vitest";
import { GitHubPanel } from "./GitHubPanel";
import { api, type GitHubConnection, type GitHubRepository, type GitHubSync, type GitHubToken } from "../../lib/api";

export const SECRET = "a".repeat(64);
export const TOKEN = `github_pat_${"x".repeat(40)}`;
export const URL_OF = (id: string) => `https://kanbrix.example.test/api/v1/integrations/github/${id}/events`;
export const inDays = (days: number) => new Date(Date.now() + days * 86_400_000).toISOString();

export function repository(fields: Partial<GitHubRepository> = {}): GitHubRepository {
  return {
    id: "repo-1", github_id: 1, full_name: "example/web", private: false, enabled: false,
    url: "https://github.com/example/web", default_branch: "main", sync: null, ...fields,
  };
}

export function sync(fields: Partial<GitHubSync> = {}): GitHubSync {
  return { state: "ready", error: null, loaded: 0, synced_at: null, history_from: null, ...fields };
}

export function token(fields: Partial<GitHubToken> = {}): GitHubToken {
  return { login: "jane-doe", kind: "fine_grained", expires_at: null, readable: true, error: null, paused_until: null, ...fields };
}

export function connection(fields: Partial<GitHubConnection> = {}): GitHubConnection {
  return {
    id: "c-1", name: "Example", created_at: "2026-12-29T10:00:00Z",
    last_event_at: new Date(Date.now() - 2 * 60_000).toISOString(),
    secret_readable: true, repositories: [], webhook: true, history_months: 12, elsewhere: [], token: null, ...fields,
  };
}

/** A connection with a token and no webhook. */
export const tokenOnly = (fields: Partial<GitHubConnection> = {}) =>
  connection({ webhook: false, secret_readable: false, last_event_at: null, token: token(), ...fields });

export function serve(connections: GitHubConnection[], can_connect = true) {
  return vi.spyOn(api.github, "list").mockResolvedValue({ connections, can_connect });
}

export function newClient() {
  return new QueryClient({ defaultOptions: { queries: { retry: false, refetchOnWindowFocus: false } } });
}

export function renderPanel(client = newClient()) {
  return render(
    <QueryClientProvider client={client}>
      <GitHubPanel workspaceId="ws-1" />
    </QueryClientProvider>,
  );
}

export const card = (name = "Example") => screen.findByRole("region", { name });
export const dialog = () => screen.getByRole("dialog");
export const press = (name: string | RegExp, scope = screen as Pick<typeof screen, "getByRole">) =>
  fireEvent.click(scope.getByRole("button", { name }));

/** Turns the default of the form, the token alone, into the webhook alone. */
export function chooseWebhookOnly() {
  fireEvent.click(screen.getByRole("checkbox", { name: "Access token" }));
  fireEvent.click(screen.getByRole("checkbox", { name: "Webhook" }));
}

export const cached = (client: QueryClient) =>
  JSON.stringify(client.getQueryCache().getAll().map(query => query.state));
