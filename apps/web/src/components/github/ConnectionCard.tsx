import { type FormEvent, type MutableRefObject, type RefObject, useEffect, useId, useRef, useState } from "react";
import { flushSync } from "react-dom";
import { api, type GitHubConnection, type GitHubHistory, type GitHubWebhook } from "../../lib/api";
import { formatDate, formatRelativeTime } from "../../lib/utils";
import { useToast } from "../ui/Toast";
import { Button } from "../ui/Button";
import { Modal } from "../ui/Modal";
import { ConfirmAction } from "../ui/ActionDialogs";
import { RepositoryList } from "./RepositoryList";
import { HistorySelect, TokenSteps } from "./TokenSteps";
import { WebhookSteps } from "./WebhookSteps";
import {
  canAsk, type Change, errorMessage, focusUnlessElsewhere, pausedUntil, type Secret, tokenState, withDefaults,
} from "./shared";

/** The time, with the day when that is not today. */
function formatResume(until: number) {
  const date = new Date(until);
  const time = { hour: "2-digit", minute: "2-digit" } as const;
  return date.toDateString() === new Date().toDateString()
    ? date.toLocaleTimeString(undefined, time)
    : date.toLocaleString(undefined, { day: "numeric", month: "short", ...time });
}

type Question = "secret" | "disconnect" | "token" | "webhook" | "load";

