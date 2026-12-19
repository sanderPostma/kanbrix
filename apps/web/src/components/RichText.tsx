import { lazy, Suspense, useContext, useEffect, useMemo, useRef, useState, type KeyboardEvent } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import ReactMarkdown from "react-markdown";
import { Mark, Node, mergeAttributes, type Editor } from "@tiptap/core";
import { EditorContent, useEditor, useEditorState } from "@tiptap/react";
import StarterKit from "@tiptap/starter-kit";
import { TableKit } from "@tiptap/extension-table";
import { Highlight } from "@tiptap/extension-highlight";
import { Image } from "@tiptap/extension-image";
import { TaskItem } from "@tiptap/extension-task-item";
import { TaskList } from "@tiptap/extension-task-list";
import { CharacterCount, Placeholder } from "@tiptap/extensions";
import { CodeBlockLowlight } from "@tiptap/extension-code-block-lowlight";
import { common, createLowlight } from "lowlight";
import {
  AtSign, Bold, Code2, FileText, Highlighter, ImagePlus, Italic, Link2, List, ListOrdered,
  Quote, Redo2, Table2, Underline, Undo2, UserPlus, Video as VideoIcon,
  type LucideIcon,
} from "lucide-react";
import { projectDocPath } from "../lib/docLinks";
import { isRichText, sanitizeRichText } from "../lib/richText";
import { MediaUploadContext, mediaFiles } from "../lib/mediaUpload";
import { cn } from "../lib/utils";
import { LinkDialog } from "./ui/ActionDialogs";
import { ProjectSpinner } from "./ui/ProjectSpinner";
import { SelectBox } from "./ui/SelectBox";
import { Avatar } from "./ui/Avatar";
import type { ProjectDoc, WorkspaceMember } from "../types";

export type MentionDoc = Pick<ProjectDoc, "id" | "project_id" | "title">;

type MentionMatch =
  | { key: string; kind: "member"; label: string; member: WorkspaceMember }
  | { key: string; kind: "doc"; label: string; doc: MentionDoc };

const HtmlSourceEditor = lazy(() => import("./HtmlSourceEditor"));
const lowlight = createLowlight(common);

const MentionNode = Node.create({
  name: "memberMention",
  group: "inline",
  inline: true,
  atom: true,
  addAttributes() {
    return {
      memberId: {
        default: null,
        parseHTML: element => element.getAttribute("data-mention-id"),
        renderHTML: attributes => ({ "data-mention-id": attributes.memberId }),
      },
      label: {
        default: "",
        parseHTML: element => element.textContent?.replace(/^@/, "") ?? "",
        rendered: false,
      },
    };
  },
  parseHTML() {
    return [{ tag: "span[data-mention-id]" }];
  },
  renderHTML({ node, HTMLAttributes }) {
    return ["span", HTMLAttributes, `@${node.attrs.label}`];
  },
  renderText({ node }) {
    return `@${node.attrs.label}`;
  },
});

const DocMentionNode = Node.create({
  name: "docMention",
  group: "inline",
  inline: true,
  atom: true,
  addAttributes() {
    return {
      docId: {
        default: null,
        parseHTML: element => element.getAttribute("data-doc-id"),
        renderHTML: attributes => ({ "data-doc-id": attributes.docId }),
      },
      href: {
        default: null,
        parseHTML: element => element.getAttribute("href"),
        renderHTML: attributes => (attributes.href ? { href: attributes.href } : {}),
      },
      label: {
        default: "",
        parseHTML: element => element.textContent?.trim() ?? "",
        rendered: false,
      },
    };
  },
  parseHTML() {
    return [{ tag: "a[data-doc-id]" }, { tag: "span[data-doc-id]" }];
  },
  renderHTML({ node, HTMLAttributes }) {
    return ["a", mergeAttributes({ class: "doc-mention" }, HTMLAttributes), node.attrs.label];
  },
  renderText({ node }) {
    return node.attrs.label;
  },
});

