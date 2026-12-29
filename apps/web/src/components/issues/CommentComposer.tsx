import { useEffect, useRef } from "react";
import { Avatar } from "../ui/Avatar";
import { Button } from "../ui/Button";
import { CompactRichEditor } from "../MarkdownEditor";
import type { MentionDoc } from "../RichText";
import type { WorkspaceMember } from "../../types";

const QUICK_REPLIES = [
  { label: "Status update…", template: "<p><strong>Status update:</strong>&nbsp;</p>" },
  { label: "Thanks…", template: "<p>Thanks!&nbsp;</p>" },
  { label: "Agree…", template: "<p>Agreed.&nbsp;</p>" },
];

interface CommentComposerProps {
  open: boolean;
  onOpenChange: (open: boolean) => void;
  value: string;
  onChange: (value: string) => void;
  onSubmit: () => Promise<void>;
  submitting: boolean;
  uploadPending: boolean;
  onUploadPendingChange: (pending: boolean) => void;
  userName: string;
  userAvatarUrl?: string | null;
  members: WorkspaceMember[];
  docs?: MentionDoc[];
}

export function CommentComposer({
  open,
  onOpenChange,
  value,
  onChange,
  onSubmit,
  submitting,
  uploadPending,
  onUploadPendingChange,
  userName,
  userAvatarUrl,
  members,
  docs = [],
}: CommentComposerProps) {
  const prompt = useRef<HTMLButtonElement>(null);
  const wasOpen = useRef(open);
  useEffect(() => {
    if (wasOpen.current && !open) prompt.current?.focus({ preventScroll: true });
    wasOpen.current = open;
  }, [open]);

  if (!open) {
    return (
      <div className="space-y-2 border-t border-border/60 pt-3">
        <div className="flex items-start gap-3">
          <Avatar name={userName} src={userAvatarUrl} size="sm" className="mt-1 shrink-0" />
          <div className="min-w-0 flex-1 space-y-2">
            <button
              ref={prompt}
              type="button"
              onClick={() => onOpenChange(true)}
              className="w-full rounded-lg border border-input bg-background px-3 py-2 text-left text-sm text-muted-foreground transition-colors hover:border-primary/40 hover:text-foreground"
            >
              Add a comment…
            </button>
            <div className="flex flex-wrap items-center gap-1.5">
              {QUICK_REPLIES.map((item) => (
                <button
                  key={item.label}
                  type="button"
                  onClick={() => {
                    onChange(item.template);
                    onOpenChange(true);
                  }}
                  className="rounded-md border border-border/70 bg-secondary/40 px-2.5 py-1 text-xs font-medium text-muted-foreground transition-colors hover:bg-accent hover:text-foreground"
                >
                  {item.label}
                </button>
              ))}
            </div>
            <p className="text-[11px] text-muted-foreground">
              Press{" "}
              <kbd className="rounded border border-border bg-secondary px-1.5 py-0.5 font-mono text-[10px] font-semibold text-foreground">
                M
              </kbd>{" "}
              to comment
            </p>
          </div>
        </div>
      </div>
    );
  }

  return (
    <fieldset disabled={submitting} className="min-w-0 border-t border-border/60 pt-3">
      <legend className="sr-only">New comment</legend>
      <div className="flex items-start gap-3">
        <Avatar name={userName} src={userAvatarUrl} size="sm" className="mt-1 shrink-0" />
        <div className="min-w-0 flex-1 space-y-2">
          <CompactRichEditor
            label="Write a comment"
            initialContent={value}
            onChange={onChange}
            placeholder="Write a comment… Type @ to mention a member or doc"
            autoFocus
            disabled={submitting}
            mentionMembers={members}
            mentionDocs={docs}
            showMentionShortcuts
            onPendingChange={onUploadPendingChange}
          />

          <div className="flex items-center gap-2">
            <Button size="sm" type="button" onClick={onSubmit} isLoading={submitting} disabled={!value.trim() || uploadPending}>
              Save
            </Button>
            <Button
              type="button"
              size="sm"
              variant="ghost"
              disabled={submitting}
              onClick={() => {
                onChange("");
                onOpenChange(false);
              }}
            >
              Cancel
            </Button>
          </div>
        </div>
      </div>
    </fieldset>
  );
}
