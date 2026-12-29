import React from "react";
import { describe, expect, it, vi } from "vitest";
import { fireEvent, render, screen } from "@testing-library/react";
import { IssueActivitySection } from "./IssueActivitySection";

describe("IssueActivitySection", () => {
  it("switches between comments and history views and triggers edit/delete callbacks", () => {
    const onViewChange = vi.fn();
    const onStartEdit = vi.fn();
    const onRequestDelete = vi.fn();
    const ref = React.createRef<HTMLElement>();

    const comment = {
      id: "c1",
      issue_id: "i1",
      author_id: "u1",
      author_name: "Ada",
      body: "Shipped the fix",
      created_at: "2026-12-01T10:00:00Z",
      updated_at: "2026-12-01T10:00:00Z",
    };

    const { rerender } = render(
      <IssueActivitySection
        activityView="comments"
        onActivityViewChange={onViewChange}
        comments={[comment]}
        linkedCommentRef={ref}
        userId="u1"
        userName="Ada"
        memberRole="Member"
        canEditIssues={true}
        canComment={true}
        editingCommentId={null}
        editingCommentBody=""
        isSavingCommentEdit={false}
        onStartEditComment={onStartEdit}
        onChangeEditingCommentBody={vi.fn()}
        onCancelEditComment={vi.fn()}
        onSaveCommentEdit={vi.fn()}
        onRequestDeleteComment={onRequestDelete}
        commentOpen={false}
        onCommentOpenChange={vi.fn()}
        newComment=""
        onNewCommentChange={vi.fn()}
        onAddComment={async () => {}}
        isSubmittingComment={false}
        isCommentUploadPending={false}
        onCommentUploadPendingChange={vi.fn()}
        isCommentEditUploadPending={false}
        onCommentEditUploadPendingChange={vi.fn()}
        members={[]}
        docs={[]}
        historyPending={false}
        historyError={false}
        historyEntries={[{ id: "h1", actor_name: "Ada", action: "moved to Done", created_at: "2026-12-01T11:00:00Z" }]}
        onRetryHistory={vi.fn()}
      />,
    );

    expect(screen.getByText("Shipped the fix")).toBeInTheDocument();
    fireEvent.click(screen.getByRole("button", { name: "Edit comment" }));
    expect(onStartEdit).toHaveBeenCalledWith(comment);
    fireEvent.click(screen.getByRole("button", { name: "Delete comment" }));
    expect(onRequestDelete).toHaveBeenCalledWith("c1");

    fireEvent.click(screen.getByRole("button", { name: /History/i }));
    expect(onViewChange).toHaveBeenCalledWith("history");

    rerender(
      <IssueActivitySection
        activityView="history"
        onActivityViewChange={onViewChange}
        comments={[comment]}
        linkedCommentRef={ref}
        userId="u1"
        userName="Ada"
        memberRole="Member"
        canEditIssues={true}
        canComment={true}
        editingCommentId={null}
        editingCommentBody=""
        isSavingCommentEdit={false}
        onStartEditComment={onStartEdit}
        onChangeEditingCommentBody={vi.fn()}
        onCancelEditComment={vi.fn()}
        onSaveCommentEdit={vi.fn()}
        onRequestDeleteComment={onRequestDelete}
        commentOpen={false}
        onCommentOpenChange={vi.fn()}
        newComment=""
        onNewCommentChange={vi.fn()}
        onAddComment={async () => {}}
        isSubmittingComment={false}
        isCommentUploadPending={false}
        onCommentUploadPendingChange={vi.fn()}
        isCommentEditUploadPending={false}
        onCommentEditUploadPendingChange={vi.fn()}
        members={[]}
        docs={[]}
        historyPending={false}
        historyError={false}
        historyEntries={[{ id: "h1", actor_name: "Ada", action: "moved to Done", created_at: "2026-12-01T11:00:00Z" }]}
        onRetryHistory={vi.fn()}
      />,
    );

    expect(screen.getByText(/moved to Done/)).toBeInTheDocument();
  });
});
