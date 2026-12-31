import { useEffect, useId, useRef } from "react";
import { Button } from "../ui/Button";
import { Input } from "../ui/Input";
import { type Secret, useCopy } from "./shared";

const EVENTS = [
  "Pull requests",
  "Pull request reviews",
  "Pushes",
  "Branch or tag creation",
  "Branch or tag deletion",
  "Repositories",
  "Workflow runs",
];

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

export function WebhookSteps({ webhook_url, secret, onSaved }: Secret & { onSaved: () => void }) {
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
