import type { GitHubConnection, GitHubConnections } from "../../lib/api";
import { copyTextToClipboard } from "../../lib/utils";
import { useToast } from "../ui/Toast";

/** The address and secret to enter at GitHub. They are kept in component state only. */
export type Secret = { webhook_url: string; secret: string };

export type Change = (change: (connections: GitHubConnection[]) => GitHubConnection[]) => Promise<void>;

/** Fills in what the answer of an older server, during an update, lacks. */
export function withDefaults(data: GitHubConnections): GitHubConnections {
  return {
    ...data,
    connections: data.connections.map(connection => ({
      ...connection,
      webhook: connection.webhook ?? true,
      token: connection.token
        ? { ...connection.token, kind: connection.token.kind ?? null, paused_until: connection.token.paused_until ?? null }
        : null,
      elsewhere: connection.elsewhere ?? [],
      repositories: connection.repositories.map(repository => ({ ...repository, sync: repository.sync ?? null })),
    })),
  };
}

const EXPIRY_WARNING_DAYS = 14;

/** Whether the token works, is about to stop working, or has to be replaced, and why. */
export function tokenState({ token }: GitHubConnection): "ok" | "expiring" | "expired" | "refused" | "unreadable" {
  if (!token) return "ok";
  if (!token.readable) return "unreadable";
  const left = token.expires_at ? Date.parse(token.expires_at) - Date.now() : Number.POSITIVE_INFINITY;
  if (left <= 0) return "expired";
  if (token.error === "refused") return "refused";
  return left <= EXPIRY_WARNING_DAYS * 86_400_000 ? "expiring" : "ok";
}

/** Whether Kanbrix can ask GitHub with the token of the connection. */
export const canAsk = (connection: GitHubConnection) =>
  connection.token !== null && ["ok", "expiring"].includes(tokenState(connection));

/** When Kanbrix asks GitHub again, while it has been asked to wait; else null. */
export function pausedUntil({ token }: GitHubConnection): number | null {
  const until = token?.paused_until ? Date.parse(token.paused_until) : 0;
  return until > Date.now() ? until : null;
}

/** Focuses the field after a failure, unless the person has moved on to something outside its form. */
export function focusUnlessElsewhere(field: HTMLElement | null) {
  const active = document.activeElement;
  if (active === document.body || field?.closest("form")?.contains(active)) field?.focus();
}

export function errorMessage(error: unknown, fallback: string) {
  return error instanceof Error ? error.message : fallback;
}

export function useCopy() {
  const { toast } = useToast();
  return async (value: string, what: string) => {
    if (await copyTextToClipboard(value)) toast(`${what} copied`, "success");
    else toast("Could not copy to clipboard", "error");
  };
}
