import { useQuery, useQueryClient } from "@tanstack/react-query";
import {
  Archive,
  ArrowLeft,
  BadgeCheck,
  BookOpen,
  ChevronRight,
  Code2,
  Copy,
  Download,
  FileCode2,
  Folder,
  GitBranch as GitBranchIcon,
  GitCommitHorizontal,
  GitPullRequest,
  Globe,
  Lock,
  PlayCircle,
  Plus,
  Shield,
  Tag,
  Terminal,
  Trash2,
} from "lucide-react";
import { useEffect, useMemo, useRef, useState } from "react";
import { Link, useSearchParams } from "react-router-dom";
import { ActionsTab } from "../components/ActionsTab";
import { PullRequestsTab } from "../components/PullRequestsTab";
import { ActivityHeatmap, aggregateDailyCounts } from "../components/ui/ActivityHeatmap";
import { Button } from "../components/ui/Button";
import { ConfirmModal } from "../components/ui/ConfirmModal";
import { Input } from "../components/ui/Input";
import { Modal } from "../components/ui/Modal";
import { ProjectSpinner } from "../components/ui/ProjectSpinner";
import { SelectBox } from "../components/ui/SelectBox";
import { useToast } from "../components/ui/Toast";
import { useWorkspace } from "../context/WorkspaceContext";
import {
  type BranchProtectionRule,
  type GitCommitDetail,
  type GitRepository,
  gitApi,
} from "../lib/api/git";
import { cn, copyTextToClipboard } from "../lib/utils";

type CodeTab = "files" | "commits" | "pulls" | "actions" | "protection";

function formatBytes(bytes: number): string {
  if (bytes < 1024) return `${bytes} B`;
  if (bytes < 1024 * 1024) return `${(bytes / 1024).toFixed(1)} KiB`;
  return `${(bytes / (1024 * 1024)).toFixed(1)} MiB`;
}

function VisibilityBadge({ visibility }: { visibility: GitRepository["visibility"] }) {
  if (visibility === "public") {
    return (
      <span className="inline-flex items-center gap-1 rounded-full border border-emerald-500/30 bg-emerald-500/10 px-2 py-0.5 text-[11px] font-medium text-emerald-700 dark:text-emerald-300">
        <Globe className="h-3 w-3" aria-hidden="true" />
        Public
      </span>
    );
  }
  return (
    <span className="inline-flex items-center gap-1 rounded-full border border-border bg-secondary px-2 py-0.5 text-[11px] font-medium text-muted-foreground">
      <Lock className="h-3 w-3" aria-hidden="true" />
      {visibility === "private" ? "Private" : "Workspace"}
    </span>
  );
}

