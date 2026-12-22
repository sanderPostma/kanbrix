// @vitest-environment jsdom
import { afterEach, describe, expect, it, vi } from "vitest";
import { act, cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import type { Editor } from "@tiptap/core";
import { CompactRichEditor } from "./MarkdownEditor";

afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
});

function paste(target: HTMLElement, files: File[], text = "") {
  const event = new Event("paste", { bubbles: true, cancelable: true });
  Object.defineProperty(event, "clipboardData", {
    value: { files, types: files.length ? ["Files"] : ["text/plain"], items: [], getData: (type: string) => type === "text/plain" ? text : "" },
  });
  fireEvent(target, event);
}

async function renderEditor(initialContent = "") {
  const onChange = vi.fn();
  render(<CompactRichEditor label="Write a comment" initialContent={initialContent} placeholder="Write…" onChange={onChange} />);
  const textbox = await screen.findByRole("textbox", { name: "Write a comment" }, { timeout: 10_000 });
  return { textbox, onChange };
}

const image = () => new File([new Uint8Array([137, 80, 78, 71])], "shot.png", { type: "image/png" });
const video = () => new File([new Uint8Array([0, 0, 0, 24])], "clip.mp4", { type: "video/mp4" });
const media = (element: HTMLElement) => Array.from(element.querySelectorAll("img[src^='data:'], video"), node => node.tagName);

describe("RichText cursor after inserted media", () => {
  it("keeps every file of one paste", async () => {
    const { textbox } = await renderEditor();

    paste(textbox, [image(), video()]);

    await waitFor(() => expect(textbox.querySelector("video")).not.toBeNull());
    expect(media(textbox).sort()).toEqual(["IMG", "VIDEO"]);
  });

  it("keeps the last medium when another file follows", async () => {
    const { textbox } = await renderEditor();

    paste(textbox, [image()]);
    await waitFor(() => expect(media(textbox)).toEqual(["IMG"]));
    paste(textbox, [video()]);

    await waitFor(() => expect(textbox.querySelector("video")).not.toBeNull());
    expect(media(textbox)).toEqual(["IMG", "VIDEO"]);
  });

  it("puts following text after the last medium", async () => {
    const { textbox, onChange } = await renderEditor();

    paste(textbox, [image()]);
    await waitFor(() => expect(media(textbox)).toEqual(["IMG"]));
    paste(textbox, [], "after");

    expect(onChange.mock.lastCall?.[0]).toMatch(/^<img [^>]+><p>after<\/p>$/);
  });

  it("keeps every file in the table cell it was pasted into", async () => {
    const { textbox } = await renderEditor();
    fireEvent.click(screen.getByRole("button", { name: "Insert table" }));

    paste(textbox, [image(), image()]);

    await waitFor(() => expect(media(textbox)).toHaveLength(2));
    expect(media(textbox.querySelector("th") as HTMLElement)).toHaveLength(2);
  });
});

/** Holds every file read back until the test releases it, like an upload that takes its time. */
function holdReads() {
  const held: Array<() => void> = [];
  const read = FileReader.prototype.readAsDataURL;
  vi.spyOn(FileReader.prototype, "readAsDataURL").mockImplementation(function (this: FileReader, blob: Blob) {
    held.push(() => read.call(this, blob));
  });
  return async (index = 0) => {
    const inserted = document.querySelectorAll("img[src^='data:'], video").length;
    await act(async () => held.splice(index, 1)[0]());
    await waitFor(() => expect(document.querySelectorAll("img[src^='data:'], video").length).toBe(inserted + 1));
  };
}

const type = (textbox: HTMLElement, text: string) => act(() => paste(textbox, [], text));
const editorOf = (textbox: HTMLElement) => (textbox as HTMLElement & { editor: Editor }).editor;
/** The text with each medium reduced to its tag, without the empty paragraph the editor keeps at the end. */
const content = (textbox: HTMLElement) => editorOf(textbox).getHTML()
  .replace(/<img [^>]+>/g, "<img>")
  .replace(/<video [^>]+><\/video>/g, "<video>")
  .replace(/<p><\/p>$/, "");

