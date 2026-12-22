import { PersonalSettings } from "./PersonalSettings";
import { ActiveSessions } from "../components/ActiveSessions";
import { ConnectedOAuthApps } from "../components/ConnectedOAuthApps";
import { PersonalAccessTokens } from "../components/PersonalAccessTokens";
import { WorkflowSettings } from "./WorkflowSettings";
import { IntegrationSettings } from "./IntegrationSettings";
import { OrganizationSettings } from "./OrganizationSettings";
import { AccountProfilePanel } from "./settings/AccountProfilePanel";
import { SettingsPanel } from "./settings/SettingsPanel";
import { SystemSection } from "./settings/SystemSection";
import type React from "react";
import { useEffect, useRef, useState } from "react";
import { useWorkspace } from "../context/WorkspaceContext";
import { useConfiguration } from "../context/useConfiguration";
import { boardPath } from "../lib/boardFilters";
import { api } from "../lib/api";
import { Button } from "../components/ui/Button";
import { Input } from "../components/ui/Input";
import { Textarea } from "../components/ui/Textarea";
import { useToast } from "../components/ui/Toast";
import { ConfirmModal } from "../components/ui/ConfirmModal";
import { Modal } from "../components/ui/Modal";
import { AvatarCropModal } from "../components/ui/AvatarCropModal";
import { ManageBoardsModal } from "../components/kanban/ManageBoardsModal";
import { Building2, SlidersHorizontal, Workflow, Cable, UserRound, Info, Trash2, Pencil, LayoutGrid } from "lucide-react";
import { Link, useNavigate, useSearchParams } from "react-router-dom";
import type { Project, Workspace } from "../types";
import { Avatar } from "../components/ui/Avatar";
import { extractWorkspaceSlugCode, workspaceSlugCode, workspaceSlugFromName } from "../lib/utils";

const sections = [
  { id: "workspace", label: "Workspace", icon: Building2 },
  { id: "organization", label: "Organization", icon: SlidersHorizontal },
  { id: "workflow", label: "Project workflow", icon: Workflow },
  { id: "integrations", label: "Integrations", icon: Cable },
  { id: "personal", label: "Personal", icon: UserRound },
  { id: "system", label: "System", icon: Info },
];

