//! People found in an external source (currently Jira) and their matches to
//! workspace members.

use crate::common::error::AppError;
use serde::{Deserialize, Serialize};
use sqlx::PgPool;
use std::collections::HashMap;
use uuid::Uuid;

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq, Hash)]
pub struct SourcePerson {
    pub account_id: String,
    pub display_name: String,
    #[serde(default)]
    pub email: Option<String>,
}

pub struct Member {
    pub user_id: Uuid,
    pub name: String,
    pub email: String,
}

#[derive(Serialize, Clone, Copy, PartialEq, Eq, Debug)]
#[serde(rename_all = "snake_case")]
pub enum MatchKind {
    Email,
    Name,
    None,
}

#[derive(Serialize, Clone, Debug)]
pub struct PersonMatch {
    #[serde(flatten)]
    pub person: SourcePerson,
    pub matched: MatchKind,
    pub user_id: Option<Uuid>,
    pub member_name: Option<String>,
}

/// Reads a Jira user object. Cloud sends `accountId`; Server / Data Center
/// sends `key` and `name` instead, so those are the fallbacks. The id is only
/// used to list each person once. Returns `None` when none of them is set.
pub(crate) fn jira_person(value: &serde_json::Value) -> Option<SourcePerson> {
    let text = |key: &str| {
        value
            .get(key)
            .and_then(serde_json::Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
    };
    let account_id = text("accountId")
        .or_else(|| text("key"))
        .or_else(|| text("name"))?;
    Some(SourcePerson {
        display_name: text("displayName").unwrap_or_default(),
        email: text("emailAddress"),
        account_id,
    })
}

/// Who a display name belongs to among the members.
enum NameSlot {
    /// Exactly one member has this name: the index of that member.
    Only(usize),
    /// Two or more members have it, so it matches nobody.
    Ambiguous,
}

/// Members looked up by email and by name without a scan: built once per
/// request or batch, then `resolve` is a map lookup for each person.
pub struct MemberIndex<'a> {
    members: &'a [Member],
    /// Trimmed, ASCII-lowercased email to the first member that has it.
    by_email: HashMap<String, usize>,
    /// Trimmed, lowercased name to its member, when it belongs to just one.
    by_name: HashMap<String, NameSlot>,
}

impl<'a> MemberIndex<'a> {
    pub fn new(members: &'a [Member]) -> Self {
        let mut by_email: HashMap<String, usize> = HashMap::with_capacity(members.len());
        let mut by_name: HashMap<String, NameSlot> = HashMap::with_capacity(members.len());
        for (index, member) in members.iter().enumerate() {
            by_email
                .entry(member.email.trim().to_ascii_lowercase())
                .or_insert(index);
            by_name
                .entry(member.name.trim().to_lowercase())
                .and_modify(|slot| *slot = NameSlot::Ambiguous)
                .or_insert(NameSlot::Only(index));
        }
        Self {
            members,
            by_email,
            by_name,
        }
    }

    /// Matches a source person to a member. The email decides when Jira exposes
    /// one; the display name is only used (and only when unique among members)
    /// when the email is absent.
    pub fn resolve(&self, person: &SourcePerson) -> PersonMatch {
        let found = |member: &Member, matched: MatchKind| PersonMatch {
            person: person.clone(),
            matched,
            user_id: Some(member.user_id),
            member_name: Some(member.name.clone()),
        };
        let none = || PersonMatch {
            person: person.clone(),
            matched: MatchKind::None,
            user_id: None,
            member_name: None,
        };

        if let Some(email) = person
            .email
            .as_deref()
            .map(str::trim)
            .filter(|e| !e.is_empty())
        {
            return self
                .by_email
                .get(&email.to_ascii_lowercase())
                .map_or_else(none, |&index| found(&self.members[index], MatchKind::Email));
        }

        let name = person.display_name.trim();
        if name.is_empty() {
            return none();
        }
        match self.by_name.get(&name.to_lowercase()) {
            Some(NameSlot::Only(index)) => found(&self.members[*index], MatchKind::Name),
            _ => none(),
        }
    }
}

/// Matches one source person to a member. Where many people are matched, build
/// a `MemberIndex` once instead.
pub(crate) fn resolve(person: &SourcePerson, members: &[Member]) -> PersonMatch {
    MemberIndex::new(members).resolve(person)
}

