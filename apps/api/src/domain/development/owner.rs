//! Which issue a key such as `KEY-12` means, for a text written at some time.

use chrono::{DateTime, Utc};
use sqlx::PgConnection;
use uuid::Uuid;

use super::keys::IssueKey;
use crate::common::error::AppError;

/// What is known about one key, seen from one issue.
#[derive(Debug)]
struct Claim {
    /// The issue's Jira key is this key, and that counts.
    external: bool,
    /// Another issue that belongs to the key's project has it as its Jira key.
    claimed: bool,
    /// The issue has this key now.
    holds: bool,
    /// Some issue has this key now.
    taken: bool,
    /// When the key changed hands, oldest first.
    changes: Vec<Change>,
}

/// One row of the history of a key.
#[derive(Debug, Clone, sqlx::FromRow)]
struct Change {
    at: DateTime<Utc>,
    /// The issue that gave the key up, when that is known.
    issue: Option<Uuid>,
    /// The key was given to an issue then, and nobody known had it before.
    assigned: bool,
}

impl Claim {
    fn means(&self, issue: Uuid, written_at: Option<DateTime<Utc>>) -> bool {
        if self.external {
            return true;
        }
        if self.claimed {
            return false;
        }
        let Some(written_at) = written_at else {
            return self.holds && self.changes.is_empty();
        };
        let after = self
            .changes
            .partition_point(|change| change.at < written_at);
        // While nobody has the key, it means the issue that gave it up last.
        let gave_up_last =
            |changes: &[Change]| changes.last().and_then(|change| change.issue) == Some(issue);
        match self.changes.get(after) {
            Some(change) if !change.assigned => change.issue == Some(issue),
            Some(_) => gave_up_last(&self.changes[..after]),
            None => self.holds || (!self.taken && gave_up_last(&self.changes)),
        }
    }
}

/// The keys that can mean one issue.
pub struct Keys {
    issue: Uuid,
    claims: Vec<(IssueKey, Claim)>,
}

impl Keys {
    /// Every key the issue has or had, and its Jira key, as far as a project of the
    /// workspace has the key's project key.
    pub async fn load(
        conn: &mut PgConnection,
        workspace: Uuid,
        issue: Uuid,
    ) -> Result<Self, AppError> {
        let candidates: Vec<String> = sqlx::query_scalar(
            "SELECT p.project_key || '-' || i.issue_number
             FROM issues i JOIN projects p ON p.id = i.project_id WHERE i.id = $2
             UNION
             SELECT external_id FROM issues WHERE id = $2 AND external_id IS NOT NULL
             UNION
             SELECT old_key FROM issue_key_redirects WHERE workspace_id = $1 AND issue_id = $2",
        )
        .bind(workspace)
        .bind(issue)
        .fetch_all(&mut *conn)
        .await?;
        let mut claims: Vec<(IssueKey, Claim)> = Vec::new();
        for key in candidates.iter().filter_map(|text| parse(text)) {
            if claims.iter().any(|(known, _)| *known == key) {
                continue;
            }
            let text = format!("{}-{}", key.project_key, key.number);
            // An issue belongs to the key's project when it is in it now or had one of its
            // keys, and then its Jira key means it wherever it is now. A Jira key of an
            // issue that never belonged there counts only when no issue has, had or claims
            // the key for that project: they could be of different projects to the reader,
            // one of them private. The key before a number is compared whole, because a
            // project key can hold characters that a pattern reads differently.
            let found: Option<(bool, bool, bool, bool)> = sqlx::query_as(
                "WITH named AS (
                     SELECT id, project_key FROM projects
                     WHERE workspace_id = $1 AND upper(project_key) = $4
                 ),
                 -- The issue itself, and the issues of the workspace with this Jira key.
                 candidates AS (
                     SELECT id, project_id, external_id FROM issues WHERE id = $2
                     UNION
                     SELECT i.id, i.project_id, i.external_id
                     FROM projects p
                     JOIN issues i ON i.project_id = p.id AND i.external_id = $3
                     WHERE p.workspace_id = $1
                 ),
                 belonging AS (
                     SELECT c.id, c.external_id FROM candidates c CROSS JOIN named
                     WHERE c.project_id = named.id
                        OR EXISTS(SELECT 1 FROM issue_key_redirects r
                                  WHERE r.issue_id = c.id AND r.workspace_id = $1
                                    AND regexp_replace(r.old_key, '-[0-9]+$', '')
                                        = named.project_key)
                 ),
                 claim AS (
                     SELECT EXISTS(SELECT 1 FROM belonging
                                   WHERE id <> $2 AND external_id = $3) AS claimed
                 )
                 SELECT
                     COALESCE(i.external_id = $3, FALSE)
                         AND (EXISTS(SELECT 1 FROM belonging WHERE id = i.id)
                              OR NOT (
                                  claim.claimed
                                  OR EXISTS(SELECT 1 FROM issues o
                                            WHERE o.project_id = named.id AND o.id <> i.id
                                              AND o.issue_number = $5)
                                  OR EXISTS(SELECT 1 FROM issue_key_redirects r
                                            WHERE r.workspace_id = $1 AND r.old_key = $3
                                              AND r.issue_id IS DISTINCT FROM i.id))),
                     claim.claimed,
                     i.project_id = named.id AND i.issue_number = $5,
                     EXISTS(SELECT 1 FROM issues o
                            WHERE o.project_id = named.id AND o.issue_number = $5)
                 FROM issues i CROSS JOIN named CROSS JOIN claim
                 WHERE i.id = $2",
            )
            .bind(workspace)
            .bind(issue)
            .bind(&text)
            .bind(&key.project_key)
            .bind(key.number)
            .fetch_optional(&mut *conn)
            .await?;
            // No project of the workspace has this project key.
            let Some((external, claimed, holds, taken)) = found else {
                continue;
            };
            let changes = sqlx::query_as(
                "SELECT created_at AS at, issue_id AS issue, reason = 'assigned' AS assigned
                 FROM issue_key_redirects
                 WHERE workspace_id = $1 AND old_key = $2 ORDER BY created_at",
            )
            .bind(workspace)
            .bind(&text)
            .fetch_all(&mut *conn)
            .await?;
            let claim = Claim {
                external,
                claimed,
                holds,
                taken,
                changes,
            };
            claims.push((key, claim));
        }
        Ok(Self { issue, claims })
    }

    /// Whether `key` is the issue's Jira key, which means it whatever the date.
    pub fn is_jira_key(&self, key: &IssueKey) -> bool {
        self.claims
            .iter()
            .any(|(known, claim)| known == key && claim.external)
    }

    pub fn all(&self) -> impl Iterator<Item = &IssueKey> {
        self.claims.iter().map(|(key, _)| key)
    }

    /// The project keys of the keys, each once.
    pub fn project_keys(&self) -> Vec<String> {
        let mut project_keys: Vec<String> = self.all().map(|key| key.project_key.clone()).collect();
        project_keys.sort();
        project_keys.dedup();
        project_keys
    }

    /// Whether `key`, written at `written_at`, means the issue.
    pub fn means(&self, key: &IssueKey, written_at: Option<DateTime<Utc>>) -> bool {
        self.claims
            .iter()
            .any(|(known, claim)| known == key && claim.means(self.issue, written_at))
    }
}

