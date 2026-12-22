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
        "bulletList" | "decisionList" => wrap("ul", node, out),
        "taskList" => task_list(node, out),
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
        // Task items are only valid inside a taskList, which renders them itself.
        "taskItem" | "blockTaskItem" => {
            let mut open = false;
            task_item(node, out, &mut open);
            close_task_item(out, &mut open);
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
        "table" => table(node, out),
        "tableRow" => wrap("tr", node, out),
        "tableHeader" => table_cell("th", node, true, out),
        "tableCell" => table_cell("td", node, true, out),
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
        "mediaGroup" => media_group(node, out),
        "media" | "mediaInline" => media(node, out),
        // Unknown and macro nodes: keep whatever readable content they carry.
        _ => children(node, out),
    }
}

/// A cell span is only worth an attribute when it merges cells; Jira sends 1 for the rest.
fn span(node: &Value, name: &str) -> Option<u64> {
    attr(node, name)
        .and_then(Value::as_u64)
        .filter(|n| *n > 1)
        .map(|n| n.min(1000))
}

/// Most columns, and most covered cells, a table may have for its spans to be kept.
/// The editor lays a table out as a dense grid of width times height, so spans that
/// cover far more than the text needs would make a small input allocate a huge grid.
const MAX_TABLE_COLUMNS: u64 = 1000;
const MAX_TABLE_CELLS: u64 = 20_000;

fn table(node: &Value, out: &mut String) {
    let spans = table_spans_fit(node);
    out.push_str("<table><tbody>");
    for row in node
        .get("content")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        if row.get("type").and_then(Value::as_str) != Some("tableRow") {
            render(row, out);
            continue;
        }
        out.push_str("<tr>");
        for cell in row
            .get("content")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            match cell.get("type").and_then(Value::as_str) {
                Some("tableHeader") => table_cell("th", cell, spans, out),
                Some("tableCell") => table_cell("td", cell, spans, out),
                _ => render(cell, out),
            }
        }
        out.push_str("</tr>");
    }
    out.push_str("</tbody></table>");
}

/// Whether the table's effective size stays within the limits: its columns, as
/// the editor counts them, and its covered cells, as the larger of columns times
/// rows and the area of all spans together. All arithmetic is checked; anything
/// that does not fit counts as too large.
///
/// The editor (prosemirror-tables) takes the width of a row as the sum of the
/// colspans of every cell that reaches into it, the row's own cells and those
/// spanning down from rows above, wherever they sit; it does not place cells in
/// free columns first. Cells that overlap therefore add up, and so does this: the
/// estimate is never smaller than the grid the editor allocates.
fn table_spans_fit(table: &Value) -> bool {
    let rows: Vec<&Value> = table
        .get("content")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter(|row| row.get("type").and_then(Value::as_str) == Some("tableRow"))
        .collect();
    let row_count = rows.len();
    // `change[r]` is how much the width of row r grows compared to row r - 1:
    // a cell adds its colspan from its own row on and takes it off after its last.
    let mut change: Vec<i128> = vec![0; row_count + 1];
    let mut covered = 0u64;
    for (index, row) in rows.iter().enumerate() {
        for cell in row
            .get("content")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter(|cell| {
                matches!(
                    cell.get("type").and_then(Value::as_str),
                    Some("tableHeader" | "tableCell")
                )
            })
        {
            let colspan = span(cell, "colspan").unwrap_or(1);
            let rowspan = span(cell, "rowspan").unwrap_or(1);
            let Some(area) = colspan
                .checked_mul(rowspan)
                .and_then(|area| covered.checked_add(area))
                .filter(|area| *area <= MAX_TABLE_CELLS)
            else {
                return false;
            };
            covered = area;
            let last = usize::try_from(rowspan)
                .ok()
                .and_then(|rowspan| index.checked_add(rowspan))
                .map_or(row_count, |end| end.min(row_count));
            change[index] += i128::from(colspan);
            change[last] -= i128::from(colspan);
        }
    }
    let mut width = 0i128;
    let mut widest = 0i128;
    for delta in &change[..row_count] {
        width += delta;
        widest = widest.max(width);
        if widest > i128::from(MAX_TABLE_COLUMNS) {
            return false;
        }
    }
    u64::try_from(widest)
        .ok()
        .and_then(|widest| widest.checked_mul(row_count as u64))
        .is_some_and(|grid| grid <= MAX_TABLE_CELLS)
}

