import type React from "react";
import { History, MessageSquare, Pencil, Trash2 } from "lucide-react";
import type { Comment, ProjectDoc, WorkspaceMember } from "../../types";
import { Avatar } from "../ui/Avatar";
import { Button } from "../ui/Button";
import { CompactRichEditor, Markdown } from "../MarkdownEditor";
import { CommentComposer } from "./CommentComposer";
import { cn, formatRelativeTime } from "../../lib/utils";

export interface ActivityHistoryEntry {
  id: string;
  actor_name?: string | null;
  action: string;
  created_at: string;
}

interface IssueActivitySectionProps {
  activityView: "comments" | "history";
  onActivityViewChange: (view: "comments" | "history") => void;
  comments: Comment[];
  linkedCommentId?: string;
  linkedCommentRef: React.RefObject<HTMLElement>;
  userId?: string;
  userName?: string;
  userAvatarUrl?: string | null;
  memberRole?: string;
  canEditIssues: boolean;
  canComment: boolean;
  editingCommentId: string | null;
  editingCommentBody: string;
  isSavingCommentEdit: boolean;
  onStartEditComment: (comment: Comment) => void;
  onChangeEditingCommentBody: (body: string) => void;
  onCancelEditComment: () => void;
  onSaveCommentEdit: (commentId: string) => void;
  onRequestDeleteComment: (commentId: string) => void;
  commentOpen: boolean;
  onCommentOpenChange: (open: boolean) => void;
  newComment: string;
  onNewCommentChange: (value: string) => void;
  onAddComment: () => Promise<void>;
  isSubmittingComment: boolean;
  isCommentUploadPending: boolean;
  onCommentUploadPendingChange: (pending: boolean) => void;
  isCommentEditUploadPending: boolean;
  onCommentEditUploadPendingChange: (pending: boolean) => void;
  members: WorkspaceMember[];
  docs: ProjectDoc[];
  historyPending: boolean;
  historyError: boolean;
  historyEntries?: ActivityHistoryEntry[];
  onRetryHistory: () => void;
}

