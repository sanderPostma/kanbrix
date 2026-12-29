import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { act, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { MemoryRouter } from "react-router-dom";
import { beforeAll, beforeEach, describe, expect, it, vi } from "vitest";
import { IssueDetailModal } from "./IssueDetailModal";
import { api } from "../../lib/api";
import { developmentApi } from "../../lib/api/development";
import { development, kanbrixRepository, pull } from "./developmentFixtures";
import type { Issue, WorkspaceMember } from "../../types";

let mockRole: "Owner" | "Admin" | "Member" | "Viewer" = "Member";
vi.mock("../../context/AuthContext", () => ({
  useAuth: () => ({ user: { id: "author", name: "Author" } }),
}));
vi.mock("../../context/WorkspaceContext", () => ({
  useWorkspace: () => ({ currentWorkspace: { id: "workspace", role: mockRole } }),
}));
vi.mock("../../context/useConfiguration", () => ({ useConfiguration: () => ({}) }));
vi.mock("../../context/useIssueForm", () => ({ useIssueForm: () => undefined }));
vi.mock("./Attachments", () => ({ Attachments: () => null }));
vi.mock("./IssueRelationsPanel", () => ({ IssueRelationsPanel: () => null }));
vi.mock("../ui/Toast", () => ({ useToast: () => ({ toast: vi.fn() }) }));

const date = "2026-12-01T00:00:00Z";
const issue: Issue = {
  id: "issue", project_id: "project", project_key: "KBX", issue_number: 1, identifier: "KBX-1",
  title: "Test ticket", type: "Task", priority: "Medium",
  status_id: "status", status_name: "Open", status_category: "todo",
  reporter_id: "author", reporter_name: "Author", position: 0,
  created_at: date, updated_at: date, labels: [],
};
const member: WorkspaceMember = {
  user_id: "member", name: "Ada Lee", email: "ada@example.com", role: "Member", joined_at: date,
};

function renderIssue(linkedCommentId?: string, shown: Issue = issue) {
  const onIssueUpdated = vi.fn();
  render(
    <MemoryRouter>
      <QueryClientProvider client={new QueryClient({ defaultOptions: { queries: { retry: false } } })}>
        <IssueDetailModal isOpen issue={shown} linkedCommentId={linkedCommentId} statuses={[]} onClose={vi.fn()}
          onIssueUpdated={onIssueUpdated} onIssueDeleted={vi.fn()} />
      </QueryClientProvider>
    </MemoryRouter>,
  );
  return onIssueUpdated;
}

describe("issue detail editors", () => {
  beforeAll(() => {
    HTMLDialogElement.prototype.showModal = function () { this.open = true; };
    HTMLDialogElement.prototype.close = function () { this.open = false; };
  });

  beforeEach(() => {
    mockRole = "Member";
    vi.spyOn(api.sprints, "list").mockResolvedValue([]);
    vi.spyOn(api.workspaces, "members").mockResolvedValue([member]);
    vi.spyOn(api.projects.docs, "list").mockResolvedValue([]);
    vi.spyOn(api.comments, "list").mockResolvedValue([]);
    vi.spyOn(developmentApi, "get").mockResolvedValue(development());
  });

  it.each([["Member", true], ["Viewer", false]] as const)(
    "lets a %s remove development entries: %s", async (role, may) => {
      mockRole = role;
      vi.spyOn(developmentApi, "get").mockResolvedValue(development({ pull_requests: [pull()] }));
      renderIssue();
      fireEvent.click(await screen.findByRole("button", { name: "Show all", hidden: true }));
      const dialog = screen.getByRole("dialog", { name: "Development KBX-1" });
      expect(within(dialog).queryByRole("button", { name: /^Not this issue/ }) !== null).toBe(may);
    });

  it("posts a quick reply with a member mention without submitting the issue form", async () => {
    const update = vi.spyOn(api.issues, "update").mockResolvedValue(issue);
    const create = vi.spyOn(api.comments, "create").mockImplementation(async (issueId, { body }) => ({
      id: "comment", issue_id: issueId, body, author_id: "author", author_name: "Author",
      created_at: date, updated_at: date,
    }));
    renderIssue();
    fireEvent.click(screen.getByRole("button", { name: "Edit issue" }));
    fireEvent.click(screen.getByRole("button", { name: "Thanks…" }));
    const composer = screen.getByRole("group", { name: "New comment" });
    fireEvent.click(await within(composer).findByRole("button", { name: "Mention Ada Lee" }, { timeout: 10_000 }));
    fireEvent.click(within(composer).getByRole("button", { name: "Save" }));

    await waitFor(() => expect(create).toHaveBeenCalledWith(issue.id, {
      body: expect.stringMatching(/^<p>Thanks!(?: |&nbsp;)+<span data-mention-id="member">@Ada Lee<\/span>/),
    }));
    expect(await screen.findByText("@Ada Lee")).toHaveAttribute("data-mention-id", member.user_id);
    expect(update).not.toHaveBeenCalled();

    const prompt = screen.getByRole("button", { name: "Add a comment…" });
    expect(prompt).toHaveFocus();
    fireEvent.keyDown(prompt, { key: "m" });
    expect(await screen.findByRole("textbox", { name: "Write a comment" }, { timeout: 10_000 })).toBeVisible();
  }, 15_000);

  it("saves an inline description with a member mention", async () => {
    const update = vi.spyOn(api.issues, "update").mockImplementation(async (_id, fields) => ({
      ...issue, description: fields.description,
    }));
    const onUpdated = renderIssue();
    fireEvent.click(screen.getByRole("button", { name: "Add a description…" }));
    const editor = await screen.findByRole("textbox", { name: "Edit description" }, { timeout: 10_000 });
    fireEvent.click(await screen.findByRole("button", { name: "Mention a member or doc" }));
    fireEvent.click(await screen.findByRole("button", { name: "Ada Lee" }));
    expect(editor).toHaveTextContent("@Ada Lee");
    fireEvent.click(screen.getByRole("button", { name: "Save" }));

    await waitFor(() => expect(update).toHaveBeenCalledWith(issue.id, {
      description: expect.stringContaining('<span data-mention-id="member">@Ada Lee</span>'),
    }));
    expect(onUpdated).toHaveBeenCalled();
  });

  it("enters edit mode on clicking Edit issue without reusing the button as submit, and saves changes", async () => {
    const update = vi.spyOn(api.issues, "update").mockImplementation(async (_id, fields) => ({
      ...issue, title: fields.title ?? issue.title,
    }));
    const onUpdated = renderIssue();
    const editButton = screen.getByRole("button", { name: "Edit issue" });
    fireEvent.click(editButton);

    // Must not reuse the clicked button DOM node as the Save submit button
    expect(editButton.isConnected).toBe(false);
    const titleInput = screen.getByLabelText("Title");
    expect(titleInput).toHaveValue(issue.title);
    fireEvent.change(titleInput, { target: { value: "Updated ticket" } });
    fireEvent.click(screen.getAllByRole("button", { name: "Save" })[0]);

    await waitFor(() => expect(update).toHaveBeenCalledWith(issue.id, { title: "Updated ticket" }));
    expect(onUpdated).toHaveBeenCalled();
  });

  it("only allows workspace owners to delete a ticket while editing", async () => {
    const remove = vi.spyOn(api.issues, "delete").mockResolvedValue(undefined);
    const { unmount } = render(
      <MemoryRouter>
        <QueryClientProvider client={new QueryClient({ defaultOptions: { queries: { retry: false } } })}>
          <IssueDetailModal isOpen issue={issue} statuses={[]} onClose={vi.fn()}
            onIssueUpdated={vi.fn()} onIssueDeleted={vi.fn()} />
        </QueryClientProvider>
      </MemoryRouter>,
    );
    fireEvent.click(screen.getByRole("button", { name: "Edit issue" }));
    expect(screen.queryByRole("button", { name: "Delete issue" })).not.toBeInTheDocument();
    unmount();

    mockRole = "Owner";
    const onDeleted = vi.fn();
    render(
      <MemoryRouter>
        <QueryClientProvider client={new QueryClient({ defaultOptions: { queries: { retry: false } } })}>
          <IssueDetailModal isOpen issue={issue} statuses={[]} onClose={vi.fn()}
            onIssueUpdated={vi.fn()} onIssueDeleted={onDeleted} />
        </QueryClientProvider>
      </MemoryRouter>,
    );
    expect(screen.queryByRole("button", { name: "Delete issue" })).not.toBeInTheDocument();
    fireEvent.click(screen.getByRole("button", { name: "Edit issue" }));
    fireEvent.click(screen.getByRole("button", { name: "Delete issue" }));
    fireEvent.click(screen.getAllByRole("button", { name: "Delete issue" })[1]);
    await waitFor(() => expect(remove).toHaveBeenCalledWith(issue.id));
    expect(onDeleted).toHaveBeenCalled();
  });

  it("highlights the linked comment when comments load", async () => {
    vi.spyOn(api.comments, "list").mockResolvedValue([
      { id: "older", issue_id: issue.id, body: "Older comment", author_id: "author",
        author_name: "Author", created_at: date, updated_at: date },
      { id: "linked", issue_id: issue.id, body: "Mentioned comment", author_id: "author",
        author_name: "Author", created_at: date, updated_at: date },
    ]);
    renderIssue("linked");

    expect((await screen.findByText("Mentioned comment")).closest("article")).toHaveClass("border-primary/60");
    expect(screen.getByText("Older comment").closest("article")).not.toHaveClass("border-primary/60");
  });

  it("allows adding a flag with an optional reason and removing the flag", async () => {
    const update = vi.spyOn(api.issues, "update").mockResolvedValue({
      ...issue,
      flagged: true,
      flag_reason: "Waiting on API key",
    });
    const onIssueUpdated = vi.fn();

    const { rerender } = render(
      <MemoryRouter>
        <QueryClientProvider client={new QueryClient({ defaultOptions: { queries: { retry: false } } })}>
          <IssueDetailModal
            isOpen
            issue={issue}
            statuses={[]}
            onClose={vi.fn()}
            onIssueUpdated={onIssueUpdated}
            onIssueDeleted={vi.fn()}
          />
        </QueryClientProvider>
      </MemoryRouter>,
    );

    fireEvent.click(screen.getByRole("button", { name: "More actions" }));
    fireEvent.click(screen.getByRole("menuitem", { name: "Add flag" }));
    fireEvent.change(screen.getByLabelText("Flag reason (optional)"), {
      target: { value: "Waiting on API key" },
    });
    fireEvent.click(screen.getByRole("button", { name: "Flag issue" }));

    await waitFor(() =>
      expect(update).toHaveBeenCalledWith(issue.id, {
        flagged: true,
        flag_reason: "Waiting on API key",
      }),
    );

    update.mockResolvedValue({ ...issue, flagged: false, flag_reason: null });
    rerender(
      <MemoryRouter>
        <QueryClientProvider client={new QueryClient({ defaultOptions: { queries: { retry: false } } })}>
          <IssueDetailModal
            isOpen
            issue={{ ...issue, flagged: true, flag_reason: "Waiting on API key" }}
            statuses={[]}
            onClose={vi.fn()}
            onIssueUpdated={onIssueUpdated}
            onIssueDeleted={vi.fn()}
          />
        </QueryClientProvider>
      </MemoryRouter>,
    );

    expect(screen.getByText(/Waiting on API key/)).toBeInTheDocument();
    fireEvent.click(screen.getAllByRole("button", { name: "Remove flag" })[0]);

    await waitFor(() =>
      expect(update).toHaveBeenCalledWith(issue.id, {
        flagged: false,
        flag_reason: null,
      }),
    );
  });

  it("renders the compact breadcrumb header with parent issue and header actions", async () => {
    vi.spyOn(api.issues, "get").mockResolvedValue({
      ...issue,
      id: "epic-18",
      identifier: "KBX-18",
      type: "Epic",
      title: "Parent epic",
    });
    vi.spyOn(api.issues, "interactions").mockResolvedValue({
      watching: true,
      watcher_count: 1,
      watchers: [],
      voted: false,
      vote_count: 0,
    });

    render(
      <MemoryRouter>
        <QueryClientProvider client={new QueryClient({ defaultOptions: { queries: { retry: false } } })}>
          <IssueDetailModal
            isOpen
            issue={{ ...issue, parent_issue_id: "epic-18" }}
            statuses={[]}
            onClose={vi.fn()}
            onIssueUpdated={vi.fn()}
            onIssueDeleted={vi.fn()}
          />
        </QueryClientProvider>
      </MemoryRouter>,
    );

    const breadcrumb = screen.getByRole("navigation", { name: "Issue breadcrumb" });
    expect(await within(breadcrumb).findByRole("link", { name: "KBX-18" })).toHaveAttribute("href", "/issues/epic-18");
    expect(within(breadcrumb).getByText("KBX-1")).toBeInTheDocument();
    expect(await screen.findByRole("button", { name: "Stop watching issue" })).toHaveTextContent("1");
    expect(screen.getByRole("button", { name: "Copy issue link" })).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "More actions" })).toBeInTheDocument();
  });

  async function openKanbrixLink() {
    vi.spyOn(developmentApi, "get").mockResolvedValue(development({
      pull_requests: [pull({ ...kanbrixRepository, url: null, title: "Kanbrix change" })],
    }));
    renderIssue();
    fireEvent.click(await screen.findByRole("button", { name: "Show all", hidden: true }));
    const dialog = within(screen.getByRole("dialog", { name: "Development KBX-1" }));
    return () => dialog.getByRole("link", { name: "Kanbrix change" });
  }

  it("follows a Kanbrix link in the same tab without a draft", async () => {
    const link = await openKanbrixLink();
    expect(link()).not.toHaveAttribute("target");
  });

  it.each([
    ["the issue is edited", () => { fireEvent.click(screen.getByRole("button", { name: "Edit issue", hidden: true })); }],
    ["a description is written", () => {
      fireEvent.click(screen.getByRole("button", { name: "Add a description…", hidden: true }));
    }],
    ["a save is running", () => {
      vi.spyOn(api.issues, "update").mockReturnValue(new Promise(() => {}));
      fireEvent.click(screen.getByRole("button", { name: "Edit issue", hidden: true }));
      fireEvent.change(screen.getByLabelText("Title"), { target: { value: "New" } });
      fireEvent.click(screen.getAllByRole("button", { name: "Save", hidden: true })[0]);
    }],
  ])("opens a Kanbrix link in a new tab while %s", async (_name, begin) => {
    const link = await openKanbrixLink();
    begin();
    await waitFor(() => expect(link()).toHaveAttribute("target", "_blank"));
    expect(link()).toHaveAttribute("rel", "noopener noreferrer");
  });

  it.each([
    ["a media upload of a comment is running", async () => {
      holdUploads();
      fireEvent.click(screen.getByRole("button", { name: "Add a comment…", hidden: true }));
      pasteScreenshot(await screen.findByRole("textbox", { name: "Write a comment", hidden: true },
        { timeout: 10_000 }));
    }],
    ["a media upload of the description is running", async () => {
      holdUploads();
      fireEvent.click(screen.getByRole("button", { name: "Add a description…", hidden: true }));
      pasteScreenshot(await screen.findByRole("textbox", { name: "Edit description", hidden: true },
        { timeout: 10_000 }));
      // The upload goes on in the full form, and nothing else is unsaved then.
      await waitFor(() => expect(uploading()).toBeInTheDocument());
    }],
    ["a reason for a flag is written", async () => {
      fireEvent.click(screen.getByRole("button", { name: "More actions", hidden: true }));
      fireEvent.click(screen.getByRole("menuitem", { name: "Add flag", hidden: true }));
      fireEvent.change(screen.getByLabelText("Flag reason (optional)"), { target: { value: "Waiting" } });
    }],
    ["something is written to the AI bot", async () => {
      fireEvent.click(screen.getByRole("button", { name: "More actions", hidden: true }));
      fireEvent.click(await screen.findByRole("menuitem", { name: "Ask Helper", hidden: true }));
      fireEvent.change(screen.getByLabelText("Ask Helper"), { target: { value: "Why?" } });
    }],
  ])("opens a Kanbrix link in a new tab while %s", async (_name, begin) => {
    vi.spyOn(api.aiBot, "status").mockResolvedValue({
      enabled: true, bot_name: "Helper", model: "model", auto_reply_mentions: false,
    } as Awaited<ReturnType<typeof api.aiBot.status>>);
    const link = await openKanbrixLink();
    expect(link()).not.toHaveAttribute("target");
    await begin();
    await waitFor(() => expect(link()).toHaveAttribute("target", "_blank"));
  }, 30_000);
});

