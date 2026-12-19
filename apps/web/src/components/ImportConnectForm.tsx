import { useEffect, useRef, useState } from "react";
import { Link } from "react-router-dom";
import { RefreshCw } from "lucide-react";
import type { Connection } from "../lib/useImportSession";
import { Button } from "./ui/Button";
import { Input } from "./ui/Input";

/**
 * Where the Jira project is and who may read it. The token is read from the field when the form is sent,
 * the field is emptied at once, and the token is never in state. After a refusal the cursor is in the empty field.
 */
export function ImportConnectForm({
  email,
  onEmailChange,
  busy,
  error,
  onConnect,
}: {
  email: string;
  onEmailChange: (email: string) => void;
  busy: boolean;
  error: string;
  onConnect: (connection: Connection) => void;
}) {
  const [baseUrl, setBaseUrl] = useState("");
  const [target, setTarget] = useState("");
  const token = useRef<HTMLInputElement>(null);

  useEffect(() => {
    if (error && !busy) token.current?.focus();
  }, [error, busy]);

  function send(event: React.FormEvent) {
    event.preventDefault();
    const secret = token.current?.value.trim() ?? "";
    if (!secret || busy) return;
    if (token.current) token.current.value = "";
    onConnect({ baseUrl, email, token: secret, target });
  }

  return (
    <div className="space-y-3">
      <form onSubmit={send} className="grid grid-cols-1 gap-3 sm:grid-cols-2">
        <Input
          label="Jira Base URL"
          name="jira-url"
          type="url"
          disabled={busy}
          placeholder="https://your-domain.atlassian.net"
          value={baseUrl}
          onChange={event => setBaseUrl(event.target.value)}
          required
        />
        <Input
          label="Atlassian Email (optional for Server PAT)"
          name="jira-email"
          type="email"
          autoComplete="email"
          disabled={busy}
          placeholder="you@example.com"
          value={email}
          onChange={event => onEmailChange(event.target.value)}
        />
        <Input
          ref={token}
          label="Jira API Token"
          type="password"
          name="import-token"
          autoComplete="off"
          disabled={busy}
          placeholder="Paste token…"
          required
        />
        <Input
          label="Jira Project Key"
          placeholder="ENG"
          name="source-project"
          disabled={busy}
          value={target}
          onChange={event => setTarget(event.target.value)}
          required
        />
        <div className="sm:col-span-2">
          <p className="mb-3 max-w-prose text-sm text-muted-foreground">
            The Jira site must be approved for this workspace.{" "}
            <Link
              to="/settings?view=integrations#jira-import-origins"
              target="_blank"
              rel="noopener"
              className="font-medium text-primary underline underline-offset-2"
            >
              Manage approved Jira origins (opens in a new tab)
            </Link>
          </p>
          <Button type="submit" size="sm" isLoading={busy} className="gap-1.5">
            <RefreshCw className="h-3.5 w-3.5" aria-hidden="true" />
            <span>Fetch &amp; Preview Tickets</span>
          </Button>
        </div>
      </form>
      {error && <p role="alert" className="text-sm text-destructive">{error}</p>}
    </div>
  );
}
