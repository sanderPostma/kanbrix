//! Converts Jira Cloud descriptions (Atlassian Document Format) to the HTML that
//! Kanbrix's rich-text editor stores, so imported headings, lists, code and marks survive.

use serde_json::Value;

/// Returns the description as HTML, or the string itself for Jira Server's wiki markup.
/// `None` when there is no visible content.
pub fn adf_to_html(value: &Value) -> Option<String> {
    if let Some(text) = value.as_str() {
        return (!text.trim().is_empty()).then(|| text.to_owned());
    }
    let mut out = String::new();
    children(value, &mut out);
    (!out.is_empty()).then_some(out)
}

fn children(node: &Value, out: &mut String) {
    if let Some(content) = node.get("content").and_then(Value::as_array) {
        for child in content {
            render(child, out);
        }
    }
}

fn attr<'a>(node: &'a Value, name: &str) -> Option<&'a Value> {
    node.get("attrs").and_then(|attrs| attrs.get(name))
}

fn attr_str<'a>(node: &'a Value, name: &str) -> Option<&'a str> {
    attr(node, name)
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
}

fn wrap(tag: &str, node: &Value, out: &mut String) {
    out.push('<');
    out.push_str(tag);
    out.push('>');
    children(node, out);
    out.push_str("</");
    out.push_str(tag);
    out.push('>');
}

fn render(node: &Value, out: &mut String) {
    match node.get("type").and_then(Value::as_str).unwrap_or_default() {
        "text" => text(node, out),
        "paragraph" => wrap("p", node, out),
        "heading" => {
            let level = attr(node, "level")
                .and_then(Value::as_u64)
                .unwrap_or(2)
                .clamp(1, 6);
            wrap(&format!("h{level}"), node, out);
        }
        "bulletList" | "decisionList" | "taskList" => wrap("ul", node, out),
        "orderedList" => {
            match attr(node, "order")
                .and_then(Value::as_u64)
                .filter(|n| *n > 1)
            {
                Some(start) => {
                    out.push_str(&format!("<ol start=\"{start}\">"));
                    children(node, out);
                    out.push_str("</ol>");
                }
                None => wrap("ol", node, out),
            }
        }
        "listItem" | "decisionItem" => wrap("li", node, out),
        "taskItem" => {
            let done = attr_str(node, "state") == Some("DONE");
            out.push_str(if done { "<li>☑ " } else { "<li>☐ " });
            children(node, out);
            out.push_str("</li>");
        }
        "codeBlock" => {
            match attr_str(node, "language").filter(|l| {
                l.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
            }) {
                Some(lang) => out.push_str(&format!("<pre><code class=\"language-{lang}\">")),
                None => out.push_str("<pre><code>"),
            }
            // Code text is literal: marks do not apply inside a code block.
            if let Some(content) = node.get("content").and_then(Value::as_array) {
                for child in content {
                    if let Some(t) = child.get("text").and_then(Value::as_str) {
                        escape_into(t, out);
                    }
                }
            }
            out.push_str("</code></pre>");
        }
        "blockquote" | "panel" => wrap("blockquote", node, out),
        "rule" => out.push_str("<hr>"),
        "hardBreak" => out.push_str("<br>"),
        "table" => {
            out.push_str("<table><tbody>");
            children(node, out);
            out.push_str("</tbody></table>");
        }
        "tableRow" => wrap("tr", node, out),
        "tableHeader" => wrap("th", node, out),
        "tableCell" => wrap("td", node, out),
        "expand" | "nestedExpand" => {
            if let Some(title) = attr_str(node, "title") {
                out.push_str("<p><strong>");
                escape_into(title, out);
                out.push_str("</strong></p>");
            }
            children(node, out);
        }
        "mention" => {
            if let Some(name) = attr_str(node, "text") {
                escape_into(name, out);
            }
        }
        "emoji" => {
            if let Some(e) = attr_str(node, "text").or_else(|| attr_str(node, "shortName")) {
                escape_into(e, out);
            }
        }
        "status" => {
            if let Some(label) = attr_str(node, "text") {
                out.push_str("<code>");
                escape_into(label, out);
                out.push_str("</code>");
            }
        }
        "date" => {
            if let Some(ms) = attr_str(node, "timestamp").and_then(|t| t.parse::<i64>().ok()) {
                if let Some(date) = chrono::DateTime::from_timestamp_millis(ms) {
                    out.push_str(&date.format("%Y-%m-%d").to_string());
                }
            }
        }
        "inlineCard" | "blockCard" | "embedCard" => {
            if let Some(url) = attr_str(node, "url").filter(|u| safe_href(u)) {
                link(url, url, out);
            }
        }
        "mediaSingle" => media_single(node, out),
        "mediaGroup" => out.push_str("<p><em>[Attachment in Jira]</em></p>"),
        "media" | "mediaInline" => media(node, out),
        // Unknown and macro nodes: keep whatever readable content they carry.
        _ => children(node, out),
    }
}

