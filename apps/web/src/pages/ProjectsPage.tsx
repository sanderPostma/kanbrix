import { ProjectTemplateGallery, BUILTIN_TEMPLATES } from "../components/ProjectTemplateGallery";
import { ProjectSpinner } from "../components/ui/ProjectSpinner";
import { canCreateProject, LoadSampleProjectButton, ProjectEmptyState } from "../components/ui/ProjectEmptyState";
import { SelectBox } from "../components/ui/SelectBox";
import { useConfiguration } from "../context/useConfiguration";
import type React from "react";
import { useState } from "react";
import { useWorkspace } from "../context/WorkspaceContext";
import { boardPath } from "../lib/boardFilters";
import { api, ApiError } from "../lib/api";
import { Button } from "../components/ui/Button";
import { Modal } from "../components/ui/Modal";
import { Input } from "../components/ui/Input";
import { Textarea } from "../components/ui/Textarea";
import { useToast } from "../components/ui/Toast";
import { useCalendar } from "./PersonalSettings";
import { ConfirmModal } from "../components/ui/ConfirmModal";
import { ManageBoardsModal } from "../components/kanban/ManageBoardsModal";
import { Plus, Layers, ArrowRight, Pencil, Trash2, Workflow, LayoutGrid, Compass, Copy, ExternalLink, Lock, Users, ShieldAlert, Repeat, Play, Mail, RefreshCw } from "lucide-react";
import { useNavigate, useSearchParams } from "react-router-dom";
import type { Project, ProjectRoadmapSettings, WorkspaceMember } from "../types";
import { copyTextToClipboard } from "../lib/utils";

const minimumProjectKeyLength = 2;
const maximumProjectKeyLength = 10;

function suggestProjectKey(name: string) {
  const words = name.toUpperCase().match(/[\p{L}\p{N}]+/gu) ?? [];
  const characters = words.length > 1 ? words.map(word => Array.from(word)[0]) : Array.from(words[0] ?? "");
  return characters.length >= minimumProjectKeyLength ? characters.slice(0, 4).join("") : "";
}

function validateProjectKey(key: string) {
  const length = Array.from(key.trim()).length;
  return length >= minimumProjectKeyLength && length <= maximumProjectKeyLength
    ? ""
    : `Project key must be between ${minimumProjectKeyLength} and ${maximumProjectKeyLength} characters.`;
}