fn table_cell(tag: &str, node: &Value, spans: bool, out: &mut String) {
    out.push('<');
    out.push_str(tag);
    for name in ["colspan", "rowspan"] {
        if let Some(n) = span(node, name).filter(|_| spans) {
            out.push_str(&format!(" {name}=\"{n}\""));
        }
    }
    out.push('>');
    children(node, out);
    out.push_str("</");
    out.push_str(tag);
    out.push('>');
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
        None => out.push_str(UNNAMED_PLACEHOLDER),
    }
}

const UNNAMED_PLACEHOLDER: &str = "<em>[Attachment in Jira]</em>";

/// Jira attachments become a placeholder that the attachment import links. An external image is a
/// link, never an embed: embedding would make every reader's browser call a third party.
fn media(node: &Value, out: &mut String) {
    if attr_str(node, "type") != Some("external") {
        return media_placeholder(node, out);
    }
    match attr_str(node, "url").filter(|u| safe_href(u)) {
        Some(url) => link(url, attr_str(node, "alt").unwrap_or(url), out),
        // No name: it is not one of the issue's files, so it must not be linked to one.
        None => out.push_str(UNNAMED_PLACEHOLDER),
    }
}

/// One paragraph per file, so each placeholder can be replaced on its own.
fn media_group(node: &Value, out: &mut String) {
    let media_nodes: Vec<&Value> = node
        .get("content")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter(|child| child.get("type").and_then(Value::as_str) == Some("media"))
        .collect();
    if media_nodes.is_empty() {
        out.push_str("<p>");
        media_placeholder(node, out);
        out.push_str("</p>");
    }
    for item in media_nodes {
        out.push_str("<p>");
        media(item, out);
        out.push_str("</p>");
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
        media_placeholder(node, out);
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

/// Action items use Tiptap's task list markup. Jira nests a taskList directly inside a
/// taskList; the nested list goes inside the preceding item, after its paragraph.
fn task_list(node: &Value, out: &mut String) {
    let mut items = String::new();
    let mut open = false;
    task_items(node, &mut items, &mut open);
    close_task_item(&mut items, &mut open);
    if !items.is_empty() {
        out.push_str("<ul data-type=\"taskList\">");
        out.push_str(&items);
        out.push_str("</ul>");
    }
}

fn task_items(list: &Value, out: &mut String, open: &mut bool) {
    let Some(content) = list.get("content").and_then(Value::as_array) else {
        return;
    };
    for child in content {
        match child
            .get("type")
            .and_then(Value::as_str)
            .unwrap_or_default()
        {
            "taskItem" | "blockTaskItem" => task_item(child, out, open),
            "taskList" if *open => task_list(child, out),
            // Nothing to nest under: the items join the outer list.
            "taskList" => task_items(child, out, open),
            _ => {
                close_task_item(out, open);
                render(child, out);
            }
        }
    }
}

fn task_item(node: &Value, out: &mut String, open: &mut bool) {
    close_task_item(out, open);
    let checked = attr_str(node, "state") == Some("DONE");
    out.push_str(&format!(
        "<li data-type=\"taskItem\" data-checked=\"{checked}\">"
    ));
    *open = true;
    if node.get("type").and_then(Value::as_str) == Some("blockTaskItem") {
        children(node, out);
    } else {
        out.push_str("<p>");
        children(node, out);
        out.push_str("</p>");
    }
}

fn close_task_item(out: &mut String, open: &mut bool) {
    if std::mem::take(open) {
        out.push_str("</li>");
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
                "https://example.atlassian.net/browse/KEY-194</a><br>✅<code>DONE</code></p>"
            ))
        );
    }

    #[test]
    fn panels_and_expands_keep_their_content() {
        let adf = doc(json!([
            {"type": "panel", "attrs": {"panelType": "info"}, "content": [{"type": "paragraph", "content": [text("note")]}]},
            {"type": "expand", "attrs": {"title": "Details"}, "content": [{"type": "paragraph", "content": [text("hidden")]}]},
        ]));
        assert_eq!(
            adf_to_html(&adf).as_deref(),
            Some(concat!(
                "<blockquote><p>note</p></blockquote>",
                "<p><strong>Details</strong></p><p>hidden</p>"
            ))
        );
    }

    fn para(t: &str) -> serde_json::Value {
        json!({"type": "paragraph", "content": [text(t)]})
    }

    fn table(rows: serde_json::Value) -> serde_json::Value {
        doc(json!([{"type": "table", "content": rows}]))
    }

    fn row(cells: Vec<serde_json::Value>) -> serde_json::Value {
        json!({"type": "tableRow", "content": cells})
    }

    fn cell(kind: &str, attrs: serde_json::Value, t: &str) -> serde_json::Value {
        json!({"type": kind, "attrs": attrs, "content": [para(t)]})
    }

    #[test]
    fn merged_table_cells_keep_their_span() {
        let adf = doc(json!([
            {"type": "table", "content": [
                row(vec![
                    cell("tableHeader", json!({"colspan": 2}), "wide"),
                    cell("tableHeader", json!({"colspan": 1, "rowspan": 1}), "plain"),
                ]),
                row(vec![
                    cell("tableCell", json!({"rowspan": 3}), "tall"),
                    cell("tableCell", json!({"colspan": 0}), "zero"),
                    cell("tableCell", json!({"colspan": "2", "rowspan": -2}), "odd"),
                    cell("tableCell", json!({}), "none"),
                ]),
            ]},
            // One cell alone may span at most 1000 columns.
            {"type": "table", "content": [
                row(vec![cell("tableCell", json!({"colspan": 5000}), "huge")]),
            ]},
        ]));
        assert_eq!(
            adf_to_html(&adf).as_deref(),
            Some(concat!(
                "<table><tbody>",
                "<tr><th colspan=\"2\"><p>wide</p></th><th><p>plain</p></th></tr>",
                "<tr><td rowspan=\"3\"><p>tall</p></td><td><p>zero</p></td>",
                "<td><p>odd</p></td><td><p>none</p></td></tr>",
                "</tbody></table>",
                "<table><tbody>",
                "<tr><td colspan=\"1000\"><p>huge</p></td></tr>",
                "</tbody></table>"
            ))
        );
    }

    /// The text of the table without its spans.
    fn flat(rows: &[&[&str]]) -> String {
        let body: String = rows
            .iter()
            .map(|cells| {
                let cells: String = cells
                    .iter()
                    .map(|t| format!("<td><p>{t}</p></td>"))
                    .collect();
                format!("<tr>{cells}</tr>")
            })
            .collect();
        format!("<table><tbody>{body}</tbody></table>")
    }

    #[test]
    fn a_table_wider_than_1000_columns_loses_all_its_spans_but_keeps_its_text() {
        // Small input, large spans: 2 x 600 columns, and a normal merged cell that goes too.
        let adf = table(json!([
            row(vec![
                cell("tableCell", json!({"colspan": 600}), "a"),
                cell("tableCell", json!({"colspan": 600}), "b"),
            ]),
            row(vec![cell(
                "tableCell",
                json!({"colspan": 2, "rowspan": 2}),
                "c"
            )]),
        ]));
        assert_eq!(
            adf_to_html(&adf).as_deref(),
            Some(flat(&[&["a", "b"], &["c"]]).as_str())
        );
    }

    #[test]
    fn rowspans_from_rows_above_count_towards_the_width() {
        // Each row alone is 600 wide; with the cell above spanning down, the second is 1200.
        let adf = table(json!([
            row(vec![cell(
                "tableCell",
                json!({"colspan": 600, "rowspan": 2}),
                "a"
            )]),
            row(vec![cell("tableCell", json!({"colspan": 600}), "b")]),
        ]));
        assert_eq!(
            adf_to_html(&adf).as_deref(),
            Some(flat(&[&["a"], &["b"]]).as_str())
        );
    }

    #[test]
    fn a_wide_cell_over_an_occupied_column_adds_to_the_width_as_the_editor_does() {
        // Row 1: a normal cell, then a 999-column cell spanning two rows. Row 2: one
        // 1000-column cell. The editor adds the still-active 999 to row 2: 1,999 columns.
        let adf = table(json!([
            row(vec![
                cell("tableCell", json!({}), "a"),
                cell("tableCell", json!({"colspan": 999, "rowspan": 2}), "b"),
            ]),
            row(vec![cell("tableCell", json!({"colspan": 1000}), "c")]),
        ]));
        assert_eq!(
            adf_to_html(&adf).as_deref(),
            Some(flat(&[&["a", "b"], &["c"]]).as_str())
        );
    }

    #[test]
    fn staggered_cells_spanning_down_add_up_to_the_width_of_their_row() {
        // Five cells of 799 columns, each spanning to the last row, start one row
        // apart: the fifth row is 5 x 799 = 3,995 columns wide for the editor,
        // although the cells never share a column in a naive layout.
        let wide = |t: &str| cell("tableCell", json!({"colspan": 799, "rowspan": 5}), t);
        let small = |t: &str| cell("tableCell", json!({}), t);
        let adf = table(json!([
            row(vec![wide("a"), small("1")]),
            row(vec![small("2"), wide("b")]),
            row(vec![small("3"), small("4"), wide("c")]),
            row(vec![small("5"), small("6"), small("7"), wide("d")]),
            row(vec![
                small("8"),
                small("9"),
                small("10"),
                small("11"),
                wide("e")
            ]),
        ]));
        let html = adf_to_html(&adf).unwrap();
        assert!(!html.contains("span"), "{html}");
        for text in ["a", "b", "c", "d", "e", "11"] {
            assert!(html.contains(&format!("<p>{text}</p>")), "{text}");
        }
    }

    #[test]
    fn the_width_estimate_equals_the_editors_for_ordinary_merged_cells() {
        // Row 2 has a cell spanning down from row 1 (2 columns) and two own cells: 4 wide.
        let adf = table(json!([
            row(vec![
                cell("tableCell", json!({"colspan": 2, "rowspan": 2}), "a"),
                cell("tableCell", json!({}), "b"),
                cell("tableCell", json!({}), "c"),
            ]),
            row(vec![
                cell("tableCell", json!({}), "d"),
                cell("tableCell", json!({}), "e")
            ]),
        ]));
        let html = adf_to_html(&adf).unwrap();
        assert!(html.contains("colspan=\"2\" rowspan=\"2\""), "{html}");
        // 4 columns exactly at a budget of 4 would pass, 3 would not: the estimate is
        // the editor's, so the limit itself is tested through a table of 1,000 columns.
        let edge = table(json!([
            row(vec![cell(
                "tableCell",
                json!({"colspan": 500, "rowspan": 2}),
                "a"
            )]),
            row(vec![cell("tableCell", json!({"colspan": 500}), "b")]),
        ]));
        assert!(adf_to_html(&edge)
            .unwrap()
            .contains("colspan=\"500\" rowspan=\"2\""));
        let over = table(json!([
            row(vec![cell(
                "tableCell",
                json!({"colspan": 500, "rowspan": 2}),
                "a"
            )]),
            row(vec![cell("tableCell", json!({"colspan": 501}), "b")]),
        ]));
        assert!(!adf_to_html(&over).unwrap().contains("span"));
    }

    #[test]
    fn a_table_covering_more_than_20000_cells_loses_all_its_spans() {
        // Two cells of 100 x 1000 cover 200,000 cells in a 200 column, 2 row table.
        let adf = table(json!([
            row(vec![
                cell("tableCell", json!({"colspan": 100, "rowspan": 1000}), "a"),
                cell("tableCell", json!({"colspan": 100, "rowspan": 1000}), "b"),
            ]),
            row(vec![]),
        ]));
        let html = adf_to_html(&adf).unwrap();
        assert!(!html.contains("span"), "{html}");
        assert!(html.contains("<p>a</p>") && html.contains("<p>b</p>"));
    }

    #[test]
    fn a_table_at_the_limits_keeps_its_spans() {
        // Exactly 1000 columns, and exactly 20,000 covered cells.
        let wide = table(json!([row(vec![
            cell("tableCell", json!({"colspan": 500}), "a"),
            cell("tableCell", json!({"colspan": 500}), "b"),
        ])]));
        let html = adf_to_html(&wide).unwrap();
        assert_eq!(html.matches("colspan=\"500\"").count(), 2, "{html}");
        let area = table(json!([row(vec![cell(
            "tableCell",
            json!({"colspan": 100, "rowspan": 200}),
            "a"
        )])]));
        let html = adf_to_html(&area).unwrap();
        assert!(html.contains("colspan=\"100\" rowspan=\"200\""), "{html}");
        let over = table(json!([row(vec![cell(
            "tableCell",
            json!({"colspan": 100, "rowspan": 201}),
            "a"
        )])]));
        assert!(!adf_to_html(&over).unwrap().contains("span"));
    }

    #[test]
    fn a_table_keeps_or_loses_its_spans_independently_of_tables_inside_it() {
        let inner_ok = table(json!([row(vec![cell(
            "tableCell",
            json!({"colspan": 2}),
            "in"
        )])]));
        let inner = inner_ok["content"][0].clone();
        let adf = table(json!([row(vec![
            json!({"type": "tableCell", "attrs": {"colspan": 700}, "content": [inner]}),
            cell("tableCell", json!({"colspan": 700}), "x"),
        ])]));
        let html = adf_to_html(&adf).unwrap();
        // The outer table is too wide; the small table inside it is fine.
        assert!(html.contains("<td colspan=\"2\"><p>in</p></td>"), "{html}");
        assert!(!html.contains("colspan=\"700\""), "{html}");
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
    fn action_items_become_task_list_markup() {
        let item = |state: &str, t: &str| json!({"type": "taskItem", "attrs": {"state": state, "localId": "a"}, "content": [text(t)]});
        let adf = doc(
            json!([{"type": "taskList", "attrs": {"localId": "l"}, "content": [
                item("TODO", "open <item>"),
                {"type": "taskList", "content": [item("DONE", "nested done")]},
                item("DONE", "done"),
                {"type": "blockTaskItem", "attrs": {"state": "TODO"}, "content": [
                    para("block one"),
                    {"type": "bulletList", "content": [{"type": "listItem", "content": [para("sub")]}]},
                ]},
            ]}]),
        );
        assert_eq!(
            adf_to_html(&adf).as_deref(),
            Some(concat!(
                "<ul data-type=\"taskList\">",
                "<li data-type=\"taskItem\" data-checked=\"false\"><p>open &lt;item&gt;</p>",
                "<ul data-type=\"taskList\"><li data-type=\"taskItem\" data-checked=\"true\"><p>nested done</p></li></ul>",
                "</li>",
                "<li data-type=\"taskItem\" data-checked=\"true\"><p>done</p></li>",
                "<li data-type=\"taskItem\" data-checked=\"false\"><p>block one</p>",
                "<ul><li><p>sub</p></li></ul></li>",
                "</ul>"
            ))
        );
    }

    #[test]
    fn nested_action_items_without_a_preceding_item_stay_at_the_outer_level() {
        let item = |state: &str, t: &str| json!({"type": "taskItem", "attrs": {"state": state}, "content": [text(t)]});
        let adf = doc(json!([
            {"type": "taskList", "content": [
                {"type": "taskList", "content": [item("TODO", "first")]},
                item("DONE", "second"),
            ]},
            {"type": "taskList", "content": []},
        ]));
        assert_eq!(
            adf_to_html(&adf).as_deref(),
            Some(concat!(
                "<ul data-type=\"taskList\">",
                "<li data-type=\"taskItem\" data-checked=\"false\"><p>first</p></li>",
                "<li data-type=\"taskItem\" data-checked=\"true\"><p>second</p></li>",
                "</ul>"
            ))
        );
    }

    #[test]
    fn decisions_stay_ordinary_list_items() {
        let adf = doc(json!([{"type": "decisionList", "content": [
            {"type": "decisionItem", "attrs": {"state": "DECIDED"}, "content": [text("use B")]},
        ]}]));
        assert_eq!(
            adf_to_html(&adf).as_deref(),
            Some("<ul><li>use B</li></ul>")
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
