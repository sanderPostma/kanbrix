//! People found in an external source (currently Jira) and their matches to
//! workspace members.

use crate::common::error::AppError;
use serde::{Deserialize, Serialize};
use sqlx::PgPool;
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

/// Matches a source person to a member. The email decides when Jira exposes
/// one; the display name is only used (and only when unique among members)
/// when the email is absent.
pub(crate) fn resolve(person: &SourcePerson, members: &[Member]) -> PersonMatch {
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
