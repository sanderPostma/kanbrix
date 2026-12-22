import { useEffect, useRef, useState } from "react";
import { useQuery, useQueryClient } from "@tanstack/react-query";
import { Link } from "react-router-dom";
import { RefreshCw, Upload, Download, ArrowRight, CheckCircle2 } from "lucide-react";
import { api, ApiError, request } from "../lib/api";
import type { Workflow } from "../context/useWorkflow";
import { useWorkspace } from "../context/WorkspaceContext";
import { useToast } from "./ui/Toast";
import { Button } from "./ui/Button";
import { ImportPeopleWarning } from "./ImportPeopleWarning";
import { JiraNumbers } from "./JiraNumbers";
import { Input } from "./ui/Input";
import { SelectBox } from "./ui/SelectBox";
import { copyIssueContent, type ContentItem, type JiraCredentials } from "../lib/jiraContentCopy";
import {
  issuesToCsv,
  parseImportFile,
  type SyncPreviewData,
} from "../lib/syncParsers";

type Provider = "jira" | "github" | "forgejo" | "linear" | "file";
type DestinationWorkflow = Pick<Workflow, "revision" | "columns">;

const DEFAULT_STATUS_TARGETS = ["Todo", "In Progress", "In Review", "Done"];

type ImportOutcome = { row: number; external_id: string; issue_id?: string; result: string; reason?: string };
type NumberCollision = {
  row: number; external_id: string; issue_id: string; requested_number: number; assigned_number: number;
};
// The token is cleared from the form after the preview, so the copy pass keeps
// the credentials in memory only (a ref, never rendered).

function sourceStatusName(status: string) {
  return status.trim() || "No Jira status";
}

function guessTargetStatus(ext: string): string {
  const v = ext.toLowerCase();
  if (v.includes("done") || v.includes("closed") || v.includes("resolved")) return "Done";
  if (v.includes("review")) return "In Review";
  if (v.includes("progress") || v.includes("doing") || v.includes("active")) return "In Progress";
  return "Todo";
}