const ATTACHMENT_PLACEHOLDER: &str = "<em>[Attachment in Jira]</em>";

/// Jira attachments cannot be fetched, so they stay a placeholder. An external image is a
/// link, never an embed: embedding would make every reader's browser call a third party.
fn media(node: &Value, out: &mut String) {
    let external = attr_str(node, "type") == Some("external");
    match attr_str(node, "url").filter(|u| external && safe_href(u)) {
        Some(url) => link(url, attr_str(node, "alt").unwrap_or(url), out),
        None => out.push_str(ATTACHMENT_PLACEHOLDER),
    }
}

fn media_single(node: &Value, out: &mut String) {
    let content = node
        .get("content")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or_default();
    out.push_str("<p>");
    let mut any = false;
    for child in content {
        if child.get("type").and_then(Value::as_str) == Some("media") {
            media(child, out);
            any = true;
        }
    }
    if !any {
        out.push_str(ATTACHMENT_PLACEHOLDER);
    }
    out.push_str("</p>");
    for child in content {
        if child.get("type").and_then(Value::as_str) == Some("caption") {
            let mut caption = String::new();
            children(child, &mut caption);
            if !caption.trim().is_empty() {
                out.push_str("<p><em>");
                out.push_str(&caption);
                out.push_str("</em></p>");
            }
        }
    }
}

fn text(node: &Value, out: &mut String) {
    let Some(t) = node.get("text").and_then(Value::as_str) else {
        return;
    };
    let marks: Vec<&Value> = node
        .get("marks")
        .and_then(Value::as_array)
        .map(|m| m.iter().collect())
        .unwrap_or_default();
    let mut closing = Vec::new();
    for mark in &marks {
        let tag = match mark.get("type").and_then(Value::as_str).unwrap_or_default() {
            "strong" => "strong",
            "em" => "em",
            "code" => "code",
            "strike" => "s",
            "underline" => "u",
            // The highlight colour is dropped; text colour is ignored altogether.
            "backgroundColor" => "mark",
            "subsup" => match attr_str(mark, "type") {
                Some("sup") => "sup",
                _ => "sub",
            },
            "link" => match attr_str(mark, "href").filter(|h| safe_href(h)) {
                Some(href) => {
                    out.push_str("<a href=\"");
                    escape_into(href, out);
                    out.push_str("\">");
                    closing.push("a");
                    continue;
                }
                None => continue,
            },
            _ => continue,
        };
        out.push('<');
        out.push_str(tag);
        out.push('>');
        closing.push(tag);
    }
    escape_into(t, out);
    for tag in closing.iter().rev() {
        out.push_str("</");
        out.push_str(tag);
        out.push('>');
    }
}

fn link(href: &str, label: &str, out: &mut String) {
    out.push_str("<a href=\"");
    escape_into(href, out);
    out.push_str("\">");
    escape_into(label, out);
    out.push_str("</a>");
}

