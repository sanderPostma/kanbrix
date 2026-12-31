import { type Ref, useId } from "react";
import type { GitHubHistory } from "../../lib/api";
import { Input } from "../ui/Input";
import { SelectBox } from "../ui/SelectBox";

const NEW_TOKEN = `https://github.com/settings/personal-access-tokens/new?${new URLSearchParams({
  name: "Kanbrix",
  description: "Kanbrix reads branches, pull requests and builds",
  contents: "read",
  pull_requests: "read",
  actions: "read",
})}`;

/** How to make an access token, and the field to paste it into. */
export function TokenSteps({ token, onChange, error, field }: {
  token: string;
  onChange: (token: string) => void;
  /** Why the last attempt with the token failed. */
  error: string | null;
  field: Ref<HTMLInputElement>;
}) {
  const errorId = useId();
  return (
    <div className="space-y-2">
      <ol aria-label="Steps for an access token" className="list-decimal space-y-1 ps-5 text-sm">
        <li>
          <a href={NEW_TOKEN} target="_blank" rel="noreferrer" className="underline">Make a token on GitHub</a>. It needs
          Contents, Pull requests and Actions, all Read-only: Kanbrix only reads.
        </li>
        <li>
          Choose the resource owner and the repositories. An organization may have to approve the token before it can
          read private repositories.
        </li>
        <li>Paste the token here.</li>
      </ol>
      <p className="text-xs text-muted-foreground">
        A classic token (ghp_) with the scope repo works too, but it can also change code on GitHub, so a fine-grained one
        is safer.
      </p>
      <p className="text-xs text-muted-foreground">
        Admins of this workspace will see the names of all repositories that the token can read.
      </p>
      <Input
        ref={field}
        label="Token"
        type="password"
        noun="token"
        // Keeps password managers from filling in a password of Kanbrix.
        autoComplete="new-password"
        aria-invalid={error ? true : undefined}
        aria-describedby={error ? errorId : undefined}
        spellCheck={false}
        placeholder="github_pat_..."
        value={token}
        onChange={event => onChange(event.target.value)}
      />
      {error && <p id={errorId} role="alert" className="text-xs font-medium text-destructive">{error}</p>}
      {/* Always there, so that screen readers announce what appears in it. */}
      <div role="status" className="text-xs">
        {token.trim().startsWith("ghp_") && (
          <p>This is a classic token. It can also change code on GitHub. Kanbrix only reads.</p>
        )}
      </div>
    </div>
  );
}

export function HistorySelect({ value, onChange }: { value: GitHubHistory; onChange: (value: GitHubHistory) => void }) {
  const id = useId();
  return (
    <div className="space-y-1.5">
      <label htmlFor={id} className="block text-xs font-semibold text-foreground">History</label>
      <SelectBox
        id={id}
        value={value === null ? "all" : String(value)}
        onChange={event => onChange(event.target.value === "all" ? null : (Number(event.target.value) as 3 | 12))}
      >
        <option value="3">3 months</option>
        <option value="12">12 months</option>
        <option value="all">Everything</option>
      </SelectBox>
    </div>
  );
}