describe("RichText media that arrives later", () => {
  it("goes where the cursor was, before what is typed meanwhile", async () => {
    const finish = holdReads();
    const { textbox } = await renderEditor();

    type(textbox, "before");
    paste(textbox, [image()]);
    type(textbox, "after");
    await finish();
    type(textbox, "!");

    expect(content(textbox)).toBe("<p>before</p><img><p>after!</p>");
  });

  it("keeps its place while text is typed in front of it and behind it", async () => {
    const finish = holdReads();
    const { textbox } = await renderEditor("<p>one two</p>");
    const editor = editorOf(textbox);

    act(() => { editor.commands.setTextSelection(5); });
    paste(textbox, [image()]);
    act(() => { editor.commands.setTextSelection(1); });
    type(textbox, "zero ");
    act(() => { editor.commands.setTextSelection(editor.state.doc.content.size - 1); });
    type(textbox, " three");
    await finish();

    expect(content(textbox)).toBe("<p>zero one </p><img><p>two three</p>");
  });

  it("keeps text selected during the upload, and the selection", async () => {
    const finish = holdReads();
    const { textbox } = await renderEditor();
    const editor = editorOf(textbox);

    type(textbox, "hello ");
    paste(textbox, [image()]);
    type(textbox, "world");
    act(() => { editor.commands.setTextSelection({ from: 1, to: 6 }); });
    await finish();

    expect(content(textbox)).toBe("<p>hello </p><img><p>world</p>");
    const { from, to } = editor.state.selection;
    expect(editor.state.doc.textBetween(from, to)).toBe("hello");
  });

  it("comes after text that was selected at the paste", async () => {
    const finish = holdReads();
    const { textbox } = await renderEditor("<p>hello world</p>");

    act(() => { editorOf(textbox).commands.setTextSelection({ from: 1, to: 6 }); });
    paste(textbox, [image()]);
    await finish();
    type(textbox, "!");

    expect(content(textbox)).toBe("<p>hello</p><img><p>! world</p>");
  });

  it("leaves the focus in the field the user went to", async () => {
    const finish = holdReads();
    const { textbox } = await renderEditor();
    const other = document.body.appendChild(document.createElement("input"));

    act(() => textbox.focus());
    paste(textbox, [image()]);
    act(() => other.focus());
    await finish();
    // The editor's own focus command waits for a frame.
    await act(() => new Promise(resolve => requestAnimationFrame(() => resolve(undefined))));

    expect(other).toHaveFocus();
    other.remove();
  });

  it("is all that undo removes", async () => {
    const finish = holdReads();
    const { textbox } = await renderEditor();

    type(textbox, "before");
    paste(textbox, [image()]);
    type(textbox, "after");
    await finish();
    act(() => { editorOf(textbox).commands.undo(); });

    expect(content(textbox)).toBe("<p>beforeafter</p>");
  });

  it("still arrives when the text around its place was deleted", async () => {
    const finish = holdReads();
    const { textbox } = await renderEditor("<p>one</p><p>two</p>");
    const editor = editorOf(textbox);

    paste(textbox, [image()]);
    act(() => { editor.chain().selectAll().deleteSelection().run(); });
    type(textbox, "new");
    await finish();

    expect(media(textbox)).toEqual(["IMG"]);
    expect(textbox).toHaveTextContent("new");
  });

  it("still arrives near its place when the whole content was replaced", async () => {
    const finish = holdReads();
    const { textbox } = await renderEditor("<p>one</p>");

    act(() => { editorOf(textbox).commands.setTextSelection(4); });
    paste(textbox, [image()]);
    act(() => { editorOf(textbox).commands.setContent("<p>uno</p><p>dos</p>", { emitUpdate: false }); });
    await finish();

    expect(content(textbox)).toBe("<p>uno</p><img><p>dos</p>");
  });

  it("keeps the order of several files with typing between their arrivals", async () => {
    const finish = holdReads();
    const { textbox } = await renderEditor();

    paste(textbox, [image(), video()]);
    await finish();
    type(textbox, "text");
    await finish();

    expect(content(textbox)).toBe("<img><video><p>text</p>");
  });

  it("stays in its table cell when the cursor has moved on", async () => {
    const finish = holdReads();
    const { textbox } = await renderEditor();
    fireEvent.click(screen.getByRole("button", { name: "Insert table" }));

    paste(textbox, [image()]);
    act(() => { editorOf(textbox).commands.goToNextCell(); });
    type(textbox, "next");
    await finish();

    const [first, second] = Array.from(textbox.querySelectorAll("th"));
    expect(media(first)).toEqual(["IMG"]);
    expect(second).toHaveTextContent("next");
  });

  it("stays in its list item when the cursor has moved on", async () => {
    const finish = holdReads();
    const { textbox } = await renderEditor("<ul><li><p>first</p></li><li><p>second</p></li></ul>");
    const editor = editorOf(textbox);

    act(() => { editor.commands.setTextSelection(8); });
    paste(textbox, [image()]);
    act(() => { editor.commands.setTextSelection(18); });
    type(textbox, "!");
    await finish();

    const [first, second] = Array.from(textbox.querySelectorAll("li"));
    expect(first).toHaveTextContent("first");
    expect(media(first)).toEqual(["IMG"]);
    expect(second).toHaveTextContent("second!");
  });
});

