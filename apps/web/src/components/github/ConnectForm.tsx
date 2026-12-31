import { type FormEvent, useId, useRef, useState } from "react";
import { api, type GitHubHistory, type GitHubWebhook } from "../../lib/api";
import { useToast } from "../ui/Toast";
import { Button } from "../ui/Button";
import { Input } from "../ui/Input";
import { HistorySelect, TokenSteps } from "./TokenSteps";
import { errorMessage, focusUnlessElsewhere } from "./shared";

export function ConnectForm({ workspaceId, another, onWebhook, reload }: {
  workspaceId: string;
  /** Set below a connection, so that the form does not read as part of it. */
  another: boolean;
  onWebhook: (webhook: GitHubWebhook) => Promise<void>;
  reload: () => void;
}) {
  const [name, setName] = useState("");
  const [withToken, setWithToken] = useState(true);
  const [withWebhook, setWithWebhook] = useState(false);
  // In component state only, like the webhook's secret.
  const [token, setToken] = useState("");
  const [history, setHistory] = useState<GitHubHistory>(12);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const tokenField = useRef<HTMLInputElement>(null);
  // A new token field for each connection made: the old one may have been left showing its text.
  const [made, setMade] = useState(0);
  const { toast } = useToast();
  const headingId = useId();
  const reasonId = useId();

  function missing() {
    if (!name.trim()) return "Enter a name to connect.";
    if (!withToken && !withWebhook) return "Tick Access token, Webhook or both.";
    if (withToken && !token.trim()) return "Paste the token to connect.";
    return null;
  }
  const reason = missing();

  function changeToken(value: string) {
    setToken(value);
    setError(null);
  }

  async function connect(event: FormEvent) {
    event.preventDefault();
    if (reason || busy) return;
    setBusy(true);
    setError(null);
    try {
      await onWebhook(await api.github.connect(workspaceId, name.trim(), withToken
        ? { webhook: withWebhook, token: token.trim(), history_months: history }
        : { webhook: true }));
      setName("");
      setToken("");
      setWithToken(true);
      setWithWebhook(false);
      setHistory(12);
      setMade(count => count + 1);
    } catch (error) {
      const message = errorMessage(error, "Could not connect GitHub");
      toast(message, "error");
      if (withToken) {
        setError(message);
        focusUnlessElsewhere(tokenField.current);
      }
      reload();
    } finally {
      setBusy(false);
    }
  }

  const way = (
    label: string, key: string, description: string, checked: boolean, onChange: (checked: boolean) => void,
  ) => (
    <div>
      <label className="flex items-center gap-2 text-sm font-medium">
        <input
          type="checkbox"
          checked={checked}
          aria-describedby={`${headingId}-${key}`}
          onChange={event => onChange(event.target.checked)}
        />
        {label}
      </label>
      <p id={`${headingId}-${key}`} className="ps-6 text-xs text-muted-foreground">{description}</p>
    </div>
  );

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
      {way("Access token", "token", "Loads history. Kanbrix asks for changes every 5 minutes.", withToken, checked => {
        setWithToken(checked);
        if (!checked) changeToken("");
      })}
      {withToken && (
        <div className="space-y-3 sm:ps-6">
          <TokenSteps key={made} token={token} onChange={changeToken} error={error} field={tokenField} />
          <HistorySelect value={history} onChange={setHistory} />
        </div>
      )}
      {way("Webhook", "webhook", "GitHub sends changes at once. Must be able to reach Kanbrix.", withWebhook, setWithWebhook)}
      {reason && <p id={reasonId} className="text-xs text-muted-foreground">{reason}</p>}
      <Button
        type="submit"
        size="sm"
        isLoading={busy}
        disabled={reason !== null}
        aria-describedby={reason ? reasonId : undefined}
      >
        Connect
      </Button>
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
