import { useRef, useState } from "react";
import { useQuery, useQueryClient } from "@tanstack/react-query";
import { api, type GitHubConnection, type GitHubConnections, type GitHubWebhook } from "../../lib/api";
import { useAuth } from "../../context/AuthContext";
import { ProjectSpinner } from "../ui/ProjectSpinner";
import { Button } from "../ui/Button";
import { ConnectForm } from "./ConnectForm";
import { ConnectionCard } from "./ConnectionCard";
import { canAsk, type Change, pausedUntil, type Secret, useCopy, withDefaults } from "./shared";

const KEY_COMMAND = "openssl rand -base64 32";

/** Whether GitHub may still tell something that is missing here. */
const isWaiting = (connection: GitHubConnection) =>
  connection.webhook && connection.secret_readable
  && (connection.last_event_at === null || connection.repositories.length === 0);

/** Whether Kanbrix is still asking GitHub for a repository of the connection. */
const isLoading = (connection: GitHubConnection) =>
  canAsk(connection) && connection.repositories.some(r => r.sync?.state === "waiting" || r.sync?.state === "loading");

function interval(data: GitHubConnections | undefined) {
  if (!data) return false;
  const { connections } = withDefaults(data);
  const waits: number[] = [];
  for (const connection of connections) {
    const until = pausedUntil(connection);
    // Nothing changes while the pause runs; look again just after it.
    if (until !== null) waits.push(until - Date.now() + 500);
    else if (isLoading(connection)) waits.push(5_000);
    if (isWaiting(connection)) waits.push(10_000);
  }
  return waits.length > 0 ? Math.min(...waits) : false;
}

export function GitHubPanel({ workspaceId }: { workspaceId: string }) {
  const { user } = useAuth();
  const client = useQueryClient();
  const queryKey = ["github-connections", user?.id, workspaceId];
  const q = useQuery({
    queryKey,
    queryFn: () => api.github.list(workspaceId),
    select: withDefaults,
    // People come back from GitHub's tab.
    refetchOnWindowFocus: "always",
    // Only while the page is visible: the interval does not run in the background.
    refetchInterval: query => interval(query.state.data),
  });
  const heading = useRef<HTMLHeadingElement>(null);
  // Not in the query cache: a secret is gone when the panel closes.
  const [secrets, setSecrets] = useState<Record<string, Secret>>({});
  const takeFocus = useRef<string | null>(null);

  const change: Change = async update => {
    // A request that is under way could bring back what has just changed.
    await client.cancelQueries({ queryKey });
    client.setQueryData<GitHubConnections>(queryKey, data =>
      data && { ...data, connections: update(data.connections) });
  };

  // After a failed action the list may be out of date: another admin was faster, or an answer was lost.
  const reload = () => void client.invalidateQueries({ queryKey });

  async function showWebhook({ connection, webhook_url, secret }: GitHubWebhook) {
    // Without a secret there are no webhook steps to take the focus, so a new card takes it itself.
    if (secret === null && !q.data?.connections.some(c => c.id === connection.id)) takeFocus.current = connection.id;
    await change(connections =>
      connections.some(c => c.id === connection.id)
        ? connections.map(c => (c.id === connection.id ? connection : c))
        : [...connections, connection]);
    if (webhook_url === null || secret === null) forgetSecret(connection.id);
    else setSecrets(shown => ({ ...shown, [connection.id]: { webhook_url, secret } }));
  }

  function forgetSecret(id: string) {
    setSecrets(({ [id]: _, ...others }) => others);
  }

  return (
    <section className="space-y-4 rounded-xl border border-border/70 bg-card p-5 shadow-[var(--shadow-sm)]">
      <div>
        <h2 ref={heading} tabIndex={-1} className="text-base font-semibold">GitHub</h2>
        <p className="mt-0.5 text-xs text-muted-foreground">Shows the branches, pull requests and builds of an issue.</p>
      </div>
      {!q.data ? (
        q.isError ? (
          <p role="alert" className="text-sm">
            Could not load the GitHub connections.{" "}
            <button type="button" className="underline" onClick={() => void q.refetch()}>Retry</button>
          </p>
        ) : (
          <ProjectSpinner size="sm" message="Loading GitHub connections." />
        )
      ) : (
        <>
          {q.data.connections.length > 0 && (
            <>
              <p className="text-xs text-muted-foreground">
                Everyone who can read an issue sees the names of its branches and pull requests and the titles of its builds, also of private repositories.
              </p>
              {q.data.connections.map(connection => (
                <ConnectionCard
                  key={connection.id}
                  workspaceId={workspaceId}
                  connection={connection}
                  canConnect={q.data.can_connect}
                  secret={secrets[connection.id]}
                  takeFocus={takeFocus}
                  change={change}
                  onWebhook={showWebhook}
                  onForgetSecret={() => forgetSecret(connection.id)}
                  onDisconnected={() => heading.current?.focus()}
                  reload={reload}
                />
              ))}
            </>
          )}
          {q.data.can_connect
            ? <ConnectForm
                workspaceId={workspaceId}
                another={q.data.connections.length > 0}
                onWebhook={showWebhook}
                reload={reload}
              />
            : <KeyMissing />}
        </>
      )}
    </section>
  );
}

function KeyMissing() {
  const copy = useCopy();
  return (
    <div className="space-y-2 text-sm">
      <p>Connecting GitHub needs a key that Kanbrix encrypts tokens and webhook secrets with. Make one with this command:</p>
      <div className="flex flex-wrap items-center gap-2">
        <code className="break-all rounded-md border border-border/60 bg-secondary/40 px-3 py-2 font-mono text-xs">{KEY_COMMAND}</code>
        <Button type="button" size="xs" variant="outline" onClick={() => void copy(KEY_COMMAND, "Command")}>Copy command</Button>
      </div>
      <p>
        Set the result as <code className="font-mono text-xs">SECRETS_ENCRYPTION_KEY</code> on the server and restart Kanbrix.
      </p>
    </div>
  );
}
