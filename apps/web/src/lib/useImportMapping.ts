import { useState } from "react";
import { useQuery } from "@tanstack/react-query";
import type { Workflow } from "../context/useWorkflow";
import { request } from "./api";

type DestinationWorkflow = Pick<Workflow, "revision" | "columns">;

/**
 * The destination's workflow and the column chosen for each Jira status. A status takes the column it
 * had at an earlier start of the run when that still exists, else the column of the same name when
 * there is exactly one; a choice by the user wins, and counts for the project and the revision it was
 * made on.
 */
export function useImportMapping(
  workspaceId: string,
  destinationId: string | undefined,
  statuses: string[],
  earlier: Record<string, string> | null = null,
) {
  const workflow = useQuery({
    queryKey: ["import-destination-workflow", workspaceId, destinationId],
    queryFn: ({ signal }) => request<DestinationWorkflow>(`/projects/${destinationId}/workflow`, { signal }),
    enabled: !!destinationId,
    retry: false,
    staleTime: 0,
  });
  const [chosen, setChosen] = useState<{ project: string; revision: number; columns: Map<string, string> } | null>(null);
  const isFor = (choice: typeof chosen, revision: number | undefined) => choice?.project === destinationId && choice?.revision === revision;
  const columns = workflow.data?.columns ?? [];
  const map: Record<string, string> = Object.fromEntries(
    statuses.map(status => {
      const mine = isFor(chosen, workflow.data?.revision) ? chosen?.columns.get(status) : undefined;
      if (mine !== undefined) return [status, columns.some(column => column.id === mine) ? mine : ""];
      const had = earlier?.[status];
      if (had !== undefined && columns.some(column => column.id === had)) return [status, had];
      const same = columns.filter(column => column.name.trim().toLowerCase() === status.trim().toLowerCase());
      return [status, same.length === 1 ? same[0].id : ""];
    }),
  );

  return {
    workflow,
    columns,
    map,
    unresolved: statuses.filter(status => !map[status]),
    choose(status: string, columnId: string) {
      const revision = workflow.data?.revision;
      if (revision === undefined || !destinationId) return;
      setChosen(current => ({
        project: destinationId,
        revision,
        columns: new Map(isFor(current, revision) ? current?.columns : []).set(status, columnId),
      }));
    },
    /** Loads the workflow again and keeps the choices whose column is still there. */
    async reload() {
      const before = chosen;
      const fresh = (await workflow.refetch()).data;
      if (!fresh || !before || before.project !== destinationId) return setChosen(null);
      setChosen({
        project: before.project,
        revision: fresh.revision,
        columns: new Map([...before.columns].filter(([, id]) => fresh.columns.some(column => column.id === id))),
      });
    },
  };
}