const mediaUrl = "/api/v1/issues/issue/attachments/media?inline=true";
const comment = {
  id: "comment", issue_id: issue.id, body: "<p>Old comment</p>", author_id: "author",
  author_name: "Author", created_at: date, updated_at: date,
};

/** Holds every attachment upload open until the test finishes or fails it. */
function holdUploads() {
  const held: Array<(response: Response) => void> = [];
  vi.spyOn(globalThis, "fetch").mockImplementation((input, init) => {
    if (init?.method === "POST" && String(input).endsWith("/attachments")) {
      return new Promise<Response>(resolve => held.push(resolve));
    }
    return Promise.reject(new TypeError("offline"));
  });
  const respond = (body: unknown, status: number) => act(async () => {
    held.shift()!(new Response(JSON.stringify(body), { status, headers: { "content-type": "application/json" } }));
  });
  return {
    finish: () => respond({ id: "media" }, 201),
    fail: () => respond({ error: { message: "Edit access required" } }, 403),
  };
}

function pasteScreenshot(target: HTMLElement) {
  const event = new Event("paste", { bubbles: true, cancelable: true });
  const files = [new File([new Uint8Array([137, 80, 78, 71])], "image.png", { type: "image/png" })];
  Object.defineProperty(event, "clipboardData", { value: { files, types: ["Files"], items: [], getData: () => "" } });
  fireEvent(target, event);
}