export function SettingsPage({ onOpenMcpConnect }: { onOpenMcpConnect: () => void }) {
  const {
    workspaces,
    currentWorkspace,
    setCurrentWorkspace,
    refreshWorkspaces,
    projects,
    currentProject,
    setCurrentProject,
    refreshProjects,
  } = useWorkspace();
  const [params] = useSearchParams();
  const navigate = useNavigate();
  const workspaceAvatarInputRef = useRef<HTMLInputElement>(null);
  const [workspaceAvatarBusy, setWorkspaceAvatarBusy] = useState(false);
  const [pendingWorkspaceAvatar, setPendingWorkspaceAvatar] = useState<File | null>(null);
  const [workspaceName, setWorkspaceName] = useState(currentWorkspace?.name || "");
  const [workspaceCode, setWorkspaceCode] = useState(
    () => extractWorkspaceSlugCode(currentWorkspace?.slug || "") || workspaceSlugCode(),
  );
  const workspaceSlug = workspaceSlugFromName(workspaceName, workspaceCode);
  const [isLoading, setIsLoading] = useState(false);
  const [editingWs, setEditingWs] = useState<Workspace | null>(null);
  const [editWsName, setEditWsName] = useState("");
  const [editWsCode, setEditWsCode] = useState(() => workspaceSlugCode());
  const editWsSlug = workspaceSlugFromName(editWsName, editWsCode);
  const [savingWs, setSavingWs] = useState(false);

  useEffect(() => {
    setWorkspaceName(currentWorkspace?.name || "");
    setWorkspaceCode(extractWorkspaceSlugCode(currentWorkspace?.slug || "") || workspaceSlugCode());
  }, [currentWorkspace?.name, currentWorkspace?.slug]);
  const [deletingTargetWs, setDeletingTargetWs] = useState<Workspace | null>(null);
  const [deletingWs, setDeletingWs] = useState(false);
  const [editingProj, setEditingProj] = useState<Project | null>(null);
  const [editProjName, setEditProjName] = useState("");
  const [editProjDesc, setEditProjDesc] = useState("");
  const [editProjTheme, setEditProjTheme] = useState("");
  const [savingProj, setSavingProj] = useState(false);

  const themePresets = ["#216bca", "#0f766e", "#7c3aed", "#c2410c", "#be123c", "#334155"];
  const [deletingProj, setDeletingProj] = useState<Project | null>(null);
  const [deletingProjBusy, setDeletingProjBusy] = useState(false);
  const [managingBoardsProj, setManagingBoardsProj] = useState<Project | null>(null);
  const { toast } = useToast();

  const handleUpdateTargetProject = async (e: React.FormEvent) => {
    e.preventDefault();
    if (!editingProj || !editProjName.trim()) return;
    try {
      setSavingProj(true);
      const theme = editProjTheme.trim();
      if (theme && !/^#[0-9a-fA-F]{6}$/.test(theme)) {
        toast("Theme color must be a #RRGGBB value", "error");
        return;
      }
      const updated = await api.projects.update(editingProj.id, {
        name: editProjName.trim(),
        description: editProjDesc.trim(),
        theme_color: theme ? theme.toLowerCase() : null,
      });
      toast("Project updated", "success");
      setEditingProj(null);
      await refreshProjects();
      if (currentProject?.id === updated.id) {
        setCurrentProject(updated);
      }
    } catch (err: any) {
      toast(err.message || "Failed to update project", "error");
    } finally {
      setSavingProj(false);
    }
  };

  const handleDeleteTargetProject = async () => {
    if (!deletingProj) return;
    try {
      setDeletingProjBusy(true);
      await api.projects.delete(deletingProj.id);
      toast("Project deleted", "success");
      if (currentProject?.id === deletingProj.id) {
        setCurrentProject(null);
      }
      setDeletingProj(null);
      await refreshProjects();
    } catch (err: any) {
      toast(err.message || "Failed to delete project", "error");
    } finally {
      setDeletingProjBusy(false);
    }
  };

  const handleRenameTargetWorkspace = async (e: React.FormEvent) => {
    e.preventDefault();
    if (!editingWs || !editWsName.trim() || editWsSlug.length < 2) return;
    try {
      setSavingWs(true);
      await api.workspaces.update(editingWs.id, {
        name: editWsName.trim(),
        slug: editWsSlug,
      });
      toast("Workspace updated", "success");
      setEditingWs(null);
      await refreshWorkspaces();
    } catch (err: any) {
      toast(err.message || "Failed to update workspace", "error");
    } finally {
      setSavingWs(false);
    }
  };

  const handleDeleteWorkspace = async () => {
    if (!deletingTargetWs) return;
    try {
      setDeletingWs(true);
      await api.workspaces.delete(deletingTargetWs.id);
      toast("Workspace deleted", "success");
      setDeletingTargetWs(null);
      await refreshWorkspaces();
    } catch (err: any) {
      toast(err.message || "Failed to delete workspace", "error");
    } finally {
      setDeletingWs(false);
    }
  };

  const handleUpdateWorkspace = async (e: React.FormEvent) => {
    e.preventDefault();
    if (!currentWorkspace || !workspaceName.trim() || workspaceSlug.length < 2) return;

    try {
      setIsLoading(true);
      await api.workspaces.update(currentWorkspace.id, {
        name: workspaceName.trim(),
        slug: workspaceSlug,
      });
      toast("Workspace updated successfully!", "success");
      refreshWorkspaces();
    } catch (err: any) {
      toast(err.message || "Failed to update workspace", "error");
    } finally {
      setIsLoading(false);
    }
  };

  const restrictions = useConfiguration().data?.configuration?.restrictions;
  const role = currentWorkspace?.role;
  const canManage =
    role === "Owner" || (role === "Admin" && !restrictions?.[role]?.includes("manage_settings"));

  const available = sections.filter(({ id }) =>
    (id !== "integrations" || canManage) && (id !== "organization" || currentWorkspace),
  );
  const requested = params.get("view") || (params.has("section") ? "organization" : "workspace");
  const active = available.find(item => item.id === requested)?.id || "workspace";

  return (
    <div className="mx-auto w-full max-w-[112rem] min-w-0 space-y-3">
      <header className="flex flex-wrap items-end justify-between gap-2">
        <div>
          {currentWorkspace ? (
            <p className="text-xs text-muted-foreground">{currentWorkspace.name}</p>
          ) : null}
          <h1 className="text-xl font-semibold tracking-tight text-foreground">Settings</h1>
        </div>
      </header>

      <div className="grid min-w-0 grid-cols-1 gap-3 lg:grid-cols-[11.5rem_minmax(0,1fr)] lg:gap-4">
        <nav
          aria-label="Settings sections"
          className="flex gap-1 overflow-x-auto border-b border-border pb-2 lg:sticky lg:top-3 lg:flex-col lg:self-start lg:overflow-visible lg:border-b-0 lg:pb-0"
        >
          {available.map(({ id, label, icon: Icon }) => (
            <Link
              key={id}
              to={{ search: `?view=${id}` }}
              aria-current={active === id ? "page" : undefined}
              className="flex min-h-9 shrink-0 items-center gap-2 rounded-md px-2.5 text-sm font-medium text-muted-foreground transition-colors hover:bg-secondary hover:text-foreground aria-[current=page]:bg-primary/10 aria-[current=page]:text-primary"
            >
              <Icon size={15} aria-hidden="true" />
              {label}
            </Link>
          ))}
        </nav>

        <div className="min-w-0 space-y-3">
          <div hidden={active !== "workspace"} className="space-y-3">
            <SettingsPanel
              title="Workspace profile"
              description="Name, avatar, and URL identifier for the current workspace."
            >
              {currentWorkspace ? (
                <form onSubmit={handleUpdateWorkspace} className="space-y-3">
                  <div className="flex flex-wrap items-center gap-3">
                    <Avatar
                      name={currentWorkspace.name}
                      src={currentWorkspace.avatar_url}
                      size="lg"
                      className="h-12 w-12 rounded-md text-sm"
                    />
                    <div className="min-w-0 flex-1 space-y-1.5">
                      <p className="text-xs text-muted-foreground">
                        {canManage
                          ? "Workspace avatar shown in the sidebar switcher."
                          : "Only workspace owners and admins can change the avatar."}
                      </p>
                      {canManage ? (
                        <div className="flex flex-wrap items-center gap-2">
                          <input
                            ref={workspaceAvatarInputRef}
                            type="file"
                            accept="image/png,image/jpeg,image/gif,image/webp"
                            className="sr-only"
                            onChange={e => {
                              const file = e.target.files?.[0];
                              e.target.value = "";
                              if (!file) return;
                              setPendingWorkspaceAvatar(file);
                            }}
                          />
                          <Button
                            type="button"
                            size="xs"
                            variant="secondary"
                            isLoading={workspaceAvatarBusy}
                            onClick={() => workspaceAvatarInputRef.current?.click()}
                          >
                            Change photo
                          </Button>
                          {currentWorkspace.avatar_url ? (
                            <Button
                              type="button"
                              size="xs"
                              variant="outline"
                              disabled={workspaceAvatarBusy}
                              onClick={async () => {
                                setWorkspaceAvatarBusy(true);
                                try {
                                  const updated = await api.workspaces.removeAvatar(
                                    currentWorkspace.id,
                                  );
                                  await refreshWorkspaces();
                                  setCurrentWorkspace(updated);
                                  toast("Workspace avatar removed", "success");
                                } catch (err: any) {
                                  toast(
                                    err.message || "Could not remove workspace avatar",
                                    "error",
                                  );
                                } finally {
                                  setWorkspaceAvatarBusy(false);
                                }
                              }}
                            >
                              Remove
                            </Button>
                          ) : null}
                          <span className="text-[11px] text-muted-foreground">
                            PNG, JPEG, GIF, or WebP · 2 MiB max
                          </span>
                        </div>
                      ) : null}
                    </div>
                  </div>
                  <div className="grid gap-3 sm:grid-cols-2">
                    <Input
                      label="Workspace name"
                      value={workspaceName}
                      onChange={e => setWorkspaceName(e.target.value)}
                      disabled={!canManage}
                      required
                    />
                    <Input
                      label="URL slug"
                      value={workspaceSlug}
                      disabled
                      helperText="Generated from the workspace name plus a unique code."
                    />
                  </div>
                  {canManage ? (
                    <div className="flex flex-wrap items-center justify-between gap-2 border-t border-border/60 pt-3">
                      <Button
                        type="button"
                        size="sm"
                        variant="ghost"
                        onClick={() => setDeletingTargetWs(currentWorkspace)}
                        className="gap-1.5 text-destructive hover:bg-destructive/10 hover:text-destructive"
                      >
                        <Trash2 className="h-3.5 w-3.5" aria-hidden="true" />
                        Delete workspace
                      </Button>
                      <Button
                        type="submit"
                        size="sm"
                        isLoading={isLoading}
                        disabled={
                          !workspaceName.trim()
                          || workspaceSlug.length < 2
                          || (
                            workspaceName.trim() === currentWorkspace.name
                            && workspaceSlug === currentWorkspace.slug
                          )
                        }
                      >
                        Save changes
                      </Button>
                    </div>
                  ) : null}
                </form>
              ) : (
                <p className="text-sm text-muted-foreground">
                  Select or create a workspace to edit its profile.
                </p>
              )}
            </SettingsPanel>

            {workspaces.length > 0 ? (
              <SettingsPanel
                title="Workspaces"
                description="Switch, rename, or delete workspaces you can manage."
              >
                <ul className="divide-y divide-border/60 overflow-hidden rounded-lg border border-border/60">
                  {workspaces.map(ws => {
                    const isCurrent = ws.id === currentWorkspace?.id;
                    const canEditWs = ws.role === "Owner" || ws.role === "Admin";
                    return (
                      <li
                        key={ws.id}
                        className="flex flex-wrap items-center justify-between gap-2 px-3 py-2.5"
                      >
                        <div className="flex min-w-0 flex-1 items-center gap-2">
                          <Avatar
                            name={ws.name}
                            src={ws.avatar_url}
                            size="sm"
                            className="rounded-md"
                          />
                          <div className="min-w-0 flex-1">
                            <div className="flex min-w-0 max-w-full flex-wrap items-center gap-1.5">
                              <span className="max-w-full truncate text-sm font-medium">{ws.name}</span>
                              <span className="rounded border border-border/70 bg-secondary/60 px-1.5 py-0.5 text-[11px] text-muted-foreground">
                                {ws.role}
                              </span>
                              {isCurrent ? (
                                <span className="rounded bg-primary/10 px-1.5 py-0.5 text-[11px] font-semibold text-primary">
                                  Active
                                </span>
                              ) : null}
                            </div>
                            <p className="truncate font-mono text-[11px] text-muted-foreground">/{ws.slug}</p>
                          </div>
                        </div>
                        <div className="flex flex-wrap items-center gap-1">
                          {!isCurrent ? (
                            <Button
                              type="button"
                              size="xs"
                              variant="outline"
                              onClick={() => setCurrentWorkspace(ws)}
                            >
                              Switch
                            </Button>
                          ) : null}
                          {canEditWs ? (
                            <>
                              <Button
                                type="button"
                                size="xs"
                                variant="secondary"
                                aria-label={`Edit workspace ${ws.name}`}
                                onClick={() => {
                                  setEditingWs(ws);
                                  setEditWsName(ws.name);
                                  setEditWsCode(extractWorkspaceSlugCode(ws.slug) || workspaceSlugCode());
                                }}
                                className="gap-1"
                              >
                                <Pencil className="h-3 w-3" aria-hidden="true" />
                                Edit
                              </Button>
                              <Button
                                type="button"
                                size="xs"
                                variant="ghost"
                                aria-label={`Delete workspace ${ws.name}`}
                                onClick={() => setDeletingTargetWs(ws)}
                                className="gap-1 text-destructive hover:bg-destructive/10 hover:text-destructive"
                              >
                                <Trash2 className="h-3 w-3" aria-hidden="true" />
                                Delete
                              </Button>
                            </>
                          ) : null}
                        </div>
                      </li>
                    );
                  })}
                </ul>
              </SettingsPanel>
            ) : null}

            {currentWorkspace ? (
              <SettingsPanel
                title="Projects"
                description={`Active project and project actions for ${currentWorkspace.name}.`}
                action={
                  <Link to="/projects" className="text-xs font-semibold text-primary hover:underline">
                    Open Projects
                  </Link>
                }
              >
                {projects.length === 0 ? (
                  <p className="text-sm text-muted-foreground">No projects in this workspace yet.</p>
                ) : (
                  <ul className="divide-y divide-border/60 overflow-hidden rounded-lg border border-border/60">
                    {projects.map(proj => {
                      const isActive = proj.id === currentProject?.id;
                      return (
                        <li
                          key={proj.id}
                          className="flex flex-wrap items-center justify-between gap-2 px-3 py-2.5"
                        >
                          <div className="min-w-0 flex-1">
                            <div className="flex min-w-0 max-w-full flex-wrap items-center gap-1.5">
                              {proj.theme_color ? (
                              <span
                                className="h-2.5 w-2.5 shrink-0 rounded-full border border-border/70"
                                style={{ backgroundColor: proj.theme_color }}
                                title={`Theme ${proj.theme_color}`}
                              />
                            ) : null}
                            <span className="rounded bg-primary/10 px-1.5 py-0.5 font-mono text-[11px] font-semibold text-primary">
                                {proj.project_key}
                              </span>
                              <span className="max-w-full truncate text-sm font-medium">{proj.name}</span>
                              {isActive ? (
                                <span className="rounded bg-primary/10 px-1.5 py-0.5 text-[11px] font-semibold text-primary">
                                  Active
                                </span>
                              ) : null}
                            </div>
                            {proj.description ? (
                              <p className="mt-0.5 line-clamp-1 [overflow-wrap:anywhere] text-xs text-muted-foreground">
                                {proj.description}
                              </p>
                            ) : null}
                          </div>
                          <div className="flex flex-wrap items-center gap-1">
                            {!isActive ? (
                              <Button
                                type="button"
                                size="xs"
                                variant="outline"
                                onClick={() => setCurrentProject(proj)}
                              >
                                Set active
                              </Button>
                            ) : null}
                            {canManage ? (
                              <>
                                <Button
                                  type="button"
                                  size="xs"
                                  variant="secondary"
                                  aria-label={`Boards for project ${proj.name}`}
                                  onClick={() => setManagingBoardsProj(proj)}
                                  className="gap-1"
                                >
                                  <LayoutGrid className="h-3 w-3" aria-hidden="true" />
                                  Boards
                                </Button>
                                <Button
                                  type="button"
                                  size="xs"
                                  variant="secondary"
                                  aria-label={`Workflow for project ${proj.name}`}
                                  onClick={() => {
                                    setCurrentProject(proj);
                                    navigate("/settings?view=workflow");
                                  }}
                                  className="gap-1"
                                >
                                  <Workflow className="h-3 w-3" aria-hidden="true" />
                                  Workflow
                                </Button>
                                <Button
                                  type="button"
                                  size="xs"
                                  variant="secondary"
                                  aria-label={`Edit project ${proj.name}`}
                                onClick={() => {
                                  setEditingProj(proj);
                                  setEditProjName(proj.name);
                                  setEditProjDesc(proj.description ?? "");
                                  setEditProjTheme(proj.theme_color ?? "");
                                }}
                                className="gap-1"
                              >
                                <Pencil className="h-3 w-3" aria-hidden="true" />
                                Edit
                              </Button>
                                <Button
                                  type="button"
                                  size="xs"
                                  variant="ghost"
                                  aria-label={`Delete project ${proj.name}`}
                                  onClick={() => setDeletingProj(proj)}
                                  className="gap-1 text-destructive hover:bg-destructive/10 hover:text-destructive"
                                >
                                  <Trash2 className="h-3 w-3" aria-hidden="true" />
                                  Delete
                                </Button>
                              </>
                            ) : null}
                          </div>
                        </li>
                      );
                    })}
                  </ul>
                )}
              </SettingsPanel>
            ) : null}
          </div>

          <Modal
            isOpen={Boolean(editingWs)}
            onClose={() => setEditingWs(null)}
            title="Edit Workspace"
            description={editingWs ? `Update name for /${editingWs.slug}.` : undefined}
          >
            <form onSubmit={handleRenameTargetWorkspace} className="space-y-4">
              <Input
                label="Workspace name"
                value={editWsName}
                onChange={e => setEditWsName(e.target.value)}
                required
              />
              <Input
                label="URL slug"
                value={editWsSlug}
                disabled
                helperText="Generated from the workspace name plus a unique code."
              />
              <div className="flex justify-end gap-2 border-t border-border pt-2">
                <Button type="button" variant="outline" onClick={() => setEditingWs(null)}>
                  Cancel
                </Button>
                <Button
                  type="submit"
                  isLoading={savingWs}
                  disabled={
                    !editWsName.trim()
                    || editWsSlug.length < 2
                    || (
                      !!editingWs
                      && editWsName.trim() === editingWs.name
                      && editWsSlug === editingWs.slug
                    )
                  }
                >
                  Save Changes
                </Button>
              </div>
            </form>
          </Modal>
          <ConfirmModal
            isOpen={Boolean(deletingTargetWs)}
            onClose={() => setDeletingTargetWs(null)}
            onConfirm={() => void handleDeleteWorkspace()}
            title="Delete Workspace"
            description={
              deletingTargetWs
                ? `Are you sure you want to delete "${deletingTargetWs.name}"? All projects, issues, and configuration history will be permanently removed.`
                : ""
            }
            confirmText="Delete Workspace"
            isLoading={deletingWs}
          />
          <Modal
            isOpen={Boolean(editingProj)}
            onClose={() => setEditingProj(null)}
            title="Edit Project"
            description={editingProj ? `Update settings for ${editingProj.project_key}.` : undefined}
          >
            <form onSubmit={handleUpdateTargetProject} className="space-y-4">
              <Input
                label="Project Name"
                value={editProjName}
                onChange={e => setEditProjName(e.target.value)}
                required
              />
              <Textarea
                label="Description"
                value={editProjDesc}
                onChange={e => setEditProjDesc(e.target.value)}
                rows={3}
              />
              <div className="space-y-2">
                <p className="block text-sm font-medium">Theme color</p>
                <p className="text-xs text-muted-foreground">
                  Overrides the workspace accent while this project is active. Leave empty to use workspace branding.
                </p>
                <div className="flex flex-wrap items-center gap-2">
                  <input
                    type="color"
                    aria-label="Pick theme color"
                    value={/^#[0-9a-fA-F]{6}$/.test(editProjTheme) ? editProjTheme : "#216bca"}
                    onChange={e => setEditProjTheme(e.target.value)}
                    className="h-10 w-12 cursor-pointer rounded-md border border-input bg-card p-1"
                  />
                  <Input
                    label="Hex"
                    value={editProjTheme}
                    onChange={e => setEditProjTheme(e.target.value)}
                    placeholder="#216bca"
                    className="min-w-[8rem] flex-1"
                  />
                  <Button
                    type="button"
                    size="sm"
                    variant="ghost"
                    onClick={() => setEditProjTheme("")}
                  >
                    Clear
                  </Button>
                </div>
                <div className="flex flex-wrap gap-1.5">
                  {themePresets.map(color => (
                    <button
                      key={color}
                      type="button"
                      aria-label={`Use ${color}`}
                      title={color}
                      onClick={() => setEditProjTheme(color)}
                      className="h-7 w-7 rounded-full border border-border/70 transition-transform hover:scale-105"
                      style={{ backgroundColor: color }}
                    />
                  ))}
                </div>
              </div>
              <div className="flex justify-end gap-2 border-t border-border pt-2">
                <Button type="button" variant="outline" onClick={() => setEditingProj(null)}>
                  Cancel
                </Button>
                <Button type="submit" isLoading={savingProj}>
                  Save Changes
                </Button>
              </div>
            </form>
          </Modal>
          <ConfirmModal
            isOpen={Boolean(deletingProj)}
            onClose={() => setDeletingProj(null)}
            onConfirm={() => void handleDeleteTargetProject()}
            title="Delete Project"
            description={
              deletingProj
                ? `Are you sure you want to delete "${deletingProj.name}" (${deletingProj.project_key})? All issues and workflow history in this project will be permanently removed.`
                : ""
            }
            confirmText="Delete Project"
            isLoading={deletingProjBusy}
          />
          {managingBoardsProj && (
            <ManageBoardsModal
              isOpen={true}
              onClose={() => setManagingBoardsProj(null)}
              projectId={managingBoardsProj.id}
              projectName={managingBoardsProj.name}
              workspaceId={currentWorkspace?.id}
              onSelectBoard={(board) => {
                setCurrentProject(managingBoardsProj);
                navigate(boardPath(board));
              }}
            />
          )}

          <div hidden={active !== "organization"}>
            <OrganizationSettings />
          </div>
          <div hidden={active !== "workflow"}>
            <WorkflowSettings />
          </div>
          <div hidden={active !== "integrations"}>
            <IntegrationSettings
              focusJiraImport={
                active === "integrations"
                && params.get("panel") === "import"
                && params.get("provider") === "jira"
              }
            />
          </div>

          <div hidden={active !== "personal"} className="space-y-3">
            <AccountProfilePanel />
            <PersonalSettings />
            <ActiveSessions />
            <ConnectedOAuthApps />
            <PersonalAccessTokens onOpenMcpConnect={onOpenMcpConnect} />
          </div>

          <div hidden={active !== "system"} className="space-y-3">
            <SystemSection active={active === "system"} />
          </div>
        </div>
      </div>
      <AvatarCropModal
        file={pendingWorkspaceAvatar}
        shape="rounded"
        title="Crop workspace avatar"
        busy={workspaceAvatarBusy}
        onClose={() => setPendingWorkspaceAvatar(null)}
        onConfirm={async (croppedFile) => {
          if (!currentWorkspace) return;
          setWorkspaceAvatarBusy(true);
          try {
            const updated = await api.workspaces.uploadAvatar(
              currentWorkspace.id,
              croppedFile,
            );
            await refreshWorkspaces();
            setCurrentWorkspace(updated);
            setPendingWorkspaceAvatar(null);
            toast("Workspace avatar updated", "success");
          } catch (err: any) {
            toast(err.message || "Could not update workspace avatar", "error");
          } finally {
            setWorkspaceAvatarBusy(false);
          }
        }}
      />
    </div>
  );
}