export function ProjectsPage() {
  const { currentWorkspace, projects, currentProject, setCurrentProject, refreshProjects, projectStatus } =
    useWorkspace();
  const canManage = !!currentWorkspace && ["Owner", "Admin"].includes(currentWorkspace.role);
  const cfg=useConfiguration().data?.configuration;
  const canCreate = canCreateProject(currentWorkspace, cfg);
  const [template,setTemplate]=useState("");
  const [isModalOpen, setIsModalOpen] = useState(false);
  const [name, setName] = useState("");
  const [roadmapProject, setRoadmapProject] = useState<Project | null>(null);
  const [roadmapSettings, setRoadmapSettings] = useState<ProjectRoadmapSettings | null>(null);
  const [roadmapLoading, setRoadmapLoading] = useState(false);
  const [roadmapSaving, setRoadmapSaving] = useState(false);
  const [roadmapSlug, setRoadmapSlug] = useState("");
  const [roadmapTitle, setRoadmapTitle] = useState("");
  const [roadmapDesc, setRoadmapDesc] = useState("");
  const [membersProject, setMembersProject] = useState<Project | null>(null);
  const [projectMembers, setProjectMembers] = useState<
    Array<{ user_id: string; name: string; email: string; role: string }>
  >([]);
  const [workspaceMembers, setWorkspaceMembers] = useState<WorkspaceMember[]>([]);
  const [membersLoading, setMembersLoading] = useState(false);
  const [membersBusyId, setMembersBusyId] = useState<string | null>(null);
  const [slaProject, setSlaProject] = useState<Project | null>(null);
  const [slaRows, setSlaRows] = useState<
    Array<{
      priority: string;
      first_response_minutes: number;
      resolution_minutes: number;
      enabled: boolean;
    }>
  >([]);
  const [slaCompliance, setSlaCompliance] = useState<{
    total_tracked: number;
    breached: number;
    at_risk: number;
    compliance_percent: number;
  } | null>(null);
  const [slaLoading, setSlaLoading] = useState(false);
  const [slaSaving, setSlaSaving] = useState(false);
  const [recurringProject, setRecurringProject] = useState<Project | null>(null);
  const [recurringRules, setRecurringRules] = useState<
    Array<{
      id: string;
      title: string;
      priority: string;
      cadence: "daily" | "weekly" | "monthly";
      next_run_at: string;
      enabled: boolean;
    }>
  >([]);
  const [recurringLoading, setRecurringLoading] = useState(false);
  const [recurringTitle, setRecurringTitle] = useState("");
  const [recurringCadence, setRecurringCadence] = useState<"daily" | "weekly" | "monthly">("weekly");
  const [recurringPriority, setRecurringPriority] = useState("Medium");
  const [recurringBusy, setRecurringBusy] = useState(false);
  const [emailProject, setEmailProject] = useState<Project | null>(null);
  const [emailSettings, setEmailSettings] = useState<{
    inbound_email_enabled: boolean;
    inbound_email_token?: string | null;
  } | null>(null);
  const [emailLoading, setEmailLoading] = useState(false);
  const [emailSaving, setEmailSaving] = useState(false);

  const openInboundEmailModal = async (proj: Project) => {
    setEmailProject(proj);
    setEmailLoading(true);
    try {
      const s = await api.projects.inboundEmail.get(proj.id);
      setEmailSettings(s);
    } catch (err) {
      toast(err instanceof Error ? err.message : "Could not load inbound email settings", "error");
      setEmailProject(null);
    } finally {
      setEmailLoading(false);
    }
  };

  const updateInboundEmail = async (patch: {
    inbound_email_enabled?: boolean;
    regenerate_token?: boolean;
  }) => {
    if (!emailProject || emailSaving) return;
    setEmailSaving(true);
    try {
      const updated = await api.projects.inboundEmail.update(emailProject.id, patch);
      setEmailSettings(updated);
      toast(
        patch.regenerate_token
          ? "Inbound email webhook token regenerated"
          : updated.inbound_email_enabled
            ? "Inbound email webhook enabled"
            : "Inbound email webhook disabled",
        "success",
      );
    } catch (err) {
      toast(err instanceof Error ? err.message : "Could not update inbound email settings", "error");
    } finally {
      setEmailSaving(false);
    }
  };

  const openSlaModal = async (proj: Project) => {
    setSlaProject(proj);
    setSlaLoading(true);
    try {
      const [policies, sum] = await Promise.all([
        api.projects.sla.list(proj.id),
        api.projects.sla.summary(proj.id),
      ]);
      const defaults = [
        { priority: "Urgent", first_response_minutes: 60, resolution_minutes: 240, enabled: false },
        { priority: "High", first_response_minutes: 240, resolution_minutes: 1440, enabled: false },
        { priority: "Medium", first_response_minutes: 480, resolution_minutes: 4320, enabled: false },
        { priority: "Low", first_response_minutes: 1440, resolution_minutes: 10080, enabled: false },
      ];
      setSlaRows(
        defaults.map((d) => {
          const existing = policies.find((p) => p.priority === d.priority);
          return existing
            ? {
                priority: existing.priority,
                first_response_minutes: existing.first_response_minutes,
                resolution_minutes: existing.resolution_minutes,
                enabled: existing.enabled,
              }
            : d;
        }),
      );
      setSlaCompliance({
        total_tracked: sum.total_tracked,
        breached: sum.breached,
        at_risk: sum.at_risk,
        compliance_percent: sum.compliance_percent,
      });
    } catch (err) {
      toast(err instanceof Error ? err.message : "Could not load SLA policies", "error");
      setSlaProject(null);
    } finally {
      setSlaLoading(false);
    }
  };

  const handleSaveSla = async (e: React.FormEvent) => {
    e.preventDefault();
    if (!slaProject || slaSaving) return;
    setSlaSaving(true);
    try {
      await api.projects.sla.save(slaProject.id, slaRows);
      const sum = await api.projects.sla.summary(slaProject.id);
      setSlaCompliance({
        total_tracked: sum.total_tracked,
        breached: sum.breached,
        at_risk: sum.at_risk,
        compliance_percent: sum.compliance_percent,
      });
      toast("SLA policies saved", "success");
    } catch (err) {
      toast(err instanceof Error ? err.message : "Could not save SLA policies", "error");
    } finally {
      setSlaSaving(false);
    }
  };

  const openRecurringModal = async (proj: Project) => {
    setRecurringProject(proj);
    setRecurringLoading(true);
    try {
      const rules = await api.projects.recurring.list(proj.id);
      setRecurringRules(rules);
    } catch (err) {
      toast(err instanceof Error ? err.message : "Could not load recurring rules", "error");
      setRecurringProject(null);
    } finally {
      setRecurringLoading(false);
    }
  };

  const handleCreateRecurring = async (e: React.FormEvent) => {
    e.preventDefault();
    if (!recurringProject || !recurringTitle.trim() || recurringBusy) return;
    setRecurringBusy(true);
    try {
      const fullProj = await api.projects.get(recurringProject.id);
      const statusId =
        fullProj.statuses?.find((s) => s.category === "Todo" || s.category === "Backlog")?.id ??
        fullProj.statuses?.[0]?.id;
      if (!statusId) {
        toast("Project has no workflow statuses", "error");
        return;
      }
      await api.projects.recurring.create(recurringProject.id, {
        title: recurringTitle.trim(),
        cadence: recurringCadence,
        priority: recurringPriority,
        status_id: statusId,
      });
      const rules = await api.projects.recurring.list(recurringProject.id);
      setRecurringRules(rules);
      setRecurringTitle("");
      toast("Recurring issue scheduled", "success");
    } catch (err) {
      toast(err instanceof Error ? err.message : "Could not create recurring issue", "error");
    } finally {
      setRecurringBusy(false);
    }
  };

  const openMembersModal = async (proj: Project) => {
    if (!currentWorkspace) return;
    setMembersProject(proj);
    setMembersLoading(true);
    try {
      const [pm, wm] = await Promise.all([
        api.projects.members.list(proj.id),
        api.workspaces.members(currentWorkspace.id),
      ]);
      setProjectMembers(pm);
      setWorkspaceMembers(wm);
    } catch (err) {
      toast(err instanceof Error ? err.message : "Could not load project members", "error");
      setMembersProject(null);
    } finally {
      setMembersLoading(false);
    }
  };

  const handleToggleProjectMember = async (
    userId: string,
    currentlyAdded: boolean,
    role: "Admin" | "Member" = "Member",
  ) => {
    if (!membersProject || membersBusyId) return;
    setMembersBusyId(userId);
    try {
      if (currentlyAdded) {
        await api.projects.members.remove(membersProject.id, userId);
        setProjectMembers((prev) => prev.filter((m) => m.user_id !== userId));
      } else {
        const added = await api.projects.members.upsert(membersProject.id, { user_id: userId, role });
        setProjectMembers((prev) => [
          ...prev.filter((m) => m.user_id !== userId),
          { user_id: added.user_id, name: added.name, email: added.email, role: added.role },
        ]);
      }
    } catch (err) {
      toast(err instanceof Error ? err.message : "Could not update project member", "error");
    } finally {
      setMembersBusyId(null);
    }
  };

  const openRoadmapModal = async (proj: Project) => {
    setRoadmapProject(proj);
    setRoadmapLoading(true);
    try {
      const s = await api.projects.roadmap.get(proj.id);
      setRoadmapSettings(s);
      setRoadmapSlug(s.roadmap_slug ?? "");
      setRoadmapTitle(s.roadmap_title ?? "");
      setRoadmapDesc(s.roadmap_description ?? "");
    } catch (err) {
      toast(err instanceof Error ? err.message : "Could not load roadmap settings", "error");
      setRoadmapProject(null);
    } finally {
      setRoadmapLoading(false);
    }
  };

  const saveRoadmapSettings = async (patch: {
    roadmap_enabled?: boolean;
    roadmap_slug?: string;
    roadmap_title?: string;
    roadmap_description?: string;
  }) => {
    if (!roadmapProject) return;
    setRoadmapSaving(true);
    try {
      const updated = await api.projects.roadmap.update(roadmapProject.id, patch);
      setRoadmapSettings(updated);
      setRoadmapSlug(updated.roadmap_slug ?? "");
      setRoadmapTitle(updated.roadmap_title ?? "");
      setRoadmapDesc(updated.roadmap_description ?? "");
      toast(
        patch.roadmap_enabled === false
          ? "Public roadmap disabled"
          : "Public roadmap settings saved",
        "success",
      );
    } catch (err) {
      toast(err instanceof Error ? err.message : "Could not save roadmap settings", "error");
    } finally {
      setRoadmapSaving(false);
    }
  };
  const [customProjectKey, setCustomProjectKey] = useState<string | null>(null);
  const [keyError, setKeyError] = useState("");
  const projectKey = customProjectKey ?? suggestProjectKey(name);
  const [description, setDescription] = useState("");
  const [isLoading, setIsLoading] = useState(false);
  const [editingProject, setEditingProject] = useState<Project | null>(null);
  const [editName, setEditName] = useState("");
  const [editDescription, setEditDescription] = useState("");
  const [isPrivate, setIsPrivate] = useState(false);
  const [editIsPrivate, setEditIsPrivate] = useState(false);
  const [deletingProject, setDeletingProject] = useState<Project | null>(null);
  const [managingBoardsProject, setManagingBoardsProject] = useState<Project | null>(null);
  const {display:formatDate}=useCalendar();
  const navigate = useNavigate();
  const [searchParams, setSearchParams] = useSearchParams();
  const openFromSetup = searchParams.get("new") === "1";
  const [firstProject, setFirstProject] = useState<string | null>(null);
  const { toast } = useToast();

  function closeCreateProject() {
    setIsModalOpen(false);
    setKeyError("");
    if (openFromSetup) {
      const next = new URLSearchParams(searchParams);
      next.delete("new");
      setSearchParams(next, { replace: true });
    }
  }

  const handleEditOpen = (proj: Project) => {
    setEditingProject(proj);
    setEditName(proj.name);
    setEditDescription(proj.description ?? "");
    setEditIsPrivate(Boolean(proj.is_private));
  };

  const handleUpdate = async (e: React.FormEvent) => {
    e.preventDefault();
    if (!editingProject || !editName.trim()) return;
    try {
      setIsLoading(true);
      const updated = await api.projects.update(editingProject.id, {
        name: editName.trim(),
        description: editDescription.trim(),
        is_private: editIsPrivate,
      });
      toast("Project updated", "success");
      await refreshProjects();
      if (currentProject?.id === updated.id) {
        setCurrentProject(updated);
      }
      setEditingProject(null);
    } catch (err: any) {
      toast(err.message || "Failed to update project", "error");
    } finally {
      setIsLoading(false);
    }
  };

  const handleDelete = async () => {
    if (!deletingProject) return;
    try {
      setIsLoading(true);
      await api.projects.delete(deletingProject.id);
      toast("Project deleted", "success");
      if (currentProject?.id === deletingProject.id) {
        setCurrentProject(null);
      }
      await refreshProjects();
      setDeletingProject(null);
    } catch (err: any) {
      toast(err.message || "Failed to delete project", "error");
    } finally {
      setIsLoading(false);
    }
  };

  const handleCreate = async (e: React.FormEvent) => {
    e.preventDefault();
    if (!currentWorkspace || !canCreate || !name.trim() || isLoading) return;
    const key = projectKey.trim().toUpperCase();
    const validation = validateProjectKey(key);
    setKeyError(validation);
    if (validation) return;

    try {
      setIsLoading(true);
      const newProj = await api.projects.create(currentWorkspace.id, {
        template: template || undefined,
        name: name.trim(),
        project_key: key,
        description: description.trim() || undefined,
        is_private: isPrivate,
      });

      toast("Project created successfully!", "success");
      await refreshProjects();
      setCurrentProject(newProj);
      if (!projects.length) setFirstProject(newProj.id);
      closeCreateProject();
      setName("");
      setCustomProjectKey(null);
      setDescription("");
      setIsPrivate(false);
    } catch (error) {
      if (error instanceof ApiError && error.status === 409) {
        setKeyError(error.message);
      } else {
        toast(error instanceof Error ? error.message : "Failed to create project", "error");
      }
    } finally {
      setIsLoading(false);
    }
  };

  return (
    <div className="mx-auto w-full min-w-0 max-w-[112rem] space-y-6">
      {firstProject && currentProject?.id === firstProject && <section className="rounded-xl border border-border bg-card p-5">
        <h2 className="font-semibold">Start working in {currentProject.name}</h2>
        <p className="my-2 text-sm text-muted-foreground">Invite a teammate, then create an issue on the board. Open the issue to assign it and move it as work progresses.</p>
        <div className="flex flex-wrap gap-2">
          {canManage && <Button variant="secondary" onClick={() => navigate("/members")}>Invite a teammate</Button>}
          <Button onClick={() => navigate("/kanban")}>Open project board</Button>
        </div>
      </section>}
      {/* Top Header */}
      <div className="page-header">
        <div>
          <h1 className="page-heading">Projects</h1>
          <p className="text-xs text-muted-foreground mt-0.5">
            Manage projects inside the <span className="font-semibold text-foreground">{currentWorkspace?.name}</span> workspace.
          </p>
        </div>

        <div className="flex flex-wrap items-center gap-2">
          {canManage && projects.length > 0 && <LoadSampleProjectButton disabled={isLoading}/>}
          {canCreate && projects.length > 0 && <Button size="sm" onClick={() => setIsModalOpen(true)} className="gap-1.5">
            <Plus className="h-3.5 w-3.5" />
            <span>New Project</span>
          </Button>}
        </div>
      </div>

      {/* Projects Grid */}
      <div className="grid grid-cols-1 md:grid-cols-2 lg:grid-cols-3 gap-4">
        {projects.map((proj) => {
          const isSelected = currentProject?.id === proj.id;

          return (
            <div
              key={proj.id}
              className={`motion-project-card min-w-0 p-5 rounded-2xl border bg-card hover:border-primary/40 hover:shadow-[var(--shadow-md)] transition-all cursor-pointer space-y-3 relative group shadow-[var(--shadow-sm)] ${
                isSelected ? "border-primary ring-1 ring-primary/30" : "border-border/75"
              }`}
            >
              <div className="flex flex-wrap items-center gap-x-3 gap-y-2">
                <div className="flex min-w-0 grow basis-40 items-center gap-2.5">
                  <span className="min-h-8 min-w-8 max-w-[55%] shrink-0 rounded-lg border border-primary/20 bg-primary/10 px-2 py-1.5 text-center font-mono text-xs font-bold text-primary [overflow-wrap:anywhere]">
                    {proj.project_key}
                  </span>
                  <div className="min-w-0">
                    <h3 className="text-sm font-semibold text-foreground transition-colors [overflow-wrap:anywhere] group-hover:text-primary">
                      {proj.name}
                    </h3>
                    <span className="text-xs text-muted-foreground">
                      Created {formatDate(proj.created_at)}
                    </span>
                  </div>
                </div>

                <div className="ml-auto flex max-w-full flex-wrap items-center justify-end gap-1.5">
                  {isSelected ? (
                    <span className="text-xs font-semibold text-primary bg-primary/10 border border-primary/20 px-2 py-0.5 rounded-full">
                      Active
                    </span>
                  ) : (
                    <button
                      type="button"
                      onClick={() => setCurrentProject(proj)}
                      className="relative z-10 rounded-full border border-border bg-secondary px-2 py-0.5 text-xs font-medium text-muted-foreground hover:border-primary/40 hover:text-foreground transition-colors"
                    >
                      Set active
                    </button>
                  )}
                  {canManage && (
                    <div className="relative z-10 flex items-center gap-1">
                      <button
                        type="button"
                        aria-label={`Manage inbound email for ${proj.name}`}
                        title="Inbound email-to-ticket"
                        onClick={() => void openInboundEmailModal(proj)}
                        className="grid h-8 w-8 place-items-center rounded-lg text-muted-foreground hover:bg-accent hover:text-foreground transition-colors"
                      >
                        <Mail className="h-3.5 w-3.5" aria-hidden="true" />
                      </button>
                      <button
                        type="button"
                        aria-label={`Manage SLA policies for ${proj.name}`}
                        title="SLA policies"
                        onClick={() => void openSlaModal(proj)}
                        className="grid h-8 w-8 place-items-center rounded-lg text-muted-foreground hover:bg-accent hover:text-foreground transition-colors"
                      >
                        <ShieldAlert className="h-3.5 w-3.5" aria-hidden="true" />
                      </button>
                      <button
                        type="button"
                        aria-label={`Manage recurring issues for ${proj.name}`}
                        title="Recurring issues"
                        onClick={() => void openRecurringModal(proj)}
                        className="grid h-8 w-8 place-items-center rounded-lg text-muted-foreground hover:bg-accent hover:text-foreground transition-colors"
                      >
                        <Repeat className="h-3.5 w-3.5" aria-hidden="true" />
                      </button>
                      <button
                        type="button"
                        aria-label={`Manage members for ${proj.name}`}
                        title="Project members"
                        onClick={() => void openMembersModal(proj)}
                        className="grid h-8 w-8 place-items-center rounded-lg text-muted-foreground hover:bg-accent hover:text-foreground transition-colors"
                      >
                        <Users className="h-3.5 w-3.5" aria-hidden="true" />
                      </button>
                      <button
                        type="button"
                        aria-label={`Manage public roadmap for ${proj.name}`}
                        title="Public roadmap & voting"
                        onClick={() => void openRoadmapModal(proj)}
                        className="grid h-8 w-8 place-items-center rounded-lg text-muted-foreground hover:bg-accent hover:text-foreground transition-colors"
                      >
                        <Compass className="h-3.5 w-3.5" aria-hidden="true" />
                      </button>
                      <button
                        type="button"
                        aria-label={`Manage boards for ${proj.name}`}
                        title="Manage boards"
                        onClick={() => setManagingBoardsProject(proj)}
                        className="grid h-8 w-8 place-items-center rounded-lg text-muted-foreground hover:bg-accent hover:text-foreground transition-colors"
                      >
                        <LayoutGrid className="h-3.5 w-3.5" aria-hidden="true" />
                      </button>
                      <button
                        type="button"
                        aria-label={`Manage workflow for ${proj.name}`}
                        title="Manage workflow"
                        onClick={() => {
                          setCurrentProject(proj);
                          navigate("/settings?view=workflow");
                        }}
                        className="grid h-8 w-8 place-items-center rounded-lg text-muted-foreground hover:bg-accent hover:text-foreground transition-colors"
                      >
                        <Workflow className="h-3.5 w-3.5" aria-hidden="true" />
                      </button>
                      <button
                        type="button"
                        aria-label={`Edit project ${proj.name}`}
                        title="Edit project"
                        onClick={() => handleEditOpen(proj)}
                        className="grid h-8 w-8 place-items-center rounded-lg text-muted-foreground hover:bg-accent hover:text-foreground transition-colors"
                      >
                        <Pencil className="h-3.5 w-3.5" aria-hidden="true" />
                      </button>
                      <button
                        type="button"
                        aria-label={`Delete project ${proj.name}`}
                        title="Delete project"
                        onClick={() => setDeletingProject(proj)}
                        className="grid h-8 w-8 place-items-center rounded-lg text-muted-foreground hover:bg-destructive/10 hover:text-destructive transition-colors"
                      >
                        <Trash2 className="h-3.5 w-3.5" aria-hidden="true" />
                      </button>
                    </div>
                  )}
                </div>
              </div>

              <p className="text-xs text-muted-foreground line-clamp-2 leading-relaxed min-h-[32px] [overflow-wrap:anywhere]">
                {proj.description || <span className="italic">No description provided.</span>}
              </p>

              <div className="flex flex-wrap items-center justify-between gap-2 pt-2 border-t border-border/40 text-xs text-muted-foreground">
                <span className="flex items-center gap-1 font-mono text-xs">
                  <Layers className="h-3.5 w-3.5" />
                  {proj.issue_counter} total issues
                  {proj.is_private && (
                    <span className="ml-1.5 inline-flex items-center gap-1 rounded bg-secondary px-1.5 py-0.5 font-sans text-[10px] font-semibold text-foreground">
                      <Lock className="h-2.5 w-2.5" aria-hidden="true" />
                      Private
                    </span>
                  )}
                </span>
                <button type="button" aria-label={`Open board for ${proj.name}`}
                  onClick={() => { setCurrentProject(proj); navigate("/kanban"); }}
                  className="text-primary font-medium flex items-center gap-1 text-xs after:absolute after:inset-0 after:rounded-2xl focus-visible:after:ring-2 focus-visible:after:ring-ring">
                  Open Board <ArrowRight className="h-3 w-3" />
                </button>
              </div>
            </div>
          );
        })}

        {projects.length > 0 && projectStatus === "error" && <p role="alert">Could not load projects. <button type="button" className="underline" onClick={() => void refreshProjects()}>Retry</button></p>}
        {projects.length > 0 && projectStatus === "loading" && <ProjectSpinner size="sm" message="Loading projects."/>}
        {!projects.length && (
          <div className="col-span-full"><ProjectEmptyState onCreate={() => setIsModalOpen(true)}/></div>
        )}
      </div>

      {/* New Project Modal */}
      <Modal
        isOpen={canCreate && (isModalOpen || openFromSetup)}
        onClose={closeCreateProject}
        title="Create New Project"
        description="Projects define separate issue backlogs, workflows, and issue identifiers."
      >
        <form onSubmit={handleCreate} className="space-y-4">
          <Input
            label="Project Name"
            placeholder="e.g. Core Platform"
            value={name}
            onChange={(e) => {
              setName(e.target.value);
              if (customProjectKey === null) setKeyError("");
            }}
            required
          />

          <Input
            label="Project Key"
            placeholder="e.g. CORE"
            value={projectKey}
            onChange={e => { setCustomProjectKey(e.target.value.toUpperCase()); setKeyError(""); }}
            onBlur={() => setKeyError(validateProjectKey(projectKey))}
            helperText="Use 2–10 characters. This is the prefix for issue IDs such as CORE-101."
            maxLength={maximumProjectKeyLength}
            error={keyError}
          />

          <label className="block text-sm">Project template<SelectBox fullWidth value={template} onChange={e=>setTemplate(e.target.value)}><option value="">Organization default</option>{cfg?.templates.map(t=><option key={t.name} value={t.name}>{t.name}</option>)}{BUILTIN_TEMPLATES.filter(b => !cfg?.templates.some(t => t.name === b.name)).map(b => <option key={b.name} value={b.name}>{b.name}</option>)}</SelectBox></label>
          <Textarea
            label="Description (Optional)"
            placeholder="What is this project focused on?"
            value={description}
            onChange={(e) => setDescription(e.target.value)}
            rows={3}
          />

          <label className="flex cursor-pointer items-center gap-2 rounded-lg border border-border/70 bg-secondary/20 px-3 py-2 text-xs text-foreground">
            <input
              type="checkbox"
              checked={isPrivate}
              onChange={(e) => setIsPrivate(e.target.checked)}
            />
            <span>
              <strong className="font-semibold">Private project</strong> — visible only to workspace Owners/Admins and explicit project members
            </span>
          </label>

          <div className="flex justify-end gap-2 pt-2 border-t border-border">
            <Button type="button" variant="outline" onClick={closeCreateProject}>
              Cancel
            </Button>
            <Button type="submit" isLoading={isLoading}>
              Create Project
            </Button>
          </div>
        </form>
      </Modal>

      {/* Edit Project Modal */}
      <Modal
        isOpen={Boolean(editingProject)}
        onClose={() => setEditingProject(null)}
        title="Edit Project"
        description={editingProject ? `Update settings for ${editingProject.project_key}.` : undefined}
      >
        <form onSubmit={handleUpdate} className="space-y-4">
          <Input
            label="Project Name"
            value={editName}
            onChange={(e) => setEditName(e.target.value)}
            required
          />
          <Textarea
            label="Description"
            value={editDescription}
            onChange={(e) => setEditDescription(e.target.value)}
            rows={3}
          />
          <label className="flex cursor-pointer items-center gap-2 rounded-lg border border-border/70 bg-secondary/20 px-3 py-2 text-xs text-foreground">
            <input
              type="checkbox"
              checked={editIsPrivate}
              onChange={(e) => setEditIsPrivate(e.target.checked)}
            />
            <span>
              <strong className="font-semibold">Private project</strong> — restrict visibility to Owners/Admins and explicit project members
            </span>
          </label>
          <div className="flex justify-end gap-2 pt-2 border-t border-border">
            <Button type="button" variant="outline" onClick={() => setEditingProject(null)}>
              Cancel
            </Button>
            <Button type="submit" isLoading={isLoading}>
              Save Changes
            </Button>
          </div>
        </form>
      </Modal>

      <ConfirmModal
        isOpen={Boolean(deletingProject)}
        onClose={() => setDeletingProject(null)}
        onConfirm={() => void handleDelete()}
        title="Delete Project"
        description={
          deletingProject
            ? `Are you sure you want to delete "${deletingProject.name}" (${deletingProject.project_key})? All issues and workflow history in this project will be permanently removed.`
            : ""
        }
        confirmText="Delete Project"
        isLoading={isLoading}
      />

      {emailProject && (
        <Modal
          isOpen={true}
          onClose={() => !emailSaving && setEmailProject(null)}
          title={`Inbound Email · ${emailProject.name}`}
          description="Forward support emails (Resend, Postmark, Mailgun, or custom) to automatically create tickets or append replies by issue key."
          maxWidth="md"
        >
          {emailLoading || !emailSettings ? (
            <ProjectSpinner size="sm" message="Loading inbound email settings…" />
          ) : (
            <div className="space-y-4">
              <div className="flex items-center justify-between gap-3 rounded-lg border border-border/75 bg-secondary/25 p-3">
                <div>
                  <p className="text-sm font-semibold text-foreground">Email-to-ticket webhook</p>
                  <p className="text-xs text-muted-foreground">
                    {emailSettings.inbound_email_enabled
                      ? "Active — POST JSON { from, subject, text } to create tickets or reply."
                      : "Disabled for this project."}
                  </p>
                </div>
                <Button
                  type="button"
                  size="sm"
                  variant={emailSettings.inbound_email_enabled ? "secondary" : "default"}
                  isLoading={emailSaving}
                  onClick={() =>
                    void updateInboundEmail({
                      inbound_email_enabled: !emailSettings.inbound_email_enabled,
                    })
                  }
                >
                  {emailSettings.inbound_email_enabled ? "Disable" : "Enable"}
                </Button>
              </div>

              {emailSettings.inbound_email_enabled && emailSettings.inbound_email_token && (
                <div className="space-y-3">
                  <div className="space-y-1.5">
                    <span className="block text-xs font-semibold text-foreground">
                      Webhook endpoint (POST)
                    </span>
                    <div className="flex items-center gap-2">
                      <input
                        type="text"
                        readOnly
                        value={`${window.location.origin}/api/v1/public/inbound-email/${emailSettings.inbound_email_token}`}
                        className="h-9 min-w-0 flex-1 rounded-md border border-border bg-background px-2.5 font-mono text-[11px] text-foreground"
                      />
                      <Button
                        type="button"
                        size="sm"
                        variant="outline"
                        className="shrink-0 gap-1.5"
                        onClick={async () => {
                          const url = `${window.location.origin}/api/v1/public/inbound-email/${emailSettings.inbound_email_token}`;
                          if (await copyTextToClipboard(url)) {
                            toast("Inbound email webhook URL copied", "success");
                          }
                        }}
                      >
                        <Copy className="h-3.5 w-3.5" aria-hidden="true" />
                        Copy
                      </Button>
                    </div>
                    <p className="text-[11px] text-muted-foreground">
                      Tip: Subjects containing <code className="font-mono">{emailProject.project_key}-123</code> append as comments on that ticket, unless the key changed hands by renumbering or by moving an issue. All other subjects create a new ticket.
                    </p>
                  </div>

                  <div className="flex items-center justify-between gap-2 border-t border-border/60 pt-3">
                    <Button
                      type="button"
                      size="sm"
                      variant="outline"
                      isLoading={emailSaving}
                      onClick={() => void updateInboundEmail({ regenerate_token: true })}
                      className="gap-1.5"
                    >
                      <RefreshCw className="h-3.5 w-3.5" aria-hidden="true" />
                      Regenerate token
                    </Button>
                    <Button type="button" size="sm" onClick={() => setEmailProject(null)}>
                      Done
                    </Button>
                  </div>
                </div>
              )}
            </div>
          )}
        </Modal>
      )}

      {slaProject && (
        <Modal
          isOpen={true}
          onClose={() => !slaSaving && setSlaProject(null)}
          title={`SLA Policies · ${slaProject.name}`}
          description="Set response and resolution SLA targets (in minutes) per priority."
          maxWidth="lg"
        >
          {slaLoading ? (
            <ProjectSpinner size="sm" message="Loading SLA policies…" />
          ) : (
            <form onSubmit={handleSaveSla} className="space-y-4">
              {slaCompliance && (
                <div className="grid grid-cols-3 gap-2 rounded-lg border border-border bg-secondary/25 p-3 text-center text-xs">
                  <div>
                    <p className="text-muted-foreground">Compliance</p>
                    <p className="text-base font-bold text-foreground">
                      {slaCompliance.compliance_percent}%
                    </p>
                  </div>
                  <div>
                    <p className="text-muted-foreground">At Risk</p>
                    <p className="text-base font-bold text-amber-600 dark:text-amber-400">
                      {slaCompliance.at_risk}
                    </p>
                  </div>
                  <div>
                    <p className="text-muted-foreground">Breached</p>
                    <p className="text-base font-bold text-destructive">
                      {slaCompliance.breached}
                    </p>
                  </div>
                </div>
              )}

              <div className="space-y-2">
                {slaRows.map((row, idx) => (
                  <div
                    key={row.priority}
                    className="grid grid-cols-[5.5rem_1fr_1fr_auto] items-center gap-2 rounded-lg border border-border/70 bg-card p-2.5 text-xs"
                  >
                    <span className="font-semibold text-foreground">{row.priority}</span>
                    <input
                      type="number"
                      min={5}
                      aria-label={`${row.priority} first response minutes`}
                      value={row.first_response_minutes}
                      onChange={(e) => {
                        const val = Math.max(5, Number(e.target.value) || 60);
                        setSlaRows((prev) =>
                          prev.map((r, i) => (i === idx ? { ...r, first_response_minutes: val } : r)),
                        );
                      }}
                      className="h-8 rounded border border-border bg-background px-2 text-xs"
                      title="First response (minutes)"
                    />
                    <input
                      type="number"
                      min={5}
                      aria-label={`${row.priority} resolution minutes`}
                      value={row.resolution_minutes}
                      onChange={(e) => {
                        const val = Math.max(5, Number(e.target.value) || 240);
                        setSlaRows((prev) =>
                          prev.map((r, i) => (i === idx ? { ...r, resolution_minutes: val } : r)),
                        );
                      }}
                      className="h-8 rounded border border-border bg-background px-2 text-xs"
                      title="Resolution target (minutes)"
                    />
                    <input
                      type="checkbox"
                      aria-label={`Enable ${row.priority} SLA`}
                      checked={row.enabled}
                      onChange={(e) =>
                        setSlaRows((prev) =>
                          prev.map((r, i) => (i === idx ? { ...r, enabled: e.target.checked } : r)),
                        )
                      }
                    />
                  </div>
                ))}
                <p className="text-[11px] text-muted-foreground">
                  Columns: Priority · First response (min) · Resolution (min) · Enabled
                </p>
              </div>

              <div className="flex justify-end gap-2 border-t border-border/60 pt-3">
                <Button type="button" variant="outline" size="sm" onClick={() => setSlaProject(null)}>
                  Close
                </Button>
                <Button type="submit" size="sm" isLoading={slaSaving}>
                  Save SLA policies
                </Button>
              </div>
            </form>
          )}
        </Modal>
      )}

      {recurringProject && (
        <Modal
          isOpen={true}
          onClose={() => !recurringBusy && setRecurringProject(null)}
          title={`Recurring Issues · ${recurringProject.name}`}
          description="Automatically create repeating tickets on a daily, weekly, or monthly schedule."
          maxWidth="lg"
        >
          {recurringLoading ? (
            <ProjectSpinner size="sm" message="Loading recurring rules…" />
          ) : (
            <div className="space-y-4">
              <form onSubmit={handleCreateRecurring} className="grid gap-2 sm:grid-cols-[1fr_7rem_7rem_auto]">
                <Input
                  placeholder="e.g. Weekly dependency & security audit"
                  value={recurringTitle}
                  onChange={(e) => setRecurringTitle(e.target.value)}
                  required
                />
                <SelectBox
                  aria-label="Cadence"
                  value={recurringCadence}
                  onChange={(e) =>
                    setRecurringCadence(e.target.value as "daily" | "weekly" | "monthly")
                  }
                >
                  <option value="daily">Daily</option>
                  <option value="weekly">Weekly</option>
                  <option value="monthly">Monthly</option>
                </SelectBox>
                <SelectBox
                  aria-label="Priority"
                  value={recurringPriority}
                  onChange={(e) => setRecurringPriority(e.target.value)}
                >
                  <option value="Low">Low</option>
                  <option value="Medium">Medium</option>
                  <option value="High">High</option>
                  <option value="Urgent">Urgent</option>
                </SelectBox>
                <Button type="submit" size="sm" isLoading={recurringBusy}>
                  Add
                </Button>
              </form>

              {recurringRules.length === 0 ? (
                <p className="py-6 text-center text-xs text-muted-foreground">
                  No recurring issue schedules yet.
                </p>
              ) : (
                <ul className="space-y-2 text-xs">
                  {recurringRules.map((rule) => (
                    <li
                      key={rule.id}
                      className="flex flex-wrap items-center justify-between gap-2 rounded-lg border border-border/70 bg-card px-3 py-2"
                    >
                      <div className="min-w-0">
                        <p className="truncate font-semibold text-foreground">{rule.title}</p>
                        <p className="text-[11px] text-muted-foreground">
                          <span className="capitalize">{rule.cadence}</span> · {rule.priority} · Next:{" "}
                          {formatDate(rule.next_run_at)}
                        </p>
                      </div>
                      <div className="flex shrink-0 items-center gap-1.5">
                        <Button
                          type="button"
                          size="sm"
                          variant="outline"
                          disabled={recurringBusy}
                          onClick={async () => {
                            try {
                              setRecurringBusy(true);
                              const res = await api.projects.recurring.runNow(
                                recurringProject.id,
                                rule.id,
                              );
                              const refreshed = await api.projects.recurring.list(recurringProject.id);
                              setRecurringRules(refreshed);
                              toast(`Created ${res.identifier}`, "success");
                            } catch (err) {
                              toast(err instanceof Error ? err.message : "Could not run rule", "error");
                            } finally {
                              setRecurringBusy(false);
                            }
                          }}
                          className="gap-1"
                        >
                          <Play className="h-3 w-3" aria-hidden="true" />
                          Run now
                        </Button>
                        <Button
                          type="button"
                          size="sm"
                          variant="ghost"
                          disabled={recurringBusy}
                          onClick={async () => {
                            try {
                              setRecurringBusy(true);
                              await api.projects.recurring.delete(recurringProject.id, rule.id);
                              setRecurringRules((prev) => prev.filter((r) => r.id !== rule.id));
                              toast("Recurring rule removed", "success");
                            } finally {
                              setRecurringBusy(false);
                            }
                          }}
                          className="text-destructive hover:bg-destructive/10"
                        >
                          <Trash2 className="h-3.5 w-3.5" aria-hidden="true" />
                        </Button>
                      </div>
                    </li>
                  ))}
                </ul>
              )}
            </div>
          )}
        </Modal>
      )}

      {membersProject && (
        <Modal
          isOpen={true}
          onClose={() => !membersBusyId && setMembersProject(null)}
          title={`Project Members · ${membersProject.name}`}
          description={
            membersProject.is_private
              ? "Private project: only workspace Owners/Admins and the members enabled below can view this project."
              : "Grant explicit project Admin or Member access for this project."
          }
          maxWidth="md"
        >
          {membersLoading ? (
            <ProjectSpinner size="sm" message="Loading members…" />
          ) : (
            <div className="space-y-2.5">
              {workspaceMembers.map((wm) => {
                const existing = projectMembers.find((pm) => pm.user_id === wm.user_id);
                const isWsAdmin = wm.role === "Owner" || wm.role === "Admin";
                return (
                  <div
                    key={wm.user_id}
                    className="flex items-center justify-between gap-3 rounded-lg border border-border/70 bg-card px-3 py-2 text-xs"
                  >
                    <div className="min-w-0">
                      <p className="truncate font-semibold text-foreground">{wm.name}</p>
                      <p className="truncate text-[11px] text-muted-foreground">
                        {wm.email} · Workspace {wm.role}
                      </p>
                    </div>
                    {isWsAdmin ? (
                      <span className="shrink-0 rounded-full bg-secondary px-2 py-0.5 text-[11px] font-medium text-muted-foreground">
                        Full access
                      </span>
                    ) : existing ? (
                      <div className="flex shrink-0 items-center gap-1.5">
                        <SelectBox
                          aria-label={`Project role for ${wm.name}`}
                          value={existing.role}
                          disabled={membersBusyId === wm.user_id}
                          onChange={(e) =>
                            void handleToggleProjectMember(
                              wm.user_id,
                              false,
                              e.target.value as "Admin" | "Member",
                            )
                          }
                        >
                          <option value="Member">Member</option>
                          <option value="Admin">Project Admin</option>
                        </SelectBox>
                        <Button
                          type="button"
                          size="sm"
                          variant="outline"
                          isLoading={membersBusyId === wm.user_id}
                          onClick={() => void handleToggleProjectMember(wm.user_id, true)}
                        >
                          Remove
                        </Button>
                      </div>
                    ) : (
                      <Button
                        type="button"
                        size="sm"
                        variant="outline"
                        isLoading={membersBusyId === wm.user_id}
                        onClick={() => void handleToggleProjectMember(wm.user_id, false, "Member")}
                      >
                        Add
                      </Button>
                    )}
                  </div>
                );
              })}
              <div className="flex justify-end pt-2">
                <Button type="button" size="sm" onClick={() => setMembersProject(null)}>
                  Done
                </Button>
              </div>
            </div>
          )}
        </Modal>
      )}

      {roadmapProject && (
        <Modal
          isOpen={true}
          onClose={() => !roadmapSaving && setRoadmapProject(null)}
          title={`Public Roadmap · ${roadmapProject.name}`}
          description="Share a customer-facing roadmap where external users can track Planned, In Progress, and Shipped items and upvote features."
          maxWidth="md"
        >
          {roadmapLoading || !roadmapSettings ? (
            <ProjectSpinner size="sm" message="Loading roadmap settings…" />
          ) : (
            <div className="space-y-4">
              <div className="flex items-center justify-between gap-3 rounded-lg border border-border/75 bg-secondary/25 p-3">
                <div>
                  <p className="text-sm font-semibold text-foreground">Public roadmap portal</p>
                  <p className="text-xs text-muted-foreground">
                    {roadmapSettings.roadmap_enabled
                      ? "Anyone with the link can view items and upvote."
                      : "Roadmap is private to workspace members."}
                  </p>
                </div>
                <Button
                  type="button"
                  size="sm"
                  variant={roadmapSettings.roadmap_enabled ? "secondary" : "default"}
                  isLoading={roadmapSaving}
                  onClick={() =>
                    void saveRoadmapSettings({
                      roadmap_enabled: !roadmapSettings.roadmap_enabled,
                    })
                  }
                >
                  {roadmapSettings.roadmap_enabled ? "Disable" : "Enable"}
                </Button>
              </div>

              {roadmapSettings.roadmap_enabled && roadmapSettings.roadmap_slug && (
                <div className="space-y-3">
                  <div className="space-y-1.5">
                    <span className="block text-xs font-semibold text-foreground">Public URL</span>
                    <div className="flex items-center gap-2">
                      <input
                        type="text"
                        readOnly
                        value={`${window.location.origin}/roadmap/${roadmapSettings.roadmap_slug}`}
                        className="h-9 min-w-0 flex-1 rounded-md border border-border bg-background px-2.5 text-xs text-foreground"
                      />
                      <Button
                        type="button"
                        size="sm"
                        variant="outline"
                        className="shrink-0 gap-1.5"
                        onClick={async () => {
                          const url = `${window.location.origin}/roadmap/${roadmapSettings.roadmap_slug}`;
                          if (await copyTextToClipboard(url)) {
                            toast("Roadmap link copied", "success");
                          }
                        }}
                      >
                        <Copy className="h-3.5 w-3.5" aria-hidden="true" />
                        Copy
                      </Button>
                      <a
                        href={`/roadmap/${roadmapSettings.roadmap_slug}`}
                        target="_blank"
                        rel="noreferrer"
                        className="inline-flex h-9 items-center justify-center rounded-md border border-border bg-card px-2.5 text-xs text-foreground hover:bg-accent"
                        title="Open public roadmap"
                      >
                        <ExternalLink className="h-3.5 w-3.5" aria-hidden="true" />
                      </a>
                    </div>
                  </div>

                  <form
                    onSubmit={(e) => {
                      e.preventDefault();
                      void saveRoadmapSettings({
                        roadmap_slug: roadmapSlug,
                        roadmap_title: roadmapTitle,
                        roadmap_description: roadmapDesc,
                      });
                    }}
                    className="space-y-3 border-t border-border/60 pt-3"
                  >
                    <Input
                      label="URL slug"
                      placeholder="my-product"
                      value={roadmapSlug}
                      onChange={(e) => setRoadmapSlug(e.target.value)}
                    />
                    <Input
                      label="Public title (optional)"
                      placeholder={`${roadmapProject.name} Roadmap`}
                      value={roadmapTitle}
                      onChange={(e) => setRoadmapTitle(e.target.value)}
                    />
                    <Textarea
                      label="Subtitle / description (optional)"
                      placeholder="See what we are building next and upvote the features you care about."
                      value={roadmapDesc}
                      onChange={(e) => setRoadmapDesc(e.target.value)}
                      rows={3}
                    />
                    <div className="flex justify-end gap-2">
                      <Button
                        type="button"
                        variant="outline"
                        size="sm"
                        onClick={() => setRoadmapProject(null)}
                      >
                        Close
                      </Button>
                      <Button type="submit" size="sm" isLoading={roadmapSaving}>
                        Save details
                      </Button>
                    </div>
                  </form>
                </div>
              )}
            </div>
          )}
        </Modal>
      )}

      {managingBoardsProject && (
        <ManageBoardsModal
          isOpen={true}
          onClose={() => setManagingBoardsProject(null)}
          projectId={managingBoardsProject.id}
          projectName={managingBoardsProject.name}
          workspaceId={currentWorkspace?.id}
          onSelectBoard={(board) => {
            setCurrentProject(managingBoardsProject);
            navigate(boardPath(board));
          }}
        />
      )}

      {canCreate && (
        <ProjectTemplateGallery
          onSelectTemplate={(tpl) => {
            setTemplate(tpl);
            setIsModalOpen(true);
          }}
        />
      )}
    </div>
  );
}