/** `linkProblem` says why the address could not be followed; the page then opens as usual. */
export function CodePage({ linkProblem }: { linkProblem?: string }) {
  const { currentProject, currentWorkspace } = useWorkspace();
  const { toast } = useToast();
  const client = useQueryClient();

  const canEdit =
    currentWorkspace?.role === "Owner" ||
    currentWorkspace?.role === "Admin" ||
    currentWorkspace?.role === "Member";
  const canManage =
    currentWorkspace?.role === "Owner" || currentWorkspace?.role === "Admin";

  const reposQueryKey = ["project-repositories", currentProject?.id];
  const reposQuery = useQuery({
    queryKey: reposQueryKey,
    enabled: Boolean(currentProject?.id),
    queryFn: () => gitApi.listRepositories(currentProject!.id),
  });
  const repos = reposQuery.data ?? [];

  // The address names what to show when the page opens; it is not followed after that.
  const [params] = useSearchParams();
  const [linked] = useState(() => linkProblem
    ? { repository: null, pull: null }
    : { repository: params.get("repository"), pull: params.get("pull") });
  const [linkedPull, setLinkedPull] = useState(linked.pull);

  const [selectedRepoId, setSelectedRepoId] = useState<string>(linked.repository ?? "");
  const activeRepo = useMemo(
    () => repos.find((r) => r.id === selectedRepoId) ?? repos[0] ?? null,
    [repos, selectedRepoId],
  );

  const [activeTab, setActiveTab] = useState<CodeTab>(linked.repository && linked.pull ? "pulls" : "files");
  // Whether the linked repository is missing is decided once, by the first current list.
  const linkChecked = useRef(linked.repository === null);
  const [repositoryMissing, setRepositoryMissing] = useState(false);
  const [problemDismissed, setProblemDismissed] = useState(false);
  useEffect(() => {
    if (linkChecked.current || !reposQuery.isSuccess || reposQuery.isFetching) return;
    linkChecked.current = true;
    if (reposQuery.data.some((r) => r.id === linked.repository)) return;
    setRepositoryMissing(true);
    setSelectedRepoId("");
    setActiveTab("files");
    setLinkedPull(null);
  }, [reposQuery.isSuccess, reposQuery.isFetching, reposQuery.data, linked.repository]);
  const problem = problemDismissed ? undefined : linkProblem ??
    (repositoryMissing ? "That repository is unavailable or you don’t have access." : undefined);
  const problemMessage = problem && <p role="alert" className="text-sm text-destructive">{problem}</p>;
  const [selectedRef, setSelectedRef] = useState<string>("");
  const [currentPath, setCurrentPath] = useState<string>("");
  const [selectedFile, setSelectedFile] = useState<string | null>(null);
  const [selectedCommitOid, setSelectedCommitOid] = useState<string | null>(null);

  // Create repo modal
  const [showCreateModal, setShowCreateModal] = useState(false);
  const [newName, setNewName] = useState("");
  const [newSlug, setNewSlug] = useState("");
  const [newDesc, setNewDesc] = useState("");
  const [newBranch, setNewBranch] = useState("main");
  const [newVisibility, setNewVisibility] = useState<"workspace" | "private" | "public">(
    "workspace",
  );
  const [newInitReadme, setNewInitReadme] = useState(true);
  const [creating, setCreating] = useState(false);

  // Delete repo modal
  const [showDeleteRepo, setShowDeleteRepo] = useState(false);

  // Branch protection form
  const [bpPattern, setBpPattern] = useState("main");
  const [bpRequirePr, setBpRequirePr] = useState(false);
  const [bpApprovals, setBpApprovals] = useState(1);
  const [bpStatusChecks, setBpStatusChecks] = useState(false);
  const [bpBlockForce, setBpBlockForce] = useState(true);
  const [bpBlockDelete, setBpBlockDelete] = useState(true);
  const [savingBp, setSavingBp] = useState(false);
  const [deleteBpTarget, setDeleteBpTarget] = useState<BranchProtectionRule | null>(null);

  const activeRepoId = activeRepo?.id;
  const activeRepoDefaultBranch = activeRepo?.default_branch;

  useEffect(() => {
    if (!activeRepoId) {
      setSelectedRef("");
      setCurrentPath("");
      setSelectedFile(null);
      setSelectedCommitOid(null);
      return;
    }
    setSelectedRef(activeRepoDefaultBranch ?? "main");
    setCurrentPath("");
    setSelectedFile(null);
    setSelectedCommitOid(null);
  }, [activeRepoId, activeRepoDefaultBranch]);

  const effectiveRef = selectedRef || activeRepo?.default_branch || "main";

  const branchesQuery = useQuery({
    queryKey: ["repo-branches", activeRepo?.id],
    enabled: Boolean(activeRepo?.id),
    queryFn: () => gitApi.listBranches(activeRepo!.id),
  });
  const tagsQuery = useQuery({
    queryKey: ["repo-tags", activeRepo?.id],
    enabled: Boolean(activeRepo?.id),
    queryFn: () => gitApi.listTags(activeRepo!.id),
  });
  const treeQuery = useQuery({
    queryKey: ["repo-tree", activeRepo?.id, effectiveRef, currentPath],
    enabled: Boolean(activeRepo?.id) && activeTab === "files" && !selectedFile,
    queryFn: () => gitApi.getTree(activeRepo!.id, effectiveRef, currentPath),
  });
  const blobQuery = useQuery({
    queryKey: ["repo-blob", activeRepo?.id, effectiveRef, selectedFile],
    enabled: Boolean(activeRepo?.id) && activeTab === "files" && Boolean(selectedFile),
    queryFn: () => gitApi.getBlob(activeRepo!.id, effectiveRef, selectedFile!),
  });

  const readmeEntry = useMemo(() => {
    if (currentPath !== "" || selectedFile) return null;
    return (
      (treeQuery.data ?? []).find(
        (e) => e.kind === "blob" && e.name.toLowerCase() === "readme.md",
      ) ?? null
    );
  }, [treeQuery.data, currentPath, selectedFile]);

  const readmeQuery = useQuery({
    queryKey: ["repo-readme", activeRepo?.id, effectiveRef, readmeEntry?.path],
    enabled: Boolean(activeRepo?.id && readmeEntry),
    queryFn: () => gitApi.getBlob(activeRepo!.id, effectiveRef, readmeEntry!.path),
  });

  const commitsQuery = useQuery({
    queryKey: ["repo-commits", activeRepo?.id, effectiveRef],
    enabled: Boolean(activeRepo?.id) && activeTab === "commits",
    queryFn: () => gitApi.listCommits(activeRepo!.id, effectiveRef, "", 100),
  });
  const commitCounts = useMemo(
    () => aggregateDailyCounts((commitsQuery.data ?? []).map((commit) => commit.authored_at)),
    [commitsQuery.data],
  );
  const commitDetailQuery = useQuery<GitCommitDetail>({
    queryKey: ["repo-commit-detail", activeRepo?.id, selectedCommitOid],
    enabled: Boolean(activeRepo?.id && selectedCommitOid) && activeTab === "commits",
    queryFn: () => gitApi.getCommitDetail(activeRepo!.id, selectedCommitOid!),
  });

  const protectionQuery = useQuery({
    queryKey: ["repo-protection", activeRepo?.id],
    enabled: Boolean(activeRepo?.id) && activeTab === "protection",
    queryFn: () => gitApi.listBranchProtection(activeRepo!.id),
  });

  const cloneUrl = activeRepo
    ? `${window.location.origin}${activeRepo.clone_path}`
    : "";

  async function copyText(text: string, label: string) {
    if (await copyTextToClipboard(text)) {
      toast(`${label} copied`, "success");
    } else {
      toast("Could not copy to clipboard", "error");
    }
  }

  async function handleCreateRepo(e: React.FormEvent) {
    e.preventDefault();
    if (!currentProject || !newName.trim() || creating) return;
    setCreating(true);
    try {
      const created = await gitApi.createRepository(currentProject.id, {
        name: newName.trim(),
        slug: newSlug.trim() || undefined,
        description: newDesc.trim() || undefined,
        default_branch: newBranch.trim() || "main",
        visibility: newVisibility,
        init_readme: newInitReadme,
      });
      setShowCreateModal(false);
      setNewName("");
      setNewSlug("");
      setNewDesc("");
      setNewBranch("main");
      setNewVisibility("workspace");
      setNewInitReadme(true);
      linkChecked.current = true;
      setProblemDismissed(true);
      await client.invalidateQueries({ queryKey: reposQueryKey });
      setSelectedRepoId(created.id);
      toast(`Repository "${created.name}" created`, "success");
    } catch (err) {
      toast(err instanceof Error ? err.message : "Could not create repository", "error");
    } finally {
      setCreating(false);
    }
  }

  async function handleToggleArchive() {
    if (!activeRepo) return;
    try {
      await gitApi.updateRepository(activeRepo.id, {
        is_archived: !activeRepo.is_archived,
      });
      await client.invalidateQueries({ queryKey: reposQueryKey });
      toast(
        activeRepo.is_archived ? "Repository unarchived" : "Repository archived (read-only)",
        "success",
      );
    } catch (err) {
      toast(err instanceof Error ? err.message : "Could not update repository", "error");
    }
  }

  async function handleDeleteRepo() {
    if (!activeRepo) return;
    try {
      await gitApi.deleteRepository(activeRepo.id);
      setShowDeleteRepo(false);
      setSelectedRepoId("");
      await client.invalidateQueries({ queryKey: reposQueryKey });
      toast(`Repository "${activeRepo.name}" deleted`, "success");
    } catch (err) {
      toast(err instanceof Error ? err.message : "Could not delete repository", "error");
    }
  }

  async function handleSaveProtection(e: React.FormEvent) {
    e.preventDefault();
    if (!activeRepo || !bpPattern.trim() || savingBp) return;
    setSavingBp(true);
    try {
      await gitApi.upsertBranchProtection(activeRepo.id, {
        branch_pattern: bpPattern.trim(),
        require_pr: bpRequirePr,
        required_approvals: bpApprovals,
        require_status_checks: bpStatusChecks,
        block_force_push: bpBlockForce,
        block_deletion: bpBlockDelete,
      });
      await client.invalidateQueries({ queryKey: ["repo-protection", activeRepo.id] });
      toast(`Branch protection saved for "${bpPattern.trim()}"`, "success");
    } catch (err) {
      toast(err instanceof Error ? err.message : "Could not save rule", "error");
    } finally {
      setSavingBp(false);
    }
  }

  async function handleDeleteProtection() {
    if (!activeRepo || !deleteBpTarget) return;
    try {
      await gitApi.deleteBranchProtection(activeRepo.id, deleteBpTarget.id);
      setDeleteBpTarget(null);
      await client.invalidateQueries({ queryKey: ["repo-protection", activeRepo.id] });
      toast("Branch protection rule removed", "success");
    } catch (err) {
      toast(err instanceof Error ? err.message : "Could not delete rule", "error");
    }
  }

  if (!currentProject) {
    return (
      <div className="mx-auto max-w-4xl py-12 text-center">
        <Code2 className="mx-auto mb-3 h-10 w-10 text-muted-foreground" aria-hidden="true" />
        {problemMessage}
        <h1 className="text-lg font-semibold">Select a project to browse Git repositories</h1>
        <p className="mt-1 text-sm text-muted-foreground">
          Choose an active project in the sidebar or create one on the{" "}
          <Link to="/projects" className="text-primary underline">
            Projects page
          </Link>
          .
        </p>
      </div>
    );
  }

  const breadcrumbs = currentPath ? currentPath.split("/") : [];
  const branches = branchesQuery.data ?? [];
  const tags = tagsQuery.data ?? [];
  const isEmptyRepo =
    !branchesQuery.isLoading && branches.length === 0 && (treeQuery.data?.length ?? 0) === 0;

  return (
    <div className="mx-auto max-w-6xl space-y-5">
      {/* Header */}
      <div className="flex flex-wrap items-start justify-between gap-3">
        <div>
          <h1 className="flex items-center gap-2 text-2xl font-bold tracking-tight">
            <Code2 className="h-6 w-6 text-primary" aria-hidden="true" />
            Code &amp; Git Repositories
          </h1>
          <p className="mt-0.5 text-sm text-muted-foreground">
            Self-hosted bare Git repositories for <strong>{currentProject.name}</strong> with Smart HTTP push/pull, commit diffs, archives, and branch protection.
          </p>
        </div>
        {canEdit && (
          <Button
            type="button"
            size="sm"
            onClick={() => setShowCreateModal(true)}
            className="gap-1.5"
          >
            <Plus className="h-4 w-4" aria-hidden="true" />
            New repository
          </Button>
        )}
      </div>

      {problemMessage}

      {reposQuery.isLoading ? (
        <ProjectSpinner size="md" message="Loading repositories…" />
      ) : repos.length === 0 ? (
        <div className="rounded-xl border border-dashed border-border bg-card p-10 text-center">
          <GitBranchIcon
            className="mx-auto mb-3 h-10 w-10 text-muted-foreground"
            aria-hidden="true"
          />
          <h2 className="text-base font-semibold">No Git repositories yet</h2>
          <p className="mx-auto mt-1 max-w-md text-sm text-muted-foreground">
            Create your first bare Git repository in <strong>{currentProject.name}</strong> to host source code directly alongside your issues, sprints, and releases.
          </p>
          {canEdit && (
            <div className="mt-4">
              <Button type="button" onClick={() => setShowCreateModal(true)} className="gap-1.5">
                <Plus className="h-4 w-4" aria-hidden="true" />
                Create first repository
              </Button>
            </div>
          )}
        </div>
      ) : activeRepo ? (
        <div className="space-y-4">
          {/* Repo Selector & Clone Bar */}
          <div className="rounded-xl border border-border/75 bg-card p-4 shadow-[var(--shadow-sm)]">
            <div className="flex flex-wrap items-center justify-between gap-3">
              <div className="flex flex-wrap items-center gap-2.5">
                <SelectBox
                  aria-label="Active repository"
                  value={activeRepo.id}
                  onChange={(e) => {
                    linkChecked.current = true;
                    setSelectedRepoId(e.target.value);
                    setProblemDismissed(true);
                    setLinkedPull(null);
                  }}
                  className="min-w-[200px] font-medium"
                >
                  {repos.map((r) => (
                    <option key={r.id} value={r.id}>
                      {r.name} ({r.slug})
                    </option>
                  ))}
                </SelectBox>
                <VisibilityBadge visibility={activeRepo.visibility} />
                {activeRepo.is_archived && (
                  <span className="inline-flex items-center gap-1 rounded-full border border-amber-500/40 bg-amber-500/10 px-2 py-0.5 text-[11px] font-medium text-amber-700 dark:text-amber-300">
                    <Archive className="h-3 w-3" aria-hidden="true" />
                    Archived
                  </span>
                )}
                <span className="text-xs text-muted-foreground">
                  {formatBytes(activeRepo.size_bytes)}
                </span>
              </div>

              <div className="flex flex-wrap items-center gap-2">
                {!isEmptyRepo && (
                  <a
                    href={gitApi.archiveUrl(activeRepo.id, effectiveRef)}
                    className="inline-flex h-8 items-center gap-1.5 rounded-lg border border-input bg-card px-3 text-xs font-medium text-foreground shadow-sm transition-colors hover:bg-accent"
                  >
                    <Download className="h-3.5 w-3.5" aria-hidden="true" />
                    .tar.gz
                  </a>
                )}
                {canEdit && (
                  <Button
                    type="button"
                    size="xs"
                    variant="outline"
                    onClick={() => void handleToggleArchive()}
                    className="gap-1"
                  >
                    <Archive className="h-3.5 w-3.5" aria-hidden="true" />
                    {activeRepo.is_archived ? "Unarchive" : "Archive"}
                  </Button>
                )}
                {canManage && (
                  <Button
                    type="button"
                    size="xs"
                    variant="outline"
                    onClick={() => setShowDeleteRepo(true)}
                    className="gap-1 text-destructive hover:bg-destructive/10"
                  >
                    <Trash2 className="h-3.5 w-3.5" aria-hidden="true" />
                    Delete
                  </Button>
                )}
              </div>
            </div>

            {activeRepo.description && (
              <p className="mt-2 text-sm text-muted-foreground">{activeRepo.description}</p>
            )}

            {/* HTTPS Clone Command Bar */}
            <div className="mt-3 flex flex-wrap items-center gap-2 rounded-lg border border-border/70 bg-secondary/35 px-3 py-2">
              <Terminal className="h-4 w-4 shrink-0 text-muted-foreground" aria-hidden="true" />
              <span className="text-xs font-semibold text-muted-foreground">HTTPS</span>
              <code className="min-w-0 flex-1 truncate font-mono text-xs text-foreground">
                {cloneUrl}
              </code>
              <Button
                type="button"
                size="xs"
                variant="outline"
                onClick={() => void copyText(cloneUrl, "Clone URL")}
                className="gap-1"
              >
                <Copy className="h-3 w-3" aria-hidden="true" />
                Copy URL
              </Button>
              <Button
                type="button"
                size="xs"
                variant="outline"
                onClick={() => void copyText(`git clone ${cloneUrl}`, "git clone command")}
                className="gap-1"
              >
                <Copy className="h-3 w-3" aria-hidden="true" />
                Copy clone
              </Button>
            </div>
            <p className="mt-1.5 text-[11px] text-muted-foreground">
              Authenticate pushes with your email &amp; password or a Personal Access Token (
              <code>kbx_pat_...</code>) from{" "}
              <Link to="/settings?view=personal" className="text-primary underline">
                Personal Settings
              </Link>
              .
              {activeRepo.visibility === "public" && (
                <>
                  {" "}
                  · ForgeFed Actor:{" "}
                  <button
                    type="button"
                    onClick={() =>
                      void copyText(
                        `${window.location.origin}/ap/repos/${activeRepo.workspace_slug}/${activeRepo.slug}`,
                        "ForgeFed Actor URL",
                      )
                    }
                    className="font-mono text-primary underline"
                  >
                    /ap/repos/{activeRepo.workspace_slug}/{activeRepo.slug}
                  </button>
                </>
              )}
            </p>
          </div>

          {/* Tabs + Branch/Tag Selector */}
          <div className="flex flex-wrap items-center justify-between gap-3 border-b border-border pb-2">
            <div className="flex flex-wrap items-center gap-1" role="tablist">
              {(
                [
                  { id: "files", label: "Files", icon: Code2 },
                  { id: "commits", label: "Commits", icon: GitCommitHorizontal },
                  { id: "pulls", label: "Pull requests", icon: GitPullRequest },
                  { id: "actions", label: "Actions", icon: PlayCircle },
                  { id: "protection", label: "Branch protection", icon: Shield },
                ] as const
              ).map(({ id, label, icon: Icon }) => (
                <button
                  key={id}
                  type="button"
                  role="tab"
                  aria-selected={activeTab === id}
                  onClick={() => {
                    setActiveTab(id);
                    setSelectedCommitOid(null);
                  }}
                  className={cn(
                    "inline-flex items-center gap-1.5 rounded-lg px-3 py-1.5 text-sm font-medium transition-colors",
                    activeTab === id
                      ? "bg-primary/10 text-primary"
                      : "text-muted-foreground hover:bg-secondary/70 hover:text-foreground",
                  )}
                >
                  <Icon className="h-4 w-4" aria-hidden="true" />
                  {label}
                </button>
              ))}
            </div>

            {(activeTab === "files" || activeTab === "commits") &&
              (branches.length > 0 || tags.length > 0) && (
              <div className="flex items-center gap-2">
                <GitBranchIcon className="h-4 w-4 text-muted-foreground" aria-hidden="true" />
                <SelectBox
                  aria-label="Git branch or tag"
                  value={effectiveRef}
                  onChange={(e) => {
                    setSelectedRef(e.target.value);
                    setCurrentPath("");
                    setSelectedFile(null);
                    setSelectedCommitOid(null);
                  }}
                >
                  {branches.length > 0 && (
                    <optgroup label="Branches">
                      {branches.map((b) => (
                        <option key={`b-${b.name}`} value={b.name}>
                          {b.name}
                          {b.is_default ? " (default)" : ""}
                        </option>
                      ))}
                    </optgroup>
                  )}
                  {tags.length > 0 && (
                    <optgroup label="Tags">
                      {tags.map((t) => (
                        <option key={`t-${t.name}`} value={t.name}>
                          {t.name}
                        </option>
                      ))}
                    </optgroup>
                  )}
                </SelectBox>
                <span className="hidden items-center gap-2 text-xs text-muted-foreground sm:inline-flex">
                  <span>
                    <strong className="text-foreground">{branches.length}</strong>{" "}
                    {branches.length === 1 ? "branch" : "branches"}
                  </span>
                  <span className="inline-flex items-center gap-1">
                    <Tag className="h-3 w-3" aria-hidden="true" />
                    <strong className="text-foreground">{tags.length}</strong>{" "}
                    {tags.length === 1 ? "tag" : "tags"}
                  </span>
                </span>
              </div>
            )}
          </div>

          {/* FILES TAB */}
          {activeTab === "files" && (
            <div className="space-y-4">
              {isEmptyRepo ? (
                <div className="rounded-xl border border-border/75 bg-card p-5 space-y-3">
                  <h2 className="text-base font-semibold">Quick setup — push your first commit</h2>
                  <p className="text-xs text-muted-foreground">
                    This bare repository is ready. Push an existing repository or create a new one locally:
                  </p>
                  <pre className="overflow-x-auto rounded-lg border border-border bg-secondary/40 p-3 font-mono text-xs text-foreground">
{`git init -b ${activeRepo.default_branch}
echo "# ${activeRepo.name}" > README.md
git add README.md
git commit -m "Initial commit"
git remote add origin ${cloneUrl}
git push -u origin ${activeRepo.default_branch}`}
                  </pre>
                </div>
              ) : (
                <>
                  {/* Breadcrumb */}
                  <div className="flex flex-wrap items-center gap-1 text-sm">
                    <button
                      type="button"
                      onClick={() => {
                        setCurrentPath("");
                        setSelectedFile(null);
                      }}
                      className="font-semibold text-primary hover:underline"
                    >
                      {activeRepo.slug}
                    </button>
                    {breadcrumbs.map((part, idx) => {
                      const prefix = breadcrumbs.slice(0, idx + 1).join("/");
                      return (
                        <span key={prefix} className="inline-flex items-center gap-1">
                          <ChevronRight className="h-3.5 w-3.5 text-muted-foreground" aria-hidden="true" />
                          <button
                            type="button"
                            onClick={() => {
                              setCurrentPath(prefix);
                              setSelectedFile(null);
                            }}
                            className="font-medium text-foreground hover:text-primary hover:underline"
                          >
                            {part}
                          </button>
                        </span>
                      );
                    })}
                    {selectedFile && (
                      <span className="inline-flex items-center gap-1">
                        <ChevronRight className="h-3.5 w-3.5 text-muted-foreground" aria-hidden="true" />
                        <span className="font-mono text-xs text-muted-foreground">
                          {selectedFile.split("/").pop()}
                        </span>
                      </span>
                    )}
                  </div>

                  {/* File Viewer OR Directory Table */}
                  {selectedFile ? (
                    <div className="overflow-hidden rounded-xl border border-border/75 bg-card">
                      <div className="flex flex-wrap items-center justify-between gap-2 border-b border-border/60 bg-secondary/30 px-4 py-2.5">
                        <div className="flex items-center gap-2">
                          <Button
                            type="button"
                            size="xs"
                            variant="outline"
                            onClick={() => setSelectedFile(null)}
                            className="gap-1"
                          >
                            <ArrowLeft className="h-3.5 w-3.5" aria-hidden="true" />
                            Back
                          </Button>
                          <span className="font-mono text-xs font-semibold text-foreground">
                            {selectedFile}
                          </span>
                          {blobQuery.data && (
                            <span className="text-xs text-muted-foreground">
                              ({formatBytes(blobQuery.data.size)})
                            </span>
                          )}
                        </div>
                        {blobQuery.data?.content != null && (
                          <Button
                            type="button"
                            size="xs"
                            variant="outline"
                            onClick={() =>
                              void copyText(blobQuery.data!.content ?? "", "File contents")
                            }
                            className="gap-1"
                          >
                            <Copy className="h-3 w-3" aria-hidden="true" />
                            Copy
                          </Button>
                        )}
                      </div>
                      {blobQuery.isLoading ? (
                        <div className="p-6">
                          <ProjectSpinner size="sm" message="Loading file…" />
                        </div>
                      ) : blobQuery.data?.truncated ? (
                        <p className="p-6 text-sm text-muted-foreground">
                          File is larger than 1 MiB and cannot be previewed inline. Clone the repository or download the archive to inspect it.
                        </p>
                      ) : blobQuery.data?.is_binary ? (
                        <p className="p-6 text-sm text-muted-foreground">
                          Binary file ({formatBytes(blobQuery.data.size)}). Clone the repository to inspect this file.
                        </p>
                      ) : (
                        <div className="overflow-x-auto bg-background/60 p-3 font-mono text-xs leading-relaxed">
                          {(blobQuery.data?.content ?? "")
                            .split("\n")
                            .map((line, lineIdx) => ({ lineNo: lineIdx + 1, line }))
                            .map(({ lineNo, line }) => (
                              <div key={`blob-ln-${lineNo}`} className="flex">
                                <span className="w-10 shrink-0 select-none pr-3 text-right text-muted-foreground/60">
                                  {lineNo}
                                </span>
                                <span className="whitespace-pre text-foreground">{line || " "}</span>
                              </div>
                            ))}
                        </div>
                      )}
                    </div>
                  ) : (
                    <div className="overflow-hidden rounded-xl border border-border/75 bg-card">
                      {treeQuery.isLoading ? (
                        <div className="p-6">
                          <ProjectSpinner size="sm" message="Loading tree…" />
                        </div>
                      ) : (
                        <ul className="divide-y divide-border/60">
                          {currentPath && (
                            <li>
                              <button
                                type="button"
                                onClick={() => {
                                  const parts = currentPath.split("/");
                                  parts.pop();
                                  setCurrentPath(parts.join("/"));
                                }}
                                className="flex w-full items-center gap-2.5 px-4 py-2.5 text-left text-sm text-muted-foreground hover:bg-secondary/40"
                              >
                                <Folder className="h-4 w-4 text-primary" aria-hidden="true" />
                                <span className="font-mono text-xs">..</span>
                              </button>
                            </li>
                          )}
                          {(treeQuery.data ?? []).map((entry) => (
                            <li key={entry.path}>
                              <button
                                type="button"
                                onClick={() => {
                                  if (entry.kind === "tree") {
                                    setCurrentPath(entry.path);
                                  } else {
                                    setSelectedFile(entry.path);
                                  }
                                }}
                                className="flex w-full items-center justify-between gap-3 px-4 py-2.5 text-left text-sm transition-colors hover:bg-secondary/40"
                              >
                                <span className="flex min-w-0 items-center gap-2.5">
                                  {entry.kind === "tree" ? (
                                    <Folder
                                      className="h-4 w-4 shrink-0 text-primary"
                                      aria-hidden="true"
                                    />
                                  ) : (
                                    <FileCode2
                                      className="h-4 w-4 shrink-0 text-muted-foreground"
                                      aria-hidden="true"
                                    />
                                  )}
                                  <span className="truncate font-medium text-foreground">
                                    {entry.name}
                                  </span>
                                </span>
                                <span className="shrink-0 font-mono text-xs text-muted-foreground">
                                  {entry.size != null ? formatBytes(entry.size) : ""}
                                </span>
                              </button>
                            </li>
                          ))}
                        </ul>
                      )}
                    </div>
                  )}

                  {/* README preview at repo root */}
                  {readmeEntry && readmeQuery.data?.content && (
                    <section className="overflow-hidden rounded-xl border border-border/75 bg-card">
                      <div className="flex items-center gap-2 border-b border-border/60 bg-secondary/30 px-4 py-2 text-xs font-semibold text-foreground">
                        <BookOpen className="h-3.5 w-3.5 text-primary" aria-hidden="true" />
                        {readmeEntry.name}
                      </div>
                      <pre className="whitespace-pre-wrap p-5 font-sans text-sm leading-relaxed text-foreground">
                        {readmeQuery.data.content}
                      </pre>
                    </section>
                  )}
                </>
              )}
            </div>
          )}

          {/* COMMITS TAB */}
          {activeTab === "commits" && (
            <div className="space-y-4">
              {selectedCommitOid ? (
                <div className="overflow-hidden rounded-xl border border-border/75 bg-card">
                  <div className="flex flex-wrap items-center justify-between gap-2 border-b border-border/60 bg-secondary/30 px-4 py-3">
                    <div className="flex items-center gap-2">
                      <Button
                        type="button"
                        size="xs"
                        variant="outline"
                        onClick={() => setSelectedCommitOid(null)}
                        className="gap-1"
                      >
                        <ArrowLeft className="h-3.5 w-3.5" aria-hidden="true" />
                        Commits
                      </Button>
                      <code className="rounded bg-secondary px-2 py-0.5 font-mono text-xs font-semibold">
                        {commitDetailQuery.data?.short_oid ?? selectedCommitOid.slice(0, 7)}
                      </code>
                    </div>
                    <Button
                      type="button"
                      size="xs"
                      variant="outline"
                      onClick={() => void copyText(selectedCommitOid, "Commit SHA")}
                      className="gap-1"
                    >
                      <Copy className="h-3 w-3" aria-hidden="true" />
                      Copy SHA
                    </Button>
                  </div>

                  {commitDetailQuery.isLoading ? (
                    <div className="p-6">
                      <ProjectSpinner size="sm" message="Loading commit diff…" />
                    </div>
                  ) : commitDetailQuery.data ? (
                    <div className="space-y-4 p-4">
                      <div>
                        <h3 className="text-base font-semibold text-foreground">
                          {commitDetailQuery.data.subject}
                        </h3>
                        <p className="mt-1 text-xs text-muted-foreground">
                          {commitDetailQuery.data.author_name} &lt;
                          {commitDetailQuery.data.author_email}&gt; ·{" "}
                          {new Date(commitDetailQuery.data.authored_at).toLocaleString()}
                        </p>
                        {commitDetailQuery.data.body && (
                          <p className="mt-2 whitespace-pre-wrap text-sm text-muted-foreground">
                            {commitDetailQuery.data.body}
                          </p>
                        )}
                      </div>

                      <div className="overflow-x-auto rounded-lg border border-border bg-background/70 p-2 font-mono text-xs leading-relaxed">
                        {commitDetailQuery.data.diff
                          .split("\n")
                          .map((line, lineIdx) => ({ lineNo: lineIdx + 1, line }))
                          .map(({ lineNo, line }) => {
                            const cls = line.startsWith("+") && !line.startsWith("+++")
                              ? "bg-emerald-500/15 text-emerald-700 dark:text-emerald-300"
                              : line.startsWith("-") && !line.startsWith("---")
                                ? "bg-rose-500/15 text-rose-700 dark:text-rose-300"
                                : line.startsWith("@@")
                                  ? "bg-sky-500/10 text-sky-700 dark:text-sky-300"
                                  : "text-foreground";
                            return (
                              <div
                                key={`diff-ln-${lineNo}`}
                                className={cn("whitespace-pre px-2", cls)}
                              >
                                {line || " "}
                              </div>
                            );
                          })}
                      </div>
                      {commitDetailQuery.data.diff_truncated && (
                        <p className="text-xs text-amber-600 dark:text-amber-400">
                          Diff truncated at 512 KiB for browser performance.
                        </p>
                      )}
                    </div>
                  ) : null}
                </div>
              ) : commitsQuery.isLoading ? (
                <ProjectSpinner size="sm" message="Loading commits…" />
              ) : (commitsQuery.data?.length ?? 0) === 0 ? (
                <div className="rounded-xl border border-dashed border-border bg-card p-8 text-center text-sm text-muted-foreground">
                  No commits on <code>{effectiveRef}</code> yet.
                </div>
              ) : (
                <div className="space-y-4">
                  <div className="rounded-xl border border-border/75 bg-card p-4">
                    <ActivityHeatmap
                      counts={commitCounts}
                      unitLabel="commits"
                      subtitle={effectiveRef}
                    />
                  </div>
                  <ul className="divide-y divide-border/60 overflow-hidden rounded-xl border border-border/75 bg-card">
                  {(commitsQuery.data ?? []).map((commit) => (
                    <li
                      key={commit.oid}
                      className="flex flex-wrap items-center justify-between gap-3 px-4 py-3 hover:bg-secondary/30"
                    >
                      <div className="min-w-0 flex-1">
                        <button
                          type="button"
                          onClick={() => setSelectedCommitOid(commit.oid)}
                          className="truncate text-left text-sm font-semibold text-foreground hover:text-primary hover:underline"
                        >
                          {commit.subject}
                        </button>
                        <p className="mt-0.5 text-xs text-muted-foreground">
                          {commit.author_name} ·{" "}
                          {new Date(commit.authored_at).toLocaleString()}
                        </p>
                      </div>
                      <div className="flex items-center gap-2">
                        {commit.signature_status === "verified" && (
                          <span className="inline-flex items-center gap-1 rounded-full border border-emerald-500/30 bg-emerald-500/10 px-2 py-0.5 text-[11px] font-medium text-emerald-700 dark:text-emerald-300">
                            <BadgeCheck className="h-3 w-3" aria-hidden="true" />
                            Verified
                          </span>
                        )}
                        <Button
                          type="button"
                          size="xs"
                          variant="outline"
                          onClick={() => setSelectedCommitOid(commit.oid)}
                          className="font-mono"
                        >
                          {commit.short_oid}
                        </Button>
                      </div>
                    </li>
                  ))}
                  </ul>
                </div>
              )}
            </div>
          )}

          {/* PULL REQUESTS TAB */}
          {activeTab === "pulls" && (
            <PullRequestsTab
              key={activeRepo.id} repo={activeRepo} branches={branches} canEdit={canEdit}
              initialPullId={activeRepo.id === linked.repository ? linkedPull ?? undefined : undefined}
              onInitialPullOpened={() => setLinkedPull(null)}
            />
          )}

          {/* ACTIONS CI/CD TAB */}
          {activeTab === "actions" && currentWorkspace && (
            <ActionsTab
              repo={activeRepo}
              workspaceId={currentWorkspace.id}
              canEdit={canEdit}
              canManage={canManage}
            />
          )}

          {/* BRANCH PROTECTION TAB */}
          {activeTab === "protection" && (
            <div className="space-y-4">
              {canManage && (
                <form
                  onSubmit={(e) => void handleSaveProtection(e)}
                  className="space-y-3 rounded-xl border border-border/75 bg-card p-5"
                >
                  <h2 className="text-sm font-semibold">Add or update branch protection rule</h2>
                  <div className="grid gap-3 sm:grid-cols-2">
                    <Input
                      label="Branch pattern"
                      placeholder="main or release/*"
                      value={bpPattern}
                      onChange={(e) => setBpPattern(e.target.value)}
                      required
                    />
                    <Input
                      label="Required PR approvals"
                      type="number"
                      min={0}
                      max={20}
                      value={String(bpApprovals)}
                      onChange={(e) => setBpApprovals(Number(e.target.value) || 0)}
                    />
                  </div>
                  <div className="flex flex-wrap gap-4 text-xs">
                    <label className="inline-flex items-center gap-2">
                      <input
                        type="checkbox"
                        checked={bpBlockDelete}
                        onChange={(e) => setBpBlockDelete(e.target.checked)}
                      />
                      Block branch deletion
                    </label>
                    <label className="inline-flex items-center gap-2">
                      <input
                        type="checkbox"
                        checked={bpBlockForce}
                        onChange={(e) => setBpBlockForce(e.target.checked)}
                      />
                      Block force pushes
                    </label>
                    <label className="inline-flex items-center gap-2">
                      <input
                        type="checkbox"
                        checked={bpRequirePr}
                        onChange={(e) => setBpRequirePr(e.target.checked)}
                      />
                      Require pull request (block direct push)
                    </label>
                    <label className="inline-flex items-center gap-2">
                      <input
                        type="checkbox"
                        checked={bpStatusChecks}
                        onChange={(e) => setBpStatusChecks(e.target.checked)}
                      />
                      Require status checks
                    </label>
                  </div>
                  <div className="flex justify-end">
                    <Button type="submit" size="sm" isLoading={savingBp}>
                      Save rule
                    </Button>
                  </div>
                </form>
              )}

              {protectionQuery.isLoading ? (
                <ProjectSpinner size="sm" message="Loading protection rules…" />
              ) : (protectionQuery.data?.length ?? 0) === 0 ? (
                <div className="rounded-xl border border-dashed border-border bg-card p-8 text-center text-sm text-muted-foreground">
                  No branch protection rules configured for <strong>{activeRepo.name}</strong>.
                </div>
              ) : (
                <div className="space-y-4">
                  <div className="rounded-xl border border-border/75 bg-card p-4">
                    <ActivityHeatmap
                      counts={commitCounts}
                      unitLabel="commits"
                      subtitle={effectiveRef}
                    />
                  </div>
                  <ul className="divide-y divide-border/60 overflow-hidden rounded-xl border border-border/75 bg-card">
                  {(protectionQuery.data ?? []).map((rule) => (
                    <li
                      key={rule.id}
                      className="flex flex-wrap items-center justify-between gap-3 px-4 py-3.5"
                    >
                      <div className="space-y-1">
                        <code className="rounded bg-primary/10 px-2 py-0.5 font-mono text-xs font-semibold text-primary">
                          {rule.branch_pattern}
                        </code>
                        <div className="flex flex-wrap gap-2 text-[11px] text-muted-foreground">
                          {rule.block_deletion && <span>• No deletion</span>}
                          {rule.block_force_push && <span>• No force push</span>}
                          {rule.require_pr && (
                            <span>• PR required ({rule.required_approvals} approvals)</span>
                          )}
                          {rule.require_status_checks && <span>• Status checks required</span>}
                        </div>
                      </div>
                      {canManage && (
                        <Button
                          type="button"
                          size="xs"
                          variant="outline"
                          onClick={() => setDeleteBpTarget(rule)}
                          className="gap-1 text-destructive hover:bg-destructive/10"
                        >
                          <Trash2 className="h-3.5 w-3.5" aria-hidden="true" />
                          Delete
                        </Button>
                      )}
                    </li>
                  ))}
                  </ul>
                </div>
              )}
            </div>
          )}
        </div>
      ) : null}

      {/* Create Repository Modal */}
      <Modal
        isOpen={showCreateModal}
        onClose={() => setShowCreateModal(false)}
        title="New Git repository"
        description={`Create a bare Git repository in ${currentProject.name}.`}
      >
        <form onSubmit={(e) => void handleCreateRepo(e)} className="space-y-3">
          <Input
            label="Repository name"
            placeholder="e.g. backend-api"
            value={newName}
            onChange={(e) => setNewName(e.target.value)}
            maxLength={120}
            required
          />
          <Input
            label="Slug (optional)"
            placeholder="auto-generated from name"
            value={newSlug}
            onChange={(e) => setNewSlug(e.target.value)}
            maxLength={100}
          />
          <Input
            label="Description"
            placeholder="Short summary of what lives in this repository"
            value={newDesc}
            onChange={(e) => setNewDesc(e.target.value)}
            maxLength={500}
          />
          <div className="grid gap-3 sm:grid-cols-2">
            <Input
              label="Default branch"
              value={newBranch}
              onChange={(e) => setNewBranch(e.target.value)}
              required
            />
            <label className="space-y-1 text-xs font-medium text-foreground">
              <span>Visibility</span>
              <SelectBox
                fullWidth
                value={newVisibility}
                onChange={(e) =>
                  setNewVisibility(e.target.value as "workspace" | "private" | "public")
                }
              >
                <option value="workspace">Workspace members</option>
                <option value="private">Private (workspace)</option>
                <option value="public">Public (anonymous clone)</option>
              </SelectBox>
            </label>
          </div>
          <label className="flex items-center gap-2 text-xs text-foreground">
            <input
              type="checkbox"
              checked={newInitReadme}
              onChange={(e) => setNewInitReadme(e.target.checked)}
            />
            Initialize repository with a README.md commit
          </label>
          <div className="flex justify-end gap-2 pt-2">
            <Button type="button" variant="outline" onClick={() => setShowCreateModal(false)}>
              Cancel
            </Button>
            <Button type="submit" isLoading={creating} disabled={!newName.trim()}>
              Create repository
            </Button>
          </div>
        </form>
      </Modal>

      <ConfirmModal
        isOpen={showDeleteRepo}
        onClose={() => setShowDeleteRepo(false)}
        onConfirm={handleDeleteRepo}
        title="Delete repository"
        description={
          activeRepo
            ? `Permanently delete "${activeRepo.name}" and its bare Git storage on disk? This cannot be undone.`
            : undefined
        }
        confirmText="Delete repository"
        variant="destructive"
      />

      <ConfirmModal
        isOpen={Boolean(deleteBpTarget)}
        onClose={() => setDeleteBpTarget(null)}
        onConfirm={handleDeleteProtection}
        title="Delete branch protection rule"
        description={
          deleteBpTarget
            ? `Remove protection rule for pattern "${deleteBpTarget.branch_pattern}"?`
            : undefined
        }
        confirmText="Delete rule"
        variant="destructive"
      />
    </div>
  );
}
