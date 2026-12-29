//! Finds issue keys such as `KEY-12` in the names and texts of pull requests.

use std::collections::HashSet;

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct IssueKey {
    pub project_key: String,
    pub number: i32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyPlace {
    Branch,
    Title,
    Description,
}

/// Finds `<project key>-<number>` in `text`, in order of appearance, each
/// key once. A project key matches in any letter case, comparing the
/// capital forms of the characters, and is reported as it stands in
/// `project_keys`. No letter or digit may stand before a key. The number is
/// the run of ASCII digits after the dash; it starts at 1 and must fit in
/// an `i32`.
pub fn find_keys(text: &str, project_keys: &[String]) -> Vec<IssueKey> {
    let capitals: Vec<Vec<char>> = project_keys
        .iter()
        .map(|project_key| project_key.chars().flat_map(char::to_uppercase).collect())
        .collect();
    let bytes = text.as_bytes();
    let mut found: Vec<IssueKey> = Vec::new();
    let mut seen: HashSet<IssueKey> = HashSet::new();
    for (start, _) in text.char_indices() {
        if text[..start]
            .chars()
            .next_back()
            .is_some_and(char::is_alphanumeric)
        {
            continue;
        }
        for (project_key, capital) in project_keys.iter().zip(&capitals) {
            let Some(after_key) = match_project_key(text, start, capital) else {
                continue;
            };
            if bytes.get(after_key) != Some(&b'-') {
                continue;
            }
            let digits_start = after_key + 1;
            let digits_end = digits_start
                + bytes[digits_start..]
                    .iter()
                    .take_while(|byte| byte.is_ascii_digit())
                    .count();
            if digits_end == digits_start {
                continue;
            }
            let Ok(number) = text[digits_start..digits_end].parse::<i32>() else {
                continue;
            };
            if number < 1 {
                continue;
            }
            let key = IssueKey {
                project_key: project_key.clone(),
                number,
            };
            if seen.insert(key.clone()) {
                found.push(key);
            }
        }
    }
    found
}

/// Matches the capital form of a project key at `start` in `text`, one
/// character of the text at a time, and returns the byte index after the
/// text that matched. A character whose capital form is longer than the
/// key's leaves no match, so the end is always a character boundary.
fn match_project_key(text: &str, start: usize, capital: &[char]) -> Option<usize> {
    if capital.is_empty() {
        return None;
    }
    let mut matched = 0;
    for (offset, character) in text[start..].char_indices() {
        for upper in character.to_uppercase() {
            if capital.get(matched) != Some(&upper) {
                return None;
            }
            matched += 1;
        }
        let end = start + offset + character.len_utf8();
        if matched == capital.len() {
            return Some(end);
        }
    }
    None
}

/// Keys of the branch, the title and the description, in that order. A key
/// found in several places is listed once, with the first place it is in.
pub fn links_of(
    branch: &str,
    title: &str,
    description: Option<&str>,
    project_keys: &[String],
) -> Vec<(IssueKey, KeyPlace)> {
    let places = [
        (Some(branch), KeyPlace::Branch),
        (Some(title), KeyPlace::Title),
        (description, KeyPlace::Description),
    ];
    let mut links: Vec<(IssueKey, KeyPlace)> = Vec::new();
    let mut seen: HashSet<IssueKey> = HashSet::new();
    for (text, place) in places {
        let Some(text) = text else {
            continue;
        };
        for key in find_keys(text, project_keys) {
            if seen.insert(key.clone()) {
                links.push((key, place));
            }
        }
    }
    links
}

#[cfg(test)]
mod tests {
    use super::*;

    fn keys(list: &[&str]) -> Vec<String> {
        list.iter().map(|key| key.to_string()).collect()
    }

    fn found(text: &str, project_keys: &[&str]) -> Vec<(String, i32)> {
        find_keys(text, &keys(project_keys))
            .into_iter()
            .map(|key| (key.project_key, key.number))
            .collect()
    }

    fn key(project_key: &str, number: i32) -> IssueKey {
        IssueKey {
            project_key: project_key.to_string(),
            number,
        }
    }

    #[test]
    fn finds_keys_by_the_link_rule() {
        type Case<'a> = (&'a str, &'a [&'a str], &'a [(&'a str, i32)]);
        let cases: &[Case] = &[
            ("KEY-12", &["KEY"], &[("KEY", 12)]),
            ("key-12", &["KEY"], &[("KEY", 12)]),
            ("feature/key-12-x", &["KEY"], &[("KEY", 12)]),
            ("KEY-12", &["key"], &[("key", 12)]),
            ("XKEY-12", &["KEY"], &[]),
            ("KEY-123", &["KEY"], &[("KEY", 123)]),
            (
                "feature/KEY-12_x-KEY-13",
                &["KEY"],
                &[("KEY", 12), ("KEY", 13)],
            ),
            ("KEY-12KEY-13", &["KEY"], &[("KEY", 12)]),
            ("KEY-012", &["KEY"], &[("KEY", 12)]),
            ("KEY-0", &["KEY"], &[]),
            ("KEY-2147483647", &["KEY"], &[("KEY", 2147483647)]),
            ("KEY-2147483648", &["KEY"], &[]),
            ("KEY-99999999999999999999999", &["KEY"], &[]),
            ("KEY 12", &["KEY"], &[]),
            ("KEY_12", &["KEY"], &[]),
            ("KEY-", &["KEY"], &[]),
            ("-12", &["KEY"], &[]),
            ("UTF-8 and SHA-256", &["KEY"], &[]),
            ("KEY-12 and KEY-12", &["KEY"], &[("KEY", 12)]),
            ("KEY-13 then KEY-12", &["KEY"], &[("KEY", 13), ("KEY", 12)]),
            ("K2-5 and AK2-5", &["K2"], &[("K2", 5)]),
            (
                "ABCDEFGHIJKLMNOP-7",
                &["ABCDEFGHIJKLMNOP"],
                &[("ABCDEFGHIJKLMNOP", 7)],
            ),
            ("MYKEY-3", &["KEY", "MYKEY"], &[("MYKEY", 3)]),
            (
                "KEY-1 MYKEY-3",
                &["KEY", "MYKEY"],
                &[("KEY", 1), ("MYKEY", 3)],
            ),
            ("ÄB-1", &["ÄB"], &[("ÄB", 1)]),
            ("äb-1", &["ÄB"], &[("ÄB", 1)]),
            ("feature/äb-1-x", &["ÄB"], &[("ÄB", 1)]),
            ("xäb-1", &["ÄB"], &[]),
            ("ßx-1", &["SSX"], &[("SSX", 1)]),
            ("SS-1", &["ß"], &[("ß", 1)]),
            ("éKEY-1", &["KEY"], &[]),
            ("KEY-1é", &["KEY"], &[("KEY", 1)]),
            ("😀KEY-1😀", &["KEY"], &[("KEY", 1)]),
            ("2KEY-1", &["KEY"], &[]),
            ("KEY-1٣", &["KEY"], &[("KEY", 1)]),
            ("KEY-12²", &["KEY"], &[("KEY", 12)]),
            ("KEY-12a", &["KEY"], &[("KEY", 12)]),
            ("-KEY-12", &["KEY"], &[("KEY", 12)]),
            ("", &["KEY"], &[]),
            ("KEY-1", &[], &[]),
        ];
        for (text, project_keys, expected) in cases {
            let expected: Vec<(String, i32)> = expected
                .iter()
                .map(|(project_key, number)| (project_key.to_string(), *number))
                .collect();
            assert_eq!(
                found(text, project_keys),
                expected,
                "text {text:?}, project keys {project_keys:?}"
            );
        }
    }

    #[test]
    fn finds_a_key_after_a_long_multibyte_title() {
        let spaced = format!("{} KEY-1", "é ".repeat(500));
        assert_eq!(found(&spaced, &["KEY"]), vec![("KEY".to_string(), 1)]);
        let emoji = format!("{}KEY-2", "😀".repeat(1000));
        assert_eq!(found(&emoji, &["KEY"]), vec![("KEY".to_string(), 2)]);
    }

    #[test]
    fn links_of_takes_each_key_once_from_the_first_place_it_is_in() {
        assert_eq!(
            links_of("feature/KEY-1", "fix KEY-1", None, &keys(&["KEY"])),
            vec![(key("KEY", 1), KeyPlace::Branch)]
        );
        assert_eq!(
            links_of("main", "fix KEY-2", Some("see KEY-2"), &keys(&["KEY"])),
            vec![(key("KEY", 2), KeyPlace::Title)]
        );
        assert_eq!(
            links_of("main", "title", Some("KEY-9"), &keys(&["KEY"])),
            vec![(key("KEY", 9), KeyPlace::Description)]
        );
        assert_eq!(
            links_of("KEY-1", "title", None, &keys(&["KEY"])),
            vec![(key("KEY", 1), KeyPlace::Branch)]
        );
        assert_eq!(links_of("main", "title", None, &keys(&["KEY"])), vec![]);
        assert_eq!(
            links_of("KEY-1", "title", Some(""), &keys(&["KEY"])),
            vec![(key("KEY", 1), KeyPlace::Branch)]
        );
    }

    #[test]
    fn links_of_lists_branch_then_title_then_description() {
        assert_eq!(
            links_of(
                "KEY-3",
                "KEY-4 and KEY-3",
                Some("KEY-5 KEY-3 KEY-4"),
                &keys(&["KEY"])
            ),
            vec![
                (key("KEY", 3), KeyPlace::Branch),
                (key("KEY", 4), KeyPlace::Title),
                (key("KEY", 5), KeyPlace::Description),
            ]
        );
    }
}
