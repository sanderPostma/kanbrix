import { useState, type ReactNode } from "react";
import { useQuery } from "@tanstack/react-query";
import { ChevronRight, Copy, GitBranch, GitCommit, Plug, Settings2, Terminal, Zap, type LucideIcon } from "lucide-react";
import { api } from "../../lib/api";
import { formatIssueForAgent } from "../../lib/agentContext";
import { issuePath } from "../../lib/issueLinks";
import { copyTextToClipboard, formatRelativeTime } from "../../lib/utils";
import type { Issue } from "../../types";
import { Button } from "../ui/Button";
import { ProjectSpinner } from "../ui/ProjectSpinner";
import { DevelopmentSummary, useDevelopmentHeadline } from "./DevelopmentSummary";
import { useToast } from "../ui/Toast";

export function IssueToolPanel({ title, icon: Icon, children, onToggle, summary }: {
  title: string;
  icon?: LucideIcon;
  children: ReactNode;
  onToggle?: (open: boolean) => void;
  summary?: ReactNode;
}) {
  return (
    <details className="group rounded-xl border border-border/70 bg-card" onToggle={event => onToggle?.(event.currentTarget.open)}>
      <summary className="flex min-h-11 cursor-pointer list-none items-center gap-2 rounded-xl px-3 py-2 text-sm font-semibold [&::-webkit-details-marker]:hidden">
        <ChevronRight className="size-4 shrink-0 text-muted-foreground group-open:rotate-90" aria-hidden="true" />
        {Icon && <Icon className="size-4 shrink-0 text-muted-foreground" aria-hidden="true" />}
        <span className="shrink-0 grow">{title}</span>
        {summary && <span className="min-w-0 truncate text-right text-xs font-normal text-muted-foreground">{summary}</span>}
      </summary>
      <div className="space-y-3 border-t border-border/70 px-3 py-3">{children}</div>
    </details>
  );
}

export function IssueDevelopment({ issue, canManageIntegrations, canEditIssues, newTab, onConnectCodingTool, onLeave }: {
  issue: Issue;
  canManageIntegrations: boolean;
  canEditIssues: boolean;
  newTab?: boolean;
  onConnectCodingTool?: () => void;
  onLeave?: () => void;
}) {
  const { toast } = useToast();
  const [command, setCommand] = useState<"branch" | "commit" | null>(null);
  const key = issue.identifier.replace(/[^A-Za-z0-9-]/g, "-");
  const slug = issue.title.toLowerCase().replace(/[^a-z0-9]+/g, "-").replace(/^-+|-+$/g, "").slice(0, 60).replace(/-+$/g, "");
  const subject = issue.title.replace(/[^\p{L}\p{M}\p{N} .,?_:/()-]/gu, " ").replace(/\s+/gu, " ").trim().slice(0, 100);
  const branch = `git switch -c feature/${key}${slug ? `-${slug}` : ""}`;
  const commit = `git commit -m "${key}${subject ? `: ${subject}` : ""}"`;

  async function copy(value: string) {
    if (await copyTextToClipboard(value)) {
      toast("Copied to clipboard", "success");
    } else {
      toast("Could not copy to clipboard", "error");
    }
  }

  const headline = useDevelopmentHeadline(issue.id);

  return (
    <IssueToolPanel title="Development" summary={headline}>
      <DevelopmentSummary key={issue.id} issueId={issue.id} issueKey={issue.identifier}
        canEditIssues={canEditIssues} newTab={newTab} onLeave={onLeave} />
      {canManageIntegrations && (
        <a href="/settings?view=integrations" target="_blank" rel="noopener noreferrer"
          className="flex min-h-8 items-center gap-2 rounded-md px-2 text-sm text-primary hover:bg-accent">
          <Settings2 className="size-4" aria-hidden="true" /> Development settings
        </a>
      )}
      <div className="space-y-1">
        {onConnectCodingTool && <Button type="button" size="sm" variant="ghost" className="gap-2 text-primary" onClick={onConnectCodingTool}>
          <Plug className="size-4" aria-hidden="true" /> Connect a coding tool
        </Button>}
        <Button type="button" size="sm" variant="ghost" className="gap-2 text-primary"
          onClick={() => void copy(formatIssueForAgent({
            issue,
            statusName: issue.status_name,
            assigneeName: issue.assignee_name ?? undefined,
            issueUrl: new URL(issuePath(issue.id), window.location.origin).href,
          }))}>
          <Terminal className="size-4" aria-hidden="true" /> Copy AI context bundle
        </Button>
        {([
          { key: "branch", label: "Create branch", icon: GitBranch },
          { key: "commit", label: "Create commit", icon: GitCommit },
        ] as const).map(({ key, label, icon: Icon }) => (
          <div key={key}>
            <Button type="button" size="sm" variant="ghost" aria-expanded={command === key}
              className="w-full justify-start gap-2 text-primary" onClick={() => setCommand(command === key ? null : key)}>
              <Icon className="size-4" aria-hidden="true" /> {label} <ChevronRight className="ml-auto size-4" aria-hidden="true" />
            </Button>
            {command === key && (
              <div className="space-y-2 rounded-md bg-muted p-2">
                <code className="block break-all text-xs">{key === "branch" ? branch : commit}</code>
                <Button type="button" size="xs" variant="outline" className="gap-1" onClick={() => void copy(key === "branch" ? branch : commit)}>
                  <Copy className="size-3" aria-hidden="true" /> Copy command
                </Button>
              </div>
            )}
          </div>
        ))}
      </div>
    </IssueToolPanel>
  );
}

const eventLabels: Record<string, string> = {
  "issue.created": "Issue created",
  "issue.status_changed": "Status changed",
  "issue.due": "Issue due",
};
const executionLabels = { delivered: "Delivered", pending: "Pending", failed: "Failed", feed: "Event feed" };

export function IssueAutomation({ issueId }: { issueId: string }) {
  const [open, setOpen] = useState(false);
  const events = useQuery({
    queryKey: ["issue-automation", issueId],
    queryFn: () => api.issues.automation(issueId),
    enabled: open,
    refetchInterval: open ? 30_000 : false,
  });
  return (
    <IssueToolPanel title="Automation" icon={Zap} summary="Rule executions" onToggle={setOpen}>
      {events.isPending ? <ProjectSpinner size="sm" message="Loading rule executions…" /> : events.isError ? (
        <p role="alert" className="text-xs">Could not load rule executions.{" "}
          <button type="button" className="text-primary underline" onClick={() => void events.refetch()}>Retry</button>
        </p>
      ) : events.data.length === 0 ? <p className="text-xs text-muted-foreground">No rule executions for this ticket yet.</p> : (
        <ul className="max-h-64 divide-y divide-border/60 overflow-y-auto">
          {events.data.map(event => (
            <li key={event.id} className="flex flex-wrap items-start justify-between gap-1 py-2 text-xs">
              <div><p className="font-medium">{eventLabels[event.event] ?? event.event}</p>
                <time dateTime={event.created_at} className="text-muted-foreground">{formatRelativeTime(event.created_at)}</time></div>
              <span className={event.status === "failed" ? "text-destructive" : "text-muted-foreground"}>{executionLabels[event.status]}</span>
            </li>
          ))}
        </ul>
      )}
    </IssueToolPanel>
  );
}