const textbox = (name: string) => screen.findByRole("textbox", { name }, { timeout: 10_000 });
const occurrences = (html: string | undefined | null) => (html ?? "").split(mediaUrl).length - 1;
const uploading = () => screen.queryByText("Uploading attachment…");

describe("issue detail saves while media is uploading", () => {
  const described: Issue = { ...issue, description: "<p>Keep me</p>" };

  beforeAll(() => {
    HTMLDialogElement.prototype.showModal = function () { this.open = true; };
    HTMLDialogElement.prototype.close = function () { this.open = false; };
  });

  beforeEach(() => {
    // Drops the spies of the tests above, together with the calls they recorded.
    vi.restoreAllMocks();
    mockRole = "Member";
    vi.spyOn(api.sprints, "list").mockResolvedValue([]);
    vi.spyOn(api.workspaces, "members").mockResolvedValue([member]);
    vi.spyOn(api.projects.docs, "list").mockResolvedValue([]);
    vi.spyOn(api.comments, "list").mockResolvedValue([]);
    vi.spyOn(developmentApi, "get").mockResolvedValue(development());
  });

  const spyUpdate = () => vi.spyOn(api.issues, "update").mockImplementation(async (_id, fields) => ({
    ...described, description: fields.description,
  }));
  const spyCreate = () => vi.spyOn(api.comments, "create").mockImplementation(async (_id, { body }) => ({ ...comment, body }));
  const spyCommentUpdate = () => vi.spyOn(api.comments, "update").mockImplementation(async (_i, _c, { body }) => ({ ...comment, body }));

  async function openFullForm() {
    renderIssue(undefined, described);
    fireEvent.click(screen.getByRole("button", { name: "Edit issue" }));
    return textbox("Edit description");
  }

  async function openDescription() {
    renderIssue(undefined, described);
    fireEvent.click(screen.getByRole("button", { name: "Edit description" }));
    return textbox("Edit description");
  }

  async function openComposer() {
    fireEvent.click(screen.getByRole("button", { name: "Thanks…" }));
    return textbox("Write a comment");
  }

  async function openCommentEdit() {
    vi.spyOn(api.comments, "list").mockResolvedValue([comment]);
    renderIssue();
    fireEvent.click(await screen.findByRole("button", { name: "Edit comment" }));
    return textbox("Edit comment");
  }

  it("blocks the full edit form until the link is in the description", async () => {
    const uploads = holdUploads();
    const update = spyUpdate();
    const editor = await openFullForm();
    const form = editor.closest("form")!;

    // Submitted in the same tick as the paste, before anything has rendered again.
    act(() => {
      pasteScreenshot(editor);
      fireEvent.submit(form);
    });
    expect(screen.getByLabelText("Title")).toBeInTheDocument();

    const saves = screen.getAllByRole("button", { name: "Save" });
    expect(saves).toHaveLength(2);
    for (const save of saves) {
      expect(save).toBeDisabled();
      fireEvent.click(save);
    }
    fireEvent.submit(form);
    expect(screen.getByText("Waiting for the upload to finish before saving.")).toBeInTheDocument();
    expect(screen.queryByText("You have unsaved changes.")).not.toBeInTheDocument();
    expect(update).not.toHaveBeenCalled();
    expect(editor.isConnected).toBe(true);

    await uploads.finish();
    await waitFor(() => expect(uploading()).not.toBeInTheDocument());
    expect(screen.getByText("You have unsaved changes.")).toBeInTheDocument();
    expect(update).not.toHaveBeenCalled();
    fireEvent.click(screen.getAllByRole("button", { name: "Save" })[0]);

    await waitFor(() => expect(update).toHaveBeenCalledOnce());
    expect(update.mock.calls[0][1].description).toContain("Keep me");
    expect(occurrences(update.mock.calls[0][1].description)).toBe(1);
  }, 15_000);

  it("blocks the inline description until the link is in it", async () => {
    const uploads = holdUploads();
    const update = spyUpdate();
    const editor = await openDescription();

    // Without a change, saving only closes the editor.
    fireEvent.change(screen.getByRole("combobox", { name: "Text style" }), { target: { value: "2" } });
    const save = screen.getByRole("button", { name: "Save" });
    // Clicked in the same tick as the paste, so the handler runs before the button is disabled.
    act(() => {
      pasteScreenshot(editor);
      fireEvent.click(save);
    });
    expect(save).toBeDisabled();
    fireEvent.click(save);
    expect(update).not.toHaveBeenCalled();
    expect(editor.isConnected).toBe(true);

    await uploads.finish();
    await waitFor(() => expect(save).toBeEnabled());
    expect(update).not.toHaveBeenCalled();
    fireEvent.click(save);

    await waitFor(() => expect(update).toHaveBeenCalledOnce());
    expect(update.mock.calls[0][1].description).toContain("Keep me");
    expect(occurrences(update.mock.calls[0][1].description)).toBe(1);
  }, 15_000);

  it("blocks a new comment until the link is in it", async () => {
    const uploads = holdUploads();
    const create = spyCreate();
    renderIssue();
    const editor = await openComposer();

    const save = screen.getByRole("button", { name: "Save" });
    // Clicked in the same tick as the paste, so the handler runs before the button is disabled.
    act(() => {
      pasteScreenshot(editor);
      fireEvent.click(save);
    });
    expect(save).toBeDisabled();
    fireEvent.click(save);
    expect(create).not.toHaveBeenCalled();
    expect(editor.isConnected).toBe(true);

    await uploads.finish();
    await waitFor(() => expect(save).toBeEnabled());
    expect(create).not.toHaveBeenCalled();
    fireEvent.click(save);

    await waitFor(() => expect(create).toHaveBeenCalledOnce());
    expect(create.mock.calls[0][1].body).toContain("Thanks!");
    expect(occurrences(create.mock.calls[0][1].body)).toBe(1);
  }, 15_000);

  it("blocks an edited comment until the link is in it", async () => {
    const uploads = holdUploads();
    const update = spyCommentUpdate();
    const editor = await openCommentEdit();

    const save = screen.getByRole("button", { name: "Save" });
    // Clicked in the same tick as the paste, so the handler runs before the button is disabled.
    act(() => {
      pasteScreenshot(editor);
      fireEvent.click(save);
    });
    expect(save).toBeDisabled();
    fireEvent.click(save);
    expect(update).not.toHaveBeenCalled();
    expect(editor.isConnected).toBe(true);

    await uploads.finish();
    await waitFor(() => expect(save).toBeEnabled());
    expect(update).not.toHaveBeenCalled();
    fireEvent.click(save);

    await waitFor(() => expect(update).toHaveBeenCalledOnce());
    expect(update.mock.calls[0][2].body).toContain("Old comment");
    expect(occurrences(update.mock.calls[0][2].body)).toBe(1);
  }, 15_000);

  it("keeps the draft and the error after a failed upload and saves without the media", async () => {
    const uploads = holdUploads();
    const update = spyUpdate();
    const editor = await openDescription();

    pasteScreenshot(editor);
    await uploads.fail();

    expect(await screen.findByRole("alert")).toHaveTextContent("Edit access required");
    expect(editor).toHaveTextContent("Keep me");
    await waitFor(() => expect(screen.getByRole("button", { name: "Save" })).toBeEnabled());
    expect(update).not.toHaveBeenCalled();
    fireEvent.change(screen.getByRole("combobox", { name: "Text style" }), { target: { value: "2" } });
    fireEvent.click(screen.getByRole("button", { name: "Save" }));

    await waitFor(() => expect(update).toHaveBeenCalledWith(issue.id, { description: expect.stringContaining("<h2>Keep me</h2>") }));
  }, 15_000);

  it("saves the description while a comment upload is pending", async () => {
    holdUploads();
    const update = spyUpdate();
    renderIssue(undefined, described);
    pasteScreenshot(await openComposer());
    fireEvent.click(screen.getByRole("button", { name: "Edit description" }));
    await textbox("Edit description");
    const section = screen.getByRole("heading", { name: "Description" }).closest("section")!;
    fireEvent.change(within(section).getByRole("combobox", { name: "Text style" }), { target: { value: "2" } });
    fireEvent.click(within(section).getByRole("button", { name: "Save" }));

    await waitFor(() => expect(update).toHaveBeenCalledWith(issue.id, { description: expect.stringContaining("<h2>Keep me</h2>") }));
  }, 15_000);

  it("carries a pending description upload into the full edit form", async () => {
    const uploads = holdUploads();
    const update = spyUpdate();
    const editor = await openDescription();

    pasteScreenshot(editor);
    fireEvent.click(screen.getByRole("button", { name: "Edit issue" }));
    expect(screen.getByRole("textbox", { name: "Edit description" })).toBe(editor);
    for (const save of screen.getAllByRole("button", { name: "Save" })) expect(save).toBeDisabled();
    fireEvent.submit(editor.closest("form")!);
    expect(screen.getByLabelText("Title")).toBeInTheDocument();

    await uploads.finish();
    await waitFor(() => expect(uploading()).not.toBeInTheDocument());
    fireEvent.click(screen.getAllByRole("button", { name: "Save" })[0]);

    await waitFor(() => expect(update).toHaveBeenCalledOnce());
    expect(occurrences(update.mock.calls[0][1].description)).toBe(1);
  }, 15_000);

  it("can cancel during an upload and is not stuck afterwards", async () => {
    holdUploads();
    const update = spyUpdate();
    pasteScreenshot(await openDescription());

    const cancel = screen.getByRole("button", { name: "Cancel" });
    expect(cancel).toBeEnabled();
    fireEvent.click(cancel);
    expect(screen.queryByRole("textbox", { name: "Edit description" })).not.toBeInTheDocument();

    fireEvent.click(screen.getByRole("button", { name: "Edit description" }));
    await textbox("Edit description");
    fireEvent.change(screen.getByRole("combobox", { name: "Text style" }), { target: { value: "2" } });
    const save = screen.getByRole("button", { name: "Save" });
    expect(save).toBeEnabled();
    fireEvent.click(save);
    await waitFor(() => expect(update).toHaveBeenCalledOnce());
  }, 15_000);

  it("accepts no new media while an edited comment is being saved", async () => {
    holdUploads();
    vi.spyOn(api.comments, "update").mockReturnValue(new Promise(() => undefined));
    const editor = await openCommentEdit();

    fireEvent.click(screen.getByRole("button", { name: "Save" }));
    await waitFor(() => expect(editor).toHaveAttribute("contenteditable", "false"));
    pasteScreenshot(editor);

    expect(uploading()).not.toBeInTheDocument();
  }, 15_000);

  async function visitHistoryDuringUpload(uploads: ReturnType<typeof holdUploads>, editor: HTMLElement) {
    vi.spyOn(api.workspaces, "activity").mockResolvedValue([]);
    pasteScreenshot(editor);
    fireEvent.click(screen.getByRole("button", { name: "History" }));
    expect(screen.queryByRole("textbox")).not.toBeInTheDocument();
    // An editor that left the page is destroyed on a timer; let it pass, as it would for a person.
    await act(() => new Promise(resolve => setTimeout(resolve, 20)));
    await uploads.finish();
    await waitFor(() => expect(uploading()).not.toBeInTheDocument());
    fireEvent.click(screen.getByRole("button", { name: /^Comments/ }));
  }

  it("finishes a new comment's upload while the history is shown", async () => {
    const uploads = holdUploads();
    const create = spyCreate();
    renderIssue();
    await visitHistoryDuringUpload(uploads, await openComposer());

    await textbox("Write a comment");
    const save = screen.getByRole("button", { name: "Save" });
    expect(save).toBeEnabled();
    fireEvent.click(save);

    await waitFor(() => expect(create).toHaveBeenCalledOnce());
    expect(occurrences(create.mock.calls[0][1].body)).toBe(1);
  }, 15_000);

  it("finishes an edited comment's upload while the history is shown", async () => {
    const uploads = holdUploads();
    const update = spyCommentUpdate();
    await visitHistoryDuringUpload(uploads, await openCommentEdit());

    await textbox("Edit comment");
    const save = screen.getByRole("button", { name: "Save" });
    expect(save).toBeEnabled();
    fireEvent.click(save);

    await waitFor(() => expect(update).toHaveBeenCalledOnce());
    expect(update.mock.calls[0][2].body).toContain("Old comment");
    expect(occurrences(update.mock.calls[0][2].body)).toBe(1);
  }, 15_000);

  it("focuses the open comment when M leads back from the history", async () => {
    vi.spyOn(api.workspaces, "activity").mockResolvedValue([]);
    renderIssue();
    const composer = await openComposer();
    await waitFor(() => expect(composer).toHaveFocus());
    const history = screen.getByRole("button", { name: "History" });
    history.focus();
    fireEvent.click(history);
    fireEvent.keyDown(history, { key: "m" });

    const editor = await textbox("Write a comment");
    await waitFor(() => expect(editor).toHaveFocus());
  }, 15_000);
});
