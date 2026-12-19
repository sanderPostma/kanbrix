import { useRef, useState } from "react";
import type { ImportRun } from "../lib/importRuns";
import { statusLabel } from "../lib/importText";
import { useImportMapping } from "../lib/useImportMapping";
import { Button } from "./ui/Button";
import { SelectBox } from "./ui/SelectBox";

/**
 * A column of the mapping is gone from the destination. The columns it has now are loaded again, and
 * every status that goes to a column it no longer has gets a new one; the import goes on after that.
 * When nothing turns out to be missing there is only the server's text, and a way to go on.
 */
export function ImportColumnRepair({
  run,
  workspaceId,
  message,
  busy,
  onRepair,
  problem,
  onGoOn,
}: {
  run: ImportRun;
  workspaceId: string;
  /** What the server said about the conflict. */
  message: string;
  busy: boolean;
  /** Resolves to true when the columns were taken. */
  onRepair: (statuses: Record<string, string>) => Promise<boolean | undefined>;
  /** Why the columns were not taken. */
  problem: string;
  onGoOn: () => void;
}) {
  const { workflow, columns } = useImportMapping(workspaceId, run.destination?.project_id, []);
  // What was in the cache when this appeared is not trusted: the answer must be newer than that.
  const since = useRef(Date.now());
  const [chosen, setChosen] = useState<Record<string, string>>({});

  if (workflow.isError) {
    return (
      <div className="space-y-3">
        <p role="alert" className="text-sm text-destructive">Could not load the columns of the destination.</p>
        <Button type="button" size="sm" onClick={() => void workflow.refetch()}>Try again</Button>
      </div>
    );
  }
  if (!workflow.isSuccess || workflow.dataUpdatedAt < since.current) {
    return <p role="status" className="text-sm text-muted-foreground">Checking the columns of the destination…</p>;
  }

  const missing = Object.entries(run.mapping ?? {})
    .filter(([, column]) => !columns.some(item => item.id === column))
    .map(([status]) => status)
    .sort();
  if (missing.length === 0) {
    return (
      <div className="space-y-3">
        <p className="text-sm text-foreground">{message}</p>
        <Button type="button" size="sm" isLoading={busy} onClick={onGoOn}>Continue</Button>
      </div>
    );
  }

  // A column that was chosen and is gone since counts as not chosen.
  const choice = (status: string) => (columns.some(item => item.id === chosen[status]) ? chosen[status] : "");
  const complete = missing.every(status => choice(status) !== "");

  async function apply() {
    if (await onRepair(Object.fromEntries(missing.map(status => [status, choice(status)])))) return;
    void workflow.refetch();
  }

  const one = missing.length === 1;
  return (
    <div className="space-y-3">
      <p className="text-sm text-foreground">
        {one
          ? `The column for the Jira status \u201c${statusLabel(missing[0])}\u201d no longer exists in the destination project. Choose another column for it, then continue.`
          : "The columns for these Jira statuses no longer exist in the destination project. Choose another column for each, then continue."}
      </p>
      <div className="space-y-2">
        {missing.map(status => (
          <div key={status} className="flex flex-wrap items-center gap-3">
            {!one && <span className="min-w-32 break-words text-sm font-medium">{statusLabel(status)}</span>}
            <div className="min-w-48 max-w-xs flex-1">
              <SelectBox
                fullWidth
                aria-label={`New column for ${statusLabel(status)}`}
                value={choice(status)}
                onChange={event => setChosen(current => ({ ...current, [status]: event.target.value }))}
              >
                <option value="">Choose a column</option>
                {columns.map(item => <option key={item.id} value={item.id}>{item.name}</option>)}
              </SelectBox>
            </div>
          </div>
        ))}
      </div>
      {problem && <p role="alert" className="text-sm text-destructive">{problem}</p>}
      <Button type="button" size="sm" isLoading={busy} disabled={!complete} onClick={() => void apply()}>
        Continue
      </Button>
    </div>
  );
}
