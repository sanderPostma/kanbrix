import { useEffect, useRef, useState, type ReactNode } from "react";
import type { Credentials } from "../lib/importRuns";
import { Button } from "./ui/Button";
import { Input } from "./ui/Input";

/**
 * Email and token, to work on a run that was left. The token is read from the field when the form is
 * sent and the field is emptied at once; it is never in state. The email is only in state.
 */
export function ImportCredentialsForm({
  legend,
  intro,
  email,
  onEmailChange,
  submitLabel,
  busy,
  disabled,
  focusToken,
  onSubmit,
}: {
  legend: string;
  intro?: ReactNode;
  email: string;
  onEmailChange: (email: string) => void;
  submitLabel: string;
  busy?: boolean;
  disabled?: boolean;
  /** Puts the cursor in the token field when the form appears, for a token that was refused. */
  focusToken?: boolean;
  onSubmit: (credentials: Credentials) => void;
}) {
  const field = useRef<HTMLInputElement>(null);
  const [filled, setFilled] = useState(false);
  useEffect(() => {
    if (focusToken) field.current?.focus();
  }, [focusToken]);

  function send(event: React.FormEvent) {
    event.preventDefault();
    const token = field.current?.value.trim() ?? "";
    if (!token || busy || disabled) return;
    if (field.current) field.current.value = "";
    setFilled(false);
    onSubmit({ email: email.trim() || undefined, token });
  }

  return (
    <form onSubmit={send}>
      <fieldset className="min-w-0 space-y-3 rounded-lg border border-border/60 bg-card p-3">
        <legend className="px-1 text-xs font-semibold text-foreground">{legend}</legend>
        {intro}
        <div className="grid grid-cols-1 gap-3 sm:grid-cols-2">
          <Input
            label="Atlassian Email (optional for Server PAT)"
            type="email"
            name="import-email"
            autoComplete="email"
            value={email}
            onChange={event => onEmailChange(event.target.value)}
          />
          <Input
            ref={field}
            label="Jira API Token"
            type="password"
            name="import-token"
            autoComplete="off"
            placeholder="Paste token…"
            onChange={event => setFilled(event.target.value.trim() !== "")}
          />
        </div>
        <Button type="submit" size="sm" isLoading={busy} disabled={!filled || disabled}>
          {submitLabel}
        </Button>
      </fieldset>
    </form>
  );
}
