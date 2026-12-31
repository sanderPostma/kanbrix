//! What GitHub and Kanbrix's own repositories hold about an issue.

mod builds;
pub mod corrections;
pub mod keys;
pub mod local;
mod owner;
pub mod read;

use chrono::{DateTime, Utc};
use serde::Serialize;
use sqlx::PgConnection;
use uuid::Uuid;

use crate::common::error::AppError;
use keys::{IssueKey, KeyPlace};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
enum Source {
    Github,
    Kanbrix,
}

impl Source {
    fn as_str(self) -> &'static str {
        match self {
            Self::Github => "github",
            Self::Kanbrix => "kanbrix",
        }
    }
}

/// Why an item is listed, the strongest reason first.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "lowercase")]
enum Place {
    Branch,
    Title,
    Closes,
    Description,
}

impl From<KeyPlace> for Place {
    fn from(place: KeyPlace) -> Self {
        match place {
            KeyPlace::Branch => Self::Branch,
            KeyPlace::Title => Self::Title,
            KeyPlace::Description => Self::Description,
        }
    }
}

/// The repository of a branch or pull request.
#[derive(Debug, Clone, Serialize)]
struct Origin {
    source: Source,
    repository: String,
    /// GitHub's id of the repository, or the id of the Kanbrix repository.
    repository_ref: String,
    /// The project of a Kanbrix repository.
    project_id: Option<Uuid>,
}

#[derive(Debug, Serialize)]
struct Branch {
    #[serde(flatten)]
    origin: Origin,
    name: String,
    url: Option<String>,
    place: Place,
    last_commit: Option<Commit>,
    /// The newest pull request from this branch, linked or not.
    pull_request: Option<i64>,
    build_state: Option<&'static str>,
    /// The id of the last commit.
    #[serde(skip)]
    commit: Option<String>,
}

#[derive(Debug, Serialize)]
struct Commit {
    title: String,
    at: DateTime<Utc>,
    author: Option<String>,
}

#[derive(Debug, Serialize)]
struct PullRequest {
    #[serde(flatten)]
    origin: Origin,
    /// Kanbrix's own pull request.
    id: Option<Uuid>,
    number: i64,
    title: String,
    state: &'static str,
    source_branch: String,
    target_branch: String,
    url: Option<String>,
    author: Option<String>,
    reviewers: Vec<Reviewer>,
    place: Place,
    updated_at: DateTime<Utc>,
    /// Whether a text of it names a key that means the issue. One that only closes the
    /// issue may not.
    #[serde(skip)]
    names_key: bool,
    build_state: Option<&'static str>,
    #[serde(skip)]
    head_commit: Option<String>,
    /// The commit that the merge made.
    #[serde(skip)]
    merge_commit: Option<String>,
    #[serde(skip)]
    merged_at: Option<DateTime<Utc>>,
    /// GitHub's id of the repository that has the source branch.
    #[serde(skip)]
    head_repository: Option<i64>,
}

#[derive(Debug, Serialize)]
struct Reviewer {
    name: String,
    verdict: String,
}

/// The branches and pull requests of one source.
#[derive(Default)]
struct Found {
    branches: Vec<Branch>,
    pull_requests: Vec<PullRequest>,
}

impl Origin {
    fn is(&self, source: &str, repository_ref: &str) -> bool {
        self.source.as_str() == source && self.repository_ref == repository_ref
    }
}

impl Found {
    /// The listed branch or pull request that a correction means, or `None` when the
    /// issue does not have it. Its title is there only when it names a key of the issue.
    fn listed(
        &self,
        source: &str,
        repository_ref: &str,
        kind: &str,
        item: &str,
    ) -> Option<Option<&str>> {
        if kind == "branch" {
            let branch = self
                .branches
                .iter()
                .find(|branch| branch.origin.is(source, repository_ref) && branch.name == item)?;
            Some(
                branch
                    .last_commit
                    .as_ref()
                    .map(|commit| commit.title.as_str()),
            )
        } else {
            let pull = self.pull_requests.iter().find(|pull| {
                pull.origin.is(source, repository_ref) && pull.number.to_string() == item
            })?;
            Some(pull.names_key.then_some(pull.title.as_str()))
        }
    }
}

/// The state a pull request is shown with.
fn shown_state(state: &str, draft: bool) -> &'static str {
    match state {
        "merged" => "merged",
        "closed" => "closed",
        _ if draft => "draft",
        _ => "open",
    }
}

/// Tells the open windows of every issue that one of the keys can mean, now or for an
/// older text, to read again.
pub async fn notify(
    conn: &mut PgConnection,
    workspace_id: Uuid,
    keys: &[IssueKey],
) -> Result<(), AppError> {
    if keys.is_empty() {
        return Ok(());
    }
    let project_keys: Vec<&str> = keys.iter().map(|key| key.project_key.as_str()).collect();
    let numbers: Vec<i32> = keys.iter().map(|key| key.number).collect();
    sqlx::query(
        "WITH named AS (
             SELECT upper(k.project_key) || '-' || k.number AS key, k.number, p.id AS project_id
             FROM unnest($2::text[], $3::int[]) AS k(project_key, number)
             JOIN projects p
               ON p.workspace_id = $1 AND upper(p.project_key) = upper(k.project_key)
         )
         SELECT pg_notify('kanbrix_development', meant.id::text)
         FROM (
             SELECT i.id FROM issues i JOIN named n
               ON i.project_id = n.project_id AND i.issue_number = n.number
             UNION
             SELECT i.id FROM named n
             JOIN projects p ON p.workspace_id = $1
             JOIN issues i ON i.project_id = p.id AND i.external_id = n.key
             UNION
             SELECT r.issue_id FROM issue_key_redirects r JOIN named n ON r.old_key = n.key
             WHERE r.workspace_id = $1 AND r.issue_id IS NOT NULL
         ) AS meant",
    )
    .bind(workspace_id)
    .bind(project_keys)
    .bind(numbers)
    .execute(conn)
    .await?;
    Ok(())
}
