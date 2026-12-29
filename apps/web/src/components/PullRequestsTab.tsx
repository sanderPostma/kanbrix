import { useQuery, useQueryClient } from "@tanstack/react-query";
import {
  ArrowLeft,
  Bot,
  CheckCircle2,
  GitMerge,
  GitPullRequest,
  MessageSquare,
  Plus,
  Sparkles,
  XCircle,
} from "lucide-react";
import { useEffect, useState } from "react";
import { Link } from "react-router-dom";
import { type GitBranch, type GitRepository, gitApi } from "../lib/api/git";
import { isUuid } from "../lib/issueLinks";
import { cn } from "../lib/utils";
import { Button } from "./ui/Button";
import { Input } from "./ui/Input";
import { Modal } from "./ui/Modal";
import { ProjectSpinner } from "./ui/ProjectSpinner";
import { SelectBox } from "./ui/SelectBox";
import { useToast } from "./ui/Toast";

export function PullRequestsTab({
  repo,
  branches,
  canEdit,
  initialPullId,
  onInitialPullOpened,
}: {
  repo: GitRepository;
  branches: GitBranch[];
  canEdit: boolean;
  /** A pull request named in the page's address. */
  initialPullId?: string;
  onInitialPullOpened?: () => void;
}) {
  const client = useQueryClient();
  const { toast } = useToast();

  const [stateFilter, setStateFilter] = useState<"open" | "merged" | "closed" | "all">("open");
  const [linkedPullId] = useState(initialPullId);
  const [selectedPrId, setSelectedPrId] = useState<string | null>(isUuid(linkedPullId) ? linkedPullId : null);
  useEffect(() => {
    if (initialPullId) onInitialPullOpened?.();
  }, [initialPullId, onInitialPullOpened]);
  const [detailTab, setDetailTab] = useState<"conversation" | "diff">("conversation");

  // New PR modal
  const [showNewModal, setShowNewModal] = useState(false);
  const [newTitle, setNewTitle] = useState("");
  const [newBody, setNewBody] = useState("");
  const [newSource, setNewSource] = useState("");
  const [newTarget, setNewTarget] = useState(repo.default_branch);
  const [newDraft, setNewDraft] = useState(false);
  const [creating, setCreating] = useState(false);

  // Review & Merge state
  const [reviewState, setReviewState] = useState<"commented" | "approved" | "changes_requested">(
    "commented",
  );
  const [reviewBody, setReviewBody] = useState("");
  const [submittingReview, setSubmittingReview] = useState(false);
  const [aiReviewing, setAiReviewing] = useState(false);
  const [mergeStrategy, setMergeStrategy] = useState<"merge" | "squash" | "rebase">("merge");
  const [merging, setMerging] = useState(false);

  // Inline comment form
  const [commentPath, setCommentPath] = useState("");
  const [commentLine, setCommentLine] = useState("1");
  const [commentBody, setCommentBody] = useState("");
  const [savingComment, setSavingComment] = useState(false);

  const listKey = ["repo-pulls", repo.id, stateFilter];
  const pullsQuery = useQuery({
    queryKey: listKey,
    queryFn: () => gitApi.listPullRequests(repo.id, stateFilter),
  });

  const detailKey = ["repo-pull-detail", repo.id, selectedPrId];
  const detailQuery = useQuery({
    queryKey: detailKey,
    enabled: Boolean(selectedPrId),
    queryFn: () => gitApi.getPullRequest(repo.id, selectedPrId!),
  });
  // Without this the address of a pull request that cannot be read would load for ever.
  const linkedPullMissing = linkedPullId !== undefined && (selectedPrId === null
    ? !isUuid(linkedPullId)
    : selectedPrId === linkedPullId && detailQuery.isError && !detailQuery.data);

  const diffQuery = useQuery({
    queryKey: ["repo-pull-diff", repo.id, selectedPrId],
    enabled: Boolean(selectedPrId) && detailTab === "diff",
    queryFn: () => gitApi.getPullRequestDiff(repo.id, selectedPrId!),
  });

  async function handleCreatePr(e: React.FormEvent) {
    e.preventDefault();
    if (!newTitle.trim() || !newSource.trim() || !newTarget.trim() || creating) return;
    setCreating(true);
    try {
      const created = await gitApi.createPullRequest(repo.id, {
        title: newTitle.trim(),
        body: newBody.trim() || undefined,
        source_branch: newSource.trim(),
        target_branch: newTarget.trim(),
        is_draft: newDraft,
      });
      setShowNewModal(false);
      setNewTitle("");
      setNewBody("");
      setNewSource("");
      setNewDraft(false);
      await client.invalidateQueries({ queryKey: ["repo-pulls", repo.id] });
      setSelectedPrId(created.id);
      toast(`Pull request #${created.number} opened`, "success");
    } catch (err) {
      toast(err instanceof Error ? err.message : "Could not create pull request", "error");
    } finally {
      setCreating(false);
    }
  }

  async function handleReview(e: React.FormEvent) {
    e.preventDefault();
    if (!selectedPrId || submittingReview) return;
    setSubmittingReview(true);
    try {
      await gitApi.createReview(repo.id, selectedPrId, {
        state: reviewState,
        body: reviewBody.trim() || undefined,
      });
      setReviewBody("");
      await client.invalidateQueries({ queryKey: detailKey });
      toast("Review submitted", "success");
    } catch (err) {
      toast(err instanceof Error ? err.message : "Could not submit review", "error");
    } finally {
      setSubmittingReview(false);
    }
  }

  async function handleAiReview() {
    if (!selectedPrId || aiReviewing) return;
    setAiReviewing(true);
    try {
      await gitApi.aiReviewPullRequest(repo.id, selectedPrId);
      await client.invalidateQueries({ queryKey: detailKey });
      toast("Kanbrix AI Bot posted a code review", "success");
    } catch (err) {
      toast(err instanceof Error ? err.message : "AI review failed", "error");
    } finally {
      setAiReviewing(false);
    }
  }

  async function handleMerge() {
    if (!selectedPrId || merging) return;
    setMerging(true);
    try {
      await gitApi.mergePullRequest(repo.id, selectedPrId, { strategy: mergeStrategy });
      await Promise.all([
        client.invalidateQueries({ queryKey: detailKey }),
        client.invalidateQueries({ queryKey: ["repo-pulls", repo.id] }),
        client.invalidateQueries({ queryKey: ["repo-branches", repo.id] }),
      ]);
      toast("Pull request merged and linked issues updated", "success");
    } catch (err) {
      toast(err instanceof Error ? err.message : "Merge failed", "error");
    } finally {
      setMerging(false);
    }
  }

  async function handleToggleClose(nextState: "open" | "closed") {
    if (!selectedPrId) return;
    try {
      await gitApi.updatePullRequest(repo.id, selectedPrId, { state: nextState });
      await Promise.all([
        client.invalidateQueries({ queryKey: detailKey }),
        client.invalidateQueries({ queryKey: ["repo-pulls", repo.id] }),
      ]);
      toast(nextState === "closed" ? "Pull request closed" : "Pull request reopened", "success");
    } catch (err) {
      toast(err instanceof Error ? err.message : "Could not update pull request", "error");
    }
  }

  async function handleAddLineComment(e: React.FormEvent) {
    e.preventDefault();
    if (!selectedPrId || !commentPath.trim() || !commentBody.trim() || savingComment) return;
    setSavingComment(true);
    try {
      await gitApi.createLineComment(repo.id, selectedPrId, {
        path: commentPath.trim(),
        line: Math.max(1, Number(commentLine) || 1),
        side: "new",
        body: commentBody.trim(),
      });
      setCommentBody("");
      await client.invalidateQueries({ queryKey: detailKey });
      toast("Inline comment added", "success");
    } catch (err) {
      toast(err instanceof Error ? err.message : "Could not add comment", "error");
    } finally {
      setSavingComment(false);
    }
  }

  async function handleToggleResolve(commentId: string, resolved: boolean) {
    if (!selectedPrId) return;
    try {
      await gitApi.updateLineComment(repo.id, selectedPrId, commentId, { resolved });
      await client.invalidateQueries({ queryKey: detailKey });
    } catch (err) {
      toast(err instanceof Error ? err.message : "Could not update comment", "error");
    }
  }

  if (selectedPrId && !linkedPullMissing) {
    const detail = detailQuery.data;
    const pr = detail?.pull_request;
    return (
      <div className="space-y-4">
        <div className="flex flex-wrap items-center justify-between gap-2">
          <Button
            type="button"
            size="xs"
            variant="outline"
            onClick={() => {
              setSelectedPrId(null);
              setDetailTab("conversation");
            }}
            className="gap-1"
          >
            <ArrowLeft className="h-3.5 w-3.5" aria-hidden="true" />
            All pull requests
          </Button>
          {pr && canEdit && (
            <div className="flex flex-wrap items-center gap-2">
              <Button
                type="button"
                size="xs"
                variant="outline"
                isLoading={aiReviewing}
                onClick={() => void handleAiReview()}
                className="gap-1"
              >
                <Sparkles className="h-3.5 w-3.5 text-primary" aria-hidden="true" />
                Review with AI Bot
              </Button>
              {pr.state === "open" && (
                <>
                  <SelectBox
                    aria-label="Merge strategy"
                    value={mergeStrategy}
                    onChange={(e) =>
                      setMergeStrategy(e.target.value as "merge" | "squash" | "rebase")
                    }
                  >
                    <option value="merge">Merge commit</option>
                    <option value="squash">Squash &amp; merge</option>
                    <option value="rebase">Rebase &amp; merge</option>
                  </SelectBox>
                  <Button
                    type="button"
                    size="xs"
                    variant="success"
                    isLoading={merging}
                    onClick={() => void handleMerge()}
                    className="gap-1"
                  >
                    <GitMerge className="h-3.5 w-3.5" aria-hidden="true" />
                    Merge PR
                  </Button>
                  <Button
                    type="button"
                    size="xs"
                    variant="outline"
                    onClick={() => void handleToggleClose("closed")}
                  >
                    Close
                  </Button>
                </>
              )}
              {pr.state === "closed" && (
                <Button
                  type="button"
                  size="xs"
                  variant="outline"
                  onClick={() => void handleToggleClose("open")}
                >
                  Reopen
                </Button>
              )}
            </div>
          )}
        </div>

        {detailQuery.isLoading || !detail || !pr ? (
          <ProjectSpinner size="sm" message="Loading pull request…" />
        ) : (
          <div className="space-y-4">
            <div className="rounded-xl border border-border/75 bg-card p-5 space-y-3">
              <div className="flex flex-wrap items-center gap-2">
                <span
                  className={cn(
                    "inline-flex items-center gap-1 rounded-full px-2.5 py-0.5 text-xs font-semibold",
                    pr.state === "merged"
                      ? "bg-purple-500/15 text-purple-700 dark:text-purple-300"
                      : pr.state === "closed"
                        ? "bg-rose-500/15 text-rose-700 dark:text-rose-300"
                        : "bg-emerald-500/15 text-emerald-700 dark:text-emerald-300",
                  )}
                >
                  {pr.state === "merged" ? (
                    <GitMerge className="h-3 w-3" aria-hidden="true" />
                  ) : pr.state === "closed" ? (
                    <XCircle className="h-3 w-3" aria-hidden="true" />
                  ) : (
                    <GitPullRequest className="h-3 w-3" aria-hidden="true" />
                  )}
                  {pr.state}
                </span>
                <h2 className="text-lg font-bold text-foreground">
                  {pr.title} <span className="font-mono text-muted-foreground">#{pr.number}</span>
                </h2>
              </div>
              <p className="text-xs text-muted-foreground">
                <code className="rounded bg-secondary px-1.5 py-0.5">{pr.source_branch}</code>{" "}
                &rarr;{" "}
                <code className="rounded bg-secondary px-1.5 py-0.5">{pr.target_branch}</code> ·
                opened by {pr.author_name || "member"} on{" "}
                {new Date(pr.created_at).toLocaleString()}
              </p>
              {pr.body && (
                <p className="whitespace-pre-wrap rounded-lg border border-border/60 bg-secondary/20 p-3 text-sm text-foreground">
                  {pr.body}
                </p>
              )}
              {detail.linked_issues.length > 0 && (
                <div className="flex flex-wrap items-center gap-2 pt-1">
                  <span className="text-xs font-medium text-muted-foreground">
                    Auto-closes issues:
                  </span>
                  {detail.linked_issues.map((item) => (
                    <Link
                      key={item.issue_id}
                      to={`/issues/${item.issue_id}`}
                      className="inline-flex items-center gap-1 rounded-md border border-primary/30 bg-primary/10 px-2 py-0.5 font-mono text-xs font-semibold text-primary hover:underline"
                    >
                      {item.identifier}: {item.title}
                    </Link>
                  ))}
                </div>
              )}
            </div>

            <fieldset
              aria-label="Pull request views"
              className="m-0 inline-flex gap-1 rounded-lg border border-border bg-secondary/40 p-0.5"
            >
              <button
                type="button"
                aria-pressed={detailTab === "conversation"}
                onClick={() => setDetailTab("conversation")}
                className="rounded-md px-3 py-1 text-xs font-medium text-muted-foreground aria-pressed:bg-card aria-pressed:text-primary aria-pressed:shadow-sm"
              >
                Conversation &amp; Reviews ({detail.reviews.length})
              </button>
              <button
                type="button"
                aria-pressed={detailTab === "diff"}
                onClick={() => setDetailTab("diff")}
                className="rounded-md px-3 py-1 text-xs font-medium text-muted-foreground aria-pressed:bg-card aria-pressed:text-primary aria-pressed:shadow-sm"
              >
                Files changed &amp; Diff ({detail.comments.length} comments)
              </button>
            </fieldset>

            {detailTab === "conversation" ? (
              <div className="space-y-3">
                {detail.reviews.map((rev) => (
                  <div
                    key={rev.id}
                    className="rounded-xl border border-border/75 bg-card p-4 space-y-2"
                  >
                    <div className="flex flex-wrap items-center justify-between gap-2 text-xs">
                      <span className="inline-flex items-center gap-1.5 font-semibold text-foreground">
                        {rev.reviewer_label && (
                          <Bot className="h-3.5 w-3.5 text-primary" aria-hidden="true" />
                        )}
                        {rev.reviewer_label || rev.reviewer_name || "Reviewer"}
                      </span>
                      <span
                        className={cn(
                          "rounded-full px-2 py-0.5 font-semibold",
                          rev.state === "approved"
                            ? "bg-emerald-500/15 text-emerald-700 dark:text-emerald-300"
                            : rev.state === "changes_requested"
                              ? "bg-amber-500/15 text-amber-700 dark:text-amber-300"
                              : "bg-secondary text-muted-foreground",
                        )}
                      >
                        {rev.state.replace("_", " ")}
                      </span>
                    </div>
                    {rev.body && (
                      <p className="whitespace-pre-wrap text-sm text-foreground">{rev.body}</p>
                    )}
                  </div>
                ))}

                {canEdit && (
                  <form
                    onSubmit={(e) => void handleReview(e)}
                    className="space-y-3 rounded-xl border border-border/75 bg-card p-4"
                  >
                    <div className="flex flex-wrap items-center justify-between gap-2">
                      <h3 className="text-sm font-semibold">Submit review</h3>
                      <SelectBox
                        aria-label="Review decision"
                        value={reviewState}
                        onChange={(e) =>
                          setReviewState(
                            e.target.value as "commented" | "approved" | "changes_requested",
                          )
                        }
                      >
                        <option value="commented">Comment</option>
                        <option value="approved">Approve</option>
                        <option value="changes_requested">Request changes</option>
                      </SelectBox>
                    </div>
                    <textarea
                      rows={3}
                      placeholder="Leave review feedback…"
                      value={reviewBody}
                      onChange={(e) => setReviewBody(e.target.value)}
                      className="w-full rounded-lg border border-input bg-background px-3 py-2 text-sm text-foreground focus:outline-none focus:ring-2 focus:ring-ring"
                    />
                    <div className="flex justify-end">
                      <Button type="submit" size="sm" isLoading={submittingReview}>
                        Post review
                      </Button>
                    </div>
                  </form>
                )}
              </div>
            ) : (
              <div className="space-y-4">
                {diffQuery.isLoading ? (
                  <ProjectSpinner size="sm" message="Computing diff…" />
                ) : diffQuery.data ? (
                  <>
                    <div className="rounded-xl border border-border/75 bg-card p-4 space-y-2">
                      <h3 className="text-xs font-semibold uppercase tracking-wider text-muted-foreground">
                        Changed files ({diffQuery.data.diff.files.length})
                      </h3>
                      <ul className="divide-y divide-border/50 text-xs">
                        {diffQuery.data.diff.files.map((f) => (
                          <li
                            key={f.path}
                            className="flex items-center justify-between gap-2 py-1.5 font-mono"
                          >
                            <button
                              type="button"
                              onClick={() => setCommentPath(f.path)}
                              className="truncate text-left text-foreground hover:text-primary hover:underline"
                            >
                              {f.path}
                            </button>
                            <span className="shrink-0 space-x-2">
                              <span className="text-emerald-600 dark:text-emerald-400">
                                +{f.additions}
                              </span>
                              <span className="text-rose-600 dark:text-rose-400">
                                -{f.deletions}
                              </span>
                            </span>
                          </li>
                        ))}
                      </ul>
                    </div>

                    <div className="overflow-x-auto rounded-xl border border-border bg-card p-3 font-mono text-xs leading-relaxed">
                      {(diffQuery.data.diff.diff || "No diff changes between branches.")
                        .split("\n")
                        .map((line, i) => ({ ln: i + 1, line }))
                        .map(({ ln, line }) => {
                          const cls =
                            line.startsWith("+") && !line.startsWith("+++")
                              ? "bg-emerald-500/15 text-emerald-700 dark:text-emerald-300"
                              : line.startsWith("-") && !line.startsWith("---")
                                ? "bg-rose-500/15 text-rose-700 dark:text-rose-300"
                                : line.startsWith("@@")
                                  ? "bg-sky-500/10 text-sky-700 dark:text-sky-300"
                                  : "text-foreground";
                          return (
                            <div key={`pr-diff-${ln}`} className={cn("whitespace-pre px-2", cls)}>
                              {line || " "}
                            </div>
                          );
                        })}
                    </div>
                  </>
                ) : (
                  <p className="text-sm text-muted-foreground">
                    Could not compute diff (branches may no longer exist).
                  </p>
                )}

                {/* Inline Line Comments */}
                <div className="rounded-xl border border-border/75 bg-card p-4 space-y-3">
                  <h3 className="flex items-center gap-1.5 text-sm font-semibold">
                    <MessageSquare className="h-4 w-4 text-primary" aria-hidden="true" />
                    Inline line comments ({detail.comments.length})
                  </h3>
                  {detail.comments.map((c) => (
                    <div
                      key={c.id}
                      className={cn(
                        "rounded-lg border p-3 text-xs space-y-1",
                        c.resolved_at
                          ? "border-border/50 bg-secondary/20 opacity-70"
                          : "border-border bg-background/60",
                      )}
                    >
                      <div className="flex flex-wrap items-center justify-between gap-2">
                        <span className="font-mono font-semibold text-primary">
                          {c.path}:{c.line}
                        </span>
                        <div className="flex items-center gap-2">
                          <span className="text-muted-foreground">
                            {c.author_name || "Member"}
                          </span>
                          {canEdit && (
                            <Button
                              type="button"
                              size="xs"
                              variant="outline"
                              onClick={() => void handleToggleResolve(c.id, !c.resolved_at)}
                              className="gap-1"
                            >
                              <CheckCircle2 className="h-3 w-3" aria-hidden="true" />
                              {c.resolved_at ? "Unresolve" : "Resolve"}
                            </Button>
                          )}
                        </div>
                      </div>
                      <p className="whitespace-pre-wrap text-sm text-foreground">{c.body}</p>
                    </div>
                  ))}

                  {canEdit && (
                    <form onSubmit={(e) => void handleAddLineComment(e)} className="space-y-2 pt-2">
                      <div className="grid gap-2 sm:grid-cols-3">
                        <div className="sm:col-span-2">
                          <Input
                            label="File path"
                            placeholder="src/main.rs"
                            value={commentPath}
                            onChange={(e) => setCommentPath(e.target.value)}
                            required
                          />
                        </div>
                        <Input
                          label="Line"
                          type="number"
                          min={1}
                          value={commentLine}
                          onChange={(e) => setCommentLine(e.target.value)}
                          required
                        />
                      </div>
                      <Input
                        label="Comment"
                        placeholder="Add inline review feedback…"
                        value={commentBody}
                        onChange={(e) => setCommentBody(e.target.value)}
                        required
                      />
                      <div className="flex justify-end">
                        <Button type="submit" size="xs" isLoading={savingComment}>
                          Add inline comment
                        </Button>
                      </div>
                    </form>
                  )}
                </div>
              </div>
            )}
          </div>
        )}
      </div>
    );
  }

  return (
    <div className="space-y-4">
      {linkedPullMissing && (
        <p role="alert" className="text-sm text-destructive">
          That pull request is unavailable or you don’t have access.
        </p>
      )}
      <div className="flex flex-wrap items-center justify-between gap-3">
        <fieldset
          aria-label="Filter pull requests by state"
          className="m-0 inline-flex gap-1 rounded-lg border border-border bg-secondary/40 p-0.5"
        >
          {(["open", "merged", "closed", "all"] as const).map((s) => (
            <button
              key={s}
              type="button"
              aria-pressed={stateFilter === s}
              onClick={() => setStateFilter(s)}
              className="rounded-md px-2.5 py-1 text-xs font-medium capitalize text-muted-foreground aria-pressed:bg-card aria-pressed:text-primary aria-pressed:shadow-sm"
            >
              {s}
            </button>
          ))}
        </fieldset>
        {canEdit && (
          <Button
            type="button"
            size="sm"
            onClick={() => {
              setNewTarget(repo.default_branch);
              setShowNewModal(true);
            }}
            className="gap-1.5"
          >
            <Plus className="h-4 w-4" aria-hidden="true" />
            New pull request
          </Button>
        )}
      </div>

      {pullsQuery.isLoading ? (
        <ProjectSpinner size="sm" message="Loading pull requests…" />
      ) : (pullsQuery.data?.length ?? 0) === 0 ? (
        <div className="rounded-xl border border-dashed border-border bg-card p-8 text-center text-sm text-muted-foreground">
          No {stateFilter === "all" ? "" : stateFilter} pull requests in{" "}
          <strong>{repo.name}</strong>.
        </div>
      ) : (
        <ul className="divide-y divide-border/60 overflow-hidden rounded-xl border border-border/75 bg-card">
          {(pullsQuery.data ?? []).map((pr) => (
            <li
              key={pr.id}
              className="flex flex-wrap items-center justify-between gap-3 px-4 py-3 hover:bg-secondary/30"
            >
              <div className="min-w-0 flex-1 space-y-0.5">
                <button
                  type="button"
                  onClick={() => setSelectedPrId(pr.id)}
                  className="text-left text-sm font-semibold text-foreground hover:text-primary hover:underline"
                >
                  {pr.title}{" "}
                  <span className="font-mono text-xs text-muted-foreground">#{pr.number}</span>
                </button>
                <p className="text-xs text-muted-foreground">
                  <code>{pr.source_branch}</code> &rarr; <code>{pr.target_branch}</code> ·{" "}
                  {pr.author_name || "Member"} · {new Date(pr.created_at).toLocaleDateString()}
                </p>
              </div>
              <span
                className={cn(
                  "rounded-full px-2.5 py-0.5 text-xs font-semibold capitalize",
                  pr.state === "merged"
                    ? "bg-purple-500/15 text-purple-700 dark:text-purple-300"
                    : pr.state === "closed"
                      ? "bg-rose-500/15 text-rose-700 dark:text-rose-300"
                      : "bg-emerald-500/15 text-emerald-700 dark:text-emerald-300",
                )}
              >
                {pr.state}
              </span>
            </li>
          ))}
        </ul>
      )}

      <Modal
        isOpen={showNewModal}
        onClose={() => setShowNewModal(false)}
        title="New pull request"
        description="Mention 'Closes KEY-123' in the description to auto-close linked Kanbrix issues on merge."
      >
        <form onSubmit={(e) => void handleCreatePr(e)} className="space-y-3">
          <div className="grid gap-3 sm:grid-cols-2">
            <Input
              label="Source branch"
              placeholder="feature/my-change"
              value={newSource}
              onChange={(e) => setNewSource(e.target.value)}
              list="pr-branch-suggestions"
              required
            />
            <Input
              label="Target branch"
              placeholder={repo.default_branch}
              value={newTarget}
              onChange={(e) => setNewTarget(e.target.value)}
              list="pr-branch-suggestions"
              required
            />
          </div>
          <datalist id="pr-branch-suggestions">
            {branches.map((b) => (
              <option key={b.name} value={b.name} />
            ))}
          </datalist>
          <Input
            label="Title"
            placeholder="Add feature or fix bug"
            value={newTitle}
            onChange={(e) => setNewTitle(e.target.value)}
            required
          />
          <label className="block space-y-1 text-xs font-medium text-foreground">
            <span>Description</span>
            <textarea
              rows={4}
              placeholder="Explain the change. Example: Closes KBX-12"
              value={newBody}
              onChange={(e) => setNewBody(e.target.value)}
              className="w-full rounded-lg border border-input bg-background px-3 py-2 text-sm text-foreground focus:outline-none focus:ring-2 focus:ring-ring"
            />
          </label>
          <label className="flex items-center gap-2 text-xs text-foreground">
            <input
              type="checkbox"
              checked={newDraft}
              onChange={(e) => setNewDraft(e.target.checked)}
            />
            Open as draft pull request
          </label>
          <div className="flex justify-end gap-2 pt-2">
            <Button type="button" variant="outline" onClick={() => setShowNewModal(false)}>
              Cancel
            </Button>
            <Button type="submit" isLoading={creating}>
              Create pull request
            </Button>
          </div>
        </form>
      </Modal>
    </div>
  );
}
