import { useEffect, useRef, useState } from "react";
import { useQueryClient } from "@tanstack/react-query";
import { Link } from "react-router-dom";
import { RefreshCw, Upload, Download } from "lucide-react";
import { api, request } from "../lib/api";
import { useWorkspace } from "../context/WorkspaceContext";
import { useToast } from "./ui/Toast";
import { Button } from "./ui/Button";
import { Input } from "./ui/Input";
import { JiraImport } from "./JiraImport";
import { SyncPreviewCard, type SyncResult } from "./SyncPreviewCard";
import {
  issuesToCsv,
  parseImportFile,
  type SyncPreviewData,
} from "../lib/syncParsers";

type Provider = "jira" | "github" | "forgejo" | "linear" | "file";

type ImportOutcome = { row: number; external_id: string; issue_id?: string; result: string; reason?: string };
type NumberCollision = {
  row: number; external_id: string; issue_id: string; requested_number: number; assigned_number: number;
};

function guessTargetStatus(ext: string): string {
  const v = ext.toLowerCase();
  if (v.includes("done") || v.includes("closed") || v.includes("resolved")) return "Done";
  if (v.includes("review")) return "In Review";
  if (v.includes("progress") || v.includes("doing") || v.includes("active")) return "In Progress";
  return "Todo";
}

export function ExternalSyncPanel({ workspaceId, jiraOnly = false }: { workspaceId: string; jiraOnly?: boolean }) {
  const { projects, currentProject, refreshProjects } = useWorkspace();
  const client = useQueryClient();
  const { toast } = useToast();
  const heading = useRef<HTMLHeadingElement>(null);
  useEffect(() => { if (jiraOnly) heading.current?.focus(); }, [jiraOnly]);

  const [provider, setProvider] = useState<Provider>("jira");
  const [baseUrl, setBaseUrl] = useState("");
  const [token, setToken] = useState("");
  const [target, setTarget] = useState("");
  const [preview, setPreview] = useState<SyncPreviewData | null>(null);
  const [targetProjectId, setTargetProjectId] = useState<string>("");
  const [projectName, setProjectName] = useState("");
  const [projectKey, setProjectKey] = useState("");
  const [statusMap, setStatusMap] = useState<Record<string, string>>({});
  const [importError, setImportError] = useState("");
  const [busy, setBusy] = useState(false);
  // The Jira import works in steps and says when it is at work: the tabs stay where they are then.
  const [jiraWorking, setJiraWorking] = useState(false);
  // Set while a preview is being fetched; leaving the page aborts it.
  const previewing = useRef<AbortController | null>(null);
  const left = useRef(false);
  useEffect(() => {
    left.current = false;
    return () => {
      left.current = true;
      previewing.current?.abort();
      previewing.current = null;
    };
  }, []);
  const [lastResult, setLastResult] = useState<SyncResult | null>(null);

  function applyPreview(data: SyncPreviewData) {
    setImportError("");
    setPreview(data);
    setProjectName(data.project_name);
    setProjectKey(data.project_key);
    setStatusMap(Object.fromEntries(data.statuses.map((s) => [s, guessTargetStatus(s)])));
    setLastResult(null);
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
            base_url: provider === "forgejo" ? baseUrl.trim() || undefined : undefined,
            token: token.trim(),
            target: target.trim(),
          }),
        },
      );
      if (left.current) return;
      applyPreview(data);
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

  async function handleImport() {
    if (!preview || busy || !preview.issues.length) return;
    setImportError("");
    setLastResult(null);
    setBusy(true);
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
        number_collisions?: NumberCollision[];
      }>(`/workspaces/${workspaceId}/sync/import`, {
        method: "POST",
        body: JSON.stringify({
          target_project_id: targetProjectId || undefined,
          source_id: preview.source_id,
          project_name: projectName.trim() || preview.project_name,
          project_key: projectKey.trim() || preview.project_key,
          description: preview.description,
          status_map: statusMap,
          issues: preview.issues,
        }),
      });
      await refreshProjects();
      await client.invalidateQueries();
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
          excluded_fields:["attachments","comments","assignees"],
          outcomes:res.outcomes,
          number_collisions:numberCollisions}, null, 2),
        updated: res.updated_count,
        skipped: res.skipped_count,
        unknownSource: res.unknown_source_count ?? 0,
        numberCollisions: numberCollisions.length,
      });
      toast(
        `Synced ${res.imported_count} tickets into ${res.project_key}`,
        "success",
      );
    } catch (err) {
      if (left.current) return;
      const reason = err instanceof Error ? err.message : "Import failed";
      setImportError(`Could not confirm the import of ${preview.issues.length} tickets. ${reason}`);
      toast(reason, "error");
    } finally {
      if (!left.current) setBusy(false);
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
              ? "Read your Jira project, choose a destination project, and review how its statuses map to your workflow. Large projects are imported in steps."
              : "Import Jira in steps, preview tickets from other sources, map workflow statuses, or export Kanbrix issues."}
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
            disabled={busy || jiraWorking}
            aria-pressed={provider === id}
            variant={provider === id ? "default" : "secondary"}
            onClick={() => {
              if (provider === id) return;
              setProvider(id);
              setPreview(null);
              setLastResult(null);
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

      {provider === "jira" ? (
        <JiraImport workspaceId={workspaceId} onWorking={setJiraWorking} />
      ) : provider === "file" ? (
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
              provider === "github"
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
            label={provider === "github" || provider === "forgejo" ? "Repository (owner/repo)" : "Linear Team Key"}
            placeholder={
              provider === "github"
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
            <Button type="submit" size="sm" isLoading={busy} className="gap-1.5">
              <RefreshCw className="h-3.5 w-3.5" aria-hidden="true" />
              <span>Fetch &amp; Preview Tickets</span>
            </Button>
          </div>
        </form>
      )}

      {provider !== "jira" && !preview && importError && <p role="alert" className="text-sm text-destructive">{importError}</p>}
      {provider !== "jira" && preview && (
        <SyncPreviewCard
          preview={preview}
          projects={projects}
          busy={busy}
          targetProjectId={targetProjectId}
          onTargetProjectChange={id => {
            setTargetProjectId(id);
            setImportError("");
            setLastResult(null);
          }}
          projectName={projectName}
          onProjectNameChange={setProjectName}
          projectKey={projectKey}
          onProjectKeyChange={setProjectKey}
          statusMap={statusMap}
          onStatusChange={(status, target) => {
            setStatusMap(previous => ({ ...previous, [status]: target }));
            setImportError("");
          }}
          importError={importError}
          lastResult={lastResult}
          onImport={() => void handleImport()}
        />
      )}
    </section>
  );
}
