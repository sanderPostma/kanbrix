import { useState } from "react";
import { useQuery } from "@tanstack/react-query";
import { useWorkspace } from "../context/WorkspaceContext";
import { IMPORT_RUNS_KEY, hasEnded, listRuns, type ImportRun } from "../lib/importRuns";
import { describeRecentRun } from "../lib/importText";
import { Button } from "./ui/Button";

const MOST = 10;
const DAYS = 30;

/** The runs of the last 30 days that finished or were stopped, so that a result can be found again. */
export function ImportRecentRuns({
  workspaceId,
  opening,
  problem,
  onShow,
}: {
  workspaceId: string;
  /** A result is on its way. */
  opening: boolean;
  /** Why a result could not be shown. */
  problem: string;
  onShow: (run: ImportRun) => void;
}) {
  const { projects } = useWorkspace();
  const recent = useQuery({
    queryKey: [IMPORT_RUNS_KEY, workspaceId, "all"],
    queryFn: ({ signal }) => listRuns(workspaceId, signal),
    retry: false,
    refetchOnMount: "always",
  });
  const [chosen, setChosen] = useState("");

  const since = Date.now() - DAYS * 86_400_000;
  const endOf = (run: ImportRun) => Date.parse(run.finished_at ?? "");
  const runs = (recent.data ?? [])
    .filter(run => hasEnded(run) && endOf(run) >= since)
    .sort((a, b) => endOf(b) - endOf(a))
    .slice(0, MOST);
  if (runs.length === 0 && !recent.isError && !problem) return null;

  return (
    <section aria-labelledby="recent-imports" className="space-y-3 border-t border-border/60 pt-4">
      <h4 id="recent-imports" className="text-sm font-semibold text-foreground">Recent imports</h4>
      {problem && <p role="alert" className="text-sm text-destructive">{problem}</p>}
      {recent.isError && (
        <p role="alert" className="text-sm text-destructive">
          Could not load the recent imports.{" "}
          <button type="button" className="underline" onClick={() => void recent.refetch()}>Try again</button>
        </p>
      )}
      <ul className="divide-y divide-border/60 rounded-lg border border-border/60 bg-secondary/20 empty:hidden">
        {runs.map(run => {
          const sentenceId = `recent-run-${run.id}`;
          const destination = projects.find(project => project.id === run.destination?.project_id);
          return (
            <li key={run.id} className="flex flex-wrap items-center justify-between gap-3 px-3 py-2">
              <p id={sentenceId} className="min-w-0 flex-1 basis-60 text-sm text-foreground">
                {describeRecentRun(run, destination ? destination.name : null)}
              </p>
              <Button
                type="button"
                size="sm"
                variant="outline"
                className="shrink-0"
                aria-describedby={sentenceId}
                disabled={opening}
                isLoading={opening && chosen === run.id}
                onClick={() => {
                  setChosen(run.id);
                  onShow(run);
                }}
              >
                Show result
              </Button>
            </li>
          );
        })}
      </ul>
    </section>
  );
}
