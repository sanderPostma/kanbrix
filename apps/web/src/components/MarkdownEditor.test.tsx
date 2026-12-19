// @vitest-environment jsdom
import {useState, type ReactNode} from "react";
import {MemoryRouter} from "react-router-dom";
import {describe,it,expect,afterEach,vi} from "vitest";
import {act,cleanup,fireEvent,render,screen,waitFor} from "@testing-library/react";
import type {Editor} from "@tiptap/core";
import {CompactRichEditor,MarkdownEditor,Markdown} from "./MarkdownEditor";

vi.mock("mermaid", () => ({
  default: {
    initialize: vi.fn(),
    render: vi.fn(async (id: string) => ({
      svg: `<svg data-testid="mermaid-svg" aria-label="${id}"><text>flow</text></svg>`,
    })),
  },
}));

afterEach(cleanup);
function renderWithRouter(ui: ReactNode) {
  return render(<MemoryRouter>{ui}</MemoryRouter>);
}
function DraftMarkdownEditor() {
  const [v, set] = useState("");
  return <MarkdownEditor label="Description" value={v} onChange={set} />;
}
function DocsMarkdownEditor({ initial }: { initial: string }) {
  const [value, setValue] = useState(initial);
  return (
    <MarkdownEditor
      label="Page content"
      variant="docs"
      value={value}
      onChange={setValue}
      mentionMembers={[]}
      mentionDocs={[]}
    />
  );
}
describe("issue Markdown",()=>{
 it("renders existing plain text, bold, lists and fenced code",()=>{
   const {container}=renderWithRouter(<Markdown text={"A **release**\n\n- item\n\n```js\nconst x = 1;\n```"}/>);
   expect(container.querySelector("strong")?.textContent).toBe("release");
   expect(screen.getByRole("listitem").textContent).toBe("item");
   expect(container.querySelector("pre code")?.textContent).toContain("const x");
 });
 it("shows an imported reporter note on plain text without turning the text into HTML",()=>{
   const text="*Originally reported by Jane Doe in Jira*\n\nExample: <img src=\"https://example.test/pixel\">\nSecond line";
   const {container}=renderWithRouter(<Markdown text={text}/>);
   expect(container.querySelector("img")).toBeNull();
   expect(container.querySelector("em")?.textContent).toBe("Originally reported by Jane Doe in Jira");
   expect(container.textContent).toContain("Second line");
 });
 it("shows a reporter name with Markdown and HTML characters literally",()=>{
   const text="*Originally reported by \\*A\\_b\\* \\[c\\] \\<d\\> in Jira*\n\nBody";
   const {container}=renderWithRouter(<Markdown text={text}/>);
   expect(container.querySelector("em")?.textContent).toBe("Originally reported by *A_b* [c] <d> in Jira");
   expect(container.querySelectorAll("em")).toHaveLength(1);
   expect(container.querySelector("a")).toBeNull();
 });
 it("previews the current draft and preserves it when returning to write mode",()=>{
   renderWithRouter(<DraftMarkdownEditor/>);fireEvent.change(screen.getByRole("textbox"),{target:{value:"**Ready**"}});
   fireEvent.click(screen.getByRole("button",{name:"Preview"}));expect(screen.getByText("Ready").tagName).toBe("STRONG");
   fireEvent.click(screen.getByRole("button",{name:"Write"}));expect((screen.getByRole("textbox") as HTMLTextAreaElement).value).toBe("**Ready**");
 });
 it("opens an empty rich draft with a ready visual editor",async()=>{
   renderWithRouter(<MarkdownEditor label="Description" value="" onChange={()=>{}} defaultMode="rich"/>);
   expect(await screen.findByRole("textbox",{name:"Description"},{timeout:10_000})).toHaveAttribute("contenteditable","true");
   expect(screen.getByRole("button",{name:"HTML source"})).toBeEnabled();
 }, 15_000);
 it("removes executable markup from stored rich text",()=>{
   const {container}=renderWithRouter(<Markdown text={'<p onclick="unused()">example<script>unused()</script></p>'}/>);
   expect(container.querySelector("script,[onclick]")).toBeNull();
 });
 it("keeps supported HTML formatting and removes page styling from previews",()=>{
   const {container}=renderWithRouter(<Markdown text={'<div class="fixed"><p style="position:fixed"><mark>Ready</mark></p><pre><code class="language-js fixed">const x = 1;</code></pre><table><tr><td colspan="2">Release</td></tr></table></div>'}/>);
   expect(screen.getByText("Ready").tagName).toBe("MARK");
   expect(screen.getByText("Release")).toHaveAttribute("colspan","2");
   expect(container.querySelector("pre code")).toHaveAttribute("class","language-js");
   expect(container.querySelector(".fixed,[style]")).toBeNull();
 });
 it("preserves uploaded image and video tags and shows upload buttons in rich mode",async()=>{
   const {container}=renderWithRouter(<Markdown text={'<img src="data:image/png;base64,AAAA" alt="pic"/><video src="data:video/mp4;base64,BBBB" controls></video>'}/>);
   expect(container.querySelector("img")).toHaveAttribute("src","data:image/png;base64,AAAA");
   expect(container.querySelector("video")).toHaveAttribute("src","data:video/mp4;base64,BBBB");
   renderWithRouter(<MarkdownEditor label="Description" value="" onChange={()=>{}} defaultMode="rich"/>);
   expect(await screen.findByRole("button",{name:"Upload image"})).toBeInTheDocument();
   expect(screen.getByRole("button",{name:"Upload video"})).toBeInTheDocument();
 });
 it("preserves legacy Markdown formatting and saves a keyboard-selected member mention", async () => {
   const onChange = vi.fn<(value: string) => void>();
   const members = [
     { user_id: "member-1", name: "Ada & Co", email: "ada@example.com", role: "Member" as const, joined_at: "" },
     { user_id: "member-2", name: "Grace Lee", email: "grace@example.com", role: "Member" as const, joined_at: "" },
   ];
   const { unmount } = render(<CompactRichEditor label="Edit description" initialContent="**Release**"
     placeholder="Write a description…" onChange={onChange} mentionMembers={members} />);
   const textbox = await screen.findByRole("textbox", { name: "Edit description" }) as HTMLElement & { editor: Editor };
   expect(textbox.querySelector("strong")).toHaveTextContent("Release");

   act(() => textbox.focus());
   act(() => { textbox.editor.commands.setTextSelection("Release".length + 1); });
   act(() => { textbox.editor.commands.insertContent(" @Ad"); });
   expect(await screen.findByRole("button", { name: "Ada & Co" })).toBeVisible();
   expect(screen.queryByRole("button", { name: "Grace Lee" })).toBeNull();
   fireEvent.keyDown(textbox, { key: "Enter" });

   const saved = onChange.mock.lastCall?.[0] ?? "";
   expect(saved).toContain('<span data-mention-id="member-1">@Ada &amp; Co</span>');
   expect(saved).not.toContain("@Ad ");
   unmount();
   renderWithRouter(<Markdown text={saved} />);
   expect(screen.getByText("@Ada & Co")).toHaveAttribute("data-mention-id", "member-1");
 });
 it("inserts a selectable project doc mention from the @ menu", async () => {
   const onChange = vi.fn<(value: string) => void>();
   const docs = [
     { id: "doc-1", project_id: "proj-1", title: "Release Notes" },
     { id: "doc-2", project_id: "proj-1", title: "Runbook" },
   ];
   const { unmount } = render(<CompactRichEditor label="Edit description" initialContent=""
     placeholder="Write a description…" onChange={onChange} mentionDocs={docs} />);
   const textbox = await screen.findByRole("textbox", { name: "Edit description" }) as HTMLElement & { editor: Editor };

   act(() => textbox.focus());
   act(() => { textbox.editor.commands.insertContent("@Rel"); });
   expect(await screen.findByRole("button", { name: "Doc Release Notes" })).toBeVisible();
   expect(screen.queryByRole("button", { name: "Doc Runbook" })).toBeNull();
   fireEvent.keyDown(textbox, { key: "Enter" });

   const saved = onChange.mock.lastCall?.[0] ?? "";
   expect(saved).toContain('data-doc-id="doc-1"');
   expect(saved).toContain('href="/docs?project=proj-1&amp;doc=doc-1"');
   expect(saved).toContain("Release Notes");
   unmount();
   renderWithRouter(<Markdown text={saved} />);
   expect(screen.getByRole("link", { name: "Release Notes" })).toHaveAttribute("data-doc-id", "doc-1");
 });
 it("renders mermaid fenced code blocks as diagrams", async () => {
   renderWithRouter(<Markdown text={"```mermaid\nflowchart LR\n  A-->B\n```"} />);
   expect(await screen.findByTestId("mermaid-svg")).toBeInTheDocument();
   await waitFor(() => expect(screen.queryByText("Rendering diagram…")).toBeNull());
 });
 it("applies prose styling so imported markdown reads as documentation", () => {
   const { container } = renderWithRouter(<Markdown text={"## Release\n\nA **ready** note"} />);
   expect(container.firstElementChild).toHaveClass("prose");
   expect(screen.getByRole("heading", { level: 2, name: "Release" })).toBeInTheDocument();
   expect(screen.getByText("ready").tagName).toBe("STRONG");
 });
 it("renders GitHub Flavored Markdown tables properly", () => {
   const md = "| Service | Status |\n| --- | --- |\n| API | Healthy |";
   renderWithRouter(<Markdown text={md} />);
   expect(screen.getByRole("table")).toBeInTheDocument();
   expect(screen.getByRole("columnheader", { name: "Service" })).toBeInTheDocument();
   expect(screen.getByRole("cell", { name: "Healthy" })).toBeInTheDocument();
 });
});

