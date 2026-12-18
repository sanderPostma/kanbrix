// @vitest-environment jsdom
import { afterEach, describe, expect, it, vi } from "vitest";
import { act, cleanup, render, screen } from "@testing-library/react";
import type { Editor } from "@tiptap/core";
import { CompactRichEditor, Markdown } from "./MarkdownEditor";

afterEach(cleanup);

type EditorElement = HTMLElement & { editor: Editor };

/** Opens the content in the editor, edits elsewhere in the text, and returns the saved HTML. */
async function editAndSave(initialContent: string) {
  const onChange = vi.fn<(value: string) => void>();
  render(<CompactRichEditor label="Edit description" initialContent={initialContent} placeholder="Write…" onChange={onChange} />);
  const textbox = await screen.findByRole("textbox", { name: "Edit description" }, { timeout: 10_000 }) as EditorElement;
  act(() => { textbox.editor.commands.insertContentAt(textbox.editor.state.doc.content.size, "<p>edited elsewhere</p>"); });
  const saved = onChange.mock.lastCall?.[0] ?? "";
  expect(saved).toContain("edited elsewhere");
  return { saved };
}

const parse = (html: string) => new DOMParser().parseFromString(html, "text/html");

describe("Jira rich text elements in the editor", () => {
  it("keeps subscript, superscript, highlight and status code when the text is edited", async () => {
    const { saved } = await editAndSave("<p>H<sub>2</sub>O x<sup>2</sup> <mark>lit</mark> <code>IN PROGRESS</code></p>");
    expect(saved).toContain("H<sub>2</sub>O x<sup>2</sup>");
    expect(saved).toContain("<mark>lit</mark>");
    expect(saved).toContain("<code>IN PROGRESS</code>");
  }, 15_000);

  it("keeps merged table cells when the text is edited", async () => {
    const { saved } = await editAndSave(
      '<table><tbody><tr><th colspan="2"><p>wide</p></th></tr><tr><td rowspan="2"><p>tall</p></td><td><p>b</p></td></tr><tr><td><p>c</p></td></tr></tbody></table>',
    );
    const doc = parse(saved);
    expect(doc.querySelector("th")?.getAttribute("colspan")).toBe("2");
    expect(doc.querySelector("td")?.getAttribute("rowspan")).toBe("2");
  }, 15_000);

  it("keeps image captions and external image links when the text is edited", async () => {
    const { saved } = await editAndSave(
      '<p><a href="https://example.com/pic.png">A picture</a></p><p><em>Figure 1 <strong>caption</strong></em></p>',
    );
    const doc = parse(saved);
    expect(doc.querySelector("a")?.getAttribute("href")).toBe("https://example.com/pic.png");
    expect(doc.querySelector("a")?.textContent).toBe("A picture");
    expect([...doc.querySelectorAll("p")].map(p => p.textContent)).toContain("Figure 1 caption");
    expect(doc.querySelector("em strong, strong em")?.textContent).toBe("caption");
  }, 15_000);
});

describe("Jira rich text elements in the read view", () => {
  it("renders subscript, superscript, highlight and status code", () => {
    const { container } = render(<Markdown text="<p>H<sub>2</sub>O x<sup>2</sup> <mark>lit</mark> <code>DONE</code></p>" />);
    expect(container.querySelector("sub")?.textContent).toBe("2");
    expect(container.querySelector("sup")?.textContent).toBe("2");
    expect(container.querySelector("mark")?.textContent).toBe("lit");
    expect(container.querySelector("code")?.textContent).toBe("DONE");
  });
});