export function ConnectionCard({
  workspaceId, connection, canConnect, secret, takeFocus, change, onWebhook, onForgetSecret, onDisconnected, reload,
}: {
  workspaceId: string;
  connection: GitHubConnection;
  canConnect: boolean;
  secret?: Secret;
  /** Names the connection that was just made and has nothing else to take the focus. */
  takeFocus: MutableRefObject<string | null>;
  change: Change;
  onWebhook: (webhook: GitHubWebhook) => Promise<void>;
  onForgetSecret: () => void;
  onDisconnected: () => void;
  reload: () => void;
}) {
  const headingId = useId();
  const { toast } = useToast();
  const [asking, setAsking] = useState<Question | null>(null);
  const [editingToken, setEditingToken] = useState(false);
  const [busy, setBusy] = useState(false);
  const heading = useRef<HTMLHeadingElement>(null);
  const renewButton = useRef<HTMLButtonElement>(null);
  const tokenButton = useRef<HTMLButtonElement>(null);
  const { id, name, webhook, token } = connection;
  const state = tokenState(connection);
  const paused = pausedUntil(connection);
  const [, setPausesOver] = useState(0);

  // The end of a pause changes what the card says, also when the next answer is the same as the last.
  useEffect(() => {
    if (paused === null) return;
    const timer = setTimeout(() => setPausesOver(count => count + 1), paused - Date.now());
    return () => clearTimeout(timer);
  }, [paused]);

  useEffect(() => {
    if (takeFocus.current !== id) return;
    takeFocus.current = null;
    heading.current?.focus();
  }, [takeFocus, id]);

  const replace = (updated: GitHubConnection) =>
    change(connections => connections.map(c => (c.id === id ? updated : c)));

  /** Runs an action of this card. Its buttons do nothing until it has ended. */
  async function act(action: () => Promise<void>, fallback: string) {
    setAsking(null);
    setBusy(true);
    try {
      await action();
    } catch (error) {
      toast(errorMessage(error, fallback), "error");
      reload();
    } finally {
      setBusy(false);
    }
  }

  const webhookWithSecret = () => act(
    async () => onWebhook(await api.github.renewSecret(workspaceId, id)),
    "Could not make a new secret",
  );

  // Another admin may have added a webhook meanwhile, and its secret is only replaced after asking.
  const addWebhook = () => act(async () => {
    const { connections } = withDefaults(await api.github.list(workspaceId));
    const current = connections.find(c => c.id === id);
    if (current?.webhook) {
      await replace(current);
      setAsking("secret");
      return;
    }
    await onWebhook(await api.github.renewSecret(workspaceId, id));
  }, "Could not add the webhook");

  /** Answers why the token could not be saved, or null when it has been. */
  async function saveToken(value: string) {
    setBusy(true);
    try {
      await replace(await api.github.setToken(workspaceId, id, value));
      closeToken();
      toast("Token saved", "success");
      return null;
    } catch (error) {
      const message = errorMessage(error, "Could not save the token");
      toast(message, "error");
      reload();
      return message;
    } finally {
      setBusy(false);
    }
  }

  // The button that was pressed goes away with what it removes.
  const removeToken = () => act(async () => {
    await replace(await api.github.removeToken(workspaceId, id));
    setEditingToken(false);
    heading.current?.focus();
    toast("Token removed", "success");
  }, "Could not remove the token");

  const removeWebhook = () => act(async () => {
    const updated = await api.github.removeWebhook(workspaceId, id);
    onForgetSecret();
    await replace(updated);
    heading.current?.focus();
    toast("Webhook removed", "success");
  }, "Could not remove the webhook");

  const load = (months: GitHubHistory) => act(async () => {
    await replace(await api.github.loadHistory(workspaceId, id, months));
    toast("Loading history", "success");
  }, "Could not load the history");

  const disconnect = () => act(async () => {
    await api.github.disconnect(workspaceId, id);
    onForgetSecret();
    await change(connections => connections.filter(c => c.id !== id));
    onDisconnected();
    toast("Disconnected", "success");
  }, "Could not disconnect");

  function closeToken() {
    setEditingToken(false);
    tokenButton.current?.focus();
  }

  // Not `disabled`, which would take the focus away, also when a dialog returns it.
  const whileBusy = (onClick: () => void) => ({
    "aria-disabled": busy || undefined,
    className: "aria-disabled:opacity-50",
    onClick: () => {
      if (!busy) onClick();
    },
  });
  const action = (label: string, onClick: () => void, ref?: RefObject<HTMLButtonElement>) => (
    <Button
      ref={ref}
      type="button"
      size="xs"
      variant="secondary"
      aria-label={`${label} for ${name}`}
      {...whileBusy(onClick)}
    >
      {label}
    </Button>
  );
  // A new secret needs the key, so the server would refuse it without one.
  const renewal = (label: string) => canConnect && action(label, () => setAsking("secret"), renewButton);
  const tokenLabel = token ? "Replace token" : "Add access token";

  // A token can only be replaced once the server has a key to seal it with.
  const keyFirst = "Set SECRETS_ENCRYPTION_KEY on the server first, then replace the token.";
  const advice = canConnect ? "Replace it." : keyFirst;
  const unreadableAdvice = canConnect
    ? "Replace the token."
    : "Set the former SECRETS_ENCRYPTION_KEY on the server, or set a new one and then replace the token.";
  const problem = {
    expired: `The token has expired. ${advice}`,
    refused: `GitHub refuses the token: it has expired or was revoked. ${advice}`,
    unreadable:
      `Kanbrix cannot read this connection's token: SECRETS_ENCRYPTION_KEY is missing or has changed. ${unreadableAdvice}`,
  };

  return (
    <section aria-labelledby={headingId} className="space-y-3 border-t border-border/60 pt-4">
      {asking === "secret" && (
        <ConfirmAction
          title={`Make a new secret for ${name}?`}
          description="The old secret stops working at once. Enter the new one in the webhook on GitHub."
          action="Make new secret"
          onCancel={() => {
            // The button that opened the question may be gone: the focus goes to the one for a new secret.
            flushSync(() => setAsking(null));
            renewButton.current?.focus();
          }}
          onConfirm={() => void webhookWithSecret()}
        />
      )}
      {asking === "token" && (
        <ConfirmAction
          title={`Remove the token of ${name}?`}
          description="Kanbrix stops asking GitHub, and only the webhook tells it about changes. What is stored stays. The token stays valid on GitHub: delete it there."
          action="Remove token"
          onCancel={() => setAsking(null)}
          onConfirm={() => void removeToken()}
        />
      )}
      {asking === "webhook" && (
        <ConfirmAction
          title={`Remove the webhook of ${name}?`}
          description="Messages from GitHub are refused, and Kanbrix only asks for changes with the token. What is stored stays. Remove the webhook on GitHub too."
          action="Remove webhook"
          onCancel={() => setAsking(null)}
          onConfirm={() => void removeWebhook()}
        />
      )}
      {asking === "disconnect" && (
        <ConfirmAction
          title={`Disconnect ${name}?`}
          description={[
            "Kanbrix removes this connection and everything it has stored from it.",
            webhook && "The webhook itself has to be removed on GitHub.",
            token && "The token stays valid on GitHub: delete it there.",
          ].filter(Boolean).join(" ")}
          action="Disconnect"
          onCancel={() => setAsking(null)}
          onConfirm={() => void disconnect()}
        />
      )}
      {asking === "load" && (
        <LoadHistory
          name={name}
          months={connection.history_months}
          onCancel={() => setAsking(null)}
          onConfirm={months => void load(months)}
        />
      )}
      <div>
        <h3 ref={heading} id={headingId} tabIndex={-1} className="break-words text-sm font-semibold">{name}</h3>
        {token && (
          <p className="break-words text-xs text-muted-foreground">
            connected as {token.login}
            {token.expires_at && state !== "expired" && state !== "refused"
              && `, token valid until ${formatDate(token.expires_at)}`}
          </p>
        )}
      </div>
      {state !== "ok" && (
        <div role={state === "expiring" ? undefined : "alert"} className="rounded-md border border-warning/40 bg-warning/10 p-3 text-sm">
          {state === "expiring"
            ? `The token expires on ${formatDate(token!.expires_at!)}. ${canConnect ? "Replace it before then." : keyFirst}`
            : `${problem[state]} What is stored stays.`}
        </div>
      )}
      {paused !== null && (
        <p className="text-xs text-muted-foreground">
          GitHub asked Kanbrix to wait. It goes on at {formatResume(paused)}.
        </p>
      )}
      {token?.kind === "classic" && (
        <p className="rounded-md border border-warning/40 bg-warning/10 p-3 text-sm">
          This connection uses a classic token, which can also change code on GitHub. Kanbrix only reads.
          {canConnect && " Replace it with a fine-grained token when you can."}
        </p>
      )}
      {webhook && (!connection.secret_readable ? (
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
      ))}
      {secret && (
        <WebhookSteps
          {...secret}
          onSaved={() => {
            onForgetSecret();
            renewButton.current?.focus();
          }}
        />
      )}
      <RepositoryList workspaceId={workspaceId} connection={connection} busy={busy} change={change} reload={reload} />
      {connection.elsewhere.length > 0 && (
        <p className="break-words text-xs text-muted-foreground">
          Already connected elsewhere: {connection.elsewhere.join(", ")}
        </p>
      )}
      {editingToken && (
        <TokenForm title={tokenLabel} busy={busy} onCancel={closeToken} onSave={saveToken} />
      )}
      <div className="flex flex-wrap gap-2">
        {canAsk(connection) && action("Load history again", () => setAsking("load"))}
        {canConnect && action(tokenLabel, () => setEditingToken(true), tokenButton)}
        {token && webhook && action("Remove token", () => setAsking("token"))}
        {webhook
          ? connection.secret_readable && renewal("New secret")
          : canConnect && action("Add webhook", () => void addWebhook())}
        {token && webhook && action("Remove webhook", () => setAsking("webhook"))}
        <Button
          type="button"
          size="xs"
          variant="outline"
          aria-label={`Disconnect ${name}`}
          {...whileBusy(() => setAsking("disconnect"))}
        >
          Disconnect
        </Button>
      </div>
    </section>
  );
}