/// The italic note that records who a Jira person was when no workspace
/// member matches, e.g. `Originally reported by Jane Doe in Jira`.
pub(crate) fn originally_line(prefix: &str, name: &str) -> String {
    format!(
        "<p><em>{prefix} {} in Jira</em></p>",
        super::jira_adf::escape_html(name)
    )
}

/// Tag names that make a text count as HTML. Keep in step with `isRichText`
/// in `apps/web/src/lib/richText.ts`; a test compares both lists.
pub(crate) const RICH_TEXT_TAGS: [&str; 26] = [
    "div",
    "p",
    "h1",
    "h2",
    "h3",
    "h4",
    "h5",
    "h6",
    "ul",
    "ol",
    "blockquote",
    "pre",
    "table",
    "hr",
    "br",
    "a",
    "img",
    "video",
    "strong",
    "b",
    "em",
    "i",
    "u",
    "s",
    "mark",
    "code",
];

/// Whitespace as the web app's `trimStart` and `\s` see it.
fn is_js_whitespace(c: char) -> bool {
    matches!(
        c,
        '\t' | '\n' | '\u{b}' | '\u{c}' | '\r' | ' ' | '\u{a0}' | '\u{1680}' | '\u{2000}'
            ..='\u{200a}'
                | '\u{2028}'
                | '\u{2029}'
                | '\u{202f}'
                | '\u{205f}'
                | '\u{3000}'
                | '\u{feff}'
    )
}

/// Whether the web app treats a text as HTML (the same rule as `isRichText`):
/// after leading whitespace it starts with one of the tags, followed by
/// whitespace, `>` or `/>`.
pub(crate) fn is_rich_text(value: &str) -> bool {
    let Some(rest) = value.trim_start_matches(is_js_whitespace).strip_prefix('<') else {
        return false;
    };
    let name_len = rest
        .find(|c: char| !c.is_ascii_alphanumeric())
        .unwrap_or(rest.len());
    let (name, after) = rest.split_at(name_len);
    if !RICH_TEXT_TAGS.iter().any(|t| t.eq_ignore_ascii_case(name)) {
        return false;
    }
    let mut chars = after.chars();
    match chars.next() {
        Some('>') => true,
        Some('/') => chars.next() == Some('>'),
        Some(c) => is_js_whitespace(c),
        None => false,
    }
}

/// Escapes a name for a line of Markdown: every ASCII punctuation character
/// is backslash-escaped and whitespace (also line breaks) becomes one space.
fn escape_markdown(name: &str) -> String {
    let mut out = String::with_capacity(name.len());
    for word in name.split_whitespace() {
        if !out.is_empty() {
            out.push(' ');
        }
        for c in word.chars() {
            if c.is_ascii_punctuation() {
                out.push('\\');
            }
            out.push(c);
        }
    }
    out
}

/// The description with the note for an unmatched reporter in front. An empty
/// or HTML description gets the HTML line; a plain or wiki text is source text
/// the app shows as Markdown with HTML skipped, so it gets a Markdown line and
/// stays plain.
pub(crate) fn with_reporter_note(prefix: &str, name: &str, description: Option<&str>) -> String {
    let description = description.unwrap_or("");
    if description.trim().is_empty() {
        originally_line(prefix, name)
    } else if is_rich_text(description) {
        format!("{}{description}", originally_line(prefix, name))
    } else {
        format!(
            "*{prefix} {} in Jira*\n\n{description}",
            escape_markdown(name)
        )
    }
}

