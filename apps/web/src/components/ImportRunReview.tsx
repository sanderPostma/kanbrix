import { useEffect, useMemo, useRef, useState, type MutableRefObject } from "react";
import { Link } from "react-router-dom";
import { ArrowRight, CheckCircle2 } from "lucide-react";
import { useWorkspace } from "../context/WorkspaceContext";
import type { ImportRun, StartBody } from "../lib/importRuns";
import { countOf, formatCount, formatSize, leftAlone, retryScope, reviewHeading, sprintTotal, startLabel, statusLabel, totalCount } from "../lib/importText";
import { useImportMapping } from "../lib/useImportMapping";
import { Button } from "./ui/Button";
import { SelectBox } from "./ui/SelectBox";
import { ImportPhaseHeading } from "./ImportPhaseHeading";
import { ImportRunPeople } from "./ImportRunPeople";
import { ImportSprintsChoice, offersSprints } from "./ImportSprintsChoice";
import { JiraNumbers } from "./JiraNumbers";

/**
 * What the reading found, and what the user decides before the import starts: the destination, a
 * column for each status, and the options. It stays mounted, hidden, while the server plans, so a
 * refused start leaves the choices as they were.
 */
export function ImportRunReview({
  run,
  workspaceId,
  userCaused,
  hidden,
  error,
  commentsFailed,
  onChange,
  onStart,
  onBack,
}: {
  run: ImportRun;
  workspaceId: string;
  userCaused: MutableRefObject<boolean>;
  hidden: boolean;
  /** Why the start did not work. */
  error: string;
  /** Whether comments had failed before the retry that led here; undefined when nobody knows. */
  commentsFailed: boolean | undefined;
  /** A choice changed, so the error is about something else. */
  onChange: () => void;
  /** Starts the import. Resolves to true when the workflow of the destination has to be looked at again. */
  onStart: (body: StartBody) => Promise<boolean | undefined>;
  /** Leaves the review; the run stays open. */
  onBack: () => void;
}) {
  const { projects, projectStatus, refreshProjects } = useWorkspace();
  const total = totalCount(run);
  const fixedId = run.destination?.project_id ?? null;
  const [chosenId, setChosenId] = useState("");
  const destination = projects.find(project => project.id === (fixedId ?? chosenId));
  const statuses = useMemo(() => Array.from(new Set(run.statuses.map(status => status.name))).sort(), [run.statuses]);
  const counts = new Map(run.statuses.map(status => [status.name, status.count]));
  const mapping = useImportMapping(workspaceId, destination?.id, statuses, run.mapping);
  const { workflow, columns, map, unresolved } = mapping;
  const [keepChosen, setKeepIds] = useState(run.options?.keep_source_ids ?? true);
  const [attachments, setAttachments] = useState(run.options?.import_attachments ?? true);
  const [sprintsChosen, setSprints] = useState(run.options?.import_sprints ?? true);
  // Once an import has started, these two stay as they were at the first start.
  const optionsFixed = fixedId !== null;
  const keepIds = optionsFixed ? (run.options?.keep_source_ids ?? true) : keepChosen;
  const sprints = optionsFixed ? (run.options?.import_sprints ?? true) : sprintsChosen;
  const alert = useRef<HTMLParagraphElement>(null);
  useEffect(() => {
    if (error && !hidden) alert.current?.focus();
  }, [error, hidden]);

  const files = run.attachments.count;
  const offersFiles = run.content_copy && files > 0;
  const sprintCount = sprintTotal(run);
  // After a retry the counts of the run are about all of it, not about what is left: they are left out.
  const filesLabel = optionsFixed ? "Import attachments" : `Import attachments (${countOf(files, "file", "files")}, ${formatSize(run.attachments.bytes)})`;
  // After a retry that has no issue left, only comments, files or sprints are tried again: no status needs a column.
  const nothingLeft = optionsFixed && run.issues.pending === 0;
  const scope = retryScope(run, commentsFailed);
  const alone = leftAlone(run);
  const cannotStart = !destination || !workflow.isSuccess || (!nothingLeft && (columns.length === 0 || unresolved.length > 0)) || total === 0;

  async function begin() {
    if (cannotStart || !workflow.data) return;
    const lookAgain = await onStart({
      target_project_id: destination.id,
      status_mapping: { workflow_revision: workflow.data.revision, status_ids: nothingLeft ? {} : map },
      keep_source_ids: keepIds,
      import_attachments: run.content_copy ? attachments : false,
      // What was not offered is not asked for.
      import_sprints: optionsFixed || offersSprints(run) ? sprints : false,
    });
    if (lookAgain) await mapping.reload();
  }

  return (
    <div hidden={hidden} className="space-y-4 rounded-xl border border-border bg-secondary/20 p-4">
      <div>
        <ImportPhaseHeading userCaused={userCaused}>
          {reviewHeading(run)}
        </ImportPhaseHeading>
        {!optionsFixed && (
          <p className="text-xs text-muted-foreground">
            Choose a destination project and map Jira statuses to Kanbrix workflow columns.
          </p>
        )}
        {optionsFixed && !nothingLeft && <p className="text-xs text-muted-foreground">Map Jira statuses to Kanbrix workflow columns.</p>}
        {scope && <p className="text-xs text-muted-foreground">{scope}</p>}
        {alone && <p className="mt-1 max-w-prose text-sm text-foreground">{alone}</p>}
      </div>

      <div className="max-w-xl space-y-2">
        {fixedId ? (
          <p className="text-sm">
            <span className="text-xs font-semibold text-foreground">Destination</span>{" "}
            <span className="font-medium">{destination ? `${destination.name} (${destination.project_key})` : run.destination?.project_key}</span>
            <span className="block text-xs text-muted-foreground">This import already has its issues in this project, so it goes on there.</span>
          </p>
        ) : (
          <>
            <label className="block space-y-1 text-xs font-semibold text-foreground">
              <span>Destination</span>
              <SelectBox
                fullWidth
                aria-label="Destination project"
                value={chosenId}
                onChange={event => {
                  setChosenId(event.target.value);
                  onChange();
                }}
              >
                <option value="">Choose a Kanbrix project</option>
                {projects.map(project => (
                  <option key={project.id} value={project.id}>
                    {project.name} ({project.project_key})
                  </option>
                ))}
              </SelectBox>
            </label>
            <div className="flex flex-wrap items-center gap-x-3 gap-y-1 text-sm">
              <Link to="/projects" target="_blank" rel="noopener" className="font-medium text-primary underline underline-offset-2">
                Create a destination project (opens in a new tab)
              </Link>
              <button
                type="button"
                onClick={() => void refreshProjects()}
                disabled={projectStatus === "loading"}
                className="font-medium text-primary underline underline-offset-2 disabled:opacity-50"
              >
                {projectStatus === "loading" ? "Refreshing projects…" : "Refresh projects"}
              </button>
            </div>
            {projectStatus === "error" && (
              <p role="alert" className="text-sm text-destructive">Could not load destination projects. Refresh projects to try again.</p>
            )}
          </>
        )}
      </div>

      <p className="max-w-prose text-sm text-muted-foreground">
        {run.content_copy
          ? `Imports title, description, type, priority, status, labels, reporter, assignee, comments${attachments || !offersFiles ? ", attachments" : ""} and source ID.${offersFiles && !attachments ? " Attachments are excluded." : ""}`
          : "Imports title, description, type, priority, status, labels, reporter, assignee and source ID. Attachments and comments are excluded."}
        {sprintCount > 0 && (sprints ? " Sprints are imported too." : " Sprints are excluded.")}
      </p>

      <div className="max-w-prose space-y-1">
        <label className="flex items-center gap-2 text-sm font-medium text-foreground">
          <input type="checkbox" checked={keepIds} disabled={optionsFixed} aria-describedby={optionsFixed ? "keep-jira-ids-hint keep-ids-fixed-hint" : "keep-jira-ids-hint"} onChange={event => setKeepIds(event.target.checked)} />
          Keep Jira IDs
        </label>
        <p id="keep-jira-ids-hint" className="text-sm text-muted-foreground">
          Imported issues get their Jira number when it is free. Existing issues never move; when a number is taken, the imported issue gets the next free one.
        </p>
        {optionsFixed && (
          <p id="keep-ids-fixed-hint" className="text-sm text-muted-foreground">This stays as it was when the import started.</p>
        )}
      </div>

      {!run.sprints.known && (
        <p role="note" className="max-w-prose text-sm text-foreground">
          Jira did not share its sprint field, so this import leaves sprints out. Check that the account may read Jira fields, then start a new import.
        </p>
      )}
      {!destination && (
        <p className="text-sm text-muted-foreground">
          {fixedId ? (
            <>
              This destination is no longer available.{" "}
              <button type="button" className="underline" onClick={() => void refreshProjects()}>Refresh projects</button>
            </>
          ) : chosenId ? (
            "This destination is no longer available. Choose another project."
          ) : (
            "Choose a destination project to load its workflow columns."
          )}
        </p>
      )}
      {destination && (workflow.isPending
        ? <p role="status" className="text-sm text-muted-foreground">Loading destination workflow…</p>
        : workflow.isError
          ? (
            <p role="alert" className="text-sm text-destructive">
              Could not load the destination workflow.{" "}
              <button type="button" className="underline" onClick={() => void workflow.refetch()}>Retry</button>
            </p>
          )
          : columns.length === 0 && !nothingLeft && (
            <p role="alert" className="text-sm text-destructive">
              The destination project has no workflow columns. Add a column or choose another project.
            </p>
          ))}

      {!nothingLeft && statuses.length > 0 && columns.length > 0 && (
        <fieldset disabled={workflow.isError} className="min-w-0 space-y-2">
          <legend className="mb-1 text-sm font-semibold text-foreground">Status mapping</legend>
          {unresolved.length > 0 && (
            <p role="status" className="text-sm font-medium text-foreground">
              {unresolved.length === 1 ? "1 Jira status needs a destination column." : `${unresolved.length} Jira statuses need destination columns.`}
            </p>
          )}
          <div className="divide-y divide-border/60 rounded-lg border border-border/60 bg-card">
            {statuses.map(status => (
              <label key={status} className="grid min-w-0 gap-1 px-3 py-2 text-sm sm:grid-cols-[minmax(0,1fr)_auto_minmax(0,1fr)] sm:items-center sm:gap-3">
                <span className="min-w-0 break-words font-medium">
                  {statusLabel(status)}
                  {!optionsFixed && (
                    <>
                      {" "}
                      <span className="font-normal text-muted-foreground">({countOf(counts.get(status) ?? 0, "issue", "issues")})</span>
                    </>
                  )}
                </span>
                <ArrowRight className="hidden h-4 w-4 text-muted-foreground sm:block" aria-hidden="true" />
                <SelectBox
                  fullWidth
                  aria-label={`Map status ${statusLabel(status)}`}
                  value={map[status]}
                  onChange={event => {
                    mapping.choose(status, event.target.value);
                    onChange();
                  }}
                >
                  <option value="">Choose a column</option>
                  {columns.map(column => <option key={column.id} value={column.id}>{column.name}</option>)}
                </SelectBox>
              </label>
            ))}
          </div>
        </fieldset>
      )}

      {offersFiles && (
        <label className="flex items-center gap-2 text-sm font-medium text-foreground">
          <input type="checkbox" checked={attachments} onChange={event => setAttachments(event.target.checked)} />
          <span>{filesLabel}</span>
        </label>
      )}

      <ImportSprintsChoice run={run} checked={sprints} fixed={optionsFixed} onChange={setSprints} />

      <ImportRunPeople workspaceId={workspaceId} runId={run.id} again={optionsFixed} />

      {!optionsFixed && run.sample.length > 0 && (
        <div className="max-h-48 divide-y divide-border/50 overflow-y-auto rounded-lg border border-border/60 bg-card text-xs">
          {run.sample.map(issue => (
            <div key={`${issue.external_id}-${issue.title}`} className="flex items-center gap-2 px-3 py-2">
              <span className="shrink-0 font-mono text-primary">{issue.external_id}</span>
              <span className="min-w-0 flex-1 truncate font-medium">{issue.title}</span>
              <span className="shrink-0 rounded bg-secondary px-1.5 py-0.5 text-muted-foreground">{issue.issue_type}</span>
              <span className="shrink-0 rounded bg-secondary px-1.5 py-0.5 text-muted-foreground">{statusLabel(issue.status ?? "")}</span>
            </div>
          ))}
          {total > run.sample.length && (
            <div className="px-3 py-2 text-center text-muted-foreground">+{formatCount(total - run.sample.length)} more tickets</div>
          )}
        </div>
      )}

      <div className="flex flex-wrap items-center gap-3">
        <Button type="button" size="sm" disabled={cannotStart} onClick={() => void begin()} className="gap-1.5">
          <CheckCircle2 className="h-3.5 w-3.5" aria-hidden="true" />
          <span>{startLabel(run)}</span>
        </Button>
        <Button type="button" size="sm" variant="outline" onClick={onBack}>Back</Button>
        {error && <p ref={alert} tabIndex={-1} role="alert" className="text-sm text-destructive focus:outline-none">{error}</p>}
      </div>

      {/* Hidden means that the import is starting: the check waits, as the numbers are about to change. */}
      {destination && <JiraNumbers key={destination.id} workspaceId={workspaceId} projectId={destination.id} paused={hidden} />}
    </div>
  );
}
