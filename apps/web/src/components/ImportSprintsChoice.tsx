import type { ImportRun } from "../lib/importRuns";
import { countOf, sprintTotal } from "../lib/importText";

/**
 * Whether importing sprints would do anything: Jira has some, or says of some issues that they are in
 * none, which takes them out of the sprints of an earlier import.
 */
export const offersSprints = (run: ImportRun) => sprintTotal(run) > 0 || run.sprints.empty_issues > 0;

/** The choice whether sprints are imported, and the issues whose sprints nobody could read. */
export function ImportSprintsChoice({
  run,
  checked,
  fixed,
  onChange,
}: {
  run: ImportRun;
  checked: boolean;
  /** The import has started before: the choice stays as it was then. */
  fixed: boolean;
  onChange: (checked: boolean) => void;
}) {
  const { active, planned, completed, unknown_issues } = run.sprints;
  const some = sprintTotal(run) > 0;
  const offered = offersSprints(run) || (fixed && checked && run.sprints.known);
  if (!offered && unknown_issues === 0) return null;
  return (
    <div className="max-w-prose space-y-1">
      {offered && (
        <>
          <label className="flex items-center gap-2 text-sm font-medium text-foreground">
            <input
              type="checkbox"
              checked={checked}
              disabled={fixed}
              aria-describedby={fixed ? "import-sprints-hint sprints-fixed-hint" : "import-sprints-hint"}
              onChange={event => onChange(event.target.checked)}
            />
            <span>Import sprints ({some ? `${active} active, ${planned} planned, ${completed} completed` : "none in Jira"})</span>
          </label>
          <p id="import-sprints-hint" className="text-sm text-muted-foreground">
            {some
              ? "Unfinished tickets that were only in completed sprints go to the backlog, as in Jira."
              : "Issues leave the sprints that an earlier import put them in."}
          </p>
          {fixed && (
            <p id="sprints-fixed-hint" className="text-sm text-muted-foreground">This stays as it was when the import started.</p>
          )}
        </>
      )}
      {unknown_issues > 0 && (
        <p className="text-sm text-foreground">
          {`${countOf(unknown_issues, "issue has", "issues have")} sprints that could not be read. ${
            unknown_issues === 1 ? "It keeps the sprint it has" : "They keep the sprint they have"
          } in Kanbrix.`}
        </p>
      )}
    </div>
  );
}
