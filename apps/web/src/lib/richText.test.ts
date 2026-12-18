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
});