export function ExternalSyncPanel({ workspaceId, jiraOnly = false }: { workspaceId: string; jiraOnly?: boolean }) {
  const { projects, projectStatus, currentProject, refreshProjects } = useWorkspace();
  const client = useQueryClient();
  const { toast } = useToast();
  const heading = useRef<HTMLHeadingElement>(null);
  useEffect(() => { if (jiraOnly) heading.current?.focus(); }, [jiraOnly]);

  const [provider, setProvider] = useState<Provider>("jira");
  const [baseUrl, setBaseUrl] = useState("");
  const [email, setEmail] = useState("");
  const [token, setToken] = useState("");
  const [target, setTarget] = useState("");
  const [preview, setPreview] = useState<SyncPreviewData | null>(null);
  const [targetProjectId, setTargetProjectId] = useState<string>("");
  const [projectName, setProjectName] = useState("");
  const [projectKey, setProjectKey] = useState("");
  const [statusMap, setStatusMap] = useState<Record<string, string>>({});
  const [jiraMapping, setJiraMapping] = useState<{
    revision: number;
    statuses: Map<string, string>;
  } | null>(null);
  const [keepSourceIds, setKeepSourceIds] = useState(true);
  const [importError, setImportError] = useState("");
  const [busy, setBusy] = useState(false);
  // True from the start of an import until its comments and files are copied.
  const [importing, setImporting] = useState(false);
  const [copyProgress, setCopyProgress] = useState<{ done: number; total: number } | null>(null);
  const [importAttachments, setImportAttachments] = useState(true);
  const jiraCredentials = useRef<JiraCredentials | null>(null);
  // Set while files and comments are being copied; leaving the page aborts it.
  const copying = useRef<AbortController | null>(null);
  // Set while a preview is being fetched; leaving the page aborts it.
  const previewing = useRef<AbortController | null>(null);
  const left = useRef(false);
  useEffect(() => {
    left.current = false;
    return () => {
      left.current = true;
      copying.current?.abort();
      copying.current = null;
      previewing.current?.abort();
      previewing.current = null;
      jiraCredentials.current = null;
    };
  }, []);
  const [lastResult, setLastResult] = useState<{
    projectKey: string;
    importedCount: number;
    report: string;
    updated: number;
    skipped: number;
    unknownSource: number;
    contentFailures: number;
    restrictedComments: number;
    restrictedFiles: number;
    removedFiles: number;
    removedComments: number;
    sprints: number;
    sprintsSkipped: "disabled" | "forbidden" | null;
    numberCollisions: number;
  } | null>(null);

  const [importSprints, setImportSprints] = useState(true);

  const isJira = preview?.provider === "jira";
  // Only a Jira Cloud preview says so; an older saved preview has no flag.
  const copiesContent = isJira && preview.content_copy === true;
  const foundSprints = (isJira && preview.sprints) || [];
  const sprintsExcluded = foundSprints.length > 0 && !importSprints;
  const sprintsLabel = `Import sprints (${(["active", "planned", "completed"] as const)
    .map(status => `${foundSprints.filter(sprint => sprint.status === status).length} ${status}`).join(", ")})`;
  const attachmentFiles = copiesContent ? preview.issues.flatMap(issue => issue.attachments ?? []) : [];
  const attachmentBytes = attachmentFiles.reduce((sum, file) => sum + file.size, 0);
  const attachmentsLabel = `Import attachments (${attachmentFiles.length} ${attachmentFiles.length === 1 ? "file" : "files"}, ${(attachmentBytes / 1_000_000).toFixed(1)} MB)`;
  const attachmentsExcluded = copiesContent && !importAttachments;
  const destination = projects.find(project => project.id === targetProjectId);
  const workflow = useQuery({
    queryKey: ["import-destination-workflow", workspaceId, destination?.id],
    queryFn: ({ signal }) => request<DestinationWorkflow>(`/projects/${destination!.id}/workflow`, { signal }),
    enabled: isJira && !!destination,
    retry: false,
    staleTime: 0,
  });
  const columns = workflow.data?.columns ?? [];
  const sourceStatuses = isJira
    ? Array.from(new Set(preview.issues.filter(issue => issue.title.trim()).map(issue => issue.status))).sort()
    : preview?.statuses ?? [];
  const jiraStatusMap = Object.fromEntries(sourceStatuses.map(status => {
    const mapped = jiraMapping && jiraMapping.revision === workflow.data?.revision
      ? jiraMapping.statuses.get(status) : undefined;
    if (mapped !== undefined) return [status, columns.some(column => column.id === mapped) ? mapped : ""];
    const matching = columns.filter(column => column.name.trim().toLowerCase() === status.trim().toLowerCase());
    return [status, matching.length === 1 ? matching[0].id : ""];
  }));
  const unresolved = isJira ? sourceStatuses.filter(status => !jiraStatusMap[status]) : [];
  const cannotSyncJira = isJira && (!destination || !workflow.isSuccess || !columns.length || !!unresolved.length);

  function applyPreview(data: SyncPreviewData) {
    setImportError("");
    setPreview(data);
    setProjectName(data.project_name);
    setProjectKey(data.project_key);
    setStatusMap(data.provider === "jira" ? {} :
      Object.fromEntries(data.statuses.map((s) => [s, guessTargetStatus(s)])));
    setJiraMapping(null);
    setImportAttachments(true);
    setLastResult(null);
    setCopyProgress(null);
    setImportSprints(true);
  }

  async function handleFetchPreview(e: React.FormEvent) {
    e.preventDefault();
    if (provider === "file" || busy) return;
    setImportError("");
    setPreview(null);
    setBusy(true);
    const controller = new AbortController();
    previewing.current = controller;
    try {
      const data = await request<SyncPreviewData>(
        `/workspaces/${workspaceId}/sync/preview`,
        {
          method: "POST",
          signal: controller.signal,
          body: JSON.stringify({
            provider,
            base_url:
              provider === "jira" || provider === "forgejo"
                ? baseUrl.trim() || undefined
                : undefined,
            email: provider === "jira" && email.trim() ? email.trim() : undefined,
            token: token.trim(),
            target: target.trim(),
          }),
        },
      );
      // A preview that arrives after the page was left must not bring the token back.
      if (left.current) return;
      applyPreview(data);
      if (provider === "jira") {
        jiraCredentials.current = {
          baseUrl: baseUrl.trim() || undefined,
          email: email.trim() || undefined,
          token: token.trim(),
        };
        setToken("");
      }
      toast(`Fetched ${data.issues.length} tickets from ${provider}`, "success");
    } catch (err) {
      if (left.current) return;
      const message = err instanceof Error ? err.message : "Could not fetch external project";
      setImportError(message);
      toast(
        message,
        "error",
      );
    } finally {
      if (previewing.current === controller) previewing.current = null;
      if (!left.current) setBusy(false);
    }
  }

  async function handleFileSelect(e: React.ChangeEvent<HTMLInputElement>) {
    const file = e.target.files?.[0];
    if (!file || busy) return;
    setBusy(true);
    try {
      const text = await file.text();
      const data = parseImportFile(file.name, text);
      applyPreview(data);
      toast(`Parsed ${data.issues.length} tickets from ${file.name}`, "success");
    } catch (err) {
      toast(err instanceof Error ? err.message : "Invalid import file", "error");
    } finally {
      setBusy(false);
      e.target.value = "";
    }
  }

  async function copyContent(outcomes: ImportOutcome[], withAttachments: boolean, signal: AbortSignal) {
    const credentials = jiraCredentials.current;
    const attachmentsByKey = new Map(preview?.issues.map(issue => [issue.external_id, issue.attachments ?? []]));
    const items = outcomes.flatMap<ContentItem>(outcome =>
      (outcome.result === "created" || outcome.result === "updated") && outcome.issue_id
        ? [{
          issueId: outcome.issue_id,
          issueKey: outcome.external_id,
          attachments: withAttachments ? attachmentsByKey.get(outcome.external_id) ?? [] : [],
        }] : []);
    if (!credentials) return { failures: [], restricted: [], restrictedFiles: [], removedFiles: [], removed: [], empty: [] };
    return copyIssueContent({
      workspaceId,
      credentials,
      items,
      signal,
      onProgress: (done, total) => {
        if (!signal.aborted) setCopyProgress({ done, total });
      },
    });
  }

  async function handleImport() {
    if (!preview || busy || !preview.issues.length || cannotSyncJira) return;
    setImportError("");
    setLastResult(null);
    setCopyProgress(null);
    setBusy(true);
    setImporting(true);
    try {
      const res = await request<{
        project_id: string;
        project_key: string;
        imported_count: number;
        outcomes?: ImportOutcome[];
        updated_count: number;
        skipped_count: number;
        unknown_source_count?: number;
        sprint_count?: number;
        sprints_skipped?: "disabled" | "forbidden" | null;
        number_collisions?: NumberCollision[];
      }>(`/workspaces/${workspaceId}/sync/import`, {
        method: "POST",
        body: JSON.stringify({
          target_project_id: targetProjectId || undefined,
          source_id: preview.source_id,
          project_name: projectName.trim() || preview.project_name,
          project_key: projectKey.trim() || preview.project_key,
          description: preview.description,
          status_map: isJira ? undefined : statusMap,
          status_mapping: isJira ? {
            workflow_revision: workflow.data!.revision,
            status_ids: jiraStatusMap,
          } : undefined,
          keep_source_ids: isJira ? keepSourceIds : undefined,
          issues: preview.issues,
          sprints: importSprints ? preview.sprints : undefined,
        }),
      });
      await refreshProjects();
      await client.invalidateQueries();
      if (left.current) return;
      const controller = new AbortController();
      copying.current = controller;
      const { failures: contentFailures, restricted, restrictedFiles, removedFiles, removed, empty } = copiesContent
        ? await copyContent(res.outcomes ?? [], importAttachments, controller.signal)
        : { failures: [], restricted: [], restrictedFiles: [], removedFiles: [], removed: [], empty: [] };
      copying.current = null;
      if (copiesContent) await client.invalidateQueries();
      if (left.current) return;
      const numberCollisions = (res.number_collisions ?? []).map(collision => ({
        source_key: collision.external_id.trim(),
        issue_key: `${res.project_key}-${collision.assigned_number}`,
        ...collision,
      }));
      setLastResult({
        projectKey: res.project_key,
        importedCount: res.imported_count,
        report: JSON.stringify({project:res.project_key, source:preview.provider,
          created:res.imported_count-res.updated_count, updated:res.updated_count, skipped:res.skipped_count,
          sprints:res.sprint_count ?? 0,
          excluded_fields:[...(copiesContent?(attachmentsExcluded?["attachments"]:[]):isJira?["attachments","comments"]:["attachments","comments","assignees"]),...(sprintsExcluded ? ["sprints"] : [])],
          outcomes:res.outcomes,
          number_collisions:numberCollisions,
          ...(isJira ? {content_failures:contentFailures, restricted_comments:restricted, restricted_files:restrictedFiles, removed_files:removedFiles, removed_comments:removed, empty_comments:empty} : {})}, null, 2),
        updated: res.updated_count,
        skipped: res.skipped_count,
        unknownSource: res.unknown_source_count ?? 0,
        contentFailures: new Set(contentFailures.map(failure => failure.issue_key)).size,
        restrictedComments: restricted.reduce((sum, issue) => sum + issue.count, 0),
        restrictedFiles: restrictedFiles.reduce((sum, issue) => sum + issue.files.length, 0),
        removedFiles: removedFiles.reduce((sum, issue) => sum + issue.files.length, 0),
        removedComments: removed.reduce((sum, issue) => sum + issue.count, 0),
        sprints: res.sprint_count ?? 0,
        sprintsSkipped: res.sprints_skipped ?? null,
        numberCollisions: numberCollisions.length,
      });
      toast(
        `Synced ${res.imported_count} tickets into ${res.project_key}`,
        "success",
      );
    } catch (err) {
      // The page was left while copying: the work stopped, nobody is waiting for a message.
      if (left.current || (err instanceof DOMException && err.name === "AbortError")) return;
      const reason = err instanceof Error ? err.message : "Import failed";
      setImportError(`Could not confirm the import of ${preview.issues.length} tickets. ${reason}`);
      toast(reason, "error");
      if (isJira && err instanceof ApiError) {
        if (err.status === 409) {
          setJiraMapping(null);
          await workflow.refetch();
        } else if (err.status === 404) {
          await refreshProjects();
        }
      }
    } finally {
      if (!left.current) {
        setBusy(false);
        setImporting(false);
      }
    }
  }

  async function handleExport(format: "csv" | "json") {
    if (!currentProject) return;
    setBusy(true);
    try {
      const issues = await api.issues.list(currentProject.id, { limit: 200 });
      const content =
        format === "csv"
          ? issuesToCsv(issues)
          : JSON.stringify(
              {
                project_name: currentProject.name,
                project_key: currentProject.project_key,
                issues,
              },
              null,
              2,
            );
      const blob = new Blob([content], {
        type: format === "csv" ? "text/csv;charset=utf-8" : "application/json",
      });
      const url = URL.createObjectURL(blob);
      const a = document.createElement("a");
      a.href = url;
      a.download = `${currentProject.project_key.toLowerCase()}-issues.${format}`;
      a.click();
      URL.revokeObjectURL(url);
      toast(`Exported ${issues.length} tickets as ${format.toUpperCase()}`, "success");
    } catch (err) {
      toast(err instanceof Error ? err.message : "Export failed", "error");
    } finally {
      setBusy(false);
    }
  }

  return (
    <section className="rounded-2xl border border-border/75 bg-card p-5 sm:p-6 space-y-5 shadow-[var(--shadow-sm)]">
      <div className="flex flex-wrap items-start justify-between gap-3">
        <div>
          <h3 ref={heading} tabIndex={jiraOnly ? -1 : undefined} className="text-base font-semibold tracking-tight text-foreground">
            {jiraOnly ? "Import from Jira" : "Sync & Import Projects (Jira, GitHub, Forgejo/Gitea, Linear, CSV/JSON)"}
          </h3>
          <p className="mt-1 text-sm text-muted-foreground">
            {jiraOnly
              ? "Preview your Jira tickets, choose a destination project, and review how their statuses map to your workflow."
              : "Preview external tickets, map workflow statuses, or export Kanbrix issues."}
          </p>
          {jiraOnly && <Link to="/settings?view=integrations" className="mt-2 inline-block text-sm font-medium text-primary underline underline-offset-2">
            Back to integrations
          </Link>}
        </div>

        {currentProject && !jiraOnly && (
          <div className="flex flex-wrap items-center gap-2">
            <Button
              type="button"
              size="sm"
              variant="outline"
              disabled={busy}
              onClick={() => void handleExport("csv")}
              className="gap-1.5"
            >
              <Download className="h-3.5 w-3.5" aria-hidden="true" />
              <span>Export CSV</span>
            </Button>
            <Button
              type="button"
              size="sm"
              variant="outline"
              disabled={busy}
              onClick={() => void handleExport("json")}
              className="gap-1.5"
            >
              <Download className="h-3.5 w-3.5" aria-hidden="true" />
              <span>Export JSON</span>
            </Button>
          </div>
        )}
      </div>

      {/* Provider Tabs */}
      {!jiraOnly && <fieldset className="m-0 flex flex-wrap gap-2 border-0 p-0" aria-label="Sync source">
        {(
          [
            ["jira", "Jira"],
            ["github", "GitHub Issues"],
            ["forgejo", "Forgejo / Gitea"],
            ["linear", "Linear"],
            ["file", "CSV / JSON File"],
          ] as const
        ).map(([id, label]) => (
          <Button
            key={id}
            type="button"
            size="sm"
            disabled={busy}
            aria-pressed={provider === id}
            variant={provider === id ? "default" : "secondary"}
            onClick={() => {
              if (provider === id) return;
              setProvider(id);
              setPreview(null);
              setLastResult(null);
              setCopyProgress(null);
              jiraCredentials.current = null;
              setImportError("");
              setTargetProjectId("");
              setToken("");
              setTarget("");
            }}
          >
            {label}
          </Button>
        ))}
      </fieldset>}

      {provider === "file" ? (
        <div className="rounded-xl border border-dashed border-border bg-secondary/20 p-5 text-center space-y-2">
          <Upload className="h-5 w-5 mx-auto text-muted-foreground" aria-hidden="true" />
          <p className="text-sm font-medium text-foreground">
            Upload a Jira, GitHub, Linear, or Kanbrix CSV / JSON export
          </p>
          <p className="text-xs text-muted-foreground">
            CSV requires a <code>title</code> or <code>summary</code> column (optional: <code>key</code>, <code>description</code>, <code>type</code>, <code>priority</code>, <code>status</code>, <code>labels</code>).
          </p>
          <label className="inline-flex cursor-pointer items-center gap-2 rounded-[var(--button-radius)] bg-primary px-3 py-2 text-xs font-semibold text-primary-foreground hover:bg-primary-hover">
            <span>Choose CSV or JSON file</span>
            <input
              type="file"
              accept=".csv,.json,text/csv,application/json"
              className="sr-only"
              disabled={busy}
              onChange={(e) => void handleFileSelect(e)}
            />
          </label>
        </div>
      ) : (
        <form onSubmit={(e) => void handleFetchPreview(e)} className="grid grid-cols-1 sm:grid-cols-2 gap-3">
          {provider === "jira" && (
            <>
              <Input
                label="Jira Base URL"
                name="jira-url"
                type="url"
                disabled={busy}
                placeholder="https://your-domain.atlassian.net"
                value={baseUrl}
                onChange={(e) => setBaseUrl(e.target.value)}
                required
              />
              <Input
                label="Atlassian Email (optional for Server PAT)"
                name="jira-email"
                type="email"
                autoComplete="email"
                disabled={busy}
                placeholder="you@company.com"
                value={email}
                onChange={(e) => setEmail(e.target.value)}
              />
            </>
          )}
          {provider === "forgejo" && (
            <Input
              label="Forgejo / Gitea Instance URL"
              name="forgejo-url"
              type="url"
              disabled={busy}
              placeholder="https://codeberg.org"
              value={baseUrl}
              onChange={(e) => setBaseUrl(e.target.value)}
            />
          )}
          <Input
            key={provider}
            label={
              provider === "jira"
                ? "Jira API Token"
                : provider === "github"
                  ? "GitHub Personal Access Token"
                  : provider === "forgejo"
                    ? "Forgejo / Gitea Access Token"
                    : "Linear API Key"
            }
            type="password"
            name="import-token"
            autoComplete="off"
            disabled={busy}
            placeholder="Paste token…"
            value={token}
            onChange={(e) => setToken(e.target.value)}
            required
          />
          <Input
            label={
              provider === "jira"
                ? "Jira Project Key"
                : provider === "github" || provider === "forgejo"
                  ? "Repository (owner/repo)"
                  : "Linear Team Key"
            }
            placeholder={
              provider === "jira"
                ? "ENG"
                : provider === "github"
                  ? "octocat/hello-world"
                  : provider === "forgejo"
                    ? "forgejo/forgejo"
                    : "ENG"
            }
            name="source-project"
            disabled={busy}
            value={target}
            onChange={(e) => setTarget(e.target.value)}
            required
          />
          <div className="sm:col-span-2">
            {provider === "jira" && <p className="mb-3 max-w-prose text-sm text-muted-foreground">
              The Jira site must be approved for this workspace.{" "}
              <Link to="/settings?view=integrations#jira-import-origins" target="_blank" rel="noopener"
                className="font-medium text-primary underline underline-offset-2">
                Manage approved Jira origins (opens in a new tab)
              </Link>
            </p>}
            <Button type="submit" size="sm" isLoading={busy} className="gap-1.5">
              <RefreshCw className="h-3.5 w-3.5" aria-hidden="true" />
              <span>Fetch &amp; Preview Tickets</span>
            </Button>
          </div>
        </form>
      )}

      {!preview && importError && <p role="alert" className="text-sm text-destructive">{importError}</p>}
      {preview && (
        <div className="rounded-xl border border-border bg-secondary/20 p-4 space-y-4">
          <div className="flex flex-wrap items-center justify-between gap-2">
            <div>
              <h4 className="text-sm font-semibold text-foreground">
                {isJira
                  ? `${preview.issues.length} Jira ${preview.issues.length === 1 ? "ticket" : "tickets"} in preview`
                  : `Preview: ${preview.issues.length} tickets ready to sync`}
              </h4>
              <p className="text-xs text-muted-foreground">
                Choose a destination project and map external statuses to Kanbrix workflow columns.
              </p>
            </div>
          </div>

          <div className={isJira ? "max-w-xl space-y-2" : "grid grid-cols-1 gap-3 sm:grid-cols-3"}>
            <label className="block text-xs font-semibold text-foreground space-y-1">
              <span>Destination</span>
              <SelectBox
                fullWidth
                aria-label="Destination project"
                value={targetProjectId}
                disabled={busy}
                onChange={(e) => {
                  setTargetProjectId(e.target.value);
                  setJiraMapping(null);
                  setImportError("");
                  setLastResult(null);
                }}
              >
                <option value="">{isJira ? "Choose a Kanbrix project" : "Create new project"}</option>
                {projects.map((p) => (
                  <option key={p.id} value={p.id}>
                    {p.name} ({p.project_key})
                  </option>
                ))}
              </SelectBox>
            </label>

            {isJira && <div className="flex flex-wrap items-center gap-x-3 gap-y-1 text-sm">
              <Link to="/projects" target="_blank" rel="noopener" className="font-medium text-primary underline underline-offset-2">
                Create a destination project (opens in a new tab)
              </Link>
              <button type="button" onClick={() => void refreshProjects()} disabled={busy || projectStatus === "loading"}
                className="font-medium text-primary underline underline-offset-2 disabled:opacity-50">
                {projectStatus === "loading" ? "Refreshing projects…" : "Refresh projects"}
              </button>
            </div>}
            {isJira && projectStatus === "error" && <p role="alert" className="text-sm text-destructive">
              Could not load destination projects. Refresh projects to try again.
            </p>}
            {!targetProjectId && !isJira && (
              <>
                <Input
                  label="New Project Name"
                  value={projectName}
                  onChange={(e) => setProjectName(e.target.value)}
                />
                <Input
                  label="Project Key"
                  value={projectKey}
                  onChange={(e) => setProjectKey(e.target.value.toUpperCase())}
                />
              </>
            )}
          </div>

          <p className="max-w-prose text-sm text-muted-foreground">{isJira
            ? copiesContent
              ? `Imports title, description, type, priority, status, labels, reporter, assignee, comments${attachmentsExcluded ? "" : ", attachments"} and source ID.${attachmentsExcluded ? " Attachments are excluded." : ""}`
              : "Imports title, description, type, priority, status, labels, reporter, assignee and source ID. Attachments and comments are excluded."
            : "Imports title, description, type, priority, status, labels and source ID. Attachments, comments and assignees are excluded."}{foundSprints.length > 0 && (sprintsExcluded ? " Sprints are excluded." : " Sprints are included.")}</p>
          {isJira && preview.sprints === null && <p role="note" className="max-w-prose text-sm text-foreground">
            Jira did not share its sprint field, so this import leaves sprints out. Check that the account may read Jira fields, then fetch the preview again.
          </p>}
          {isJira && <div className="max-w-prose space-y-1">
            <label className="flex items-center gap-2 text-sm font-medium text-foreground">
              <input
                type="checkbox"
                checked={keepSourceIds}
                disabled={busy}
                aria-describedby="keep-jira-ids-hint"
                onChange={(e) => setKeepSourceIds(e.target.checked)}
              />
              Keep Jira IDs
            </label>
            <p id="keep-jira-ids-hint" className="text-sm text-muted-foreground">
              Imported issues get their Jira number when it is free. Existing issues never move; when a number is taken, the imported issue gets the next free one.
            </p>
          </div>}
          {isJira && !destination && <p className="text-sm text-muted-foreground">
            {targetProjectId ? "This destination is no longer available. Choose another project." : "Choose a destination project to load its workflow columns."}
          </p>}
          {isJira && destination && (workflow.isPending
            ? <p role="status" className="text-sm text-muted-foreground">Loading destination workflow…</p>
            : workflow.isError
              ? <p role="alert" className="text-sm text-destructive">Could not load the destination workflow.{" "}
                <button type="button" className="underline" onClick={() => void workflow.refetch()}>Retry</button>
              </p>
              : !columns.length && <p role="alert" className="text-sm text-destructive">
                The destination project has no workflow columns. Add a column or choose another project.
              </p>)}
          {sourceStatuses.length > 0 && (!isJira || !!columns.length) && (
            <fieldset disabled={busy || (isJira && workflow.isError)} className="min-w-0 space-y-2">
              <legend className="mb-1 text-sm font-semibold text-foreground">Status mapping</legend>
              {isJira && unresolved.length > 0 && (
                <p role="status" className="text-sm font-medium text-foreground">
                  {unresolved.length === 1 ? "1 Jira status needs a destination column." :
                    `${unresolved.length} Jira statuses need destination columns.`}
                </p>
              )}
              <div className="divide-y divide-border/60 rounded-lg border border-border/60 bg-card">
                {sourceStatuses.map((extStatus) => (
                  <label key={extStatus} className="grid min-w-0 gap-1 px-3 py-2 text-sm sm:grid-cols-[minmax(0,1fr)_auto_minmax(0,1fr)] sm:items-center sm:gap-3">
                    <span className="min-w-0 break-words font-medium">{isJira ? sourceStatusName(extStatus) : extStatus}</span>
                    <ArrowRight className="hidden h-4 w-4 text-muted-foreground sm:block" aria-hidden="true" />
                    <SelectBox
                      fullWidth
                      aria-label={`Map status ${isJira ? sourceStatusName(extStatus) : extStatus}`}
                      value={isJira ? jiraStatusMap[extStatus] : statusMap[extStatus] ?? "Todo"}
                      onChange={(e) => {
                        const value = e.target.value;
                        if (isJira && workflow.data) {
                          const revision = workflow.data.revision;
                          setJiraMapping(current => ({
                            revision,
                            statuses: new Map(current?.revision === revision ? current.statuses : []).set(extStatus, value),
                          }));
                        } else {
                          setStatusMap(prev => ({ ...prev, [extStatus]: value }));
                        }
                        setImportError("");
                      }}
                    >
                      {isJira
                        ? <>
                          <option value="">Choose a column</option>
                          {columns.map(column => <option key={column.id} value={column.id}>{column.name}</option>)}
                        </>
                        : DEFAULT_STATUS_TARGETS.map(status => <option key={status} value={status}>{status}</option>)}
                    </SelectBox>
                  </label>
                ))}
              </div>
            </fieldset>
          )}

          {attachmentFiles.length > 0 && (
            <label className="flex items-center gap-2 text-sm font-medium text-foreground">
              <input
                type="checkbox"
                checked={importAttachments}
                disabled={busy}
                onChange={e => setImportAttachments(e.target.checked)}
              />
              <span>{attachmentsLabel}</span>
            </label>
          )}

          {isJira && !!preview.people?.length && <ImportPeopleWarning people={preview.people} />}
          {foundSprints.length > 0 && <div className="max-w-prose space-y-1">
            <label className="flex items-center gap-2 text-sm font-medium text-foreground">
              <input
                type="checkbox"
                checked={importSprints}
                disabled={busy}
                aria-describedby="import-sprints-hint"
                onChange={e => setImportSprints(e.target.checked)}
              />
              <span>{sprintsLabel}</span>
            </label>
            <p id="import-sprints-hint" className="text-sm text-muted-foreground">
              Unfinished tickets that were only in completed sprints go to the backlog, as in Jira.
            </p>
          </div>}

          <div className="max-h-48 overflow-y-auto rounded-lg border border-border/60 bg-card divide-y divide-border/50 text-xs">
            {preview.issues.slice(0, 10).map((issue) => (
              <div key={`${issue.external_id}-${issue.title}`} className="flex items-center gap-2 px-3 py-2">
                <span className="font-mono text-primary shrink-0">{issue.external_id}</span>
                <span className="min-w-0 flex-1 truncate font-medium">{issue.title}</span>
                <span className="rounded bg-secondary px-1.5 py-0.5 text-muted-foreground shrink-0">
                  {issue.issue_type}
                </span>
                <span className="rounded bg-secondary px-1.5 py-0.5 text-muted-foreground shrink-0">
                  {isJira ? sourceStatusName(issue.status) : issue.status}
                </span>
              </div>
            ))}
            {preview.issues.length > 10 && (
              <div className="px-3 py-2 text-center text-muted-foreground">
                +{preview.issues.length - 10} more tickets
              </div>
            )}
          </div>

          <div className="flex flex-wrap items-center gap-3">
            <Button
              type="button"
              size="sm"
              isLoading={busy}
              disabled={cannotSyncJira || !preview.issues.length}
              onClick={() => void handleImport()}
              className="gap-1.5"
            >
              <CheckCircle2 className="h-3.5 w-3.5" aria-hidden="true" />
              <span>Sync {preview.issues.length} {preview.issues.length === 1 ? "Ticket" : "Tickets"} to Kanbrix</span>
            </Button>
            {importError && <p role="alert">{importError}</p>}
            {copyProgress && (
              <div aria-live="polite" className="text-xs text-muted-foreground">
                <p>{`Copying comments${attachmentFiles.length > 0 && importAttachments ? " and attachments" : ""}: ${copyProgress.done} / ${copyProgress.total} issues`}</p>
                {busy && <p>Keep this tab open until copying finishes.</p>}
              </div>
            )}
            {lastResult && <Button size="sm" variant="outline" onClick={() => {
              const url = URL.createObjectURL(new Blob([lastResult.report], {type:"application/json"}));
              const anchor = document.createElement("a");
              anchor.href = url;
              anchor.download = `${lastResult.projectKey}-import-report.json`;
              anchor.click();
              setTimeout(() => URL.revokeObjectURL(url), 1000);
            }}>Download import report</Button>}
            {lastResult && (
              <span role="status" className="text-xs font-medium text-emerald-600 dark:text-emerald-400">
                {lastResult.projectKey}: {lastResult.importedCount - lastResult.updated} created, {lastResult.updated} updated, {lastResult.skipped} skipped.
                {lastResult.sprints > 0 && <> {lastResult.sprints} {lastResult.sprints === 1 ? "sprint" : "sprints"} imported.</>}
                {lastResult.sprintsSkipped === "forbidden" && <> You may not manage sprints in this workspace, so none were imported.</>}
                {lastResult.sprintsSkipped === "disabled" && <> Sprints are turned off for this project, so none were imported.</>}
                {lastResult.unknownSource > 0 && (
                  <> {lastResult.unknownSource} matched existing issues with an unknown source. See the import report for details.</>
                )}
                {lastResult.numberCollisions > 0 && (
                  <> {lastResult.numberCollisions === 1
                    ? "1 issue got another number because its own was already in use."
                    : `${lastResult.numberCollisions} issues got another number because theirs were already in use.`}</>
                )}
                {lastResult.restrictedComments > 0 && (
                  <> {lastResult.restrictedComments === 1
                    ? "1 restricted comment was not copied."
                    : `${lastResult.restrictedComments} restricted comments were not copied.`}</>
                )}
                {lastResult.removedComments > 0 && (
                  <> {lastResult.removedComments === 1
                    ? "1 comment that Jira no longer returns was removed."
                    : `${lastResult.removedComments} comments that Jira no longer returns were removed.`}</>
                )}
                {lastResult.restrictedFiles > 0 && (
                  <> {lastResult.restrictedFiles === 1
                    ? "1 file of a restricted comment was not copied."
                    : `${lastResult.restrictedFiles} files of restricted comments were not copied.`}</>
                )}
                {lastResult.removedFiles > 0 && (
                  <> {lastResult.removedFiles === 1
                    ? "1 file copied earlier was removed because it is now in a restricted comment."
                    : `${lastResult.removedFiles} files copied earlier were removed because they are now in restricted comments.`}</>
                )}
                {lastResult.contentFailures > 0 && (
                  <> {lastResult.contentFailures} {lastResult.contentFailures === 1 ? "issue" : "issues"} could not be fully copied. See the import report for details.</>
                )}
              </span>
            )}
          </div>
          {isJira && destination && (
            <JiraNumbers key={destination.id} workspaceId={workspaceId} projectId={destination.id} paused={importing} />
          )}
        </div>
      )}
    </section>
  );
}
