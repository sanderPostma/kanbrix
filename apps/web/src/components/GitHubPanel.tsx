import { type FormEvent, useEffect, useId, useLayoutEffect, useRef, useState } from "react";
import { useQuery, useQueryClient } from "@tanstack/react-query";
import { api, type GitHubConnection, type GitHubConnections, type GitHubRepository, type GitHubWebhook } from "../lib/api";
import { useAuth } from "../context/AuthContext";
import { copyTextToClipboard, formatRelativeTime } from "../lib/utils";
import { useToast } from "./ui/Toast";
import { Button } from "./ui/Button";
import { Input } from "./ui/Input";
import { ConfirmAction } from "./ui/ActionDialogs";
import { ProjectSpinner } from "./ui/ProjectSpinner";

const KEY_COMMAND = "openssl rand -base64 32";

const EVENTS = [
  "Pull requests",
  "Pull request reviews",
  "Pushes",
  "Branch or tag creation",
  "Branch or tag deletion",
  "Repositories",
];

/** The address and secret to enter at GitHub. They are kept in component state only. */
type Secret = Pick<GitHubWebhook, "webhook_url" | "secret">;

type Change = (change: (connections: GitHubConnection[]) => GitHubConnection[]) => Promise<void>;

/** Whether GitHub may still tell something that is missing here. */
const isWaiting = (connection: GitHubConnection) =>
  connection.secret_readable && (connection.last_event_at === null || connection.repositories.length === 0);

/** Whether the address is one that GitHub, out on the internet, will likely not reach. */
function isLocalAddress(address: string): boolean {
  let url: URL;
  try {
    url = new URL(address);
  } catch {
    return true;
  }
  const host = url.hostname;
  return host === "localhost"
    || host.endsWith(".localhost")
    || /^(0|10|127)(\.\d+){3}$/.test(host)
    || /^(192\.168|169\.254|172\.(1[6-9]|2\d|3[01]))(\.\d+){2}$/.test(host)
    // IPv6 hosts stand in brackets: loopback, unique local and link local.
    || /^\[(::1\]|f[cd]|fe[89ab])/.test(host);
}

function errorMessage(error: unknown, fallback: string) {
  return error instanceof Error ? error.message : fallback;
}

