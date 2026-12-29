import { ProjectLabelPicker } from "./ProjectLabelPicker";
import { IssueActivitySection } from "./IssueActivitySection";
import { MoveIssueModal } from "./MoveIssueModal";
import { AssigneePicker, issueAssignees } from "./AssigneePicker";
import {
  createDraft,
  type IssueDraft,
  MetaChip,
  PropertyRow,
  RESOLUTION_OPTIONS,
  SECURITY_LEVELS,
} from "./IssueDetailPrimitives";
import { IssueTypeIcon } from "./IssueTypeIcon";
import { IssueRelationsPanel } from "./IssueRelationsPanel";
import { IssueAutomation, IssueDevelopment } from "./IssueTools";
import { IssueTimeTools } from "./IssueTimeTools";
import { ConfirmAction } from "../ui/ActionDialogs";
import { SelectBox } from "../ui/SelectBox";
import { DateField } from "../ui/DateField";
import { Input } from "../ui/Input";
import { useQuery, useQueryClient } from "@tanstack/react-query";
import { useAuth } from "../../context/AuthContext";
import { Attachments } from "./Attachments";
import { CompactRichEditor, Markdown } from "../MarkdownEditor";
import React, { useMemo, useState, useEffect, useRef } from "react";
import { flushSync } from "react-dom";
import { createIssueMediaUploader, MediaUploadContext, useUploadPending } from "../../lib/mediaUpload";
import { useIssueForm } from "../../context/useIssueForm";
import { useConfiguration } from "../../context/useConfiguration";
import { useWorkspace } from "../../context/WorkspaceContext";
import { CustomFields } from "../CustomFields";
import { Modal } from "../ui/Modal";
import { Button } from "../ui/Button";
import { Avatar } from "../ui/Avatar";
import { LabelBadge } from "../ui/LabelBadge";
import type { Issue, Comment, IssueStatus } from "../../types";
import { api } from "../../lib/api";
import { formatIssueForAgent } from "../../lib/agentContext";
import { issuePath } from "../../lib/issueLinks";
import { useToast } from "../ui/Toast";
import { cn, formatDate, formatRelativeTime } from "../../lib/utils";
import { Link } from "react-router-dom";
import { useDropdownDisclosure } from "../ui/useDropdownDisclosure";
import { ArrowRightLeft, Bot, Copy, Eye, Flag, Lock, Maximize2, Minimize2, MoreHorizontal, Pencil, Share2, Sparkles, ThumbsUp, Trash2 } from "lucide-react";

interface IssueDetailModalProps {
  isOpen: boolean;
  onClose: () => void;
  issue: Issue | null;
  linkedCommentId?: string;
  onConnectCodingTool?: () => void;
  /** Closes the issue when one of its links leads to another page. */
  onLeave?: () => void;
  statuses: IssueStatus[];
  onIssueUpdated: (issue: Issue) => void;
  onIssueDeleted: () => void;
}

