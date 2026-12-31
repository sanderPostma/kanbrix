import type React from "react";
import { createContext, useCallback, useContext, useEffect, useRef, useState } from "react";
import type { Project, Workspace } from "../types";
import { api } from "../lib/api";
import {
  activeProjectKey,
  activeWorkspaceKey,
  legacyActiveProjectKey,
  legacyActiveWorkspaceKey,
  legacyProjectSelectionKey,
  legacyWorkspaceSelectionKey,
  projectSelectionKey,
  workspaceSelectionKey,
} from "../lib/workspaceSelection";
import { readMigratedItem } from "../lib/storageMigration";
import { useAuth } from "./AuthContext";

type LoadStatus = "loading" | "ready" | "error";

type WorkspaceContextType = {
  workspaces: Workspace[];
  currentWorkspace: Workspace | null;
  projects: Project[];
  projectStatus: LoadStatus;
  workspaceStatus: LoadStatus;
  currentProject: Project | null;
  isLoading: boolean;
  setCurrentWorkspace: (workspace: Workspace) => void;
  setCurrentProject: (project: Project | null) => void;
  refreshWorkspaces: () => Promise<void>;
  refreshProjects: () => Promise<void>;
};

const WorkspaceContext = createContext<WorkspaceContextType | undefined>(undefined);

export function WorkspaceProvider({ children }: { children: React.ReactNode }) {
  const { user } = useAuth();
  const userId = user?.id;
  const currentUser = useRef(userId);
  currentUser.current = userId;
  const loadedUser = useRef(userId);
  const [workspaces, setWorkspaces] = useState<Workspace[]>([]);
  const [currentWorkspace, setCurrentWorkspaceState] = useState<Workspace | null>(null);
  const [projects, setProjects] = useState<Project[]>([]);
  const [currentProject, setCurrentProjectState] = useState<Project | null>(null);
  const [workspaceStatus, setWorkspaceStatus] = useState<LoadStatus>("loading");
  const [projectStatus, setProjectStatus] = useState<LoadStatus>("loading");

  const projectRequest = useRef(0);
  const workspaceRequest = useRef(0);
  const activeWorkspaceId = useRef<string | undefined>(undefined);

  const selectWorkspace = useCallback((workspace: Workspace | null) => {
    if (currentUser.current !== userId) return;
    if (activeWorkspaceId.current !== workspace?.id) {
      activeWorkspaceId.current = workspace?.id;
      ++projectRequest.current;
      setProjectStatus(workspace ? "loading" : "ready");
      setProjects([]);
      setCurrentProjectState(null);
    }
    setCurrentWorkspaceState(workspace);
    if (userId && workspace) {
      localStorage.setItem(workspaceSelectionKey(userId), workspace.id);
    }
  }, [userId]);

  const setCurrentProject = useCallback((project: Project | null) => {
    if (currentUser.current !== userId || (project && project.workspace_id !== activeWorkspaceId.current)) return;
    setCurrentProjectState(project);
    if (userId && project) {
      localStorage.setItem(projectSelectionKey(userId, project.workspace_id), project.id);
    }
  }, [userId]);

  const refreshWorkspaces = useCallback(async () => {
    if (currentUser.current !== userId) return;
    const request = ++workspaceRequest.current;
    if (!userId) {
      setWorkspaceStatus("ready");
      return;
    }

    setWorkspaceStatus("loading");
    try {
      const list = await api.workspaces.list();
      if (request !== workspaceRequest.current || currentUser.current !== userId) return;
      setWorkspaces(list);
      const savedId = readMigratedItem(workspaceSelectionKey(userId), legacyWorkspaceSelectionKey(userId))
        ?? readMigratedItem(activeWorkspaceKey, legacyActiveWorkspaceKey);
      selectWorkspace(list.find(workspace => workspace.id === savedId) ?? list[0] ?? null);
      setWorkspaceStatus("ready");
    } catch {
      if (request === workspaceRequest.current && currentUser.current === userId) {
        setWorkspaceStatus("error");
      }
    }
  }, [selectWorkspace, userId]);

  const refreshProjects = useCallback(async () => {
    const workspaceId = activeWorkspaceId.current;
    if (!workspaceId || !userId || currentUser.current !== userId) return;
    const request = ++projectRequest.current;
    const isCurrent = () => currentUser.current === userId &&
      activeWorkspaceId.current === workspaceId &&
      request === projectRequest.current;
    setProjectStatus("loading");
    try {
      const list = await api.projects.list(workspaceId);
      if (!isCurrent()) return;
      setProjects(list);
      const savedId = readMigratedItem(projectSelectionKey(userId, workspaceId), legacyProjectSelectionKey(userId, workspaceId))
        ?? readMigratedItem(activeProjectKey, legacyActiveProjectKey);
      setCurrentProject(list.find(project => project.id === savedId) ?? list[0] ?? null);
      setProjectStatus("ready");
    } catch {
      if (isCurrent()) setProjectStatus("error");
    }
  }, [setCurrentProject, userId]);

  useEffect(() => {
    if (loadedUser.current !== userId) {
      loadedUser.current = userId;
      setWorkspaces([]);
      selectWorkspace(null);
    }
    void refreshWorkspaces();
  }, [refreshWorkspaces, selectWorkspace, userId]);

  const currentWorkspaceId = currentWorkspace?.id;
  useEffect(() => {
    if (currentWorkspaceId) void refreshProjects();
  }, [currentWorkspaceId, refreshProjects]);

  return (
    <WorkspaceContext.Provider
      value={{
        workspaces,
        currentWorkspace,
        projects,
        projectStatus,
        workspaceStatus,
        currentProject,
        isLoading: workspaceStatus === "loading",
        setCurrentWorkspace: selectWorkspace,
        setCurrentProject,
        refreshWorkspaces,
        refreshProjects,
      }}
    >
      {children}
    </WorkspaceContext.Provider>
  );
}

export function ProjectScope({ project, workspace, onProjectChange, children }: {
  /** Without one the surrounding project stays. */
  project?: Project;
  workspace?: Workspace;
  /** Takes the place of choosing a project inside the scope. */
  onProjectChange?: (project: Project | null) => void;
  children: React.ReactNode;
}) {
  const context = useWorkspace();
  return (
    <WorkspaceContext.Provider value={{
      ...context,
      currentProject: project ?? context.currentProject,
      currentWorkspace: workspace ?? context.currentWorkspace,
      setCurrentProject: onProjectChange ?? context.setCurrentProject,
    }}>
      {children}
    </WorkspaceContext.Provider>
  );
}

export function useWorkspace() {
  const context = useContext(WorkspaceContext);
  if (!context) {
    throw new Error("useWorkspace must be used within a WorkspaceProvider");
  }
  return context;
}
