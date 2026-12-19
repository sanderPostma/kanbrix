import { useState } from "react";
import { useQuery, useQueryClient } from "@tanstack/react-query";
import { useWorkspace } from "../context/WorkspaceContext";
import { IMPORT_RUNS_KEY, cancelRun, getRun, hasEnded, listOpenRuns, type Credentials, type ImportRun } from "../lib/importRuns";
import { describeOpenRun } from "../lib/importText";
import { Button } from "./ui/Button";
import { ImportCredentialsForm } from "./ImportCredentialsForm";
import { ImportStopDialog } from "./ImportStopDialog";

/** The runs of this workspace that nobody has finished: pick one up with a token, or stop it. */
export function ImportOpenRuns({
  workspaceId,
  email,
  onEmailChange,
  onContinue,
  onStopped,
}: {
  workspaceId: string;
  email: string;
  onEmailChange: (email: string) => void;
  onContinue: (run: ImportRun, credentials: Credentials) => void;
  /** Shows the run as it was when it was stopped. */
  onStopped: (run: ImportRun) => void;
}) {
  const { projects } = useWorkspace();
  const client = useQueryClient();
  const open = useQuery({
    queryKey: [IMPORT_RUNS_KEY, workspaceId, "open"],
    queryFn: ({ signal }) => listOpenRuns(workspaceId, signal),
    retry: false,
    refetchOnMount: "always",
  });
  const [continuing, setContinuing] = useState<string | null>(null);
  const [stopping, setStopping] = useState<ImportRun | null>(null);

  const runs = open.data ?? [];
  if (open.isError) {
    return (
      <p role="alert" className="text-sm text-destructive">
        Could not load the unfinished imports.{" "}
        <button type="button" className="underline" onClick={() => void open.refetch()}>Try again</button>
      </p>
    );
  }
  if (runs.length === 0) return null;

  function closeDialog() {
    // It ended while the list showed it as open.
    if (stopping && hasEnded(stopping)) void client.invalidateQueries({ queryKey: [IMPORT_RUNS_KEY, workspaceId] });
    setStopping(null);
  }

  return (
    <section aria-labelledby="unfinished-imports" className="space-y-3 border-t border-border/60 pt-4">
      <h4 id="unfinished-imports" className="text-sm font-semibold text-foreground">Unfinished imports</h4>
      <ul className="space-y-3">
        {runs.map(run => {
          const destination = run.destination && projects.find(project => project.id === run.destination?.project_id);
          const sentence = describeOpenRun(run, destination ? destination.name : null);
          const sentenceId = `open-run-${run.id}`;
          return (
            <li key={run.id} className="space-y-3 rounded-lg border border-border/60 bg-secondary/20 p-3">
              <div className="flex flex-wrap items-center justify-between gap-3">
                <p id={sentenceId} className="min-w-0 text-sm text-foreground">{sentence}</p>
                <div className="flex shrink-0 gap-2">
                  <Button
                    type="button"
                    size="sm"
                    aria-describedby={sentenceId}
                    aria-expanded={continuing === run.id}
                    onClick={() => setContinuing(continuing === run.id ? null : run.id)}
                  >
                    Continue
                  </Button>
                  <Button type="button" size="sm" variant="outline" aria-describedby={sentenceId} onClick={() => setStopping(run)}>
                    Stop
                  </Button>
                </div>
              </div>
              {continuing === run.id && (
                <ImportCredentialsForm
                  legend={`Continue the import of ${run.source.project_key}`}
                  intro={
                    <p className="text-sm text-muted-foreground">
                      Jira site <span className="font-medium text-foreground">{run.source.base_url}</span>, project{" "}
                      <span className="font-medium text-foreground">{run.source.project_key}</span>. Your token is
                      kept in this page only while you work.
                    </p>
                  }
                  email={email}
                  onEmailChange={onEmailChange}
                  submitLabel="Continue import"
                  onSubmit={credentials => onContinue(run, credentials)}
                />
              )}
            </li>
          );
        })}
      </ul>
      {stopping && (
        <ImportStopDialog
          run={stopping}
          onRefresh={async () => setStopping(await getRun(workspaceId, stopping.id))}
          onStop={async () => onStopped(await cancelRun(workspaceId, stopping.id))}
          onClose={closeDialog}
        />
      )}
    </section>
  );
}