export function IssueDetailModal({
  isOpen,
  onClose,
  issue,
  linkedCommentId,
  onConnectCodingTool,
  onLeave,
  statuses,
  onIssueUpdated,
  onIssueDeleted,
}: IssueDetailModalProps) {
  const [confirmDelete, setConfirmDelete] = useState(false);
  const client = useQueryClient();
  const cfg = useIssueForm();
  const restrictions = useConfiguration().data?.configuration?.restrictions;
  const { currentWorkspace } = useWorkspace();
  const { user } = useAuth();
  const role = currentWorkspace?.role;
  const canComment = !!role && role !== "Viewer";
  const canEditIssues = canComment && (role === "Owner" || !restrictions?.[role]?.includes("edit_issues"));
  const canDeleteIssues = role === "Owner";
  const canManageIntegrations = role === "Owner" || (role === "Admin" &&
    !restrictions?.[role]?.some(permission => permission === "manage_integrations" || permission === "manage_settings"));
  const projectId = issue?.project_id;
  const workspaceId = currentWorkspace?.id;
  const sprints = useQuery({
    queryKey: ["project-sprints", projectId],
    queryFn: () => api.sprints.list(projectId!),
    enabled: isOpen && !!projectId,
  });
  const members = useQuery({
    queryKey: ["workspace-members", workspaceId],
    queryFn: () => api.workspaces.members(workspaceId!),
    enabled: isOpen && !!workspaceId,
  });
  const docs = useQuery({
    queryKey: ["project-docs", projectId],
    queryFn: () => api.projects.docs.list(projectId!),
    enabled: isOpen && !!projectId,
  });
  const components = useQuery({
    queryKey: ["project-components", projectId],
    queryFn: () => api.components.list(projectId!),
    enabled: isOpen && Boolean(projectId && api.components?.list),
  });
  const releases = useQuery({
    queryKey: ["project-releases", projectId],
    queryFn: () => api.releases.list(projectId!),
    enabled: isOpen && Boolean(projectId && api.releases?.list),
  });
  const interactions = useQuery({
    queryKey: ["issue-interactions", issue?.id],
    queryFn: () => api.issues.interactions(issue!.id),
    enabled: isOpen && Boolean(issue?.id && api.issues?.interactions),
  });
  const parentIssue = useQuery({
    queryKey: ["issue-parent", issue?.parent_issue_id],
    queryFn: () => api.issues.get(issue!.parent_issue_id!),
    enabled: isOpen && Boolean(issue?.parent_issue_id && api.issues?.get),
  });
  const aiBotStatus = useQuery({
    queryKey: ["workspace-ai-bot-status", workspaceId],
    queryFn: () => api.aiBot.status(workspaceId!),
    enabled: isOpen && Boolean(workspaceId && api.aiBot?.status),
  });
  const [aiBotOpen, setAiBotOpen] = useState(false);
  const [aiBotPrompt, setAiBotPrompt] = useState("");
  const [aiBotBusy, setAiBotBusy] = useState(false);
  const [aiBotResult, setAiBotResult] = useState<{ bot_name: string; model: string; content: string } | null>(null);
  const [creatingAiSubtasks, setCreatingAiSubtasks] = useState(false);

  const parsedAiSubtasks = useMemo(() => {
    if (!aiBotResult?.content) return [];
    const lines = aiBotResult.content.split(/\r?\n/);
    const titles: string[] = [];
    for (const line of lines) {
      const m = line.match(/^\s*(?:[-*]\s*\[\s*[xX ]?\s*\]\s*|[-*]\s+|\d+\.\s+)(.+)$/);
      if (!m) continue;
      let clean = m[1]
        .replace(/\*\*([^*]+)\*\*/g, "$1")
        .replace(/`([^`]+)`/g, "$1")
        .replace(/\s*\(\s*\d+\s*(?:pts?|points?|sp)\s*\)\s*$/i, "")
        .trim();
      const splitIdx = clean.search(/\s+[—–-]\s+/);
      if (splitIdx > 8) clean = clean.slice(0, splitIdx).trim();
      if (clean.length >= 3 && clean.length <= 200) {
        titles.push(clean);
      }
      if (titles.length >= 12) break;
    }
    return titles;
  }, [aiBotResult]);

  const handleCreateAiSubtasks = async () => {
    if (!issue || parsedAiSubtasks.length === 0 || creatingAiSubtasks || !canEditIssues) return;
    const defaultStatusId =
      statuses.find((s) => s.category === "Todo" || s.category === "Backlog")?.id ??
      statuses[0]?.id ??
      issue.status_id;
    setCreatingAiSubtasks(true);
    let createdCount = 0;
    try {
      for (const title of parsedAiSubtasks) {
        await api.issues.create(issue.project_id, {
          title,
          type: "Task",
          priority: issue.priority,
          status_id: defaultStatusId,
          parent_issue_id: issue.id,
        });
        createdCount++;
      }
      await Promise.all([
        client.invalidateQueries({ queryKey: ["issue-relations", issue.id] }),
        client.invalidateQueries({ queryKey: ["issues", issue.project_id] }),
      ]);
      toast(
        `Created ${createdCount} subtask${createdCount === 1 ? "" : "s"} from AI breakdown`,
        "success",
      );
    } catch (err) {
      toast(
        err instanceof Error
          ? err.message
          : `Created ${createdCount} subtask(s) before an error occurred`,
        "error",
      );
    } finally {
      setCreatingAiSubtasks(false);
    }
  };
  const [moreActionsOpen, setMoreActionsOpen] = useState(false);
  const moreActionsMenu = useDropdownDisclosure(moreActionsOpen, setMoreActionsOpen);
  const [interactionBusy, setInteractionBusy] = useState(false);
  const [flagBusy, setFlagBusy] = useState(false);
  const [flagPromptOpen, setFlagPromptOpen] = useState(false);
  const [flagReasonDraft, setFlagReasonDraft] = useState("");
  const [cloneBusy, setCloneBusy] = useState(false);
  const [moveOpen, setMoveOpen] = useState(false);
  const [targetProjectId, setTargetProjectId] = useState("");
  const [targetStatusId, setTargetStatusId] = useState("");
  const [moveBusy, setMoveBusy] = useState(false);
  const workspaceProjects = useQuery({
    queryKey: ["workspace-projects", workspaceId],
    queryFn: () => api.projects.list(workspaceId!),
    enabled: isOpen && moveOpen && Boolean(workspaceId && api.projects?.list),
  });
  const projectBoards = useQuery({
    queryKey: ["project-boards", issue?.project_id],
    queryFn: () => api.projects.boards.list(issue!.project_id),
    enabled: isOpen && Boolean(issue?.project_id && api.projects?.boards?.list),
  });
  const targetProjectDetail = useQuery({
    queryKey: ["project-workflow", targetProjectId],
    queryFn: () => api.projects.get(targetProjectId),
    enabled: isOpen && moveOpen && Boolean(targetProjectId && api.projects?.get),
  });
  const [comments, setComments] = useState<Comment[]>([]);
  const linkedCommentRef = useRef<HTMLElement>(null);
  const [activityView, setActivityView] = useState<"comments" | "history">("comments");
  const [newComment, setNewComment] = useState("");
  const [commentOpen, setCommentOpen] = useState(false);
  const [isSubmittingComment, setIsSubmittingComment] = useState(false);
  const [editingCommentId, setEditingCommentId] = useState<string | null>(null);
  const [editingCommentBody, setEditingCommentBody] = useState("");
  const [isSavingCommentEdit, setIsSavingCommentEdit] = useState(false);
  const [deletingCommentId, setDeletingCommentId] = useState<string | null>(null);
  const [isUpdating, setIsUpdating] = useState(false);
  const [editor, setEditor] = useState<{ original: IssueDraft; draft: IssueDraft } | null>(null);
  const [saveError, setSaveError] = useState("");
  const [descriptionDraft, setDescriptionDraft] = useState<string | null>(null);
  const [descriptionError, setDescriptionError] = useState("");
  // Saving a text waits for the media of its editor; otherwise the text is saved without the link.
  const descriptionUpload = useUploadPending();
  const commentUpload = useUploadPending();
  const commentEditUpload = useUploadPending();
  const [layoutMode, setLayoutMode] = useState<"modal" | "drawer">(() => {
    try {
      return localStorage.getItem("kanbrix-issue-layout") === "drawer" ? "drawer" : "modal";
    } catch {
      return "modal";
    }
  });
  const toggleLayoutMode = () => {
    setLayoutMode((prev) => {
      const next = prev === "drawer" ? "modal" : "drawer";
      try {
        localStorage.setItem("kanbrix-issue-layout", next);
      } catch {
        // ignore storage errors
      }
      return next;
    });
  };
  const { toast } = useToast();
  const draft = editor?.draft;
  const hasLinkedComment = !!linkedCommentId && comments.some(comment => comment.id === linkedCommentId);

  useEffect(() => {
    if (linkedCommentId) setActivityView("comments");
  }, [linkedCommentId]);

  useEffect(() => {
    void linkedCommentId;
    if (activityView === "comments" && hasLinkedComment) {
      linkedCommentRef.current?.scrollIntoView?.({ block: "nearest" });
    }
  }, [activityView, hasLinkedComment, linkedCommentId]);

  const isDirty = useMemo(() => {
    if (!editor) return false;
    return JSON.stringify(editor.draft) !== JSON.stringify(editor.original);
  }, [editor]);

  function changeDraft(fields: Partial<IssueDraft>) {
    setEditor(current => current && { ...current, draft: { ...current.draft, ...fields } });
  }

  function cancelEditing() {
    setEditor(null);
    setSaveError("");
  }

  function startEditing() {
    if (!issue || !canEditIssues) return;
    const original = createDraft(issue);
    setEditor({ original, draft: { ...original, description: descriptionDraft ?? original.description } });
    setSaveError("");
    cancelDescriptionEdit();
  }

  function cancelDescriptionEdit() {
    setDescriptionDraft(null);
    setDescriptionError("");
  }

  const issueId = issue?.id;
  const history = useQuery({
    queryKey: ["issue-history", workspaceId, issueId],
    queryFn: () => api.workspaces.activity(workspaceId!, issueId!),
    enabled: isOpen && !!workspaceId && !!issueId && activityView === "history",
  });
  const historyEntries = history.data?.filter(entry => entry.entity_type === "issue" && entry.entity_id === issueId);
  useEffect(() => {
    setEditor(null);
    setSaveError("");
    setDescriptionDraft(null);
    setDescriptionError("");
    setComments([]);
    setNewComment("");
    setCommentOpen(false);
    setEditingCommentId(null);
    setEditingCommentBody("");
    setDeletingCommentId(null);
    setFlagPromptOpen(false);
    setFlagReasonDraft("");
    setActivityView("comments");
    if (!isOpen || !issueId) return;
    let active = true;
    api.comments.list(issueId).then(list => {
      if (active) setComments(current => [...list, ...current.filter(comment => !list.some(item => item.id === comment.id))]);
    }).catch(error => {
      if (active) console.error("Failed to load comments", error);
    });
    return () => { active = false; };
  }, [isOpen, issueId]);

  const uploadMedia = useMemo(
    () => issueId
      ? createIssueMediaUploader(issueId, () =>
          void client.invalidateQueries({ queryKey: ["get", "/api/v1/issues/{issue}/attachments"] }))
      : null,
    [issueId, client],
  );

  if (!issue) return null;

  const statusName = statuses.find(status => status.id === (draft?.status_id ?? issue.status_id))?.name
    ?? issue.status_name;
  const sprintName = sprints.data?.find(sprint => sprint.id === (draft?.sprint_id ?? issue.sprint_id))?.name
    ?? (issue.sprint_id ? "Current sprint" : "No sprint");
  const boardName = projectBoards.data?.find(board => board.id === (draft?.board_id ?? issue.board_id))?.name
    ?? projectBoards.data?.find(board => board.is_default)?.name
    ?? "Board";
  const componentName = components.data?.find(c => c.id === (draft?.component_id ?? issue.component_id))?.name
    ?? (issue.component_id ? "Assigned component" : "None");
  const releaseName = releases.data?.find(r => r.id === (draft?.release_id ?? issue.release_id))?.name
    ?? (issue.release_id ? "Assigned release" : "None");
  const securityLabel = SECURITY_LEVELS.find(s => s.value === (draft?.security_level ?? issue.security_level ?? "workspace"))?.label
    ?? "Workspace";
  const otherProjects = (workspaceProjects.data ?? []).filter(p => p.id !== issue.project_id);
  const targetStatuses = targetProjectDetail.data?.statuses ?? [];
  const visibleFields = cfg?.fields.filter(field => !field.issue_type || field.issue_type === (draft?.type ?? issue.type)) ?? [];
  const archivedValues = Object.entries(issue.custom_values ?? {}).filter(([id]) => cfg && !cfg.fields.some(field => field.id === id));

  const handleToggleWatch = async () => {
    if (interactionBusy || !api.issues?.watch || !api.issues?.unwatch) return;
    setInteractionBusy(true);
    try {
      if (interactions.data?.watching) {
        await api.issues.unwatch(issue.id);
      } else {
        await api.issues.watch(issue.id);
      }
      await client.invalidateQueries({ queryKey: ["issue-interactions", issue.id] });
    } catch (error) {
      toast(error instanceof Error ? error.message : "Could not update watch status", "error");
    } finally {
      setInteractionBusy(false);
    }
  };

  const handleToggleVote = async () => {
    if (interactionBusy || !api.issues?.vote || !api.issues?.unvote) return;
    setInteractionBusy(true);
    try {
      if (interactions.data?.voted) {
        await api.issues.unvote(issue.id);
      } else {
        await api.issues.vote(issue.id);
      }
      await client.invalidateQueries({ queryKey: ["issue-interactions", issue.id] });
    } catch (error) {
      toast(error instanceof Error ? error.message : "Could not update vote", "error");
    } finally {
      setInteractionBusy(false);
    }
  };

  const handleAddFlag = async () => {
    if (!canEditIssues || flagBusy) return;
    setFlagBusy(true);
    try {
      const reason = flagReasonDraft.trim();
      const updated = await api.issues.update(issue.id, {
        flagged: true,
        flag_reason: reason || null,
      });
      onIssueUpdated(updated);
      setFlagPromptOpen(false);
      setFlagReasonDraft("");
      toast("Flag added to issue", "success");
    } catch (error) {
      toast(error instanceof Error ? error.message : "Could not flag issue", "error");
    } finally {
      setFlagBusy(false);
    }
  };

  const handleRemoveFlag = async () => {
    if (!canEditIssues || flagBusy) return;
    setFlagBusy(true);
    try {
      const updated = await api.issues.update(issue.id, {
        flagged: false,
        flag_reason: null,
      });
      onIssueUpdated(updated);
      setFlagPromptOpen(false);
      setFlagReasonDraft("");
      toast("Flag removed from issue", "success");
    } catch (error) {
      toast(error instanceof Error ? error.message : "Could not remove flag", "error");
    } finally {
      setFlagBusy(false);
    }
  };

  const handleClone = async () => {
    if (!canEditIssues || cloneBusy || !api.issues?.clone) return;
    setCloneBusy(true);
    try {
      const cloned = await api.issues.clone(issue.id, { include_subtasks: true });
      await client.invalidateQueries({ queryKey: ["board-issues"] });
      await client.invalidateQueries({ queryKey: ["dashboard-issues"] });
      toast(`Cloned as ${cloned.identifier}`, "success");
    } catch (error) {
      toast(error instanceof Error ? error.message : "Could not clone issue", "error");
    } finally {
      setCloneBusy(false);
    }
  };

  const handleMoveAcrossProjects = async (event: React.FormEvent) => {
    event.preventDefault();
    if (!canEditIssues || moveBusy || !targetProjectId || !targetStatusId || !api.issues?.move) return;
    setMoveBusy(true);
    try {
      const moved = await api.issues.move(issue.id, {
        target_project_id: targetProjectId,
        target_status_id: targetStatusId,
      });
      await client.invalidateQueries({ queryKey: ["board-issues"] });
      await client.invalidateQueries({ queryKey: ["dashboard-issues"] });
      toast(`Moved to ${moved.identifier}`, "success");
      setMoveOpen(false);
      setTargetProjectId("");
      setTargetStatusId("");
      onIssueDeleted();
      onClose();
    } catch (error) {
      toast(error instanceof Error ? error.message : "Could not move issue", "error");
    } finally {
      setMoveBusy(false);
    }
  };

  const handleSave = async (event: React.FormEvent) => {
    event.preventDefault();
    if (!editor || isUpdating || descriptionUpload.isPending()) return;
    const { original, draft: next } = editor;
    if (!next.title.trim()) {
      setSaveError("Enter an issue title.");
      return;
    }
    const fields = Object.fromEntries(
      Object.entries(next).filter(([key, value]) => JSON.stringify(value) !== JSON.stringify(original[key as keyof IssueDraft])),
    ) as Partial<IssueDraft>;
    if (!Object.keys(fields).length) {
      cancelEditing();
      return;
    }
    if (fields.due_date) fields.due_date += "T00:00:00Z";
    if (fields.start_date) fields.start_date += "T00:00:00Z";

    setSaveError("");
    setIsUpdating(true);
    try {
      const updated = await api.issues.update(issue.id, fields);
      onIssueUpdated(updated);
      if (fields.status_id) void client.invalidateQueries({ queryKey: ["issue-automation", issue.id] });
      if (activityView === "history") void history.refetch();
      cancelEditing();
      toast("Issue updated", "success");
    } catch (error) {
      setSaveError(error instanceof Error ? error.message : "Failed to update issue");
    } finally {
      setIsUpdating(false);
    }
  };

  const handleSaveDescription = async () => {
    if (!canEditIssues || descriptionDraft === null || isUpdating || descriptionUpload.isPending()) return;
    if (descriptionDraft === (issue.description ?? "")) {
      cancelDescriptionEdit();
      return;
    }

    setDescriptionError("");
    setIsUpdating(true);
    try {
      const updated = await api.issues.update(issue.id, { description: descriptionDraft });
      onIssueUpdated(updated);
      if (activityView === "history") void history.refetch();
      cancelDescriptionEdit();
      toast("Description updated", "success");
    } catch (error) {
      setDescriptionError(error instanceof Error ? error.message : "Failed to update description");
    } finally {
      setIsUpdating(false);
    }
  };

  const handleAddComment = async () => {
    if (!canComment || isSubmittingComment || !newComment.trim() || commentUpload.isPending()) return;

    try {
      setIsSubmittingComment(true);
      const created = await api.comments.create(issue.id, { body: newComment.trim() });
      setComments(prev => prev.some(comment => comment.id === created.id) ? prev : [...prev, created]);
      setNewComment("");
      setCommentOpen(false);
      toast("Comment posted", "success");
    } catch (err: any) {
      toast(err.message || "Failed to post comment", "error");
    } finally {
      setIsSubmittingComment(false);
    }
  };

  const handleSaveCommentEdit = async (commentId: string) => {
    const trimmed = editingCommentBody.trim();
    if (!trimmed || isSavingCommentEdit || commentEditUpload.isPending()) return;

    try {
      setIsSavingCommentEdit(true);
      const updated = await api.comments.update(issue.id, commentId, { body: trimmed });
      setComments(prev => prev.map(comment => (comment.id === updated.id ? updated : comment)));
      setEditingCommentId(null);
      setEditingCommentBody("");
      toast("Comment updated", "success");
    } catch (err: any) {
      toast(err.message || "Failed to update comment", "error");
    } finally {
      setIsSavingCommentEdit(false);
    }
  };

  const handleDeleteComment = async (commentId: string) => {
    setDeletingCommentId(null);
    try {
      await api.comments.delete(issue.id, commentId);
      setComments(prev => prev.filter(comment => comment.id !== commentId));
      if (editingCommentId === commentId) {
        setEditingCommentId(null);
        setEditingCommentBody("");
      }
      toast("Comment deleted", "success");
    } catch (err: any) {
      toast(err.message || "Failed to delete comment", "error");
    }
  };

  const handleDelete = async () => {
    setConfirmDelete(false);

    try {
      await api.issues.delete(issue.id);
      toast("Issue deleted", "success");
      onIssueDeleted();
      onClose();
    } catch (err: any) {
      toast(err.message || "Failed to delete issue", "error");
    }
  };

  const handleCopyAgentContext = async () => {
    const issueUrl = typeof window !== "undefined"
      ? `${window.location.origin}${issuePath(issue.id)}`
      : undefined;
    const markdown = formatIssueForAgent({
      issue,
      statusName,
      sprintName: issue.sprint_id ? sprintName : undefined,
      assigneeName: issue.assignee_name ?? undefined,
      issueUrl,
      comments,
    });
    try {
      await navigator.clipboard.writeText(markdown);
      toast("Agent context copied", "success");
    } catch {
      toast("Could not copy agent context", "error");
    }
  };

  const headerIconButtonClass =
    "inline-flex h-8 min-w-8 items-center justify-center rounded-lg border border-border bg-card text-muted-foreground transition-colors hover:bg-accent hover:text-foreground disabled:pointer-events-none disabled:opacity-50";

  const handleCopyIssueLink = async () => {
    try {
      await navigator.clipboard.writeText(new URL(issuePath(issue.id), window.location.origin).href);
      toast("Issue link copied", "success");
    } catch {
      toast("Could not copy issue link", "error");
    }
  };

  const handleAiBotAssist = async (
    action: "summarize" | "triage" | "suggest_reply" | "break_down" | "ask",
    postComment = false,
  ) => {
    if (!workspaceId || aiBotBusy) return;
    if (action === "ask" && !aiBotPrompt.trim()) return;
    setAiBotBusy(true);
    try {
      const res = await api.aiBot.assistIssue(workspaceId, issue.id, {
        action,
        prompt: action === "ask" ? aiBotPrompt.trim() : undefined,
        post_comment: postComment,
      });
      setAiBotResult({ bot_name: res.bot_name, model: res.model, content: res.content });
      if (action === "ask") setAiBotPrompt("");
      if (postComment) {
        const refreshed = await api.comments.list(issue.id);
        setComments(refreshed);
        toast(`${res.bot_name} posted a comment`, "success");
      }
    } catch (error) {
      toast(error instanceof Error ? error.message : "AI Bot request failed", "error");
    } finally {
      setAiBotBusy(false);
    }
  };

  const handlePostAiResultAsComment = async () => {
    if (!aiBotResult || aiBotBusy || !canComment) return;
    setAiBotBusy(true);
    try {
      const body = `🤖 **${aiBotResult.bot_name}**\n\n${aiBotResult.content}`;
      const created = await api.comments.create(issue.id, { body });
      setComments((prev) => [...prev, created]);
      toast("Posted AI reply as comment", "success");
    } catch (error) {
      toast(error instanceof Error ? error.message : "Could not post comment", "error");
    } finally {
      setAiBotBusy(false);
    }
  };

  // Following a link away from the issue would drop any of this.
  const unsaved = Boolean(draft) || descriptionDraft !== null || editingCommentId !== null ||
    newComment.replace(/<p>(\s|&nbsp;|<br[^>]*>)*<\/p>/g, "").trim() !== "" ||
    isUpdating || isSubmittingComment || isSavingCommentEdit ||
    descriptionUpload.pending || commentUpload.pending || commentEditUpload.pending ||
    (flagPromptOpen && flagReasonDraft.trim() !== "") || aiBotPrompt.trim() !== "";

  const modal = (
    <Modal
      isOpen={isOpen}
      onClose={() => {
        if (isUpdating) return;
        setMoreActionsOpen(false);
        if (draft) cancelEditing();
        else if (descriptionDraft !== null) cancelDescriptionEdit();
        else onClose();
      }}
      onKeyDown={event => {
        if (
          isUpdating ||
          confirmDelete ||
          event.defaultPrevented ||
          event.repeat ||
          event.ctrlKey ||
          event.metaKey ||
          event.altKey ||
          event.shiftKey ||
          (event.target instanceof Element &&
            (event.target.closest("dialog") !== event.currentTarget ||
             event.target.closest("input,textarea,select,[contenteditable=true]")))
        ) {
          return;
        }
        if (canComment && event.key.toLowerCase() === "m") {
          event.preventDefault();
          flushSync(() => {
            setActivityView("comments");
            setCommentOpen(true);
          });
          // A composer that was already open does not focus itself again; a new one does.
          event.currentTarget.querySelector<HTMLElement>('[role="textbox"][aria-label="Write a comment"]')?.focus();
          return;
        }
        if (draft && user && event.key === "l") {
          event.preventDefault();
          if (!draft.assignee_ids.includes(user.id)) {
            changeDraft({ assignee_ids: [...draft.assignee_ids, user.id] });
          }
        }
      }}
      title={issue.identifier}
      description={issue.project_key}
      headerContent={
        <nav aria-label="Issue breadcrumb" className="flex min-w-0 items-center gap-1.5 text-sm font-medium text-muted-foreground">
          {issue.parent_issue_id && parentIssue.data ? (
            <>
              <Link
                to={issuePath(parentIssue.data.id)}
                className="inline-flex min-w-0 items-center gap-1.5 rounded-md px-1 py-0.5 text-muted-foreground transition-colors hover:bg-accent hover:text-foreground"
                title={parentIssue.data.title}
              >
                <IssueTypeIcon type={parentIssue.data.type} className="h-3.5 w-3.5 shrink-0" />
                <span className="truncate font-mono text-xs">{parentIssue.data.identifier}</span>
              </Link>
              <span className="select-none text-muted-foreground/50" aria-hidden="true">/</span>
            </>
          ) : issue.project_key ? (
            <>
              <span className="truncate px-0.5 font-mono text-xs text-muted-foreground">
                {issue.project_key}
              </span>
              <span className="select-none text-muted-foreground/50" aria-hidden="true">/</span>
            </>
          ) : null}
          <span className="inline-flex min-w-0 items-center gap-1.5 px-0.5 text-foreground">
            <IssueTypeIcon type={draft?.type ?? issue.type} className="h-3.5 w-3.5 shrink-0" />
            <span className="truncate font-mono text-xs font-semibold tracking-tight">{issue.identifier}</span>
          </span>
        </nav>
      }
      maxWidth="issue"
      variant={layoutMode}
      headerActions={
        <>
          {interactions.data && (
            <button
              type="button"
              disabled={interactionBusy}
              aria-pressed={interactions.data.watching}
              aria-label={interactions.data.watching ? "Stop watching issue" : "Watch issue"}
              title={interactions.data.watching ? "Stop watching" : "Watch issue"}
              onClick={() => void handleToggleWatch()}
              className={cn(
                headerIconButtonClass,
                "gap-1.5 px-2.5 text-xs font-medium",
                interactions.data.watching && "border-primary/40 bg-primary/10 text-primary hover:bg-primary/15 hover:text-primary",
              )}
            >
              <Eye className="h-4 w-4" aria-hidden="true" />
              <span className="tabular-nums">{interactions.data.watcher_count}</span>
            </button>
          )}
          <button
            type="button"
            onClick={() => void handleCopyIssueLink()}
            aria-label="Copy issue link"
            title="Copy issue link"
            className={headerIconButtonClass}
          >
            <Share2 className="h-4 w-4" aria-hidden="true" />
          </button>
          <div className="relative" {...moreActionsMenu.container}>
            <button
              type="button"
              {...moreActionsMenu.trigger}
              aria-haspopup="menu"
              aria-label="More actions"
              title="More actions"
              onClick={() => setMoreActionsOpen((open) => !open)}
              className={cn(headerIconButtonClass, moreActionsOpen && "bg-accent text-foreground")}
            >
              <MoreHorizontal className="h-4 w-4" aria-hidden="true" />
            </button>
            {moreActionsOpen && (
              <div
                {...moreActionsMenu.panel}
                role="menu"
                aria-label="Issue actions"
                className="absolute right-0 top-full z-40 mt-1.5 w-52 rounded-xl border border-border bg-popover p-1.5 text-sm shadow-lg"
              >
                {canEditIssues && (
                  issue.flagged ? (
                    <button
                      type="button"
                      role="menuitem"
                      disabled={flagBusy}
                      onMouseDown={(e) => e.preventDefault()}
                      onClick={() => {
                        setMoreActionsOpen(false);
                        void handleRemoveFlag();
                      }}
                      className="flex w-full items-center gap-2 rounded-lg px-2.5 py-2 text-left text-xs font-medium text-amber-700 transition-colors hover:bg-amber-500/10 disabled:opacity-50 dark:text-amber-300"
                    >
                      <Flag className="h-3.5 w-3.5 fill-current" aria-hidden="true" />
                      <span>Remove flag</span>
                    </button>
                  ) : (
                    <button
                      type="button"
                      role="menuitem"
                      disabled={flagBusy}
                      onMouseDown={(e) => e.preventDefault()}
                      onClick={() => {
                        setMoreActionsOpen(false);
                        setFlagReasonDraft("");
                        setFlagPromptOpen(true);
                      }}
                      className="flex w-full items-center gap-2 rounded-lg px-2.5 py-2 text-left text-xs font-medium text-foreground transition-colors hover:bg-accent disabled:opacity-50"
                    >
                      <Flag className="h-3.5 w-3.5 text-muted-foreground" aria-hidden="true" />
                      <span>Add flag</span>
                    </button>
                  )
                )}
                {interactions.data && (
                  <button
                    type="button"
                    role="menuitem"
                    disabled={interactionBusy}
                    onMouseDown={(e) => e.preventDefault()}
                    onClick={() => {
                      setMoreActionsOpen(false);
                      void handleToggleVote();
                    }}
                    className="flex w-full items-center justify-between gap-2 rounded-lg px-2.5 py-2 text-left text-xs font-medium text-foreground transition-colors hover:bg-accent disabled:opacity-50"
                  >
                    <span className="inline-flex items-center gap-2">
                      <ThumbsUp
                        className={cn("h-3.5 w-3.5", interactions.data.voted ? "text-primary" : "text-muted-foreground")}
                        aria-hidden="true"
                      />
                      <span>{interactions.data.voted ? "Remove vote" : "Vote for issue"}</span>
                    </span>
                    <span className="rounded bg-secondary px-1.5 py-0.5 text-[11px] tabular-nums text-muted-foreground">
                      {interactions.data.vote_count}
                    </span>
                  </button>
                )}
                {aiBotStatus.data?.enabled && (
                  <button
                    type="button"
                    role="menuitem"
                    onMouseDown={(e) => e.preventDefault()}
                    onClick={() => {
                      setMoreActionsOpen(false);
                      setAiBotOpen((open) => !open);
                    }}
                    className="flex w-full items-center gap-2 rounded-lg px-2.5 py-2 text-left text-xs font-medium text-primary transition-colors hover:bg-primary/10"
                  >
                    <Bot className="h-3.5 w-3.5" aria-hidden="true" />
                    <span>Ask {aiBotStatus.data.bot_name}</span>
                  </button>
                )}
                <button
                  type="button"
                  role="menuitem"
                  onMouseDown={(e) => e.preventDefault()}
                  onClick={() => {
                    setMoreActionsOpen(false);
                    void handleCopyAgentContext();
                  }}
                  className="flex w-full items-center gap-2 rounded-lg px-2.5 py-2 text-left text-xs font-medium text-foreground transition-colors hover:bg-accent"
                >
                  <Sparkles className="h-3.5 w-3.5 text-muted-foreground" aria-hidden="true" />
                  <span>Copy for AI</span>
                </button>
                {canEditIssues && (
                  <>
                    <div className="my-1 border-t border-border/60" />
                    <button
                      type="button"
                      role="menuitem"
                      disabled={cloneBusy}
                      onMouseDown={(e) => e.preventDefault()}
                      onClick={() => {
                        setMoreActionsOpen(false);
                        void handleClone();
                      }}
                      className="flex w-full items-center gap-2 rounded-lg px-2.5 py-2 text-left text-xs font-medium text-foreground transition-colors hover:bg-accent disabled:opacity-50"
                    >
                      <Copy className="h-3.5 w-3.5 text-muted-foreground" aria-hidden="true" />
                      <span>Clone issue</span>
                    </button>
                    <button
                      type="button"
                      role="menuitem"
                      onMouseDown={(e) => e.preventDefault()}
                      onClick={() => {
                        setMoreActionsOpen(false);
                        setTargetProjectId("");
                        setTargetStatusId("");
                        setMoveOpen(true);
                      }}
                      className="flex w-full items-center gap-2 rounded-lg px-2.5 py-2 text-left text-xs font-medium text-foreground transition-colors hover:bg-accent"
                    >
                      <ArrowRightLeft className="h-3.5 w-3.5 text-muted-foreground" aria-hidden="true" />
                      <span>Move to project</span>
                    </button>
                  </>
                )}
              </div>
            )}
          </div>
          <button
            type="button"
            onClick={toggleLayoutMode}
            aria-label={layoutMode === "drawer" ? "Switch to centered modal" : "Switch to side drawer"}
            title={layoutMode === "drawer" ? "Switch to centered modal" : "Switch to side drawer"}
            className={headerIconButtonClass}
          >
            {layoutMode === "drawer" ? <Maximize2 className="h-4 w-4" aria-hidden="true" /> : <Minimize2 className="h-4 w-4" aria-hidden="true" />}
          </button>
        </>
      }
    >
      <form className="space-y-5" onSubmit={handleSave}>
        <fieldset disabled={isUpdating} className="min-w-0 space-y-5">
          <header className="space-y-3">
            <div className={cn("flex flex-wrap items-start justify-between gap-3", layoutMode === "drawer" && "flex-col")}>
              <div className={cn("space-y-2", layoutMode === "drawer" ? "w-full min-w-0" : "min-w-[16rem] flex-1")}>
                {draft ? (
                  <label className="block space-y-1.5">
                    <span className="text-xs font-medium text-muted-foreground">{"Title"}</span>
                    <input
                      type="text"
                      // biome-ignore lint/a11y/noAutofocus: title input mounts only after user explicitly clicks Edit
                      autoFocus
                      required
                      maxLength={255}
                      value={draft.title}
                      onChange={event => changeDraft({ title: event.target.value })}
                      className="w-full rounded-lg border border-input bg-background px-3 py-2 text-xl font-semibold tracking-tight text-foreground shadow-sm outline-none transition-[border-color,box-shadow] focus:border-primary focus:ring-2 focus:ring-primary/20"
                    />
                  </label>
                ) : (
                  <h3 className="min-w-0 break-words text-2xl font-semibold tracking-tight text-foreground">
                    {issue.title}
                  </h3>
                )}
                <div className="flex flex-wrap items-center gap-1.5">
                  <MetaChip>{statusName}</MetaChip>
                  <MetaChip>{draft?.priority ?? issue.priority}</MetaChip>
                  <MetaChip>
                    <span className="inline-flex items-center gap-1">
                      <IssueTypeIcon type={draft?.type ?? issue.type} className="h-3 w-3" />
                      <span>{draft?.type ?? issue.type}</span>
                    </span>
                  </MetaChip>
                  {(draft?.resolution ?? issue.resolution) && (
                    <MetaChip>{draft?.resolution ?? issue.resolution}</MetaChip>
                  )}
                  {issue.flagged && (
                    <span
                      className="inline-flex items-center gap-1 rounded-md border border-amber-500/40 bg-amber-500/15 px-2 py-0.5 text-xs font-semibold text-amber-700 dark:text-amber-300"
                      title={issue.flag_reason || "Flagged impediment"}
                    >
                      <Flag className="h-3 w-3 fill-current" aria-hidden="true" />
                      Flagged
                    </span>
                  )}
                  {(draft?.security_level ?? issue.security_level) && (draft?.security_level ?? issue.security_level) !== "workspace" && (
                    <MetaChip>
                      <span className="inline-flex items-center gap-1">
                        <Lock className="h-3 w-3" aria-hidden="true" />
                        <span>{securityLabel}</span>
                      </span>
                    </MetaChip>
                  )}
                  {draft && isDirty && (
                    <span className="inline-flex items-center rounded-md border border-warning/30 bg-warning/10 px-2 py-0.5 text-xs font-medium text-warning">
                      Unsaved changes
                    </span>
                  )}
                </div>
              </div>

              <div className={cn("flex flex-wrap items-center gap-1.5", layoutMode === "drawer" ? "justify-start" : "justify-end")}>
                {draft ? (
                  <React.Fragment key="editing-actions">
                    <Button key="save-issue" type="submit" size="sm" isLoading={isUpdating} disabled={descriptionUpload.pending}>
                      {"Save"}
                    </Button>
                    <Button key="cancel-edit" type="button" variant="outline" size="sm" onClick={cancelEditing}>
                      {"Cancel"}
                    </Button>
                    {canDeleteIssues && (
                      <Button
                        key="delete-issue"
                        type="button"
                        variant="ghost"
                        size="icon"
                        onClick={() => setConfirmDelete(true)}
                        className="text-destructive hover:bg-destructive/10 hover:text-destructive"
                        title="Delete issue"
                        aria-label="Delete issue"
                      >
                        <Trash2 className="h-4 w-4" />
                      </Button>
                    )}
                  </React.Fragment>
                ) : (
                  <React.Fragment key="viewing-actions">
                    <Button
                      key="edit-issue"
                      type="button"
                      size="sm"
                      className="gap-1.5"
                      disabled={!canEditIssues}
                      title={!canEditIssues ? "You do not have permission to edit issues" : undefined}
                      onClick={startEditing}
                    >
                      <Pencil className="h-3.5 w-3.5" aria-hidden="true" />
                      {"Edit issue"}
                    </Button>
                  </React.Fragment>
                )}
              </div>
            </div>
            {aiBotOpen && aiBotStatus.data?.enabled && (
              <div className="space-y-3 rounded-xl border border-primary/30 bg-primary/5 p-3.5 text-xs">
                <div className="flex flex-wrap items-center justify-between gap-2">
                  <div className="flex items-center gap-2 font-semibold text-foreground">
                    <Bot className="h-4 w-4 text-primary" aria-hidden="true" />
                    <span>{aiBotStatus.data.bot_name}</span>
                    <span className="rounded bg-card px-1.5 py-0.5 font-mono text-[10px] font-normal text-muted-foreground">
                      {aiBotStatus.data.model}
                    </span>
                  </div>
                  <div className="flex flex-wrap items-center gap-1.5">
                    <Button
                      type="button"
                      size="xs"
                      variant="outline"
                      disabled={aiBotBusy}
                      onClick={() => void handleAiBotAssist("summarize")}
                    >
                      Summarize
                    </Button>
                    <Button
                      type="button"
                      size="xs"
                      variant="outline"
                      disabled={aiBotBusy}
                      onClick={() => void handleAiBotAssist("triage")}
                    >
                      Triage
                    </Button>
                    <Button
                      type="button"
                      size="xs"
                      variant="outline"
                      disabled={aiBotBusy}
                      onClick={() => void handleAiBotAssist("suggest_reply")}
                    >
                      Suggest reply
                    </Button>
                    <Button
                      type="button"
                      size="xs"
                      variant="outline"
                      disabled={aiBotBusy}
                      onClick={() => void handleAiBotAssist("break_down")}
                    >
                      Break down
                    </Button>
                    <Button
                      type="button"
                      size="xs"
                      variant="ghost"
                      disabled={aiBotBusy}
                      onClick={() => setAiBotOpen(false)}
                    >
                      Close
                    </Button>
                  </div>
                </div>
                <div className="flex items-center gap-2">
                  <input
                    type="text"
                    aria-label={`Ask ${aiBotStatus.data.bot_name}`}
                    placeholder={`Ask ${aiBotStatus.data.bot_name} anything about this ticket…`}
                    value={aiBotPrompt}
                    disabled={aiBotBusy}
                    onChange={(e) => setAiBotPrompt(e.target.value)}
                    onKeyDown={(e) => {
                      if (e.key === "Enter") {
                        e.preventDefault();
                        void handleAiBotAssist("ask");
                      }
                    }}
                    className="h-8 min-w-0 flex-1 rounded-md border border-input bg-background px-2.5 text-xs text-foreground"
                  />
                  <Button
                    type="button"
                    size="xs"
                    isLoading={aiBotBusy}
                    disabled={!aiBotPrompt.trim()}
                    onClick={() => void handleAiBotAssist("ask")}
                  >
                    Ask
                  </Button>
                </div>
                {aiBotStatus.data.auto_reply_mentions && (
                  <p className="text-[11px] text-muted-foreground">
                    Tip: mention <code className="rounded bg-card px-1 py-0.5 font-mono">@{aiBotStatus.data.bot_handle}</code> in any comment for an automatic reply.
                  </p>
                )}
                {aiBotResult && (
                  <div className="space-y-2 rounded-lg border border-border bg-card p-3">
                    <div className="prose prose-sm max-w-none dark:prose-invert">
                      <Markdown text={aiBotResult.content} />
                    </div>
                    <div className="flex flex-wrap items-center justify-end gap-1.5 border-t border-border/60 pt-2">
                      <Button
                        type="button"
                        size="xs"
                        variant="outline"
                        onClick={async () => {
                          try {
                            await navigator.clipboard.writeText(aiBotResult.content);
                            toast("Copied AI response", "success");
                          } catch {
                            toast("Could not copy response", "error");
                          }
                        }}
                      >
                        Copy
                      </Button>
                      {canEditIssues && parsedAiSubtasks.length > 0 && (
                        <Button
                          type="button"
                          size="xs"
                          variant="secondary"
                          isLoading={creatingAiSubtasks}
                          disabled={aiBotBusy}
                          onClick={() => void handleCreateAiSubtasks()}
                        >
                          Create {parsedAiSubtasks.length} subtask
                          {parsedAiSubtasks.length === 1 ? "" : "s"}
                        </Button>
                      )}
                      {canComment && (
                        <Button
                          type="button"
                          size="xs"
                          isLoading={aiBotBusy}
                          onClick={() => void handlePostAiResultAsComment()}
                        >
                          Post as comment
                        </Button>
                      )}
                    </div>
                  </div>
                )}
              </div>
            )}
            {issue.flagged && (
              <div
                role="status"
                className="flex flex-wrap items-center justify-between gap-2 rounded-lg border border-amber-500/40 bg-amber-500/10 px-3 py-2 text-xs text-amber-800 dark:text-amber-200"
              >
                <div className="flex min-w-0 items-center gap-2">
                  <Flag className="h-3.5 w-3.5 shrink-0 fill-current text-amber-600 dark:text-amber-400" aria-hidden="true" />
                  <span className="font-semibold">Flagged</span>
                  {issue.flag_reason && (
                    <span className="min-w-0 break-words text-amber-900/90 dark:text-amber-100/90">
                      — {issue.flag_reason}
                    </span>
                  )}
                </div>
                {canEditIssues && (
                  <Button
                    type="button"
                    size="xs"
                    variant="ghost"
                    isLoading={flagBusy}
                    onClick={() => void handleRemoveFlag()}
                    className="text-amber-800 hover:bg-amber-500/20 dark:text-amber-200"
                  >
                    Remove flag
                  </Button>
                )}
              </div>
            )}
            {canEditIssues && !issue.flagged && flagPromptOpen && (
              <div className="flex flex-wrap items-center gap-2 rounded-lg border border-amber-500/35 bg-amber-500/5 px-3 py-2 text-xs">
                <Flag className="h-3.5 w-3.5 shrink-0 text-amber-600 dark:text-amber-400" aria-hidden="true" />
                <input
                  type="text"
                  aria-label="Flag reason (optional)"
                  placeholder="Optional reason (e.g. Waiting on dependency)…"
                  maxLength={240}
                  value={flagReasonDraft}
                  onChange={(event) => setFlagReasonDraft(event.target.value)}
                  onKeyDown={(event) => {
                    if (event.key === "Enter") {
                      event.preventDefault();
                      void handleAddFlag();
                    } else if (event.key === "Escape") {
                      event.preventDefault();
                      event.stopPropagation();
                      setFlagPromptOpen(false);
                    }
                  }}
                  className="h-8 min-w-[12rem] flex-1 rounded-md border border-input bg-background px-2.5 text-xs text-foreground"
                />
                <Button
                  type="button"
                  size="xs"
                  isLoading={flagBusy}
                  onClick={() => void handleAddFlag()}
                  className="gap-1 bg-amber-600 text-white hover:bg-amber-700"
                >
                  <Flag className="h-3 w-3" aria-hidden="true" />
                  Flag issue
                </Button>
                <Button
                  type="button"
                  size="xs"
                  variant="ghost"
                  disabled={flagBusy}
                  onClick={() => {
                    setFlagPromptOpen(false);
                    setFlagReasonDraft("");
                  }}
                >
                  Cancel
                </Button>
              </div>
            )}
            {saveError && <p role="alert" className="text-sm text-destructive">{saveError}</p>}
          </header>

          <div className="grid min-w-0 items-start gap-5 lg:grid-cols-[minmax(0,1fr)_minmax(16.5rem,20rem)]">
            <div className="min-w-0 space-y-5">
              <section className="space-y-2 rounded-xl border border-border/70 bg-background/40 p-4">
                <div className="flex items-center justify-between gap-2">
                  <h3 className="text-sm font-semibold text-foreground">{"Description"}</h3>
                  {!draft && descriptionDraft === null && issue.description && canEditIssues && (
                    <button
                      type="button"
                      onClick={() => setDescriptionDraft(issue.description ?? "")}
                      className="text-xs font-medium text-primary hover:underline"
                    >
                      Edit description
                    </button>
                  )}
                </div>
                {draft || (canEditIssues && descriptionDraft !== null) ? (
                  <>
                    <CompactRichEditor
                      label="Edit description"
                      initialContent={draft?.description ?? descriptionDraft ?? ""}
                      onChange={description => draft ? changeDraft({ description }) : setDescriptionDraft(description)}
                      placeholder="Write a description… Type @ to mention a member or doc"
                      mentionMembers={members.data ?? []}
                      mentionDocs={docs.data ?? []}
                      autoFocus={!draft}
                      disabled={isUpdating}
                      onPendingChange={descriptionUpload.onPendingChange}
                    />
                    {!draft && (
                      <>
                        {descriptionError && <p role="alert" className="text-sm text-destructive">{descriptionError}</p>}
                        <div className="flex items-center gap-2">
                          <Button type="button" size="sm" onClick={handleSaveDescription} isLoading={isUpdating} disabled={descriptionUpload.pending}>Save</Button>
                          <Button type="button" size="sm" variant="ghost" onClick={cancelDescriptionEdit}>Cancel</Button>
                        </div>
                      </>
                    )}
                  </>
                ) : issue.description ? (
                  <div className="prose-issue text-sm leading-relaxed text-foreground">
                    <Markdown text={issue.description} />
                  </div>
                ) : canEditIssues ? (
                  <button
                    type="button"
                    onClick={() => setDescriptionDraft("")}
                    className="w-full rounded-lg border border-input bg-background px-3 py-2 text-left text-sm text-muted-foreground hover:border-primary/40 hover:text-foreground"
                  >
                    Add a description…
                  </button>
                ) : (
                  <p className="text-sm text-muted-foreground">
                    No description yet.
                  </p>
                )}
              </section>

              <section className="space-y-4">
                <Attachments issue={issue.id} readOnly={!canEditIssues} />
                <IssueRelationsPanel
                  issue={issue}
                  statuses={statuses}
                  config={cfg}
                  readOnly={!canEditIssues}
                  onChanged={() => onIssueUpdated(issue)}
                />
              </section>

              <IssueActivitySection
                activityView={activityView}
                onActivityViewChange={setActivityView}
                comments={comments}
                linkedCommentId={linkedCommentId}
                linkedCommentRef={linkedCommentRef}
                userId={user?.id}
                userName={user?.name}
                userAvatarUrl={user?.avatar_url}
                memberRole={role}
                canEditIssues={canEditIssues}
                canComment={canComment}
                editingCommentId={editingCommentId}
                editingCommentBody={editingCommentBody}
                isSavingCommentEdit={isSavingCommentEdit}
                onStartEditComment={comment => {
                  setEditingCommentId(comment.id);
                  setEditingCommentBody(comment.body);
                }}
                onChangeEditingCommentBody={setEditingCommentBody}
                onCancelEditComment={() => {
                  setEditingCommentId(null);
                  setEditingCommentBody("");
                }}
                onSaveCommentEdit={id => void handleSaveCommentEdit(id)}
                onRequestDeleteComment={setDeletingCommentId}
                commentOpen={commentOpen}
                onCommentOpenChange={setCommentOpen}
                newComment={newComment}
                onNewCommentChange={setNewComment}
                onAddComment={handleAddComment}
                isSubmittingComment={isSubmittingComment}
                isCommentUploadPending={commentUpload.pending}
                onCommentUploadPendingChange={commentUpload.onPendingChange}
                isCommentEditUploadPending={commentEditUpload.pending}
                onCommentEditUploadPendingChange={commentEditUpload.onPendingChange}
                members={members.data ?? []}
                docs={docs.data ?? []}
                historyPending={history.isPending}
                historyError={history.isError}
                historyEntries={historyEntries}
                onRetryHistory={() => void history.refetch()}
              />
            </div>

            <aside
              aria-label={"Issue details"}
              className="min-w-0 space-y-1 rounded-xl border border-border/70 bg-secondary/25 p-3 sm:p-4 lg:sticky lg:top-0"
            >
              <div className="mb-1 flex items-center justify-between gap-2 px-0.5">
                <h3 className="text-sm font-semibold text-foreground">{"Issue details"}</h3>
                {!draft && canEditIssues && (
                  <button
                    type="button"
                    onClick={startEditing}
                    className="text-xs font-medium text-primary hover:underline"
                  >
                    Edit fields
                  </button>
                )}
              </div>

              <dl className="min-w-0">
                <PropertyRow label={"Status"}>
                  {draft ? (
                    <SelectBox
                      fullWidth
                      aria-label={"Status"}
                      value={draft.status_id}
                      unavailableLabel={issue.status_name}
                      onChange={event => changeDraft({ status_id: event.target.value })}
                      disabled={isUpdating}
                    >
                      {statuses.map(status => (
                        <option key={status.id} value={status.id}>{status.name}</option>
                      ))}
                    </SelectBox>
                  ) : statusName}
                </PropertyRow>

                <PropertyRow label={"Priority"}>
                  {draft ? (
                    <SelectBox
                      fullWidth
                      aria-label={"Priority"}
                      value={draft.priority}
                      onChange={event => changeDraft({ priority: event.target.value })}
                      disabled={isUpdating}
                    >
                      {Array.from(new Set([issue.priority, ...(cfg?.priorities ?? [])])).map(value => (
                        <option key={value}>{value}</option>
                      ))}
                    </SelectBox>
                  ) : issue.priority}
                </PropertyRow>

                <PropertyRow label={"Type"}>
                  {draft ? (
                    <SelectBox
                      fullWidth
                      aria-label={"Type"}
                      value={draft.type}
                      onChange={event => changeDraft({ type: event.target.value })}
                      disabled={isUpdating}
                    >
                      {Array.from(new Set([issue.type, draft.type, ...(cfg?.types ?? [])])).map(value => (
                        <option key={value} value={value}>{value}</option>
                      ))}
                    </SelectBox>
                  ) : issue.type}
                </PropertyRow>

                <PropertyRow label="Assignees">
                  {draft ? (
                    <div className="space-y-1.5">
                      <AssigneePicker
                        members={members.data ?? []}
                        selectedIds={draft.assignee_ids}
                        onChange={assignee_ids => changeDraft({ assignee_ids })}
                        disabled={isUpdating || members.isError}
                        loading={members.isPending}
                        currentUserId={user?.id}
                      />
                      {members.isError && (
                        <button type="button" className="block text-xs text-primary underline" onClick={() => void members.refetch()}>
                          Retry assignees
                        </button>
                      )}
                    </div>
                  ) : (() => {
                    const list = issueAssignees(issue);
                    if (list.length === 0) return <span className="text-muted-foreground">Unassigned</span>;
                    return (
                      <div className="flex flex-wrap gap-1.5">
                        {list.map((assignee) => (
                          <span
                            key={assignee.user_id}
                            className="inline-flex items-center gap-1.5 rounded-full bg-secondary/70 py-0.5 pl-1 pr-2 text-xs"
                          >
                            <Avatar name={assignee.name} src={assignee.avatar_url} size="sm" className="h-5 w-5 text-[10px]" />
                            <span>{assignee.name}</span>
                          </span>
                        ))}
                      </div>
                    );
                  })()}
                </PropertyRow>

                <PropertyRow label="Sprint">
                  {draft ? (
                    <div className="space-y-1.5">
                      <SelectBox
                        fullWidth
                        aria-label="Sprint"
                        value={draft.sprint_id ?? ""}
                        unavailableLabel="Current sprint"
                        disabled={isUpdating || sprints.isPending || sprints.isError}
                        onChange={event => changeDraft({ sprint_id: event.target.value || null })}
                      >
                        <option value="">{sprints.isPending ? "Loading sprints…" : "No sprint"}</option>
                        {sprints.data
                          ?.filter(sprint => sprint.status !== "completed" || sprint.id === issue.sprint_id)
                          .map(sprint => (
                            <option key={sprint.id} value={sprint.id}>{sprint.name}</option>
                          ))}
                      </SelectBox>
                      {sprints.isError && (
                        <button type="button" className="text-xs text-primary underline" onClick={() => void sprints.refetch()}>
                          Retry sprints
                        </button>
                      )}
                    </div>
                  ) : sprintName}
                </PropertyRow>

                {(projectBoards.data?.length ?? 0) > 1 && (
                  <PropertyRow label="Board">
                    {draft ? (
                      <SelectBox
                        fullWidth
                        aria-label="Board"
                        value={draft.board_id ?? ""}
                        unavailableLabel={boardName}
                        disabled={isUpdating || projectBoards.isPending}
                        onChange={event => changeDraft({ board_id: event.target.value || null })}
                      >
                        {projectBoards.data?.map(board => (
                          <option key={board.id} value={board.id}>
                            {board.name}
                            {board.is_default ? " (default)" : ""}
                          </option>
                        ))}
                      </SelectBox>
                    ) : boardName}
                  </PropertyRow>
                )}

                <PropertyRow label="Resolution">
                  {draft ? (
                    <SelectBox
                      fullWidth
                      aria-label="Resolution"
                      value={draft.resolution ?? ""}
                      onChange={event => changeDraft({ resolution: event.target.value || null })}
                      disabled={isUpdating}
                    >
                      <option value="">Unresolved</option>
                      {RESOLUTION_OPTIONS.map(res => (
                        <option key={res} value={res}>{res}</option>
                      ))}
                    </SelectBox>
                  ) : (
                    issue.resolution ?? "Unresolved"
                  )}
                </PropertyRow>

                <PropertyRow label="Component">
                  {draft ? (
                    <SelectBox
                      fullWidth
                      aria-label="Component"
                      value={draft.component_id ?? ""}
                      unavailableLabel="Assigned component"
                      disabled={isUpdating || components.isPending}
                      onChange={event => changeDraft({ component_id: event.target.value || null })}
                    >
                      <option value="">{components.isPending ? "Loading components…" : "None"}</option>
                      {components.data?.map(comp => (
                        <option key={comp.id} value={comp.id}>{comp.name}</option>
                      ))}
                    </SelectBox>
                  ) : componentName}
                </PropertyRow>

                <PropertyRow label="Release">
                  {draft ? (
                    <SelectBox
                      fullWidth
                      aria-label="Release"
                      value={draft.release_id ?? ""}
                      unavailableLabel="Assigned release"
                      disabled={isUpdating || releases.isPending}
                      onChange={event => changeDraft({ release_id: event.target.value || null })}
                    >
                      <option value="">{releases.isPending ? "Loading releases…" : "None"}</option>
                      {releases.data?.map(rel => (
                        <option key={rel.id} value={rel.id}>{rel.name}</option>
                      ))}
                    </SelectBox>
                  ) : releaseName}
                </PropertyRow>

                <PropertyRow label="Start date">
                  {draft ? (
                    <DateField
                      label="Start date"
                      hideLabel
                      value={draft.start_date ?? ""}
                      onChange={date => changeDraft({ start_date: date || null })}
                    />
                  ) : (
                    issue.start_date ? formatDate(issue.start_date.slice(0, 10)) : "—"
                  )}
                </PropertyRow>

                <PropertyRow label="Due date">
                  {draft ? (
                    <DateField
                      label="Due date"
                      hideLabel
                      value={draft.due_date ?? ""}
                      onChange={date => changeDraft({ due_date: date || null })}
                    />
                  ) : (
                    issue.due_date ? formatDate(issue.due_date.slice(0, 10)) : "—"
                  )}
                </PropertyRow>

                <PropertyRow label="Security">
                  {draft ? (
                    <SelectBox
                      fullWidth
                      aria-label="Security level"
                      value={draft.security_level}
                      onChange={event => changeDraft({ security_level: event.target.value as "workspace" | "members" | "admins" })}
                      disabled={isUpdating}
                    >
                      {SECURITY_LEVELS.map(level => (
                        <option key={level.value} value={level.value}>{level.label}</option>
                      ))}
                    </SelectBox>
                  ) : securityLabel}
                </PropertyRow>

                <PropertyRow label={"Labels"} align="start">
                  {draft ? (
                    <ProjectLabelPicker
                      selected={draft.labels}
                      toggle={id => changeDraft({
                        labels: draft.labels.includes(id)
                          ? draft.labels.filter(label => label !== id)
                          : [...draft.labels, id].sort(),
                      })}
                    />
                  ) : issue.labels?.length ? (
                    <div className="flex flex-wrap gap-1.5">
                      {issue.labels.map(label => <LabelBadge key={label.id} label={label} />)}
                    </div>
                  ) : (
                    <span className="text-muted-foreground">No labels</span>
                  )}
                </PropertyRow>

                {draft ? (
                  <div className="border-b border-border/40 py-2.5 last:border-b-0">
                    <CustomFields
                      fields={cfg?.fields ?? []}
                      kind={draft.type}
                      values={draft.custom_values}
                      change={custom_values => changeDraft({ custom_values })}
                    />
                  </div>
                ) : visibleFields.length > 0 ? (
                  visibleFields.map(field => {
                    const value = issue.custom_values?.[field.id];
                    const options = Array.isArray(value)
                      ? value.map(option => field.option_labels?.[option] || option).join(", ")
                      : value;
                    const display = typeof options === "string" && !Array.isArray(value)
                      ? field.option_labels?.[options] || options
                      : options;
                    return (
                      <PropertyRow key={field.id} label={field.label}>
                        {display == null || display === "" ? "—" : display}
                      </PropertyRow>
                    );
                  })
                ) : null}

                {archivedValues.length > 0 && (
                  <details className="border-b border-border/40 py-2.5 text-sm last:border-b-0">
                    <summary className="cursor-pointer text-xs text-muted-foreground">Archived field values</summary>
                    <div className="mt-2 space-y-1">
                      {archivedValues.map(([id, value]) => (
                        <p key={id} className="text-sm">{id}: {String(value ?? "")}</p>
                      ))}
                    </div>
                  </details>
                )}

                <PropertyRow label="Reporter">
                  <span className="inline-flex items-center gap-2">
                    <Avatar name={issue.reporter_name} src={issue.reporter_avatar_url} size="sm" />
                    {issue.reporter_name}
                  </span>
                </PropertyRow>
              </dl>

              <p className="px-0.5 pt-2 text-xs text-muted-foreground">
                Created {formatRelativeTime(issue.created_at)}
              </p>
              <div className="space-y-2 pt-2">
                <IssueDevelopment issue={issue} canManageIntegrations={canManageIntegrations} canEditIssues={canEditIssues}
                  newTab={unsaved} onConnectCodingTool={onConnectCodingTool} onLeave={onLeave} />
                <IssueTimeTools issueId={issue.id} canEdit={canEditIssues}>
                  {draft ? (
                    <Input label="Story points" type="number" min={0} max={2147483647} step={1}
                      value={draft.story_points ?? ""}
                      onChange={event => changeDraft({ story_points: event.target.value === "" ? null : event.target.valueAsNumber })} />
                  ) : (
                    <dl><PropertyRow label="Story points">{issue.story_points ?? "—"}</PropertyRow></dl>
                  )}
                </IssueTimeTools>
                <IssueAutomation issueId={issue.id} />
              </div>
            </aside>
          </div>
        </fieldset>

        {draft && (
          <div className="sticky bottom-0 -mx-1 flex flex-wrap items-center justify-between gap-3 border-t border-border/70 bg-card/95 px-1 py-3 backdrop-blur supports-[backdrop-filter]:bg-card/80">
            <p className="text-xs text-muted-foreground">
              {descriptionUpload.pending
                ? "Waiting for the upload to finish before saving."
                : isDirty ? "You have unsaved changes." : "No changes yet."}
            </p>
            <div className="flex flex-wrap gap-2">
              <Button type="button" variant="outline" size="sm" onClick={cancelEditing} disabled={isUpdating}>
                {"Cancel"}
              </Button>
              <Button type="submit" size="sm" isLoading={isUpdating} disabled={!isDirty || descriptionUpload.pending}>
                {"Save"}
              </Button>
            </div>
          </div>
        )}
      </form>

      {confirmDelete && (
        <ConfirmAction
          title="Delete issue?"
          description={`“${issue.title}” will be archived.`}
          action="Delete issue"
          onCancel={() => setConfirmDelete(false)}
          onConfirm={handleDelete}
        />
      )}

      {moveOpen && (
        <MoveIssueModal
          isOpen={moveOpen}
          issueIdentifier={issue.identifier}
          moveBusy={moveBusy}
          projectsPending={workspaceProjects.isPending}
          projectsSuccess={workspaceProjects.isSuccess}
          otherProjects={otherProjects}
          targetProjectId={targetProjectId}
          onTargetProjectChange={projectId => {
            setTargetProjectId(projectId);
            setTargetStatusId("");
          }}
          statusesPending={targetProjectDetail.isPending}
          targetStatuses={targetStatuses}
          targetStatusId={targetStatusId}
          onTargetStatusChange={setTargetStatusId}
          onClose={() => setMoveOpen(false)}
          onSubmit={e => void handleMoveAcrossProjects(e)}
        />
      )}
      {deletingCommentId && (
        <ConfirmAction
          title="Delete comment"
          description="Permanently delete this comment? This action cannot be undone."
          action="Delete comment"
          onCancel={() => setDeletingCommentId(null)}
          onConfirm={() => void handleDeleteComment(deletingCommentId)}
        />
      )}
    </Modal>
  );

  // Rich text inside the issue uploads pasted or dropped media as attachments of this issue.
  return (
    <MediaUploadContext.Provider value={canEditIssues ? uploadMedia : null}>
      {modal}
    </MediaUploadContext.Provider>
  );
}
