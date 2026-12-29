import { AiBotSettingsPanel } from "../components/AiBotSettingsPanel";
import { EmailSettingsPanel } from "../components/EmailSettingsPanel";
import { ExternalSyncPanel } from "../components/ExternalSyncPanel";
import { GitHubPanel } from "../components/github/GitHubPanel";
import { WebhookAutomationPanel } from "../components/WebhookAutomationPanel";
import { ProjectSpinner } from "../components/ui/ProjectSpinner";
import { ConfirmAction } from "../components/ui/ActionDialogs";
import { SelectBox } from "../components/ui/SelectBox";
import { useEffect, useState } from "react";
import { useLocation } from "react-router-dom";
import { useQuery } from "@tanstack/react-query";
import { useWorkflow } from "../context/useWorkflow";
import { useWorkspace } from "../context/WorkspaceContext";
import { useAuth } from "../context/AuthContext";
import { request } from "../lib/api";
import { Button } from "../components/ui/Button";
import { control } from "../components/CustomFields";
import { useToast } from "../components/ui/Toast";
interface Rules {
  events: string[];
  destination: string;
  notify_assignee: boolean;
  credential: boolean;
  jira_allowed_origins: string[];
}
interface Integration {
  settings: Rules;
  destinations: string[];
  history: {
    id: number;
    event: string;
    attempts: number;
    delivered: boolean;
    destination: string;
    created_at: string;
  }[];
}
export function IntegrationSettings({ focusJiraImport = false }: { focusJiraImport?: boolean }) {
  const { currentWorkspace, currentProject } = useWorkspace();
  const workflow = useWorkflow();
  const { user } = useAuth();
  const ws = currentWorkspace?.id;
  const { hash } = useLocation();
  const [pollHistory, setPollHistory] = useState(false);
  const admin =
    !!currentWorkspace && ["Owner", "Admin"].includes(currentWorkspace.role);
  const q = useQuery({
    queryKey: ["integrations", user?.id, ws],
    queryFn: () => request<Integration>(`/workspaces/${ws}/integrations`),
    enabled: admin && !focusJiraImport,
    refetchInterval: pollHistory ? 30_000 : false,
  });
  useEffect(() => {
    if (q.isSuccess && !focusJiraImport && hash === "#jira-import-origins") {
      document.getElementById("jira-import-origins")?.focus();
    }
  }, [q.isSuccess, focusJiraImport, hash]);
  if (!admin) return null;
  if (focusJiraImport) return <ExternalSyncPanel key={`${ws}-jira`} workspaceId={ws!} jiraOnly />;
  if (q.isError && !q.data) return <p role="alert">Could not load integrations. <button type="button" className="underline" onClick={() => void q.refetch()}>Retry</button></p>;
  if (!q.data) return <ProjectSpinner size="sm" message="Loading integrations."/>;
  return (
    <div className="space-y-6">
      <AiBotSettingsPanel workspaceId={ws!} />
      <EmailSettingsPanel workspaceId={ws!} />
      {currentProject && <GitTransitions key={`git-${currentProject.id}`} base={`/workspaces/${ws}/projects/${currentProject.id}/git-transitions`} statuses={workflow.data?.columns ?? currentProject.statuses ?? []} />}
      <GitHubPanel key={`github-${ws}`} workspaceId={ws!} />
      <ExternalSyncPanel key={`sync-${ws}`} workspaceId={ws!} />
      <WebhookAutomationPanel
        key={`webhooks-${ws}`}
        workspaceId={ws!}
        onDestinationsChanged={() => void q.refetch()}
      />
      <Editor
        key={`automation-${ws}`}
        integration={q.data}
        base={`/workspaces/${ws}/integrations`}
        refresh={() => q.refetch()}
        onHistoryToggle={setPollHistory}
      />
    </div>
  );
}
function Editor({
  integration,
  base,
  refresh,
  onHistoryToggle,
}: {
  integration: Integration;
  base: string;
  refresh: () => void;
  onHistoryToggle: (open: boolean) => void;
}) {
  const [draft, set] = useState(integration.settings);
  const [tokenAction, setTokenAction] = useState<boolean | null>(null);
  const [token, setToken] = useState("");
  const [busy, pending] = useState(false);
  const { toast } = useToast();
  async function act(fn: () => Promise<unknown>) {
    pending(true);
    try {
      await fn();
      refresh();
      toast("Integration updated", "success");
    } catch (e) {
      toast(e instanceof Error ? e.message : "Update failed", "error");
    } finally {
      pending(false);
    }
  }
  function changeToken(enable: boolean) {
    setTokenAction(null);
    void act(async () => {
      const res = await request<{ token: string | null }>(`${base}/credential`, {
        method: "POST", body: JSON.stringify(enable),
      });
      setToken(res.token ?? "");
    });
  }
  return (
    <section className="space-y-4 rounded-xl border border-border/70 bg-card p-5 shadow-[var(--shadow-sm)]">
      {tokenAction !== null && <ConfirmAction title={tokenAction ? "Rotate feed token?" : "Revoke feed token?"} description="Clients using the current token will lose access." action={tokenAction ? "Rotate token" : "Revoke token"} onCancel={() => setTokenAction(null)} onConfirm={() => changeToken(tokenAction)} />}
      <div>
        <h2 className="text-base font-semibold">Integrations and automation</h2>
        <p className="mt-0.5 text-xs text-muted-foreground">
          Choose which issue events are published to your webhook or read-only event feed.
        </p>
      </div>
      <fieldset className="space-y-4" disabled={busy}>
        <div className="space-y-2">
          <p className="text-xs font-medium text-muted-foreground">Events</p>
          <div className="flex flex-wrap gap-x-5 gap-y-2">
            {["issue.created", "issue.status_changed", "issue.due"].map((ev) => (
              <label className="flex items-center gap-2 text-sm" key={ev}>
                <input
                  type="checkbox"
                  checked={draft.events.includes(ev)}
                  onChange={(e) =>
                    set({
                      ...draft,
                      events: e.target.checked
                        ? [...draft.events, ev]
                        : draft.events.filter((v) => v !== ev),
                    })
                  }
                />
                <span className="font-mono text-xs">{ev}</span>
              </label>
            ))}
          </div>
        </div>
        <label className="block space-y-1.5 text-sm">
          <span>Webhook destination</span>
          <SelectBox fullWidth
            value={draft.destination}
            onChange={(e) => set({ ...draft, destination: e.target.value })}
          >
            <option value="">Event feed only</option>
            {integration.destinations.map((v) => (
              <option key={v}>{v}</option>
            ))}
          </SelectBox>
        </label>
        <label className="flex items-center gap-2 text-sm">
          <input
            type="checkbox"
            checked={draft.notify_assignee}
            onChange={(e) =>
              set({ ...draft, notify_assignee: e.target.checked })
            }
          />
          Notify the issue assignee
        </label>
        <label className="block space-y-1.5 text-sm">
          <span>Approved Jira HTTPS origins (one per line)</span>
          <textarea
            className={`${control} min-h-24 w-full`}
            value={(draft.jira_allowed_origins ?? []).join("\n")}
            onChange={(e) =>
              set({
                ...draft,
                jira_allowed_origins: e.target.value
                  .split(/\r?\n/)
                  .map((origin) => origin.trim())
                  .filter(Boolean),
              })
            }
            id="jira-import-origins"
            placeholder="https://jira.company.example"
            aria-describedby="jira-origin-help"
          />
          <span id="jira-origin-help" className="block text-xs text-muted-foreground">
            Only workspace Owners and Admins can change this list. Add HTTPS origins only, with no path. Destinations must resolve to public IP addresses.
          </span>
        </label>
        <Button
          type="button"
          size="sm"
          isLoading={busy}
          onClick={() =>
            act(() =>
              request(base, { method: "PUT", body: JSON.stringify(draft) }),
            )
          }
        >
          Save rules
        </Button>
        <div className="space-y-2 border-t border-border/60 pt-4">
          <p className="text-sm font-medium">Read-only event feed</p>
          <code className="block break-all rounded-md border border-border/60 bg-secondary/40 px-3 py-2 font-mono text-xs text-foreground">
            {location.origin}/api/v1{base}/events?after=0
          </code>
          <div className="flex flex-wrap gap-2">
            {[true, false]
              .filter((enable) => enable || integration.settings.credential)
              .map((enable) => (
                <Button
                  type="button"
                  key={String(enable)}
                  size="sm"
                  variant="secondary"
                  onClick={() => integration.settings.credential ? setTokenAction(enable) : changeToken(enable)}
                >
                  {enable
                    ? integration.settings.credential
                      ? "Rotate token"
                      : "Create token"
                    : "Revoke token"}
                </Button>
              ))}
          </div>
          {token && (
            <label className="block space-y-1.5 text-sm">
              <span>Copy this bearer token now</span>
              <input
                className={control}
                readOnly
                value={token}
                onFocus={(e) => e.target.select()}
              />
            </label>
          )}
        </div>
        <details
          className="border-t border-border/60 pt-3"
          onToggle={(e) => onHistoryToggle(e.currentTarget.open)}
        >
          <summary className="cursor-pointer text-sm font-medium text-foreground">
            Recent events ({integration.history.length})
          </summary>
          {integration.history.length === 0 ? (
            <p className="mt-2 text-xs text-muted-foreground">No events recorded yet.</p>
          ) : (
            <div className="mt-2 divide-y divide-border/60">
              {integration.history.map((h) => (
                <div
                  key={h.id}
                  className="flex flex-wrap items-center justify-between gap-3 py-2 text-xs"
                >
                  <span>
                    {h.event} ·{" "}
                    {h.destination
                      ? h.delivered
                        ? "Delivered"
                        : h.attempts >= 5
                          ? "Failed"
                          : "Pending"
                      : "Feed"}{" "}
                    · {new Date(h.created_at).toLocaleString()}
                  </span>
                  {!h.delivered && h.attempts >= 5 && (
                    <Button
                      type="button"
                      size="xs"
                      variant="outline"
                      onClick={() =>
                        act(() =>
                          request(`${base}/events/${h.id}/retry`, {
                            method: "POST",
                          }),
                        )
                      }
                    >
                      Retry
                    </Button>
                  )}
                </div>
              ))}
            </div>
          )}
        </details>
      </fieldset>
    </section>
  );
}