/// A whole text that is one key, with the project key in capitals.
fn parse(text: &str) -> Option<IssueKey> {
    let (project_key, number) = text.rsplit_once('-')?;
    let parsed: i32 = number.parse().ok()?;
    (!project_key.is_empty() && parsed > 0 && parsed.to_string() == number).then(|| IssueKey {
        project_key: project_key.to_uppercase(),
        number: parsed,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    fn day(day: u32) -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 1, day, 0, 0, 0).unwrap()
    }

    fn claim() -> Claim {
        Claim {
            external: false,
            claimed: false,
            holds: true,
            taken: true,
            changes: Vec::new(),
        }
    }

    fn gave_up(on: u32, issue: Uuid) -> Change {
        Change {
            at: day(on),
            issue: Some(issue),
            assigned: false,
        }
    }

    #[test]
    fn a_text_without_a_date_means_only_a_key_that_never_changed_hands() {
        let issue = Uuid::new_v4();
        assert!(claim().means(issue, None));
        let changed = Claim {
            changes: vec![gave_up(1, issue)],
            ..claim()
        };
        assert!(!changed.means(issue, None));
        let not_held = Claim {
            holds: false,
            ..claim()
        };
        assert!(!not_held.means(issue, None));
        let imported = Claim {
            external: true,
            holds: false,
            ..changed
        };
        assert!(imported.means(issue, None));
    }

    #[test]
    fn a_text_means_the_issue_that_had_the_key_when_it_was_written() {
        let (first, second) = (Uuid::new_v4(), Uuid::new_v4());
        // `first` gave the key up on day 10 and `second` got it on day 20.
        let assigned = Change {
            at: day(20),
            issue: None,
            assigned: true,
        };
        let changes = vec![gave_up(10, first), assigned];
        let of_first = Claim {
            holds: false,
            changes: changes.clone(),
            ..claim()
        };
        let of_second = Claim { changes, ..claim() };
        for (written, first_meant, second_meant) in [
            (5, true, false),
            (10, true, false),
            // Nobody has it then: the one that gave it up last.
            (15, true, false),
            (25, false, true),
        ] {
            assert_eq!(of_first.means(first, Some(day(written))), first_meant);
            assert_eq!(of_second.means(second, Some(day(written))), second_meant);
        }
    }

    #[test]
    fn while_nobody_has_a_key_it_means_the_issue_that_gave_it_up_last() {
        let (first, second) = (Uuid::new_v4(), Uuid::new_v4());
        let free = |changes| Claim {
            holds: false,
            taken: false,
            changes,
            ..claim()
        };
        let both = free(vec![gave_up(10, first), gave_up(20, second)]);
        assert!(both.means(second, Some(day(25))));
        assert!(!both.means(first, Some(day(25))));
        // An issue that has been deleted since gave it up last: nobody.
        let deleted = Change {
            at: day(20),
            issue: None,
            assigned: false,
        };
        let gone = free(vec![gave_up(10, first), deleted]);
        assert!(!gone.means(first, Some(day(25))));
        assert!(!gone.means(first, Some(day(15))));
    }

    #[test]
    fn the_jira_key_of_another_issue_of_the_project_means_that_one() {
        let claimed = Claim {
            claimed: true,
            ..claim()
        };
        assert!(!claimed.means(Uuid::new_v4(), Some(day(1))));
        assert!(!claimed.means(Uuid::new_v4(), None));
    }
}
