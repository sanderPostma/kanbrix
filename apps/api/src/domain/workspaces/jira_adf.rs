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
                out.push('[');
                escape_into(label, out);
                out.push(']');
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
        "mediaSingle" | "mediaGroup" => {
            let media: Vec<&Value> = node
                .get("content")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter(|child| child.get("type").and_then(Value::as_str) == Some("media"))
                .collect();
            if media.is_empty() {
                out.push_str("<p>");
                media_placeholder(node, out);
                out.push_str("</p>");
            }
            for item in media {
                out.push_str("<p>");
                media_placeholder(item, out);
                out.push_str("</p>");
            }
        }
        "media" | "mediaInline" => media_placeholder(node, out),
        // Unknown and macro nodes: keep whatever readable content they carry.
        _ => children(node, out),
    }
}

/// The inline note that stands in for an embedded Jira attachment. Named after the
/// file when Jira gives its name (`alt`), so the attachment import can find and replace it.
pub fn attachment_placeholder(filename: &str) -> String {
    format!("<em>[Attachment in Jira: {}]</em>", escape_html(filename))
}

/// The media nodes of a document that stand for one of the issue's own files, in
/// document order. An external image (`type: external`) is a link to somewhere
/// else, not a file of the issue, and is left out. A `mediaSingle` or
/// `mediaGroup` without media children stands for itself, as its placeholder
/// does.
fn file_nodes(value: &Value) -> Vec<&Value> {
    fn walk<'a>(node: &'a Value, out: &mut Vec<&'a Value>) {
        let kind = node.get("type").and_then(Value::as_str);
        let children = node.get("content").and_then(Value::as_array);
        let embeds_itself = match kind {
            Some("media" | "mediaInline") => true,
            Some("mediaSingle" | "mediaGroup") => !children.is_some_and(|c| {
                c.iter()
                    .any(|child| child.get("type").and_then(Value::as_str) == Some("media"))
            }),
            _ => false,
        };
        if embeds_itself && attr_str(node, "type") != Some("external") {
            out.push(node);
        }
        for child in children.into_iter().flatten() {
            walk(child, out);
        }
    }
    let mut nodes = Vec::new();
    walk(value, &mut nodes);
    nodes
}

/// Names of the files a document embeds (the `alt` of its media nodes), in
/// document order; the same names the placeholders carry. External images have
/// none.
pub fn media_names(value: &Value) -> Vec<String> {
    file_nodes(value)
        .into_iter()
        .filter_map(|node| attr_str(node, "alt").filter(|name| !name.is_empty()))
        .map(str::to_owned)
        .collect()
}

/// Whether the document embeds a file (not an external image) that has no usable
/// name, so no placeholder can say which of the issue's files it is.
pub fn has_unnamed_file(value: &Value) -> bool {
    file_nodes(value)
        .into_iter()
        .any(|node| attr_str(node, "alt").is_none_or(str::is_empty))
}

fn media_placeholder(node: &Value, out: &mut String) {
    match attr_str(node, "alt") {
        Some(filename) => out.push_str(&attachment_placeholder(filename)),
        None => out.push_str("<em>[Attachment in Jira]</em>"),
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

/// Reverses [`escape_html`].
pub(crate) fn unescape_html(text: &str) -> String {
    text.replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&amp;", "&")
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
    use super::{adf_to_html, attachment_placeholder};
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
                "https://example.atlassian.net/browse/KEY-194</a><br>✅[DONE]</p>"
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
    fn media_with_filename_gets_a_named_placeholder() {
        let adf = doc(json!([
            {"type": "mediaSingle", "content": [{"type": "media", "attrs": {"type": "file", "id": "x", "alt": "a&b.png"}}]},
            {"type": "paragraph", "content": [{"type": "mediaInline", "attrs": {"id": "y", "alt": "clip.mp4"}}]},
            {"type": "mediaGroup", "content": [{"type": "media", "attrs": {"type": "file", "id": "z", "alt": ""}}]}
        ]));
        assert_eq!(
            adf_to_html(&adf).as_deref(),
            Some(concat!(
                "<p><em>[Attachment in Jira: a&amp;b.png]</em></p>",
                "<p><em>[Attachment in Jira: clip.mp4]</em></p>",
                "<p><em>[Attachment in Jira]</em></p>"
            ))
        );
        assert_eq!(
            attachment_placeholder("a&b.png"),
            "<em>[Attachment in Jira: a&amp;b.png]</em>"
        );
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

    #[test]
    fn media_names_lists_the_files_a_document_embeds_in_order() {
        use super::media_names;
        let doc = json!({"type": "doc", "content": [
            {"type": "mediaSingle", "content": [{"type": "media", "attrs": {"alt": "a&b.png"}}]},
            {"type": "paragraph", "content": [{"type": "mediaInline", "attrs": {"alt": "clip.mp4"}}]},
            {"type": "mediaGroup", "content": [
                {"type": "media", "attrs": {"alt": "x.pdf"}},
                {"type": "media", "attrs": {"alt": ""}},
                {"type": "media", "attrs": {}}
            ]},
            {"type": "mediaSingle", "attrs": {"alt": "own.png"}},
            {"type": "paragraph", "attrs": {"alt": "not-media.png"}}
        ]});
        assert_eq!(
            media_names(&doc),
            ["a&b.png", "clip.mp4", "x.pdf", "own.png"]
        );
        assert!(media_names(&json!("Server text")).is_empty());
    }

    #[test]
    fn external_media_is_no_file_and_nameless_files_are_noticed() {
        use super::{has_unnamed_file, media_names};
        let file = |attrs: serde_json::Value| json!({"type": "mediaSingle", "content": [{"type": "media", "attrs": attrs}]});
        let doc = |nodes: serde_json::Value| json!({"type": "doc", "content": nodes});
        // An external image is a link, never one of the issue's files.
        let external = doc(json!([file(
            json!({"type": "external", "url": "https://example.test/a.png", "alt": "plan.pdf"})
        )]));
        assert!(media_names(&external).is_empty());
        assert!(!has_unnamed_file(&external));
        let external_nameless = doc(json!([file(
            json!({"type": "external", "url": "https://example.test/a.png"})
        )]));
        assert!(!has_unnamed_file(&external_nameless));
        // A file without an `alt`, or with an empty one, is a file nobody can name.
        for attrs in [
            json!({"type": "file", "id": "x"}),
            json!({"type": "file", "id": "x", "alt": ""}),
            json!({"id": "x"}),
        ] {
            assert!(has_unnamed_file(&doc(json!([file(attrs)]))));
        }
        let inline = doc(
            json!([{"type": "paragraph", "content": [{"type": "mediaInline", "attrs": {"id": "y"}}]}]),
        );
        assert!(has_unnamed_file(&inline));
        // Named files are fine, and so is a document without media.
        let named = doc(json!([file(
            json!({"type": "file", "id": "x", "alt": "a.png"})
        )]));
        assert!(!has_unnamed_file(&named));
        assert_eq!(media_names(&named), ["a.png"]);
        assert!(!has_unnamed_file(&json!("Server text")));
        // A file with an alt next to an external one: only the file counts.
        let mixed = doc(json!([
            file(
                json!({"type": "external", "url": "https://example.test/a.png", "alt": "ext.png"})
            ),
            file(json!({"type": "file", "id": "x", "alt": "own.png"})),
        ]));
        assert_eq!(media_names(&mixed), ["own.png"]);
    }
}
