import { ArrowRight, CheckCircle2 } from "lucide-react";
import type { Project } from "../types";
import type { SyncPreviewData } from "../lib/syncParsers";
import { Button } from "./ui/Button";
import { Input } from "./ui/Input";
import { SelectBox } from "./ui/SelectBox";

const DEFAULT_STATUS_TARGETS = ["Todo", "In Progress", "In Review", "Done"];

/** What an import of the other sources left behind: the line, and the report to download. */
export type SyncResult = {
  projectKey: string;
  importedCount: number;
  report: string;
  updated: number;
  skipped: number;
  unknownSource: number;
  numberCollisions: number;
};

/** The preview of a GitHub, Forgejo, Linear or file import: destination, status mapping, sample, and the sync button. */
export function SyncPreviewCard({
  preview,
  projects,
  busy,
  targetProjectId,
  onTargetProjectChange,
  projectName,
  onProjectNameChange,
  projectKey,
  onProjectKeyChange,
  statusMap,
  onStatusChange,
  importError,
  lastResult,
  onImport,
}: {
  preview: SyncPreviewData;
  projects: Project[];
  busy: boolean;
  targetProjectId: string;
  onTargetProjectChange: (id: string) => void;
  projectName: string;
  onProjectNameChange: (name: string) => void;
  projectKey: string;
  onProjectKeyChange: (key: string) => void;
  statusMap: Record<string, string>;
  onStatusChange: (status: string, target: string) => void;
  importError: string;
  lastResult: SyncResult | null;
  onImport: () => void;
}) {
  return (
    <div className="rounded-xl border border-border bg-secondary/20 p-4 space-y-4">
      <div className="flex flex-wrap items-center justify-between gap-2">
        <div>
          <h4 className="text-sm font-semibold text-foreground">
            Preview: {preview.issues.length} tickets ready to sync
          </h4>
          <p className="text-xs text-muted-foreground">
            Choose a destination project and map external statuses to Kanbrix workflow columns.
          </p>
        </div>
      </div>

      <div className="grid grid-cols-1 gap-3 sm:grid-cols-3">
        <label className="block text-xs font-semibold text-foreground space-y-1">
          <span>Destination</span>
          <SelectBox
            fullWidth
            aria-label="Destination project"
            value={targetProjectId}
            disabled={busy}
            onChange={(e) => {
              onTargetProjectChange(e.target.value);
            }}
          >
            <option value="">Create new project</option>
            {projects.map((p) => (
              <option key={p.id} value={p.id}>
                {p.name} ({p.project_key})
              </option>
            ))}
          </SelectBox>
        </label>

        {!targetProjectId && (
          <>
            <Input
              label="New Project Name"
              value={projectName}
              onChange={(e) => onProjectNameChange(e.target.value)}
            />
            <Input
              label="Project Key"
              value={projectKey}
              onChange={(e) => onProjectKeyChange(e.target.value.toUpperCase())}
            />
          </>
        )}
      </div>

      <p className="max-w-prose text-sm text-muted-foreground">
        Imports title, description, type, priority, status, labels and source ID. Attachments, comments and assignees are excluded.
      </p>
      {preview.statuses.length > 0 && (
        <fieldset disabled={busy} className="min-w-0 space-y-2">
          <legend className="mb-1 text-sm font-semibold text-foreground">Status mapping</legend>
          <div className="divide-y divide-border/60 rounded-lg border border-border/60 bg-card">
            {preview.statuses.map((extStatus) => (
              <label key={extStatus} className="grid min-w-0 gap-1 px-3 py-2 text-sm sm:grid-cols-[minmax(0,1fr)_auto_minmax(0,1fr)] sm:items-center sm:gap-3">
                <span className="min-w-0 break-words font-medium">{extStatus}</span>
                <ArrowRight className="hidden h-4 w-4 text-muted-foreground sm:block" aria-hidden="true" />
                <SelectBox
                  fullWidth
                  aria-label={`Map status ${extStatus}`}
                  value={statusMap[extStatus] ?? "Todo"}
                  onChange={(e) => {
                    onStatusChange(extStatus, e.target.value);
                  }}
                >
                  {DEFAULT_STATUS_TARGETS.map(status => <option key={status} value={status}>{status}</option>)}
                </SelectBox>
              </label>
            ))}
          </div>
        </fieldset>
      )}

      <div className="max-h-48 overflow-y-auto rounded-lg border border-border/60 bg-card divide-y divide-border/50 text-xs">
        {preview.issues.slice(0, 10).map((issue) => (
          <div key={`${issue.external_id}-${issue.title}`} className="flex items-center gap-2 px-3 py-2">
            <span className="font-mono text-primary shrink-0">{issue.external_id}</span>
            <span className="min-w-0 flex-1 truncate font-medium">{issue.title}</span>
            <span className="rounded bg-secondary px-1.5 py-0.5 text-muted-foreground shrink-0">
              {issue.issue_type}
            </span>
            <span className="rounded bg-secondary px-1.5 py-0.5 text-muted-foreground shrink-0">
              {issue.status}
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
          disabled={!preview.issues.length}
          onClick={onImport}
          className="gap-1.5"
        >
          <CheckCircle2 className="h-3.5 w-3.5" aria-hidden="true" />
          <span>Sync {preview.issues.length} {preview.issues.length === 1 ? "Ticket" : "Tickets"} to Kanbrix</span>
        </Button>
        {importError && <p role="alert">{importError}</p>}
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
            {lastResult.unknownSource > 0 && (
              <> {lastResult.unknownSource} matched existing issues with an unknown source. See the import report for details.</>
            )}
            {lastResult.numberCollisions > 0 && (
              <> {lastResult.numberCollisions === 1
                ? "1 issue got another number because its own was already in use."
                : `${lastResult.numberCollisions} issues got another number because theirs were already in use.`}</>
            )}
          </span>
        )}
      </div>
    </div>
  );
}