function mentionAtCursor(editor: Editor) {
  const { empty, $from, from } = editor.state.selection;
  if (!empty || !$from.parent.isTextblock || $from.parent.type.spec.code || editor.isActive("code")) return null;
  const before = $from.parent.textBetween(0, $from.parentOffset, undefined, "\uFFFC");
  const match = /(?:^|[\s(\uFFFC])(@([^@\uFFFC]*))$/.exec(before);
  return match ? { from: from - match[1].length, to: from, query: match[2] } : null;
}

const VideoNode = Node.create({
  name: "video",
  group: "block",
  atom: true,
  addAttributes() {
    return {
      src: { default: null },
      controls: { default: true },
    };
  },
  parseHTML() {
    return [{ tag: "video[src]" }];
  },
  renderHTML({ HTMLAttributes }) {
    return ["video", mergeAttributes({ controls: true, class: "max-w-full rounded-lg" }, HTMLAttributes)];
  },
});

// Jira subscript and superscript text. Only the stored tags are supported; there is no toolbar button.
const SubscriptMark = Mark.create({
  name: "subscript",
  excludes: "superscript",
  parseHTML() {
    return [{ tag: "sub" }];
  },
  renderHTML({ HTMLAttributes }) {
    return ["sub", HTMLAttributes, 0];
  },
});

const SuperscriptMark = Mark.create({
  name: "superscript",
  excludes: "subscript",
  parseHTML() {
    return [{ tag: "sup" }];
  },
  renderHTML({ HTMLAttributes }) {
    return ["sup", HTMLAttributes, 0];
  },
});

// Stored as a plain <li data-type="taskItem" data-checked>: the checkbox is drawn by the editor's
// node view (and, in the read view, added when the content is shown), never saved.
const TaskItemNode = TaskItem.extend({
  renderHTML({ HTMLAttributes }) {
    return ["li", mergeAttributes(this.options.HTMLAttributes, HTMLAttributes, { "data-type": this.name }), 0];
  },
});

const MAX_INLINE_MEDIA_BYTES = 10 * 1024 * 1024;

function readFileAsDataUrl(file: File): Promise<string> {
  return new Promise((resolve, reject) => {
    const reader = new FileReader();
    reader.onload = () => resolve(String(reader.result ?? ""));
    reader.onerror = () => reject(reader.error ?? new Error("Failed to read file"));
    reader.readAsDataURL(file);
  });
}

export default function RichText({
  initialContent, onChange, label, placeholder, compact = false, autoFocus = false,
  disabled = false, mentionMembers, mentionDocs, showMentionShortcuts = false, convertMarkdown = false,
  hideViewSwitcher = false,
}: {
  initialContent: string;
  onChange: (value: string) => void;
  label: string;
  placeholder: string;
  compact?: boolean;
  autoFocus?: boolean;
  disabled?: boolean;
  mentionMembers?: WorkspaceMember[];
  mentionDocs?: MentionDoc[];
  showMentionShortcuts?: boolean;
  convertMarkdown?: boolean;
  hideViewSwitcher?: boolean;
}) {
  const [linkOpen, setLinkOpen] = useState(false);
  const [htmlSource, setHtmlSource] = useState<string | null>(null);
  const [focused, setFocused] = useState(false);
  const [uploadError, setUploadError] = useState("");
  const [uploadingCount, setUploadingCount] = useState(0);
  const uploadMedia = useContext(MediaUploadContext);
  // Paste/drop handlers are registered once with the editor; they call the latest closure.
  const insertMediaRef = useRef<(files: File[]) => void>(() => undefined);
  const [mentionChoice, setMentionChoice] = useState<{ key: string; index: number } | null>(null);
  const imageInputRef = useRef<HTMLInputElement>(null);
  const videoInputRef = useRef<HTMLInputElement>(null);
  const content = useMemo(() => convertMarkdown && initialContent && !isRichText(initialContent)
    ? renderToStaticMarkup(<ReactMarkdown skipHtml>{initialContent}</ReactMarkdown>)
    : initialContent, [convertMarkdown, initialContent]);
  const [startingContent] = useState(() => sanitizeRichText(content));
  const editor = useEditor({
    immediatelyRender: false,
    extensions: [
      StarterKit.configure({ codeBlock: false, link: { openOnClick: false, defaultProtocol: "https" } }),
      TableKit.configure({ table: { renderWrapper: true } }),
      Highlight,
      SubscriptMark,
      SuperscriptMark,
      TaskList,
      TaskItemNode.configure({ nested: true }),
      Image.configure({ allowBase64: true }),
      VideoNode,
      MentionNode,
      DocMentionNode,
      Placeholder.configure({ placeholder }),
      CharacterCount,
      CodeBlockLowlight.configure({ lowlight }),
    ],
    content: startingContent,
    autofocus: autoFocus ? "end" : false,
    editable: !disabled,
    editorProps: {
      transformPastedHTML: sanitizeRichText,
      handlePaste: (_view, event) => {
        const files = mediaFiles(event.clipboardData?.files);
        if (!files.length) return false;
        event.preventDefault();
        insertMediaRef.current(files);
        return true;
      },
      handleDrop: (_view, event, _slice, moved) => {
        if (moved) return false;
        const files = mediaFiles(event.dataTransfer?.files);
        if (!files.length) return false;
        event.preventDefault();
        insertMediaRef.current(files);
        return true;
      },
      attributes: {
        role: "textbox",
        "aria-label": label,
        "aria-multiline": "true",
        class: cn(
          "rich-editor-content prose prose-sm dark:prose-invert max-w-none break-words",
          compact ? "min-h-24 px-3 py-2.5" : "min-h-32 px-4 py-3",
        ),
      },
    },
    onFocus: () => setFocused(true),
    onBlur: () => {
      setFocused(false);
      setMentionChoice(null);
    },
    onUpdate: ({ editor: updated }) => onChange(updated.isEmpty ? "" : updated.getHTML()),
  });

  useEffect(() => {
    if (editor && !editor.isDestroyed) editor.setEditable(!disabled, false);
  }, [editor, disabled]);

  async function insertMediaFile(file: File) {
    const video = file.type.startsWith("video/");
    const kind = video ? "Video" : "Image";
    if (!uploadMedia && file.size > MAX_INLINE_MEDIA_BYTES) {
      throw new Error(`${kind} is too large. Maximum inline size is 10 MiB.`);
    }
    // In an issue, media becomes an attachment that the content links to; elsewhere it is inlined.
    const src = uploadMedia ? await uploadMedia(file) : await readFileAsDataUrl(file);
    if (!editor || editor.isDestroyed) return;
    if (video) editor.chain().focus().insertContent({ type: "video", attrs: { src } }).run();
    else editor.chain().focus().setImage({ src, alt: file.name }).run();
  }

  insertMediaRef.current = (files: File[]) => {
    if (disabled) return;
    setUploadError("");
    for (const file of files) {
      setUploadingCount(count => count + 1);
      insertMediaFile(file)
        .catch(err => setUploadError(err instanceof Error ? err.message : "Could not add the file."))
        .finally(() => setUploadingCount(count => count - 1));
    }
  };

  useEffect(() => {
    if (!editor || editor.isDestroyed || (editor.isEmpty && !content) || content === editor.getHTML()) return;
    editor.commands.setContent(sanitizeRichText(content), { emitUpdate: false });
  }, [editor, content]);

  const state = useEditorState({
    editor,
    selector: () => editor && !editor.isDestroyed ? ({
      bold: editor.isActive("bold"),
      italic: editor.isActive("italic"),
      underline: editor.isActive("underline"),
      highlight: editor.isActive("highlight"),
      link: editor.isActive("link"),
      bulletList: editor.isActive("bulletList"),
      orderedList: editor.isActive("orderedList"),
      quote: editor.isActive("blockquote"),
      code: editor.isActive("codeBlock"),
      table: editor.isActive("table"),
      heading: [1, 2, 3].find(level => editor.isActive("heading", { level })) ?? 0,
      canUndo: editor.can().undo(),
      canRedo: editor.can().redo(),
      words: editor.storage.characterCount.words(),
      mention: mentionAtCursor(editor),
    }) : null,
  });

  if (!editor || !state) return <ProjectSpinner size="sm" message="Loading editor…" />;

  const canMention = !!(mentionMembers?.length || mentionDocs?.length);
  const mention = focused && !disabled && canMention ? state.mention : null;
  const mentionKey = mention ? `${mention.from}:${mention.query}` : "";
  const choice = mentionChoice?.key === mentionKey ? mentionChoice.index : 0;
  const query = mention?.query.trim().toLocaleLowerCase() ?? "";
  const matches: MentionMatch[] = mention && choice !== -1
    ? [
        ...(mentionMembers ?? [])
          .filter(member => member.name.toLocaleLowerCase().includes(query))
          .map(member => ({
            key: `member:${member.user_id}`,
            kind: "member" as const,
            label: member.name,
            member,
          })),
        ...(mentionDocs ?? [])
          .filter(doc => doc.title.toLocaleLowerCase().includes(query))
          .map(doc => ({
            key: `doc:${doc.id}`,
            kind: "doc" as const,
            label: doc.title,
            doc,
          })),
      ].slice(0, 8)
    : [];
  const activeChoice = Math.min(choice, Math.max(matches.length - 1, 0));

  function insertMentionMatch(match: MentionMatch, range?: { from: number; to: number }) {
    if (!editor?.isEditable) return;
    const { $from, from, to } = editor.state.selection;
    const before = $from.parent.textBetween(Math.max(0, $from.parentOffset - 1), $from.parentOffset, undefined, "\uFFFC");
    const node = match.kind === "member"
      ? { type: "memberMention", attrs: { memberId: match.member.user_id, label: match.member.name } }
      : {
          type: "docMention",
          attrs: {
            docId: match.doc.id,
            href: projectDocPath(match.doc.project_id, match.doc.id),
            label: match.doc.title,
          },
        };
    const content = [node, { type: "text", text: " " }];
    if (!range && before && !/[\s(]/.test(before)) content.unshift({ type: "text", text: " " });
    editor.chain().focus().insertContentAt(range ?? { from, to }, content).run();
    setMentionChoice(null);
  }

  function insertMention(member: WorkspaceMember, range?: { from: number; to: number }) {
    insertMentionMatch({ key: `member:${member.user_id}`, kind: "member", label: member.name, member }, range);
  }

  function startMention() {
    if (state?.mention) {
      setMentionChoice(null);
      editor?.commands.focus();
      return;
    }
    editor?.chain().focus().command(({ tr }) => {
      const { $from } = tr.selection;
      const before = $from.parent.textBetween(Math.max(0, $from.parentOffset - 1), $from.parentOffset, undefined, "\uFFFC");
      tr.insertText(before && !/[\s(]/.test(before) ? " @" : "@");
      return true;
    }).run();
  }

  function handleMentionKeys(event: KeyboardEvent<HTMLDivElement>) {
    if (!mention || !matches.length || event.nativeEvent.isComposing ||
      !(event.target instanceof Element && event.target.closest("[contenteditable=true]"))) return;
    switch (event.key) {
      case "ArrowDown":
      case "ArrowUp": {
        const step = event.key === "ArrowDown" ? 1 : -1;
        setMentionChoice({ key: mentionKey, index: (activeChoice + step + matches.length) % matches.length });
        break;
      }
      case "Enter":
        if (event.shiftKey || event.ctrlKey || event.metaKey || event.altKey) return;
        insertMentionMatch(matches[activeChoice], mention);
        break;
      case "Escape":
        setMentionChoice({ key: mentionKey, index: -1 });
        break;
      default:
        return;
    }
    event.preventDefault();
    event.stopPropagation();
  }

  const toolbarGroups: Array<Array<{
    label: string;
    icon: LucideIcon;
    disabled?: boolean;
    pressed?: boolean;
    run: () => void;
  }>> = [
    [
      { label: "Undo", icon: Undo2, disabled: !state.canUndo, run: () => editor.chain().focus().undo().run() },
      { label: "Redo", icon: Redo2, disabled: !state.canRedo, run: () => editor.chain().focus().redo().run() },
    ],
    [
      { label: "Bold", icon: Bold, pressed: state.bold, run: () => editor.chain().focus().toggleBold().run() },
      { label: "Italic", icon: Italic, pressed: state.italic, run: () => editor.chain().focus().toggleItalic().run() },
      { label: "Underline", icon: Underline, pressed: state.underline, run: () => editor.chain().focus().toggleUnderline().run() },
      { label: "Highlight", icon: Highlighter, pressed: state.highlight, run: () => editor.chain().focus().toggleHighlight().run() },
      { label: "Insert link", icon: Link2, run: () => setLinkOpen(true) },
    ],
    [
      { label: "Bullet list", icon: List, pressed: state.bulletList, run: () => editor.chain().focus().toggleBulletList().run() },
      { label: "Numbered list", icon: ListOrdered, pressed: state.orderedList, run: () => editor.chain().focus().toggleOrderedList().run() },
      { label: "Quote", icon: Quote, pressed: state.quote, run: () => editor.chain().focus().toggleBlockquote().run() },
      { label: "Code block", icon: Code2, pressed: state.code, run: () => editor.chain().focus().toggleCodeBlock().run() },
      { label: "Insert table", icon: Table2, disabled: state.table, run: () => editor.chain().focus().insertTable({ rows: 3, cols: 2, withHeaderRow: true }).run() },
      { label: "Upload image", icon: ImagePlus, run: () => imageInputRef.current?.click() },
      { label: "Upload video", icon: VideoIcon, run: () => videoInputRef.current?.click() },
    ],
  ];
  const buttonClass = cn(
    "inline-flex shrink-0 items-center justify-center gap-1.5 rounded-md px-2 text-xs font-medium text-muted-foreground hover:bg-accent hover:text-foreground aria-pressed:bg-accent aria-pressed:text-accent-foreground disabled:opacity-40",
    compact ? "min-h-7" : "min-h-9",
  );

  return (
    <div onKeyDownCapture={handleMentionKeys} className={cn("rich-editor-surface relative min-w-0 border border-input bg-card", compact ? "rounded-lg" : "rounded-xl")}>
      {!compact && !hideViewSwitcher && <fieldset aria-label="Editor view" className="m-0 flex gap-1 rounded-t-[inherit] border-0 border-b border-border bg-muted/60 p-1.5">
        <button type="button" className={buttonClass} aria-pressed={htmlSource === null} onClick={() => setHtmlSource(null)}>
          Visual editor
        </button>
        <button type="button" className={buttonClass} aria-pressed={htmlSource !== null}
          onClick={() => setHtmlSource(previous => previous ?? (editor.isEmpty ? "" : editor.getHTML()))}>
          <Code2 size={15} aria-hidden="true" /> HTML source
        </button>
      </fieldset>}

      {htmlSource !== null ? (
        <Suspense fallback={<ProjectSpinner size="sm" message="Loading HTML editor…" className="px-3" />}>
          <HtmlSourceEditor initialContent={htmlSource} onChange={value => {
            editor.commands.setContent(sanitizeRichText(value), { emitUpdate: false });
            onChange(editor.isEmpty ? "" : editor.getHTML());
          }} />
        </Suspense>
      ) : (
        <>
          <fieldset aria-label="Text formatting" className={cn(
            "m-0 flex flex-wrap items-center gap-1 rounded-t-[inherit] border-0 border-b border-border px-2 py-1.5",
            compact && "bg-muted/40",
          )}>
            <SelectBox aria-label="Text style" className={compact ? "[--control-height:1.75rem] text-xs" : undefined} value={state.heading} onChange={event => {
              const level = Number(event.target.value);
              if (level === 1 || level === 2 || level === 3) editor.chain().focus().setHeading({ level }).run();
              else editor.chain().focus().setParagraph().run();
            }}>
              <option value={0}>Paragraph</option>
              <option value={1}>Heading 1</option>
              <option value={2}>Heading 2</option>
              <option value={3}>Heading 3</option>
            </SelectBox>
            {toolbarGroups.map(group => (
              <div key={group[0].label} className="flex items-center gap-0.5 border-s border-border ps-1">
                {group.map(({ label: action, icon: Icon, disabled, pressed, run }) => (
                  <button key={action} type="button" aria-label={action} title={action} aria-pressed={pressed} disabled={disabled}
                    className={cn(buttonClass, compact ? "w-7" : "w-9")} onMouseDown={event => event.preventDefault()} onClick={run}>
                    <Icon size={compact ? 14 : 16} aria-hidden="true" />
                  </button>
                ))}
              </div>
            ))}
            {canMention && (
              <button type="button" aria-label="Mention a member or doc" title="Mention a member or doc"
                className={cn(buttonClass, compact ? "w-7" : "w-9")}
                disabled={disabled || state.code} onMouseDown={event => event.preventDefault()} onClick={startMention}>
                <AtSign size={compact ? 14 : 16} aria-hidden="true" />
              </button>
            )}
          </fieldset>
          {state.link && (
            <button type="button" className={cn(buttonClass, "mx-2 mt-1")} onClick={() => editor.chain().focus().extendMarkRange("link").unsetLink().run()}>Remove link</button>
          )}
          {state.table && (
            <fieldset aria-label="Table editing" className="m-0 flex flex-wrap gap-1 border-0 border-b border-border px-2 py-1">
              <button type="button" className={buttonClass} onClick={() => editor.chain().focus().addRowAfter().run()}>Add row</button>
              <button type="button" className={buttonClass} onClick={() => editor.chain().focus().addColumnAfter().run()}>Add column</button>
              <button type="button" className={buttonClass} onClick={() => editor.chain().focus().deleteRow().run()}>Delete row</button>
              <button type="button" className={buttonClass} onClick={() => editor.chain().focus().deleteColumn().run()}>Delete column</button>
              <button type="button" className={buttonClass} onClick={() => editor.chain().focus().deleteTable().run()}>Remove table</button>
            </fieldset>
          )}
          <EditorContent editor={editor} />
          {matches.length > 0 ? (
            <fieldset aria-label="Matching mentions" className="m-0 grid gap-0.5 border-0 border-t border-border/60 px-2 py-1.5 sm:grid-cols-2">
              <span className="sr-only" aria-live="polite">{matches[activeChoice]?.label}</span>
              {matches.map((match, index) => (
                <button key={match.key} type="button" aria-label={match.kind === "doc" ? `Doc ${match.label}` : match.label}
                  onMouseDown={event => event.preventDefault()}
                  onClick={() => insertMentionMatch(match, mention ?? undefined)}
                  className={cn("flex min-h-8 min-w-0 items-center gap-2 rounded-md px-2 text-left text-xs hover:bg-accent", index === activeChoice && "bg-accent")}>
                  {match.kind === "member" ? (
                    <Avatar name={match.member.name} src={match.member.avatar_url} size="xs" className="shrink-0" />
                  ) : (
                    <FileText className="size-3.5 shrink-0 text-primary" aria-hidden="true" />
                  )}
                  <span className="min-w-0 truncate">
                    {match.label}
                    {match.kind === "doc" && <span className="ms-1 text-muted-foreground">doc</span>}
                  </span>
                </button>
              ))}
            </fieldset>
          ) : showMentionShortcuts && canMention && (
            <fieldset aria-label="Quick mentions" className="m-0 flex items-center gap-1 overflow-x-auto border-0 border-t border-border/60 px-2 py-1.5">
              <UserPlus className="mx-1 h-3.5 w-3.5 shrink-0 text-muted-foreground" aria-hidden="true" />
              {(mentionMembers ?? []).map(member => (
                <button key={member.user_id} type="button" aria-label={`Mention ${member.name}`} disabled={disabled}
                  onMouseDown={event => event.preventDefault()} onClick={() => insertMention(member, mention ?? undefined)}
                  className="inline-flex min-h-7 shrink-0 items-center gap-1.5 rounded-md px-2 text-xs text-foreground hover:bg-accent">
                  <Avatar name={member.name} src={member.avatar_url} size="xs" className="h-4 w-4 text-[8px]" />
                  <span className="max-w-[10rem] truncate">+ {member.name}</span>
                </button>
              ))}
              {(mentionDocs ?? []).slice(0, 6).map(doc => (
                <button key={doc.id} type="button" aria-label={`Mention doc ${doc.title}`} disabled={disabled}
                  onMouseDown={event => event.preventDefault()}
                  onClick={() => insertMentionMatch({ key: `doc:${doc.id}`, kind: "doc", label: doc.title, doc }, mention ?? undefined)}
                  className="inline-flex min-h-7 shrink-0 items-center gap-1.5 rounded-md px-2 text-xs text-foreground hover:bg-accent">
                  <FileText className="size-3.5 text-primary" aria-hidden="true" />
                  <span className="max-w-[10rem] truncate">+ {doc.title}</span>
                </button>
              ))}
            </fieldset>
          )}
        </>
      )}
      {uploadingCount > 0 && (
        <p role="status" className="border-t border-border px-3 py-1.5 text-xs text-muted-foreground">
          Uploading {uploadingCount === 1 ? "attachment" : `${uploadingCount} attachments`}…
        </p>
      )}
      {uploadError && (
        <p role="alert" className="border-t border-destructive/30 bg-destructive/10 px-3 py-1.5 text-xs text-destructive">
          {uploadError}
        </p>
      )}
      {!compact && <div className="flex flex-wrap justify-between gap-2 border-t border-border px-3 py-2 text-xs text-muted-foreground">
        {htmlSource !== null && <span>Unsupported markup is removed from the saved draft.</span>}
        <span className="ms-auto tabular-nums">{state.words} {state.words === 1 ? "word" : "words"}</span>
      </div>}
      <input
        ref={imageInputRef}
        type="file"
        accept="image/png,image/jpeg,image/gif,image/webp,image/svg+xml"
        aria-label="Upload image file"
        className="hidden"
        onChange={(e) => {
          const files = mediaFiles(e.target.files);
          e.target.value = "";
          insertMediaRef.current(files);
        }}
      />
      <input
        ref={videoInputRef}
        type="file"
        accept="video/mp4,video/webm,video/ogg"
        aria-label="Upload video file"
        className="hidden"
        onChange={(e) => {
          const files = mediaFiles(e.target.files);
          e.target.value = "";
          insertMediaRef.current(files);
        }}
      />
      {linkOpen && (
        <LinkDialog onClose={() => setLinkOpen(false)} onInsert={url => {
          if (!editor.can().setLink({ href: url })) return false;
          const chain = editor.chain().focus();
          if (editor.state.selection.empty && !editor.isActive("link")) {
            const { from } = editor.state.selection;
            chain.insertContent({ type: "text", text: url })
              .setTextSelection({ from, to: from + url.length })
              .setLink({ href: url })
              .setTextSelection(from + url.length)
              .unsetMark("link")
              .run();
          } else {
            chain.extendMarkRange("link").setLink({ href: url }).run();
          }
        }} />
      )}
    </div>
  );
}