/** The whole text, every trailing paragraph included, with each image reduced to its file name. */
const exact = (textbox: HTMLElement) => editorOf(textbox).getHTML().replace(/<img [^>]*alt="([^"]*)"[^>]*>/g, "[$1]");
const named = (...names: string[]) => names.map(name => new File([new Uint8Array([137, 80, 78, 71])], name, { type: "image/png" }));

function drop(target: HTMLElement, files: File[]) {
  const event = new Event("drop", { bubbles: true, cancelable: true });
  Object.defineProperties(event, {
    dataTransfer: { value: { files, types: ["Files"], items: [], getData: () => "" } },
    clientX: { value: 10 },
    clientY: { value: 10 },
  });
  fireEvent(target, event);
}

/** jsdom has no layout: says which place in the text the pointer is over. */
const pointAt = (textbox: HTMLElement, pos: number) =>
  vi.spyOn(editorOf(textbox).view, "posAtCoords").mockReturnValue({ pos, inside: -1, affinity: 1 });

describe("RichText several files after existing text", () => {
  it.each([
    ["a paragraph", "<p>abcd</p>", 5, "<p>abcd</p>[a0][a1][a2]<p>!</p>"],
    ["a heading", "<h2>abcd</h2>", 5, "<h2>abcd</h2>[a0][a1][a2]<p>!</p>"],
    ["a code block", "<pre><code>abcd</code></pre>", 5, "<pre><code>abcd</code></pre>[a0][a1][a2]<p>!</p>"],
    ["a list item", "<ul><li><p>abcd</p></li></ul>", 7, "<ul><li><p>abcd</p>[a0][a1][a2]<p>!</p></li></ul><p></p>"],
    [
      "a table cell", "<table><tbody><tr><td><p>abcd</p></td></tr></tbody></table>", 8,
      '<div class="tableWrapper"><table style="min-width: 25px;"><colgroup><col style="min-width: 25px;"></colgroup>'
        + '<tbody><tr><td><p>abcd</p>[a0][a1][a2]<p>!</p></td></tr></tbody></table></div><p></p>',
    ],
  ])("keeps their order at the end of %s", async (_name, initial, end, expected) => {
    const finish = holdReads();
    const { textbox } = await renderEditor(initial);

    act(() => { editorOf(textbox).commands.setTextSelection(end); });
    paste(textbox, named("a0", "a1", "a2"));
    await finish();
    await finish();
    await finish();
    type(textbox, "!");

    expect(exact(textbox)).toBe(expected);
  });
});