export function GitHubPanel({ workspaceId }: { workspaceId: string }) {
  const { user } = useAuth();
  const client = useQueryClient();
  const queryKey = ["github-connections", user?.id, workspaceId];
  const q = useQuery({
    queryKey,
    queryFn: () => api.github.list(workspaceId),
    // People come back from GitHub's tab.
    refetchOnWindowFocus: "always",
    // Only while the page is visible: the interval does not run in the background.
    refetchInterval: query => (query.state.data?.connections.some(isWaiting) ? 10_000 : false),
  });
  const heading = useRef<HTMLHeadingElement>(null);
  // Not in the query cache: a secret is gone when the panel closes.
  const [secrets, setSecrets] = useState<Record<string, Secret>>({});

  const change: Change = async update => {
    // A request that is under way could bring back what has just changed.
    await client.cancelQueries({ queryKey });
    client.setQueryData<GitHubConnections>(queryKey, data =>
      data && { ...data, connections: update(data.connections) });
  };

  // After a failed action the list may be out of date: another admin was faster, or an answer was lost.
  const reload = () => void client.invalidateQueries({ queryKey });

  async function showWebhook({ connection, webhook_url, secret }: GitHubWebhook) {
    await change(connections =>
      connections.some(c => c.id === connection.id)
        ? connections.map(c => (c.id === connection.id ? connection : c))
        : [...connections, connection]);
    setSecrets(shown => ({ ...shown, [connection.id]: { webhook_url, secret } }));
  }

  function forgetSecret(id: string) {
    setSecrets(({ [id]: _, ...others }) => others);
  }

  return (
    <section className="space-y-4 rounded-xl border border-border/70 bg-card p-5 shadow-[var(--shadow-sm)]">
      <div>
        <h2 ref={heading} tabIndex={-1} className="text-base font-semibold">GitHub</h2>
        <p className="mt-0.5 text-xs text-muted-foreground">Shows the branches and pull requests of an issue.</p>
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
                Everyone who can read an issue sees the names of its branches and pull requests, also of private repositories.
              </p>
              {q.data.connections.map(connection => (
                <ConnectionCard
                  key={connection.id}
                  workspaceId={workspaceId}
                  connection={connection}
                  canConnect={q.data.can_connect}
                  secret={secrets[connection.id]}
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

function ConnectForm({ workspaceId, another, onWebhook, reload }: {
  workspaceId: string;
  /** Set below a connection, so that the form does not read as part of it. */
  another: boolean;
  onWebhook: (webhook: GitHubWebhook) => Promise<void>;
  reload: () => void;
}) {
  const [name, setName] = useState("");
  const [busy, setBusy] = useState(false);
  const { toast } = useToast();
  const headingId = useId();

  async function connect(event: FormEvent) {
    event.preventDefault();
    if (!name.trim() || busy) return;
    setBusy(true);
    try {
      await onWebhook(await api.github.connect(workspaceId, name.trim()));
      setName("");
    } catch (error) {
      toast(errorMessage(error, "Could not connect GitHub"), "error");
      reload();
    } finally {
      setBusy(false);
    }
  }

  const form = (
    <form onSubmit={event => void connect(event)} className="space-y-3">
      <Input
        label="Name"
        placeholder="Example organization"
        helperText="What the connection is for."
        maxLength={100}
        value={name}
        onChange={event => setName(event.target.value)}
      />
      <Button type="submit" size="sm" isLoading={busy} disabled={!name.trim()}>Connect</Button>
    </form>
  );

  // The form stays in its place in the tree, so that the first connection does not clear it.
  return (
    <section
      aria-labelledby={another ? headingId : undefined}
      className={another ? "space-y-3 border-t border-border/60 pt-4" : undefined}
    >
      {another && <h3 id={headingId} className="text-sm font-semibold">Add another connection</h3>}
      {form}
    </section>
  );
}

function useCopy() {
  const { toast } = useToast();
  return async (value: string, what: string) => {
    if (await copyTextToClipboard(value)) toast(`${what} copied`, "success");
    else toast("Could not copy to clipboard", "error");
  };
}

function KeyMissing() {
  const copy = useCopy();
  return (
    <div className="space-y-2 text-sm">
      <p>Connecting GitHub needs a key that Kanbrix encrypts the webhook secrets with. Make one with this command:</p>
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

function ConnectionCard({
  workspaceId, connection, canConnect, secret, change, onWebhook, onForgetSecret, onDisconnected, reload,
}: {
  workspaceId: string;
  connection: GitHubConnection;
  canConnect: boolean;
  secret?: Secret;
  change: Change;
  onWebhook: (webhook: GitHubWebhook) => Promise<void>;
  onForgetSecret: () => void;
  onDisconnected: () => void;
  reload: () => void;
}) {
  const headingId = useId();
  const { toast } = useToast();
  const [asking, setAsking] = useState<"secret" | "disconnect" | null>(null);
  const [unticking, setUnticking] = useState<GitHubRepository | null>(null);
  // The ticks that are being saved, by repository.
  const [saving, setSaving] = useState<Record<string, boolean>>({});
  const [busy, setBusy] = useState(false);
  const renewButton = useRef<HTMLButtonElement>(null);
  const repositoryList = useRef<HTMLUListElement>(null);
  const refreshHadFocus = useRef(false);
  const { id, name, repositories } = connection;

  useLayoutEffect(() => {
    if (!refreshHadFocus.current) return;
    refreshHadFocus.current = false;
    repositoryList.current?.focus();
  });

  async function choose(repository: GitHubRepository, enabled: boolean) {
    setSaving(ticks => ({ ...ticks, [repository.id]: enabled }));
    try {
      const saved = await api.github.chooseRepository(workspaceId, id, repository.id, enabled);
      await change(connections => connections.map(c => c.id === id
        ? { ...c, repositories: c.repositories.map(r => (r.id === saved.id ? saved : r)) }
        : c));
    } catch (error) {
      toast(errorMessage(error, "Could not save the repository"), "error");
      reload();
    } finally {
      setSaving(({ [repository.id]: _, ...others }) => others);
    }
  }

  async function renew() {
    setAsking(null);
    setBusy(true);
    try {
      await onWebhook(await api.github.renewSecret(workspaceId, id));
    } catch (error) {
      toast(errorMessage(error, "Could not make a new secret"), "error");
      reload();
    } finally {
      setBusy(false);
    }
  }

  async function disconnect() {
    setAsking(null);
    setBusy(true);
    try {
      await api.github.disconnect(workspaceId, id);
      onForgetSecret();
      await change(connections => connections.filter(c => c.id !== id));
      onDisconnected();
      toast("Disconnected", "success");
    } catch (error) {
      toast(errorMessage(error, "Could not disconnect"), "error");
      reload();
      setBusy(false);
    }
  }

  // A new secret needs the key, so the server would refuse it without one.
  const renewal = (label: string) => canConnect && (
    <Button
      ref={renewButton}
      type="button"
      size="xs"
      variant="secondary"
      disabled={busy}
      aria-label={`${label} for ${name}`}
      onClick={() => setAsking("secret")}
    >
      {label}
    </Button>
  );

  return (
    <section aria-labelledby={headingId} className="space-y-3 border-t border-border/60 pt-4">
      {asking === "secret" && (
        <ConfirmAction
          title={`Make a new secret for ${name}?`}
          description="The old secret stops working at once. Enter the new one in the webhook on GitHub."
          action="Make new secret"
          onCancel={() => setAsking(null)}
          onConfirm={() => void renew()}
        />
      )}
      {asking === "disconnect" && (
        <ConfirmAction
          title={`Disconnect ${name}?`}
          description="Kanbrix removes this connection and everything it has stored from it. The webhook itself has to be removed on GitHub."
          action="Disconnect"
          onCancel={() => setAsking(null)}
          onConfirm={() => void disconnect()}
        />
      )}
      {unticking && (
        <ConfirmAction
          title={`Untick ${unticking.full_name}?`}
          description={`Kanbrix removes the branches and pull requests of ${unticking.full_name} that it has stored.`}
          action="Remove"
          onCancel={() => setUnticking(null)}
          onConfirm={() => {
            setUnticking(null);
            void choose(unticking, false);
          }}
        />
      )}
      <h3 id={headingId} className="break-words text-sm font-semibold">{name}</h3>
      {!connection.secret_readable ? (
        <div role="alert" className="space-y-2 rounded-md border border-warning/40 bg-warning/10 p-3 text-sm">
          <p>
            Kanbrix cannot read this connection's secret: SECRETS_ENCRYPTION_KEY is missing or has changed. Messages
            from GitHub are refused.
          </p>
          {renewal("Make a new secret")}
        </div>
      ) : (
        <p className="text-xs text-muted-foreground">
          {connection.last_event_at
            ? `Last message ${formatRelativeTime(connection.last_event_at)}`
            : "Waiting for the first message from GitHub"}
        </p>
      )}
      {secret && (
        <WebhookSteps
          {...secret}
          onSaved={() => {
            onForgetSecret();
            renewButton.current?.focus();
          }}
        />
      )}
      {repositories.length === 0 ? (
        <div className="space-y-1 text-xs text-muted-foreground">
          <p>Repositories appear here after their first message.</p>
          <p>
            The first message of an organization webhook tells nothing about repositories: a repository then appears
            with its next change.
          </p>
          <RefreshButton name={name} onClick={reload} onGoneWithFocus={() => { refreshHadFocus.current = true; }} />
        </div>
      ) : (
        <fieldset className="min-w-0">
          <legend className="mb-1.5 text-xs text-muted-foreground">
            Tick the repositories whose branches and pull requests Kanbrix should show.
          </legend>
          <ul ref={repositoryList} tabIndex={-1} aria-label={`Repositories of ${name}`} className="space-y-1.5">
            {repositories.map(repository => (
              <li key={repository.id}>
                <label className="flex items-center gap-2 text-sm">
                  <input
                    type="checkbox"
                    className="aria-disabled:opacity-50"
                    checked={saving[repository.id] ?? repository.enabled}
                    // Not `disabled`, which would take the focus away.
                    aria-disabled={repository.id in saving || undefined}
                    onChange={event => {
                      if (repository.id in saving) return;
                      if (event.target.checked) void choose(repository, true);
                      else setUnticking(repository);
                    }}
                  />
                  <span className="min-w-0 break-all">{repository.full_name}</span>{" "}
                  {repository.private && (
                    <span className="rounded border border-border/70 px-1.5 text-[11px] text-muted-foreground">Private</span>
                  )}
                </label>
              </li>
            ))}
          </ul>
        </fieldset>
      )}
      <div className="flex flex-wrap gap-2">
        {connection.secret_readable && renewal("New secret")}
        <Button
          type="button"
          size="xs"
          variant="outline"
          disabled={busy}
          aria-label={`Disconnect ${name}`}
          onClick={() => setAsking("disconnect")}
        >
          Disconnect
        </Button>
      </div>
    </section>
  );
}

function RefreshButton({ name, onClick, onGoneWithFocus }: {
  name: string;
  onClick: () => void;
  onGoneWithFocus: () => void;
}) {
  const button = useRef<HTMLButtonElement>(null);

  // A layout effect is cleaned up while the button is still in the page and can tell whether it has the focus.
  // biome-ignore lint/correctness/useExhaustiveDependencies: only when the button goes away
  useLayoutEffect(() => {
    const element = button.current;
    return () => {
      if (document.activeElement === element) onGoneWithFocus();
    };
  }, []);

  return (
    <Button ref={button} type="button" size="xs" variant="outline" aria-label={`Refresh ${name}`} onClick={onClick}>
      Refresh
    </Button>
  );
}

function WebhookSteps({ webhook_url, secret, onSaved }: Secret & { onSaved: () => void }) {
  const headingId = useId();
  const heading = useRef<HTMLHeadingElement>(null);
  const copy = useCopy();

  // biome-ignore lint/correctness/useExhaustiveDependencies: each new secret takes the focus
  useEffect(() => {
    heading.current?.focus();
  }, [secret]);

  const field = (label: string, value: string, copyLabel: string, what: string) => (
    <div className="flex flex-wrap items-end gap-2">
      <div className="min-w-0 flex-1">
        <Input label={label} className="font-mono text-xs" readOnly value={value} onFocus={event => event.target.select()} />
      </div>
      <Button type="button" size="sm" variant="outline" onClick={() => void copy(value, what)}>{copyLabel}</Button>
    </div>
  );

  return (
    <section aria-labelledby={headingId} className="space-y-3 rounded-md border border-border/60 bg-secondary/40 p-3 text-sm">
      <h4 ref={heading} id={headingId} tabIndex={-1} className="font-semibold">Add the webhook on GitHub</h4>
      {field("Payload URL", webhook_url, "Copy address", "Address")}
      {webhook_url.startsWith("http://") && (
        <p className="text-xs text-muted-foreground">
          This address is not encrypted: anyone on the way can read the messages. GitHub recommends https.
        </p>
      )}
      {isLocalAddress(webhook_url) && (
        <p className="text-xs text-muted-foreground">
          GitHub can only deliver to an address that it can reach from the internet.
        </p>
      )}
      {field("Secret", secret, "Copy secret", "Secret")}
      <p className="text-xs font-medium">The secret is not shown again. Copy it before you close these steps.</p>
      <ol className="list-decimal space-y-1 ps-5">
        <li>On GitHub, open Settings, Webhooks, Add webhook of the repository or organization.</li>
        <li>Enter the address as Payload URL and the secret as Secret.</li>
        <li>Choose the content type application/json.</li>
        <li>
          Choose "Let me select individual events" and tick these:
          <ul aria-label="Events" className="list-disc ps-5">
            {EVENTS.map(event => <li key={event}>{event}</li>)}
          </ul>
        </li>
        <li>Leave Active ticked and add the webhook.</li>
        <li>Repositories start unticked. Tick them here once they appear.</li>
      </ol>
      <Button type="button" size="sm" onClick={onSaved}>I have saved the secret</Button>
    </section>
  );
}
