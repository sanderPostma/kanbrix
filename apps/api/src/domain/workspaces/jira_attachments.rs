//! Reads the attachments of a Jira issue as the preview lists them.

use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{HashMap, HashSet};

/// A file attached to a Jira issue, listed in the import preview so it can be copied.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq, Hash)]
pub struct SourceAttachment {
    pub id: String,
    pub filename: String,
    #[serde(default)]
    pub size: i64,
    pub mime_type: Option<String>,
}

/// The id given to an entry of Jira's list that has no usable one (see
/// `valid_attachment_id`), followed by its position in the list. The colon is
/// not allowed in an id of Jira's, so nothing Jira lists can look like it.
const NO_ID_PREFIX: &str = "missing:";
/// The id given to every entry of an id that is listed with different data,
/// followed by its position: nobody can tell which of them the file is.
const REPEATED_ID_PREFIX: &str = "conflict:";
/// What a file without a name is called in a report.
const NO_NAME: &str = "a file without a name";

/// An id that can safely be put into the download URL.
fn valid_attachment_id(id: &str) -> bool {
    !id.is_empty()
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

/// Reads `fields.attachment`. Every entry is kept so it can be counted and
/// reported: one without a usable id gets the id `missing:<position>`, and when
/// an id is listed with different data each of its entries gets
/// `conflict:<position>`; none of these can be copied. A repeat that equals an
/// earlier entry is the same file and is left out, so no two entries of the
/// result have the same id. One without a filename is kept under a name made from
/// its id.
pub(crate) fn jira_attachments(fields: &Value) -> Vec<SourceAttachment> {
    let mut listed: Vec<(usize, SourceAttachment)> = Vec::new();
    let entries = fields
        .get("attachment")
        .and_then(Value::as_array)
        .into_iter()
        .flatten();
    for (position, item) in entries.enumerate() {
        let id = item
            .get("id")
            .and_then(Value::as_str)
            .filter(|id| valid_attachment_id(id));
        let name = item
            .get("filename")
            .and_then(Value::as_str)
            .filter(|name| !name.is_empty());
        let filename = match (name, id) {
            (Some(name), _) => name.to_owned(),
            (None, Some(id)) => format!("attachment-{id}"),
            (None, None) => NO_NAME.to_owned(),
        };
        let entry = SourceAttachment {
            id: id.map_or_else(|| format!("{NO_ID_PREFIX}{position}"), str::to_owned),
            filename,
            size: item.get("size").and_then(Value::as_i64).unwrap_or(0),
            mime_type: item
                .get("mimeType")
                .and_then(Value::as_str)
                .filter(|m| !m.is_empty())
                .map(str::to_owned),
        };
        listed.push((position, entry));
    }
    // What is left of an id after its equal repeats are gone: more than one entry
    // means that its data differs.
    let mut seen: HashSet<SourceAttachment> = HashSet::new();
    listed.retain(|(_, entry)| seen.insert(entry.clone()));
    let mut entries_of: HashMap<String, usize> = HashMap::new();
    for (_, entry) in &listed {
        *entries_of.entry(entry.id.clone()).or_default() += 1;
    }
    listed
        .into_iter()
        .map(|(position, mut entry)| {
            if entries_of[&entry.id] > 1 {
                entry.id = format!("{REPEATED_ID_PREFIX}{position}");
            }
            entry
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_preview_entry_without_a_filename_is_kept_under_a_name_made_from_its_id() {
        let fields = serde_json::json!({"attachment": [
            {"id": "10", "filename": "a.png", "size": 3, "mimeType": "image/png"},
            {"id": "11", "size": 5},
            {"id": "12", "filename": "", "size": 7},
            {"id": "13", "filename": "b.png"}
        ]});
        let listed = jira_attachments(&fields);
        let seen: Vec<(&str, &str)> = listed
            .iter()
            .map(|f| (f.id.as_str(), f.filename.as_str()))
            .collect();
        assert_eq!(
            seen,
            [
                ("10", "a.png"),
                ("11", "attachment-11"),
                ("12", "attachment-12"),
                ("13", "b.png")
            ]
        );
    }

    #[test]
    fn an_entry_without_an_id_is_kept_under_a_generated_id_with_its_name() {
        let fields = serde_json::json!({"attachment": [
            {"id": "10", "filename": "a.png", "size": 3},
            {"filename": "no-id.png", "size": 4},
            {"id": "", "filename": "empty-id.png"},
            {"id": 7, "filename": "number-id.png"},
            {"size": 9},
            {"id": "13", "filename": "b.png"}
        ]});
        let listed = jira_attachments(&fields);
        let seen: Vec<(&str, &str, i64)> = listed
            .iter()
            .map(|f| (f.id.as_str(), f.filename.as_str(), f.size))
            .collect();
        // The generated id carries the position in Jira's list.
        assert_eq!(
            seen,
            [
                ("10", "a.png", 3),
                ("missing:1", "no-id.png", 4),
                ("missing:2", "empty-id.png", 0),
                ("missing:3", "number-id.png", 0),
                ("missing:4", "a file without a name", 9),
                ("13", "b.png", 0)
            ]
        );
    }

    /// The ids and names `jira_attachments` gives these entries.
    fn ids_and_names(entries: Vec<Value>) -> Vec<(String, String)> {
        jira_attachments(&serde_json::json!({ "attachment": entries }))
            .into_iter()
            .map(|file| (file.id, file.filename))
            .collect()
    }

    fn pairs(expected: &[(&str, &str)]) -> Vec<(String, String)> {
        expected
            .iter()
            .map(|(id, name)| (id.to_string(), name.to_string()))
            .collect()
    }

    #[test]
    fn a_repeated_id_counts_once_when_the_data_is_equal_and_is_refused_whole_when_it_is_not() {
        let seen = ids_and_names(vec![
            serde_json::json!({"id": "10", "filename": "a.png", "size": 3, "mimeType": "image/png"}),
            serde_json::json!({"id": "10", "filename": "a.png", "size": 3, "mimeType": "image/png"}),
            serde_json::json!({"id": "11", "filename": "b.png", "size": 3}),
            serde_json::json!({"id": "11", "filename": "other.png", "size": 3}),
            serde_json::json!({"id": "10", "filename": "a.png", "size": 4, "mimeType": "image/png"}),
            serde_json::json!({"id": "12", "filename": "c.png"}),
            serde_json::json!({"id": "12", "filename": "c.png"}),
        ]);
        assert_eq!(
            seen,
            pairs(&[
                ("conflict:0", "a.png"),
                ("conflict:2", "b.png"),
                ("conflict:3", "other.png"),
                ("conflict:4", "a.png"),
                ("12", "c.png")
            ])
        );
    }

    #[test]
    fn an_unusable_id_counts_as_none_and_no_two_entries_share_an_id() {
        let seen = ids_and_names(vec![
            serde_json::json!({"id": "301", "filename": "a.png"}),
            serde_json::json!({"id": "30\u{0}1", "filename": "nul.png"}),
            serde_json::json!({"id": "missing:3", "filename": "generated.png"}),
            serde_json::json!({"id": "", "filename": "empty.png"}),
            serde_json::json!({"id": "conflict:0", "filename": "repeat.png"}),
            serde_json::json!({"id": "../x"}),
        ]);
        assert_eq!(
            seen,
            pairs(&[
                ("301", "a.png"),
                ("missing:1", "nul.png"),
                ("missing:2", "generated.png"),
                ("missing:3", "empty.png"),
                ("missing:4", "repeat.png"),
                ("missing:5", "a file without a name")
            ])
        );
    }
}