/** The token is kept in this form only, so closing it forgets the token. */
function TokenForm({ title, busy, onSave, onCancel }: {
  title: string;
  /** Set while an action of the connection runs, also this one. */
  busy: boolean;
  onSave: (token: string) => Promise<string | null>;
  onCancel: () => void;
}) {
  const headingId = useId();
  const heading = useRef<HTMLHeadingElement>(null);
  const [token, setToken] = useState("");
  const [saving, setSaving] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const field = useRef<HTMLInputElement>(null);

  useEffect(() => {
    heading.current?.focus();
  }, []);

  async function save(event: FormEvent) {
    event.preventDefault();
    if (!token.trim() || busy) return;
    setSaving(true);
    setError(null);
    const failure = await onSave(token.trim());
    // A saved token has closed the form.
    if (failure === null) return;
    setSaving(false);
    setError(failure);
    focusUnlessElsewhere(field.current);
  }

  return (
    <section aria-labelledby={headingId} className="rounded-md border border-border/60 bg-secondary/40 p-3">
      <form onSubmit={event => void save(event)} className="space-y-3">
        <h4 ref={heading} id={headingId} tabIndex={-1} className="text-sm font-semibold">{title}</h4>
        <TokenSteps
          token={token}
          onChange={value => {
            setToken(value);
            setError(null);
          }}
          error={error}
          field={field}
        />
        <div className="flex flex-wrap gap-2">
          <Button
            type="submit"
            size="sm"
            isLoading={saving}
            disabled={!token.trim()}
            // Another action of the connection; while this one saves, the button shows that itself.
            aria-disabled={(busy && !saving) || undefined}
            className="aria-disabled:opacity-50"
          >
            Save token
          </Button>
          <Button
            type="button"
            size="sm"
            variant="secondary"
            aria-disabled={saving || undefined}
            className="aria-disabled:opacity-50"
            // The answer would close a form that was opened again meanwhile.
            onClick={() => {
              if (!saving) onCancel();
            }}
          >
            Cancel
          </Button>
        </div>
      </form>
    </section>
  );
}

function LoadHistory({ name, months, onCancel, onConfirm }: {
  name: string;
  months: GitHubHistory;
  onCancel: () => void;
  onConfirm: (months: GitHubHistory) => void;
}) {
  const [chosen, setChosen] = useState(months);
  return (
    <Modal
      isOpen
      title={`Load history of ${name} again?`}
      description="Kanbrix reads the pull requests and builds of all ticked repositories again. Nothing that is stored is lost, and no issue moves."
      onClose={onCancel}
      maxWidth="sm"
    >
      <div className="space-y-4">
        <HistorySelect value={chosen} onChange={setChosen} />
        <div className="flex justify-end gap-2">
          <Button type="button" variant="secondary" onClick={onCancel}>Cancel</Button>
          <Button type="button" onClick={() => onConfirm(chosen)}>Load history</Button>
        </div>
      </div>
    </Modal>
  );
}
