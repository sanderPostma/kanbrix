// @vitest-environment jsdom
import { afterEach, describe, expect, it, vi } from "vitest";
import { act, cleanup, fireEvent, render, screen } from "@testing-library/react";
import type { Editor } from "@tiptap/core";
import { CompactRichEditor, Markdown } from "./MarkdownEditor";
import { sanitizeRichText } from "../lib/richText";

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
  return { saved, textbox, onChange };
}

const parse = (html: string) => new DOMParser().parseFromString(html, "text/html");

const NESTED_TASKS =
  '<ul data-type="taskList"><li data-type="taskItem" data-checked="false"><p>open</p>' +
  '<ul data-type="taskList"><li data-type="taskItem" data-checked="true"><p>nested done</p></li></ul></li>' +
  '<li data-type="taskItem" data-checked="true"><p>done</p></li></ul>';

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

  it("keeps action items, their checked state and their nesting when the text is edited", async () => {
    const { saved } = await editAndSave(NESTED_TASKS);
    const doc = parse(saved);
    const outer = doc.querySelector('ul[data-type="taskList"]');
    expect(outer).not.toBeNull();
    const items = [...doc.querySelectorAll('li[data-type="taskItem"]')];
    expect(items.map(li => [li.querySelector("p")?.textContent, li.getAttribute("data-checked")])).toEqual([
      ["open", "false"],
      ["nested done", "true"],
      ["done", "true"],
    ]);
    const nested = doc.querySelector('li[data-type="taskItem"] > ul[data-type="taskList"] > li[data-type="taskItem"]');
    expect(nested?.textContent).toBe("nested done");
    // What the editor saves is what the sanitiser would store.
    expect(sanitizeRichText(saved)).toBe(saved);
    expect(saved).not.toContain("<input");
  }, 15_000);

  it("lets a person tick and untick an action item", async () => {
    const { textbox, onChange } = await editAndSave('<ul data-type="taskList"><li data-type="taskItem" data-checked="false"><p>ship it</p></li></ul>');
    const checkbox = textbox.querySelector<HTMLInputElement>('li input[type="checkbox"]');
    expect(checkbox).not.toBeNull();
    expect(checkbox?.checked).toBe(false);

    fireEvent.click(checkbox as HTMLInputElement);
    expect(parse(onChange.mock.lastCall?.[0] ?? "").querySelector("li[data-type='taskItem']")?.getAttribute("data-checked")).toBe("true");

    fireEvent.click(textbox.querySelector('input[type="checkbox"]') as HTMLInputElement);
    expect(parse(onChange.mock.lastCall?.[0] ?? "").querySelector("li[data-type='taskItem']")?.getAttribute("data-checked")).toBe("false");
  }, 15_000);

  it("keeps old checkbox characters in plain lists as they are", async () => {
    const { saved } = await editAndSave("<ul><li>☐ old open</li><li>☑ old done</li></ul>");
    const doc = parse(saved);
    expect(doc.querySelector("[data-type]")).toBeNull();
    expect([...doc.querySelectorAll("li")].map(li => li.textContent)).toEqual(["☐ old open", "☑ old done"]);
  }, 15_000);

  it("keeps decisions as ordinary list items", async () => {
    const { saved } = await editAndSave("<ul><li>use option B</li></ul>");
    const doc = parse(saved);
    expect(doc.querySelector("[data-type]")).toBeNull();
    expect(doc.querySelector("ul > li")?.textContent).toBe("use option B");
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

  it("shows action items as disabled checkboxes that a screen reader can tell apart", () => {
    const { container } = render(<Markdown text={NESTED_TASKS} />);
    const boxes = screen.getAllByRole("checkbox") as HTMLInputElement[];
    expect(boxes.map(box => [box.checked, box.disabled])).toEqual([[false, true], [true, true], [true, true]]);
    expect(screen.getAllByRole("checkbox", { name: "Open" })).toHaveLength(1);
    expect(screen.getAllByRole("checkbox", { name: "Done" })).toHaveLength(2);
    // The checkbox leads its own item, not the nested one.
    const first = container.querySelector('li[data-type="taskItem"]');
    expect(first?.firstElementChild).toBe(boxes[0]);
  });

  it("does not turn other list items or injected markup into checkboxes", () => {
    const { container } = render(<Markdown text={'<ul><li>☐ old</li><li data-type="taskItem">one</li></ul><ul data-type="other"><li data-type="x" data-checked="true">a</li></ul><input type="checkbox" checked>'} />);
    expect(container.querySelectorAll("input")).toHaveLength(1);
    expect(screen.getByRole("checkbox", { name: "Open" })).toBeDisabled();
  });
});
