import { describe, expect, it } from "vitest";
import { isRichText, sanitizeRichText } from "./richText";

describe("richText", () => {
  it("detects HTML rich text vs plain markdown", () => {
    expect(isRichText("<p>Hello</p>")).toBe(true);
    expect(isRichText("  <ul><li>Item</li></ul>")).toBe(true);
    expect(isRichText("# Markdown heading")).toBe(false);
    expect(isRichText("Plain text <not-a-tag>")).toBe(false);
  });

  it("strips dangerous scripts and event handlers while preserving safe formatting", () => {
    const dirty = '<p class="evil" onclick="alert(1)">Hello <strong>world</strong><script>alert(2)</script></p>';
    const clean = sanitizeRichText(dirty);
    expect(clean).toBe("<p>Hello <strong>world</strong></p>");
  });

  it("preserves language-* class on code elements and strips unknown classes", () => {
    const html = '<pre><code class="language-ts extra">const x = 1;</code></pre><p class="foo">text</p>';
    const clean = sanitizeRichText(html);
    expect(clean).toContain('<code class="language-ts">const x = 1;</code>');
    expect(clean).toContain("<p>text</p>");
  });

  it("validates data-mention-id and data-doc-id attributes strictly", () => {
    const html = [
      '<span data-mention-id="user_123">Ada</span>',
      '<div data-mention-id="user_123">Invalid tag</div>',
      '<span data-mention-id="bad space">Invalid id</span>',
      '<a href="/docs?project=p1&doc=d1" data-doc-id="doc-1">Spec</a>',
      '<a href="https://evil.example" data-doc-id="doc-2">External</a>',
    ].join("");
    const clean = sanitizeRichText(html);

    expect(clean).toContain('<span data-mention-id="user_123">Ada</span>');
    expect(clean).toContain("<div>Invalid tag</div>");
    expect(clean).toContain("<span>Invalid id</span>");
    expect(clean).toContain('href="/docs?project=p1&amp;doc=d1"');
    expect(clean).toContain('class="doc-mention"');
    expect(clean).not.toContain("https://evil.example");
  });

  it("keeps attachment URLs for pasted images and videos", () => {
    const html =
      '<p><img src="/api/v1/issues/i1/attachments/a1?inline=true" alt="shot.png"></p>' +
      '<video controls="true" src="/api/v1/issues/i1/attachments/a2?inline=true"></video>';
    const clean = sanitizeRichText(html);
    expect(clean).toContain('src="/api/v1/issues/i1/attachments/a1?inline=true"');
    expect(clean).toContain('src="/api/v1/issues/i1/attachments/a2?inline=true"');
  });

  it("keeps subscript, superscript, highlight, status code and merged table cells", () => {
    const html =
      '<p>H<sub>2</sub>O x<sup>2</sup> <mark>lit</mark> <code>DONE</code></p>' +
      '<table><tbody><tr><th colspan="2"><p>a</p></th></tr><tr><td rowspan="3"><p>b</p></td><td><p>c</p></td></tr></tbody></table>';
    const clean = sanitizeRichText(html);
    expect(clean).toContain("H<sub>2</sub>O x<sup>2</sup>");
    expect(clean).toContain("<mark>lit</mark> <code>DONE</code>");
    expect(clean).toContain('<th colspan="2">');
    expect(clean).toContain('<td rowspan="3">');
  });

  it("keeps task list markup, including nested lists and checked state", () => {
    const html =
      '<ul data-type="taskList"><li data-type="taskItem" data-checked="false"><p>open</p>' +
      '<ul data-type="taskList"><li data-type="taskItem" data-checked="true"><p>done</p></li></ul></li></ul>';
    const clean = sanitizeRichText(html);
    expect(clean).toBe(html);
  });

  it("removes data-type and data-checked values that are not part of the task list format", () => {
    const html = [
      '<ul data-type="other"><li data-type="taskList" data-checked="true">a</li></ul>',
      '<ul data-type="taskItem"><li data-type="taskItem" data-checked="yes">b</li></ul>',
      '<div data-type="taskList" data-checked="true">c</div>',
      '<ol data-type="taskList"><li data-type="taskItem" data-checked="true">d</li></ol>',
      '<ul data-type="taskList"><li data-checked="true">e</li></ul>',
      '<ul data-type="TASKLIST"><li data-type="taskitem" data-checked="TRUE">f</li></ul>',
    ].join("");
    const clean = sanitizeRichText(html);
    const doc = new DOMParser().parseFromString(clean, "text/html");
    const taskLists = [...doc.querySelectorAll('[data-type="taskList"]')];
    expect(taskLists.map(node => node.tagName)).toEqual(["UL"]);
    const taskItems = [...doc.querySelectorAll('[data-type="taskItem"]')];
    expect(taskItems.map(node => node.textContent)).toEqual(["b", "d"]);
    expect(clean).not.toContain('data-type="other"');
    expect(clean).not.toContain('data-checked="yes"');
    expect(clean).not.toContain('data-checked="TRUE"');
    expect([...doc.querySelectorAll("[data-checked]")].map(node => node.textContent)).toEqual(["d"]);
    expect(doc.querySelector("div")?.getAttributeNames()).toEqual([]);
  });

  it("still removes every other data attribute and unsafe attribute from task items", () => {
    const html =
      '<ul data-type="taskList" data-extra="1" onclick="x()" style="color:red">' +
      '<li data-type="taskItem" data-checked="true" data-id="9" data-x="y" class="evil" onmouseover="x()"><p data-foo="1">t</p></li></ul>';
    const clean = sanitizeRichText(html);
    expect(clean).toBe('<ul data-type="taskList"><li data-type="taskItem" data-checked="true"><p>t</p></li></ul>');
  });

  it("drops form controls that an editor might serialise next to a task item", () => {
    const clean = sanitizeRichText(
      '<ul data-type="taskList"><li data-type="taskItem" data-checked="true"><label><input type="checkbox" checked></label><p>t</p></li></ul>',
    );
    expect(clean).not.toContain("<input");
    expect(clean).not.toContain("<label");
  });
});