fn safe_href(href: &str) -> bool {
    let lower = href.trim_start().to_ascii_lowercase();
    lower.starts_with("https://") || lower.starts_with("http://") || lower.starts_with("mailto:")
}

/// Escapes text for use inside HTML element content or attribute values.
pub(crate) fn escape_html(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    escape_into(text, &mut out);
    out
}

fn escape_into(text: &str, out: &mut String) {
    for c in text.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            _ => out.push(c),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::adf_to_html;
    use serde_json::json;

    fn text(t: &str) -> serde_json::Value {
        json!({"type": "text", "text": t})
    }

    fn marked(t: &str, marks: serde_json::Value) -> serde_json::Value {
        json!({"type": "text", "text": t, "marks": marks})
    }

    fn doc(content: serde_json::Value) -> serde_json::Value {
        json!({"type": "doc", "version": 1, "content": content})
    }

    #[test]
    fn headings_and_paragraphs_become_html_blocks() {
        let adf = doc(json!([
            {"type": "heading", "attrs": {"level": 2}, "content": [text("Before and after")]},
            {"type": "paragraph", "content": [text("Today, the designer runs alone.")]},
        ]));
        assert_eq!(
            adf_to_html(&adf).as_deref(),
            Some("<h2>Before and after</h2><p>Today, the designer runs alone.</p>")
        );
    }

    #[test]
    fn marks_wrap_text_and_links_keep_safe_targets() {
        let adf = doc(json!([{"type": "paragraph", "content": [
            marked("Workflow Designer app", json!([{"type": "strong"}])),
            text(" ("),
            marked("packages/workflow-designer", json!([{"type": "code"}])),
            text(", "),
            marked("docs", json!([{"type": "link", "attrs": {"href": "https://example.com/a?b=1&c=2"}}])),
            text(", "),
            marked("bad", json!([{"type": "link", "attrs": {"href": "javascript:alert(1)"}}])),
            text(") "),
            marked("both", json!([{"type": "em"}, {"type": "strike"}])),
        ]}]));
        assert_eq!(
            adf_to_html(&adf).as_deref(),
            Some(concat!(
                "<p><strong>Workflow Designer app</strong> (<code>packages/workflow-designer</code>, ",
                "<a href=\"https://example.com/a?b=1&amp;c=2\">docs</a>, bad) <em><s>both</s></em></p>"
            ))
        );
    }

    #[test]
    fn lists_code_blocks_quotes_and_rules_are_kept() {
        let adf = doc(json!([
            {"type": "bulletList", "content": [
                {"type": "listItem", "content": [{"type": "paragraph", "content": [text("one")]}]},
                {"type": "listItem", "content": [{"type": "paragraph", "content": [text("two")]}]},
            ]},
            {"type": "orderedList", "attrs": {"order": 3}, "content": [
                {"type": "listItem", "content": [{"type": "paragraph", "content": [text("three")]}]},
            ]},
            {"type": "codeBlock", "attrs": {"language": "ts"}, "content": [text("const a = 1 < 2;")]},
            {"type": "blockquote", "content": [{"type": "paragraph", "content": [text("quoted")]}]},
            {"type": "rule"},
        ]));
        assert_eq!(
            adf_to_html(&adf).as_deref(),
            Some(concat!(
                "<ul><li><p>one</p></li><li><p>two</p></li></ul>",
                "<ol start=\"3\"><li><p>three</p></li></ol>",
                "<pre><code class=\"language-ts\">const a = 1 &lt; 2;</code></pre>",
                "<blockquote><p>quoted</p></blockquote><hr>"
            ))
        );
    }

    #[test]
    fn tables_keep_header_and_body_cells() {
        let cell = |kind: &str, t: &str| json!({"type": kind, "content": [{"type": "paragraph", "content": [text(t)]}]});
        let adf = doc(json!([{"type": "table", "content": [
            {"type": "tableRow", "content": [cell("tableHeader", "Situation"), cell("tableHeader", "Today")]},
            {"type": "tableRow", "content": [cell("tableCell", "Admin opens"), cell("tableCell", "No entry")]},
        ]}]));
        assert_eq!(
            adf_to_html(&adf).as_deref(),
            Some(concat!(
                "<table><tbody>",
                "<tr><th><p>Situation</p></th><th><p>Today</p></th></tr>",
                "<tr><td><p>Admin opens</p></td><td><p>No entry</p></td></tr>",
                "</tbody></table>"
            ))
        );
    }

    #[test]
    fn inline_nodes_become_readable_text() {
        let adf = doc(json!([{"type": "paragraph", "content": [
            {"type": "mention", "attrs": {"id": "abc", "text": "@Jane Doe"}},
            text(" see "),
            {"type": "inlineCard", "attrs": {"url": "https://example.atlassian.net/browse/KEY-194"}},
            {"type": "hardBreak"},
            {"type": "emoji", "attrs": {"shortName": ":tick:", "text": "✅"}},
            {"type": "status", "attrs": {"text": "DONE"}},
        ]}]));
        assert_eq!(
            adf_to_html(&adf).as_deref(),
            Some(concat!(
                "<p>@Jane Doe see <a href=\"https://example.atlassian.net/browse/KEY-194\">",
                "https://example.atlassian.net/browse/KEY-194</a><br>✅<code>DONE</code></p>"
            ))
        );
    }

    #[test]
    fn panels_expands_and_tasks_keep_their_content() {
        let adf = doc(json!([
            {"type": "panel", "attrs": {"panelType": "info"}, "content": [{"type": "paragraph", "content": [text("note")]}]},
            {"type": "expand", "attrs": {"title": "Details"}, "content": [{"type": "paragraph", "content": [text("hidden")]}]},
            {"type": "taskList", "content": [
                {"type": "taskItem", "attrs": {"state": "DONE"}, "content": [text("shipped")]},
                {"type": "taskItem", "attrs": {"state": "TODO"}, "content": [text("pending")]},
            ]},
        ]));
        assert_eq!(
            adf_to_html(&adf).as_deref(),
            Some(concat!(
                "<blockquote><p>note</p></blockquote>",
                "<p><strong>Details</strong></p><p>hidden</p>",
                "<ul><li>☑ shipped</li><li>☐ pending</li></ul>"
            ))
        );
    }

    #[test]
    fn image_captions_follow_the_media_in_italics() {
        let media = json!({"type": "media", "attrs": {"type": "file", "id": "x"}});
        let adf = doc(json!([
            {"type": "mediaSingle", "content": [media.clone(), {"type": "caption", "content": [
                text("Fig 1 "),
                marked("<b>", json!([{"type": "strong"}])),
                marked("docs", json!([{"type": "link", "attrs": {"href": "https://example.com/a?b=1&c=2"}}])),
            ]}]},
            {"type": "mediaSingle", "content": [media.clone(), {"type": "caption"}]},
            {"type": "mediaSingle", "content": [media, {"type": "caption", "content": []}]},
        ]));
        assert_eq!(
            adf_to_html(&adf).as_deref(),
            Some(concat!(
                "<p><em>[Attachment in Jira]</em></p>",
                "<p><em>Fig 1 <strong>&lt;b&gt;</strong><a href=\"https://example.com/a?b=1&amp;c=2\">docs</a></em></p>",
                "<p><em>[Attachment in Jira]</em></p>",
                "<p><em>[Attachment in Jira]</em></p>"
            ))
        );
    }

    #[test]
    fn external_images_become_links_not_embeds() {
        let external = |attrs: serde_json::Value| json!({"type": "media", "attrs": attrs});
        let adf = doc(json!([
            {"type": "mediaSingle", "content": [external(json!({"type": "external", "url": "https://example.com/pic.png?a=1&b=2", "alt": "A <pic>"}))]},
            {"type": "mediaSingle", "content": [external(json!({"type": "external", "url": "https://example.com/p.png"}))]},
            {"type": "mediaSingle", "content": [external(json!({"type": "external", "url": "javascript:alert(1)", "alt": "x"}))]},
            {"type": "mediaSingle", "content": [external(json!({"type": "external"}))]},
            {"type": "paragraph", "content": [
                {"type": "mediaInline", "attrs": {"type": "external", "url": "https://example.com/i.png", "alt": "inline"}},
                text(" "),
                {"type": "mediaInline", "attrs": {"type": "external", "url": "data:image/png;base64,AA"}},
            ]},
        ]));
        let html = adf_to_html(&adf).expect("html");
        assert_eq!(
            html,
            concat!(
                "<p><a href=\"https://example.com/pic.png?a=1&amp;b=2\">A &lt;pic&gt;</a></p>",
                "<p><a href=\"https://example.com/p.png\">https://example.com/p.png</a></p>",
                "<p><em>[Attachment in Jira]</em></p>",
                "<p><em>[Attachment in Jira]</em></p>",
                "<p><a href=\"https://example.com/i.png\">inline</a> <em>[Attachment in Jira]</em></p>"
            )
        );
        assert!(!html.contains("<img"));
    }

    #[test]
    fn highlight_becomes_mark_and_text_colour_is_ignored() {
        let adf = doc(json!([{"type": "paragraph", "content": [
            marked("lit", json!([{"type": "backgroundColor", "attrs": {"color": "#fedec8"}}])),
            text(" "),
            marked("red", json!([{"type": "textColor", "attrs": {"color": "#ff0000"}}])),
            text(" "),
            marked("both", json!([{"type": "strong"}, {"type": "backgroundColor", "attrs": {"color": "#fff"}}])),
        ]}]));
        assert_eq!(
            adf_to_html(&adf).as_deref(),
            Some("<p><mark>lit</mark> red <strong><mark>both</mark></strong></p>")
        );
    }

    #[test]
    fn sub_and_superscript_are_kept() {
        let adf = doc(json!([{"type": "paragraph", "content": [
            text("H"),
            marked("2", json!([{"type": "subsup", "attrs": {"type": "sub"}}])),
            text("O x"),
            marked("2", json!([{"type": "subsup", "attrs": {"type": "sup"}}])),
        ]}]));
        assert_eq!(
            adf_to_html(&adf).as_deref(),
            Some("<p>H<sub>2</sub>O x<sup>2</sup></p>")
        );
    }

    #[test]
    fn status_is_escaped_inline_code() {
        let adf = doc(json!([{"type": "paragraph", "content": [
            {"type": "status", "attrs": {"text": "A & <B>", "color": "blue"}},
            {"type": "status", "attrs": {"text": ""}},
        ]}]));
        assert_eq!(
            adf_to_html(&adf).as_deref(),
            Some("<p><code>A &amp; &lt;B&gt;</code></p>")
        );
    }

    #[test]
    fn media_is_noted_and_empty_documents_are_none() {
        let adf = doc(
            json!([{"type": "mediaSingle", "content": [{"type": "media", "attrs": {"type": "file", "id": "x"}}]}]),
        );
        assert_eq!(
            adf_to_html(&adf).as_deref(),
            Some("<p><em>[Attachment in Jira]</em></p>")
        );
        assert_eq!(adf_to_html(&doc(json!([]))), None);
        assert_eq!(adf_to_html(&json!(null)), None);
    }

    #[test]
    fn plain_string_descriptions_are_returned_unchanged() {
        // Jira Server/Data Center (API v2) returns wiki markup as a string.
        assert_eq!(
            adf_to_html(&json!("h2. Title")).as_deref(),
            Some("h2. Title")
        );
    }

    #[test]
    fn text_is_html_escaped() {
        let adf =
            doc(json!([{"type": "paragraph", "content": [text("<script>\"x\" & 'y'</script>")]}]));
        assert_eq!(
            adf_to_html(&adf).as_deref(),
            Some("<p>&lt;script&gt;&quot;x&quot; &amp; &#39;y&#39;&lt;/script&gt;</p>")
        );
    }
}