type GitRules = { opened: string | null; merged: string | null };

function GitTransitions({ base, statuses }: { base: string; statuses: {id: string; name: string}[] }) {
  const query = useQuery({queryKey: ["git-transitions", base], queryFn: () => request<GitRules>(base)});
  const [draft, setDraft] = useState<GitRules | null>(null);
  const [saving, setSaving] = useState(false);
  const { toast } = useToast();
  const rules = draft ?? query.data;
  if (!rules) {
    return (
      <section className="rounded-xl border border-border/70 bg-card p-5 shadow-[var(--shadow-sm)]">
        {query.isError ? (
          <p role="alert" className="text-sm text-destructive">Could not load Git transitions.</p>
        ) : (
          <ProjectSpinner size="sm" message="Loading Git transitions…" />
        )}
      </section>
    );
  }
  async function save() {
    setSaving(true);
    try {
      await request(base, {method: "PUT", body: JSON.stringify(draft)});
      await query.refetch();
      setDraft(null);
      toast("Git transitions saved", "success");
    } catch {
      toast("Could not save Git transitions", "error");
    } finally { setSaving(false); }
  }
  return (
    <section className="space-y-4 rounded-xl border border-border/70 bg-card p-5 shadow-[var(--shadow-sm)]">
      <div>
        <h2 className="text-base font-semibold">Project pull request transitions</h2>
        <p className="mt-0.5 text-xs text-muted-foreground">
          Automatically move linked issues when a pull request is opened or merged.
        </p>
      </div>
      <fieldset disabled={saving} className="space-y-4">
        <div className="grid gap-4 sm:grid-cols-2">
          {(["opened", "merged"] as const).map(event => (
            <label key={event} className="block space-y-1.5 text-sm">
              <span>Pull request {event}</span>
              <SelectBox
                fullWidth
                aria-label={`Pull request ${event}`}
                value={rules[event] ?? ""}
                onChange={e => setDraft({...rules, [event]: e.target.value || null})}
              >
                <option value="">Default ({event === "opened" ? "In Review" : "Done"})</option>
                {statuses.map(status => <option key={status.id} value={status.id}>{status.name}</option>)}
              </SelectBox>
            </label>
          ))}
        </div>
        <Button type="button" size="sm" isLoading={saving} disabled={!draft} onClick={() => void save()}>
          Save transitions
        </Button>
      </fieldset>
    </section>
  );
}