describe("RichText several files of one paste", () => {
  it("stand in the order they were pasted, whichever is ready first", async () => {
    const held: Array<() => void> = [];
    const read = FileReader.prototype.readAsDataURL;
    vi.spyOn(FileReader.prototype, "readAsDataURL").mockImplementation(function (this: FileReader, blob: Blob) {
      held.push(() => read.call(this, blob));
    });
    const { textbox } = await renderEditor("<p>text</p>");
    const editor = editorOf(textbox);

    act(() => { editor.commands.setTextSelection(5); });
    paste(textbox, [image(), video()]);
    await act(async () => held[1]());
    await act(async () => { await new Promise(resolve => setTimeout(resolve, 50)); });
    expect(media(textbox)).toEqual([]);
    await act(async () => held[0]());
    await waitFor(() => expect(media(textbox)).toHaveLength(2));

    expect(content(textbox)).toBe("<p>text</p><img><video>");
  });

  it("keep that order when one between them fails first", async () => {
    const held: Array<() => void> = [];
    const read = FileReader.prototype.readAsDataURL;
    vi.spyOn(FileReader.prototype, "readAsDataURL").mockImplementation(function (this: FileReader, blob: Blob) {
      held.push(() => read.call(this, blob));
    });
    const { textbox } = await renderEditor("<p>text</p>");
    const tooLarge = video();
    Object.defineProperty(tooLarge, "size", { value: 11 * 1024 * 1024 });

    act(() => { editorOf(textbox).commands.setTextSelection(5); });
    paste(textbox, [image(), tooLarge, video()]);
    expect(await screen.findByRole("alert")).toHaveTextContent("Video is too large");
    await act(async () => held[1]());
    await act(async () => { await new Promise(resolve => setTimeout(resolve, 50)); });
    await act(async () => held[0]());
    await waitFor(() => expect(media(textbox)).toHaveLength(2));

    expect(content(textbox)).toBe("<p>text</p><img><video>");
  });
});

describe("RichText selection ending where media arrives", () => {
  it.each([
    ["last", "<p>hello</p><p></p>", 8, "<p>X</p>[a0]<p></p>"],
    ["first", "<p></p><p>hello</p>", 1, "[a0]<p>X</p>"],
  ])("does not come to hold the medium in an empty %s line", async (_name, initial, place, expected) => {
    const warn = vi.spyOn(console, "warn");
    const finish = holdReads();
    const { textbox } = await renderEditor(initial);
    const editor = editorOf(textbox);

    act(() => { editor.commands.setTextSelection(place); });
    paste(textbox, named("a0"));
    act(() => { editor.commands.setTextSelection({ from: 1, to: 8 }); });
    await finish();
    type(textbox, "X");

    expect(exact(textbox)).toBe(expected);
    expect(warn).not.toHaveBeenCalled();
  });
});

describe("RichText selection made backwards", () => {
  it("keeps its direction when media arrives", async () => {
    const finish = holdReads();
    const { textbox } = await renderEditor("<p>hello world</p>");
    const editor = editorOf(textbox);

    act(() => { editor.commands.setTextSelection(12); });
    paste(textbox, [image()]);
    act(() => { editor.commands.setTextSelection({ from: 6, to: 1 }); });
    expect(editor.state.selection).toMatchObject({ anchor: 6, head: 1 });
    await finish();

    expect(editor.state.selection).toMatchObject({ anchor: 6, head: 1 });
  });
});

describe("RichText dropped media", () => {
  it("goes where it is dropped, and the cursor after it", async () => {
    const finish = holdReads();
    const { textbox } = await renderEditor("<p>one two</p>");

    act(() => { editorOf(textbox).commands.setTextSelection(8); });
    pointAt(textbox, 5);
    drop(textbox, named("a0", "a1"));
    await finish();
    await finish();
    type(textbox, "!");

    expect(exact(textbox)).toBe("<p>one </p>[a0][a1]<p>!two</p>");
  });

  it("goes to the selection when the pointer is over no text", async () => {
    const finish = holdReads();
    const { textbox } = await renderEditor("<p>one two</p>");

    act(() => { editorOf(textbox).commands.setTextSelection(8); });
    // The editor asks first, to accept the drop at all.
    pointAt(textbox, 5).mockReturnValueOnce({ pos: 5, inside: -1, affinity: 1 }).mockReturnValueOnce(null);
    drop(textbox, named("a0"));
    await finish();

    expect(exact(textbox)).toBe("<p>one two</p>[a0]<p></p>");
  });

  it("does not leave the drop place behind for a later paste", async () => {
    const finish = holdReads();
    const { textbox } = await renderEditor("<p>one two</p>");

    pointAt(textbox, 5);
    drop(textbox, named("a0"));
    await finish();
    act(() => { editorOf(textbox).commands.setTextSelection(editorOf(textbox).state.doc.content.size - 1); });
    paste(textbox, named("a1"));
    await finish();

    expect(exact(textbox)).toBe("<p>one </p>[a0]<p>two</p>[a1]<p></p>");
  });
});
