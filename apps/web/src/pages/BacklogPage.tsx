import { ProjectEmptyState } from "../components/ui/ProjectEmptyState";
import { useCallback, useEffect, useRef, useState } from "react";
import { useQueryClient } from "@tanstack/react-query";
import { useWorkspace } from "../context/WorkspaceContext";
import { api } from "../lib/api";
import type { Issue, Sprint } from "../types";
import { SprintPlanning } from "../components/sprints/SprintPlanning";
import { NewSprintModal } from "../components/sprints/NewSprintModal";
import { ProjectSpinner } from "../components/ui/ProjectSpinner";

interface BacklogPageProps {
  onIssueClick: (issue: Issue) => void;
  onOpenNewIssue: () => void;
}

export function BacklogPage({ onIssueClick, onOpenNewIssue }: BacklogPageProps) {
  const { currentProject } = useWorkspace();
  const queryClient = useQueryClient();
  const [sprints, setSprints] = useState<Sprint[]>([]);
  const [issues, setIssues] = useState<Issue[]>([]);
  const [isNewSprintModalOpen, setIsNewSprintModalOpen] = useState(false);
  const [isLoading, setIsLoading] = useState(true);

  const [loadFailed, setLoadFailed] = useState(false);
  const latestRequest = useRef<AbortController | null>(null);
  const projectId = currentProject?.id;

  const loadData = useCallback(async () => {
    latestRequest.current?.abort();
    const request = new AbortController();
    latestRequest.current = request;
    setLoadFailed(false);
    if (!projectId) {
      setIsLoading(false);
      return;
    }
    try {
      const [sprintList, issueList] = await Promise.all([
        api.sprints.list(projectId),
        api.issues.listOpenSprints(projectId, request.signal),
      ]);

      if (request.signal.aborted) return;
      setSprints(sprintList);
      setIssues(issueList);
    } catch {
      if (!request.signal.aborted) setLoadFailed(true);
    } finally {
      if (!request.signal.aborted) setIsLoading(false);
    }
  }, [projectId]);

  useEffect(() => {
    setIsLoading(true);
    void loadData();
    return () => { latestRequest.current?.abort(); };
  }, [loadData]);

  if (!currentProject) return <ProjectEmptyState/>;

  if (isLoading) {
    return (
      <ProjectSpinner
        message="Loading backlog & sprints…"
        subMessage={`Project: ${currentProject.name}`}
      />
    );
  }

  if (loadFailed) {
    return (
      <section className="mx-auto max-w-[112rem] space-y-4">
        <div className="page-header">
          <h1 className="page-heading">Backlog &amp; Sprints</h1>
        </div>
        <div role="alert" className="rounded-xl border border-destructive/30 bg-destructive/5 p-5 text-sm">
          <p className="font-medium text-foreground">Could not load this project’s sprints and issues.</p>
          <button
            type="button"
            className="mt-2 font-medium text-primary underline"
            onClick={() => { setIsLoading(true); void loadData(); }}
          >
            Retry
          </button>
        </div>
      </section>
    );
  }

  return (
    <div className="mx-auto max-w-[112rem]">
      <SprintPlanning
        sprints={sprints}
        issues={issues}
        onIssueClick={onIssueClick}
        onRefresh={loadData}
        onOpenNewSprint={() => setIsNewSprintModalOpen(true)}
        onOpenNewIssue={onOpenNewIssue}
      />

      {isNewSprintModalOpen && (
        <NewSprintModal
          onClose={() => setIsNewSprintModalOpen(false)}
          onSuccess={() => {
            void loadData();
            void queryClient.invalidateQueries({ queryKey: ["project-sprints", currentProject.id] });
          }}
        />
      )}
    </div>
  );
}