export function IssueActivitySection({
  activityView,
  onActivityViewChange,
  comments,
  linkedCommentId,
  linkedCommentRef,
  userId,
  userName,
  userAvatarUrl,
  memberRole,
  canEditIssues,
  canComment,
  editingCommentId,
  editingCommentBody,
  isSavingCommentEdit,
  onStartEditComment,
  onChangeEditingCommentBody,
  onCancelEditComment,
  onSaveCommentEdit,
  onRequestDeleteComment,
  commentOpen,
  onCommentOpenChange,
  newComment,
  onNewCommentChange,
  onAddComment,
  isSubmittingComment,
  isCommentUploadPending,
  onCommentUploadPendingChange,
  isCommentEditUploadPending,
  onCommentEditUploadPendingChange,
  members,
  docs,
  historyPending,
  historyError,
  historyEntries,
  onRetryHistory,
}: IssueActivitySectionProps) {
  return (
    <section className="space-y-3 rounded-xl border border-border/70 bg-card p-4">
      <div className="flex flex-wrap items-center justify-between gap-2">
        <div className="flex items-center gap-2 text-sm font-semibold text-foreground">
          <MessageSquare className="h-4 w-4 text-primary" aria-hidden="true" />
          Activity
        </div>
        <fieldset className="m-0 inline-flex rounded-lg border border-border/70 bg-secondary/40 p-0.5" aria-label="Issue activity view">
          <button
            type="button"
            aria-pressed={activityView === "comments"}
            onClick={() => onActivityViewChange("comments")}
            className={cn(
              "inline-flex items-center gap-1.5 rounded-md px-2.5 py-1.5 text-xs font-medium transition-colors",
              activityView === "comments"
                ? "bg-background text-foreground shadow-sm"
                : "text-muted-foreground hover:text-foreground",
            )}
          >
            <MessageSquare className="h-3.5 w-3.5" aria-hidden="true" />
            Comments ({comments.length})
          </button>
          <button
            type="button"
            aria-pressed={activityView === "history"}
            onClick={() => onActivityViewChange("history")}
            className={cn(
              "inline-flex items-center gap-1.5 rounded-md px-2.5 py-1.5 text-xs font-medium transition-colors",
              activityView === "history"
                ? "bg-background text-foreground shadow-sm"
                : "text-muted-foreground hover:text-foreground",
            )}
          >
            <History className="h-3.5 w-3.5" aria-hidden="true" />
            History
          </button>
        </fieldset>
      </div>

      {/* Hidden rather than removed: open comment editors keep their text and uploads. */}
      <div className="space-y-3" hidden={activityView !== "comments"}>
        <div className="space-y-2.5">
          {comments.map(comment => {
            const isAuthor = !!userId && userId === comment.author_id;
            const canEditThisComment = canEditIssues && isAuthor;
            const canDeleteThisComment = canEditIssues && (isAuthor || memberRole === "Owner" || memberRole === "Admin");
            const isEditingThis = editingCommentId === comment.id;
            const wasEdited =
              Boolean(comment.updated_at && comment.created_at) &&
              Math.abs(new Date(comment.updated_at).getTime() - new Date(comment.created_at).getTime()) > 1000;

            return (
              <article
                key={comment.id}
                ref={comment.id === linkedCommentId ? linkedCommentRef : undefined}
                className={cn(
                  "flex gap-3 rounded-lg border px-3 py-2.5",
                  comment.id === linkedCommentId ? "border-primary/60 bg-primary/5" : "border-border/50 bg-secondary/15",
                )}
              >
                <Avatar name={comment.author_name} src={comment.author_avatar_url} size="sm" className="mt-0.5 shrink-0" />
                <div className="min-w-0 flex-1 space-y-1.5">
                  <div className="flex flex-wrap items-center justify-between gap-2">
                    <div className="flex flex-wrap items-baseline gap-2">
                      <span className="text-sm font-semibold text-foreground">{comment.author_name}</span>
                      <time className="text-xs text-muted-foreground" dateTime={comment.created_at}>
                        {formatRelativeTime(comment.created_at)}
                      </time>
                      {wasEdited && (
                        <span className="text-[11px] text-muted-foreground">(edited)</span>
                      )}
                    </div>
                    {!isEditingThis && (canEditThisComment || canDeleteThisComment) && (
                      <div className="flex items-center gap-1">
                        {canEditThisComment && (
                          <button
                            type="button"
                            aria-label="Edit comment"
                            onClick={() => onStartEditComment(comment)}
                            className="rounded p-1 text-muted-foreground transition-colors hover:bg-secondary hover:text-foreground"
                          >
                            <Pencil className="h-3.5 w-3.5" aria-hidden="true" />
                          </button>
                        )}
                        {canDeleteThisComment && (
                          <button
                            type="button"
                            aria-label="Delete comment"
                            onClick={() => onRequestDeleteComment(comment.id)}
                            className="rounded p-1 text-muted-foreground transition-colors hover:bg-destructive/10 hover:text-destructive"
                          >
                            <Trash2 className="h-3.5 w-3.5" aria-hidden="true" />
                          </button>
                        )}
                      </div>
                    )}
                  </div>
                  {isEditingThis ? (
                    <div className="space-y-2 pt-1">
                      <CompactRichEditor
                        key={comment.id}
                        initialContent={comment.body}
                        onChange={onChangeEditingCommentBody}
                        label="Edit comment"
                        placeholder="Edit your comment…"
                        autoFocus
                        disabled={isSavingCommentEdit}
                        onPendingChange={onCommentEditUploadPendingChange}
                      />
                      <div className="flex items-center justify-end gap-2">
                        <Button
                          type="button"
                          size="sm"
                          variant="ghost"
                          disabled={isSavingCommentEdit}
                          onClick={onCancelEditComment}
                        >
                          Cancel
                        </Button>
                        <Button
                          type="button"
                          size="sm"
                          disabled={!editingCommentBody.trim() || isSavingCommentEdit || isCommentEditUploadPending}
                          isLoading={isSavingCommentEdit}
                          onClick={() => onSaveCommentEdit(comment.id)}
                        >
                          Save
                        </Button>
                      </div>
                    </div>
                  ) : (
                    <Markdown text={comment.body} />
                  )}
                </div>
              </article>
            );
          })}

          {comments.length === 0 && (
            <p className="rounded-lg border border-dashed border-border/70 px-3 py-5 text-center text-sm text-muted-foreground">
              No comments yet.
            </p>
          )}
        </div>

        {canComment && (
          <CommentComposer
            open={commentOpen}
            onOpenChange={onCommentOpenChange}
            value={newComment}
            onChange={onNewCommentChange}
            onSubmit={onAddComment}
            submitting={isSubmittingComment}
            uploadPending={isCommentUploadPending}
            onUploadPendingChange={onCommentUploadPendingChange}
            userName={userName ?? "User"}
            userAvatarUrl={userAvatarUrl}
            members={members}
            docs={docs}
          />
        )}
      </div>

      {activityView === "history" && (
        <div className="space-y-2 text-sm" aria-live="polite">
          {historyPending && <p className="text-muted-foreground">Loading issue history…</p>}
          {historyError && (
            <button type="button" className="text-primary underline" onClick={onRetryHistory}>
              Retry history
            </button>
          )}
          {historyEntries?.length === 0 && (
            <p className="rounded-lg border border-dashed border-border/70 px-3 py-5 text-center text-muted-foreground">
              No recorded changes.
            </p>
          )}
          {historyEntries?.map(entry => (
            <div
              key={entry.id}
              className="flex flex-wrap items-center justify-between gap-2 rounded-lg border border-border/60 bg-secondary/10 px-3 py-2"
            >
              <span className="text-sm text-foreground">
                <span className="font-medium">{entry.actor_name ?? "System"}</span>
                <span className="text-muted-foreground"> · {entry.action}</span>
              </span>
              <time className="text-xs text-muted-foreground" dateTime={entry.created_at}>
                {formatRelativeTime(entry.created_at)}
              </time>
            </div>
          ))}
        </div>
      )}
    </section>
  );
}