describe("docs MarkdownEditor", () => {
  it("opens markdown pages in Markdown mode with Visual and HTML source tabs", () => {
    renderWithRouter(<DocsMarkdownEditor initial={"## Imported\n\nHello **world**"} />);
    expect(screen.getByRole("button", { name: "Visual" })).toHaveAttribute("aria-pressed", "false");
    expect(screen.getByRole("button", { name: "Markdown" })).toHaveAttribute("aria-pressed", "true");
    expect(screen.getByRole("button", { name: "HTML source" })).toBeEnabled();
    expect((screen.getByRole("textbox", { name: "Page content" }) as HTMLTextAreaElement).value).toContain("## Imported");
  });

  it("previews markdown and switches to the visual editor for WYSIWYG editing", async () => {
    renderWithRouter(<DocsMarkdownEditor initial="**Ready**" />);
    fireEvent.click(screen.getByRole("button", { name: "Preview" }));
    expect(screen.getByText("Ready").tagName).toBe("STRONG");
    fireEvent.click(screen.getByRole("button", { name: "Write" }));
    fireEvent.click(screen.getByRole("button", { name: "Visual" }));
    expect(await screen.findByRole("textbox", { name: "Page content" }, { timeout: 10_000 })).toHaveAttribute(
      "contenteditable",
      "true",
    );
    expect(screen.getByRole("button", { name: "Visual" })).toHaveAttribute("aria-pressed", "true");
  }, 15_000);

  it("opens rich HTML pages in Visual mode and blocks lossy markdown editing", async () => {
    renderWithRouter(
      <MarkdownEditor
        label="Page content"
        variant="docs"
        value={"<p>Architecture overview</p>"}
        onChange={() => {}}
        mentionMembers={[]}
        mentionDocs={[]}
      />,
    );
    expect(screen.getByRole("button", { name: "Visual" })).toHaveAttribute("aria-pressed", "true");
    expect(await screen.findByRole("textbox", { name: "Page content" }, { timeout: 10_000 })).toHaveAttribute(
      "contenteditable",
      "true",
    );
    fireEvent.click(screen.getByRole("button", { name: "Markdown" }));
    expect(screen.getByText(/stored as rich HTML/i)).toBeInTheDocument();
    expect(screen.getByText("Architecture overview")).toBeInTheDocument();
  }, 15_000);
});