/// Members of a workspace with their user id, display name and email.
pub(crate) async fn workspace_members(pool: &PgPool, ws: Uuid) -> Result<Vec<Member>, AppError> {
    let rows: Vec<(Uuid, String, String)> = sqlx::query_as(
        r#"
        SELECT u.id, u.name, u.email
        FROM workspace_members wm
        JOIN users u ON u.id = wm.user_id
        WHERE wm.workspace_id = $1
        ORDER BY u.name ASC, u.id ASC
        "#,
    )
    .bind(ws)
    .fetch_all(pool)
    .await?;
    Ok(rows
        .into_iter()
        .map(|(user_id, name, email)| Member {
            user_id,
            name,
            email,
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn member(name: &str, email: &str) -> Member {
        Member {
            user_id: Uuid::new_v4(),
            name: name.into(),
            email: email.into(),
        }
    }

    fn person(name: &str, email: Option<&str>) -> SourcePerson {
        SourcePerson {
            account_id: "acc-1".into(),
            display_name: name.into(),
            email: email.map(str::to_string),
        }
    }

    #[test]
    fn matches_by_email_case_insensitively() {
        let members = [member("Someone Else", "Jane@Example.test")];
        let m = resolve(&person("Jane Doe", Some("jane@EXAMPLE.test")), &members);
        assert_eq!(m.matched, MatchKind::Email);
        assert_eq!(m.user_id, Some(members[0].user_id));
        assert_eq!(m.member_name.as_deref(), Some("Someone Else"));
    }

    #[test]
    fn matches_by_unique_display_name_when_email_hidden() {
        let members = [
            member("jane doe", "jane@example.test"),
            member("John Roe", "john@example.test"),
        ];
        let m = resolve(&person("Jane Doe", None), &members);
        assert_eq!(m.matched, MatchKind::Name);
        assert_eq!(m.user_id, Some(members[0].user_id));
    }

    #[test]
    fn ambiguous_display_name_does_not_match() {
        let members = [
            member("Jane Doe", "jane1@example.test"),
            member("Jane Doe", "jane2@example.test"),
        ];
        let m = resolve(&person("Jane Doe", None), &members);
        assert_eq!(m.matched, MatchKind::None);
        assert_eq!(m.user_id, None);
        assert_eq!(m.member_name, None);
    }

    #[test]
    fn email_present_but_unknown_does_not_fall_back_to_name() {
        let members = [member("Jane Doe", "jane@example.test")];
        let m = resolve(&person("Jane Doe", Some("other@example.test")), &members);
        assert_eq!(m.matched, MatchKind::None);
        assert_eq!(m.user_id, None);
    }

    /// The rule written as a scan of every member, to compare `MemberIndex` with.
    fn resolve_linear(person: &SourcePerson, members: &[Member]) -> PersonMatch {
        let found = |member: &Member, matched: MatchKind| PersonMatch {
            person: person.clone(),
            matched,
            user_id: Some(member.user_id),
            member_name: Some(member.name.clone()),
        };
        let none = || PersonMatch {
            person: person.clone(),
            matched: MatchKind::None,
            user_id: None,
            member_name: None,
        };

        if let Some(email) = person
            .email
            .as_deref()
            .map(str::trim)
            .filter(|e| !e.is_empty())
        {
            return members
                .iter()
                .find(|m| m.email.trim().eq_ignore_ascii_case(email))
                .map_or_else(none, |m| found(m, MatchKind::Email));
        }

        let name = person.display_name.trim();
        if name.is_empty() {
            return none();
        }
        let mut named = members
            .iter()
            .filter(|m| m.name.trim().to_lowercase() == name.to_lowercase());
        match (named.next(), named.next()) {
            (Some(only), None) => found(only, MatchKind::Name),
            _ => none(),
        }
    }

    /// A small deterministic generator, so a failing case can be rerun.
    struct Lcg(u64);

    impl Lcg {
        fn next(&mut self, below: usize) -> usize {
            self.0 = self
                .0
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            ((self.0 >> 33) as usize) % below
        }
    }

    const NAMES: [&str; 12] = [
        "Jane Doe",
        "jane doe",
        "JANE DOE",
        "  Jane Doe ",
        "John Roe",
        "\u{c9}lodie M\u{fc}ller",
        "\u{e9}lodie m\u{fc}ller",
        "\u{c9}LODIE M\u{dc}LLER",
        "\u{130}pek",
        "\u{3a3}igma",
        "",
        "   ",
    ];

    const EMAILS: [&str; 10] = [
        "jane@example.test",
        "Jane@Example.TEST",
        " jane@example.test ",
        "john@example.test",
        "JOHN@EXAMPLE.TEST",
        "elodie@example.test",
        "\u{c9}lodie@example.test",
        "\u{e9}lodie@example.test",
        "",
        "  ",
    ];

    #[test]
    fn member_index_answers_exactly_as_the_linear_scan() {
        let mut rng = Lcg(0x5eed);
        for case in 0..20_000 {
            let members: Vec<Member> = (0..rng.next(9))
                .map(|_| member(NAMES[rng.next(NAMES.len())], EMAILS[rng.next(EMAILS.len())]))
                .collect();
            let index = MemberIndex::new(&members);
            for _ in 0..4 {
                let email = match rng.next(3) {
                    0 => None,
                    _ => Some(EMAILS[rng.next(EMAILS.len())]),
                };
                let who = person(NAMES[rng.next(NAMES.len())], email);
                let old = resolve_linear(&who, &members);
                let new = index.resolve(&who);
                assert_eq!(
                    (&new.person, new.matched, new.user_id, &new.member_name),
                    (&old.person, old.matched, old.user_id, &old.member_name),
                    "case {case}: {who:?} against {:?}",
                    members
                        .iter()
                        .map(|m| (&m.name, &m.email))
                        .collect::<Vec<_>>()
                );
                let wrapped = resolve(&who, &members);
                assert_eq!(
                    (wrapped.matched, wrapped.user_id),
                    (old.matched, old.user_id)
                );
            }
        }
    }

    #[test]
    fn member_index_with_no_members_matches_nobody() {
        let index = MemberIndex::new(&[]);
        for who in [
            person("Jane Doe", None),
            person("Jane Doe", Some("jane@example.test")),
        ] {
            let found = index.resolve(&who);
            assert_eq!(found.matched, MatchKind::None);
            assert_eq!((found.user_id, found.member_name), (None, None));
        }
    }

    #[test]
    fn the_first_member_wins_for_a_duplicate_email_and_a_shared_name_never_matches() {
        let members = [
            member("Jane Doe", "Jane@Example.test"),
            member("Jane Doe", "jane@example.test"),
            member("\u{c9}lodie", "a@example.test"),
            member("\u{e9}LODIE", "b@example.test"),
            member("Zoe", "zoe@example.test"),
        ];
        let index = MemberIndex::new(&members);
        let by_email = index.resolve(&person("Other", Some(" JANE@example.TEST ")));
        assert_eq!(by_email.user_id, Some(members[0].user_id));
        assert_eq!(
            index.resolve(&person("jane doe", None)).matched,
            MatchKind::None
        );
        assert_eq!(
            index.resolve(&person("\u{c9}LODIE", None)).matched,
            MatchKind::None
        );
        let zoe = index.resolve(&person("ZOE", None));
        assert_eq!(
            (zoe.matched, zoe.user_id),
            (MatchKind::Name, Some(members[4].user_id))
        );
    }

    #[test]
    fn originally_line_escapes_the_name() {
        assert_eq!(
            originally_line("Originally reported by", "Jane Doe"),
            "<p><em>Originally reported by Jane Doe in Jira</em></p>"
        );
        assert_eq!(
            originally_line("Originally by", "<b>J & \"D\"</b>"),
            "<p><em>Originally by &lt;b&gt;J &amp; &quot;D&quot;&lt;/b&gt; in Jira</em></p>"
        );
    }

    #[test]
    fn rich_text_rule_matches_the_web_app() {
        for tag in RICH_TEXT_TAGS {
            assert!(is_rich_text(&format!("<{tag}>x")), "<{tag}>");
            assert!(is_rich_text(&format!("<{}>x", tag.to_uppercase())));
            assert!(is_rich_text(&format!("<{tag} class=\"c\">x")));
            assert!(is_rich_text(&format!("<{tag}/>x")));
            assert!(is_rich_text(&format!("<{tag}\nid=\"x\">")));
            assert!(!is_rich_text(&format!("<{tag}x>text")), "<{tag}x>");
            assert!(!is_rich_text(&format!("<{tag}")));
        }
        assert!(is_rich_text("  \n\t<p>Hello</p>"));
        assert!(is_rich_text("\u{a0}<p>Hello</p>"));
        assert!(!is_rich_text("# Markdown heading"));
        assert!(!is_rich_text("Plain text <not-a-tag>"));
        assert!(!is_rich_text("Text <p>later</p>"));
        assert!(!is_rich_text("<span>x</span>"));
        assert!(!is_rich_text("</p>"));
        assert!(!is_rich_text(""));
    }

    #[test]
    fn rich_text_tag_list_is_the_one_of_the_web_app() {
        let web = include_str!("../../../../web/src/lib/richText.ts");
        let start = web.find("^<(").expect("isRichText pattern") + 3;
        let end = web[start..].find(")(").expect("end of tag list") + start;
        let listed: Vec<&str> = web[start..end].split('|').collect();
        let mut expected: Vec<String> = Vec::new();
        for tag in &listed {
            if *tag == "h[1-6]" {
                expected.extend((1..=6).map(|n| format!("h{n}")));
            } else {
                expected.push((*tag).to_string());
            }
        }
        let mut ours: Vec<String> = RICH_TEXT_TAGS.iter().map(|t| (*t).to_string()).collect();
        ours.sort();
        expected.sort();
        assert_eq!(ours, expected);
    }

    #[test]
    fn note_is_html_for_empty_and_html_descriptions() {
        let html = "<p><em>Originally reported by Jane Doe in Jira</em></p>";
        let note = |d| with_reporter_note("Originally reported by", "Jane Doe", d);
        assert_eq!(note(None), html);
        assert_eq!(note(Some("")), html);
        assert_eq!(note(Some(" \n ")), html);
        assert_eq!(note(Some("<p>Body</p>")), format!("{html}<p>Body</p>"));
        assert_eq!(
            note(Some(" <ul><li>x</li></ul>")),
            format!("{html} <ul><li>x</li></ul>")
        );
    }

    #[test]
    fn note_is_escaped_markdown_for_plain_descriptions() {
        let note = |name, d| with_reporter_note("Originally reported by", name, Some(d));
        assert_eq!(
            note("Jane Doe", "Example: <img src=\"https://example.test/pixel\">\nTwo"),
            "*Originally reported by Jane Doe in Jira*\n\nExample: <img src=\"https://example.test/pixel\">\nTwo"
        );
        assert_eq!(
            note("*A_b* [c] <d>", "text"),
            "*Originally reported by \\*A\\_b\\* \\[c\\] \\<d\\> in Jira*\n\ntext"
        );
        assert_eq!(
            note("`x` &amp; \\ ![i](u)", "text"),
            "*Originally reported by \\`x\\` \\&amp\\; \\\\ \\!\\[i\\]\\(u\\) in Jira*\n\ntext"
        );
        // A name cannot end the note line or start a block.
        assert_eq!(
            note("Jane\n\n# Doe", "text"),
            "*Originally reported by Jane \\# Doe in Jira*\n\ntext"
        );
    }

    #[test]
    fn jira_person_reads_cloud_user_json() {
        let p = jira_person(&json!({
            "accountId": "5b10ac8d",
            "displayName": "Jane Doe",
            "emailAddress": "jane@example.test",
            "active": true
        }))
        .unwrap();
        assert_eq!(p.account_id, "5b10ac8d");
        assert_eq!(p.display_name, "Jane Doe");
        assert_eq!(p.email.as_deref(), Some("jane@example.test"));

        let hidden = jira_person(&json!({"accountId": "x", "displayName": "John Roe"})).unwrap();
        assert_eq!(hidden.email, None);
        assert!(jira_person(&json!({"displayName": "No Id"})).is_none());
        assert!(jira_person(&serde_json::Value::Null).is_none());
    }

    #[test]
    fn jira_person_falls_back_to_key_then_name_for_server_users() {
        let by_key = jira_person(&json!({
            "key": "jdoe-key", "name": "jdoe", "displayName": "Jane Doe"
        }))
        .unwrap();
        assert_eq!(by_key.account_id, "jdoe-key");
        assert_eq!(by_key.display_name, "Jane Doe");

        let by_name = jira_person(&json!({"name": "jdoe", "displayName": "Jane Doe"})).unwrap();
        assert_eq!(by_name.account_id, "jdoe");

        let cloud_first = jira_person(&json!({
            "accountId": "acc", "key": "k", "name": "n"
        }))
        .unwrap();
        assert_eq!(cloud_first.account_id, "acc");

        assert!(jira_person(&json!({"displayName": "No Id", "key": " ", "name": ""})).is_none());
    }
}
