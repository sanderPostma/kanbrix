//! The branches and pull requests of a repository as they are stored, with the issue keys they
//! name: what the messages of GitHub (`apply`) and the answers to Kanbrix's own questions
//! share.
//!
//! A listing counts as a message of the moment it was asked for. It gives way to every message
//! received after that moment and replaces what older ones said, by the rules in `apply` for
//! late and repeated messages. The push time counts first. Without a difference there, the
//! sequence numbers decide: a listing has the highest one that existed when it was asked for.
//! A branch that a listing holds comes back without a newer push time, as the listing is the
//! later knowledge and a branch made on GitHub's website moves no push time.
//! A pull request of an answer with the stored `updated_at` gives way to a message about pull
//! requests received after the question.

use std::collections::{HashMap, HashSet};

use chrono::{DateTime, TimeDelta, Utc};
use serde::{Deserialize, Serialize};
use sqlx::{types::Json, PgConnection, QueryBuilder};
use uuid::Uuid;

use crate::{
    common::error::AppError,
    domain::development::keys::{links_of, IssueKey, KeyPlace},
};

/// The length of the columns for the name of a branch.
pub(super) const MAX_BRANCH_CHARS: usize = 255;

/// The length of the columns for the author of a commit or pull request.
pub(super) const MAX_AUTHOR_CHARS: usize = 255;

/// The length of the columns for the id of a commit.
const MAX_ID_CHARS: usize = 64;

/// How far a push time may lie after the message was received, as clocks differ. A time further
/// ahead would make every later message of the branch look older.
pub(super) const PUSH_TIME_AHEAD: TimeDelta = TimeDelta::days(1);

/// The most branch names in one statement. A statement binds at most 65,535 values.
const NAMES_PER_STATEMENT: usize = 10_000;

pub(super) const PULL_REQUEST: &str = "pull_request";
pub(super) const BRANCH: &str = "branch";

/// What a review says.
#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum Verdict {
    Approved,
    ChangesRequested,
    Commented,
    Dismissed,
}

/// One review of a pull request.
#[derive(Debug, Clone)]
pub struct Review {
    pub reviewer: String,
    pub verdict: Verdict,
    pub at: DateTime<Utc>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum PullState {
    Open,
    Merged,
    Closed,
}

/// A pull request as GitHub answers it.
#[derive(Debug, Clone)]
pub struct PullRequestState {
    pub number: i64,
    pub title: String,
    /// Read for keys, never stored.
    pub body: String,
    pub state: PullState,
    pub draft: bool,
    pub source_branch: String,
    pub target_branch: String,
    /// Empty for a deleted user.
    pub author: String,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    pub merged_at: Option<DateTime<Utc>>,
    pub head_id: Option<String>,
    pub head_repository_id: Option<i64>,
    /// Counts for a merged pull request only.
    pub merge_commit_id: Option<String>,
    pub reviews: Vec<Review>,
    /// `None` when GitHub did not tell it.
    pub requested: Option<Vec<String>>,
}

/// A branch as GitHub answers it.
#[derive(Debug, Clone)]
pub struct BranchState {
    pub name: String,
    pub commit_id: String,
    pub commit_title: String,
    /// `None` for a date that cannot be read.
    pub commit_at: Option<DateTime<Utc>>,
    pub commit_author: Option<String>,
}

/// The moment a listing of a repository was asked for.
#[derive(Debug, Clone)]
pub struct Snapshot {
    pub workspace: Uuid,
    pub repository: Uuid,
    pub asked_at: DateTime<Utc>,
    /// The highest sequence number of a message at that moment.
    pub sequence: i64,
    /// The repository's `pushed_at`. It must not be read after the listed branches.
    pub pushed_at: Option<DateTime<Utc>>,
}

/// What storing changed.
#[derive(Debug, Default)]
pub struct Stored {
    /// The issue keys that were or are named by what changed.
    pub keys: Vec<IssueKey>,
    pub changed: bool,
}

/// One entry of the column `reviews`.
#[derive(Serialize, Deserialize, Clone, PartialEq)]
pub(super) struct Reviewer {
    name: String,
    verdict: Option<Verdict>,
    requested: bool,
    /// When the review of the verdict was submitted.
    at: Option<DateTime<Utc>>,
}

#[derive(sqlx::FromRow)]
pub(super) struct StoredKey {
    pub(super) project_key: String,
    pub(super) number: i32,
    pub(super) place: String,
}

impl StoredKey {
    pub(super) fn key(&self) -> IssueKey {
        IssueKey {
            project_key: self.project_key.clone(),
            number: self.number,
        }
    }
}

/// The branch or pull request whose keys are written.
pub(super) struct Item<'a> {
    pub(super) workspace: Uuid,
    pub(super) repository: Uuid,
    pub(super) kind: &'static str,
    pub(super) name: &'a str,
}

fn add_review(reviewers: &mut Vec<Reviewer>, review: &Review) {
    let index = match reviewers
        .iter()
        .position(|known| known.name == review.reviewer)
    {
        Some(index) => index,
        None => {
            reviewers.push(Reviewer {
                name: review.reviewer.clone(),
                verdict: None,
                requested: false,
                at: None,
            });
            reviewers.len() - 1
        }
    };
    let known = &mut reviewers[index];
    let newer = known.at.is_none_or(|at| review.at > at);
    let applies = match (review.verdict, known.verdict) {
        (_, None) => true,
        (
            Verdict::Commented,
            Some(Verdict::Approved | Verdict::ChangesRequested | Verdict::Dismissed),
        ) => false,
        (Verdict::Commented, _) => newer,
        // A dismissal counts even when a later comment arrived before it: the review that it
        // dismisses may still arrive.
        (Verdict::Dismissed, Some(Verdict::Commented)) => true,
        (Verdict::Dismissed, _) => known.at.is_none_or(|at| review.at >= at),
        // A decision counts even when a later comment arrived before it.
        (_, Some(Verdict::Commented)) => true,
        _ => newer,
    };
    if applies {
        known.verdict = Some(review.verdict);
        known.at = Some(review.at);
    }
}

/// Makes `requested` the list of people who are asked for a review.
fn set_requested(reviewers: &mut Vec<Reviewer>, requested: &[&str]) {
    for known in reviewers.iter_mut() {
        known.requested = requested.contains(&known.name.as_str());
    }
    for &name in requested {
        if !reviewers.iter().any(|known| known.name == name) {
            reviewers.push(Reviewer {
                name: name.into(),
                verdict: None,
                requested: true,
                at: None,
            });
        }
    }
}

/// The reviewers after a change: `requested` replaces who is asked, when it is given, and each
/// review is added. Sorted by name.
pub(super) fn merge_reviewers(
    before: &[Reviewer],
    requested: Option<&[&str]>,
    reviews: &[Review],
) -> Vec<Reviewer> {
    let mut reviewers = before.to_vec();
    if let Some(requested) = requested {
        set_requested(&mut reviewers, requested);
    }
    for review in reviews {
        add_review(&mut reviewers, review);
    }
    reviewers.retain(|known| known.requested || known.verdict.is_some());
    reviewers.sort_by(|a, b| a.name.cmp(&b.name));
    reviewers
}

/// The keys of all projects of the workspace, archived ones too.
pub(super) async fn project_keys(
    connection: &mut PgConnection,
    workspace: Uuid,
) -> Result<Vec<String>, AppError> {
    let keys: Vec<String> =
        sqlx::query_scalar("SELECT project_key FROM projects WHERE workspace_id = $1")
            .bind(workspace)
            .fetch_all(connection)
            .await?;
    Ok(keys.iter().map(|key| key.to_uppercase()).collect())
}

/// The columns of a pull request.
pub(super) struct PullColumns<'a> {
    pub(super) number: i64,
    pub(super) title: &'a str,
    pub(super) state: &'a str,
    pub(super) draft: bool,
    pub(super) source_branch: &'a str,
    pub(super) target_branch: &'a str,
    pub(super) author: &'a str,
    pub(super) reviews: &'a [Reviewer],
    pub(super) created_at: DateTime<Utc>,
    pub(super) updated_at: DateTime<Utc>,
    pub(super) merged_at: Option<DateTime<Utc>>,
    pub(super) head_id: Option<&'a str>,
    pub(super) head_repository_id: Option<i64>,
    pub(super) merge_commit_id: Option<&'a str>,
}

/// Inserts or replaces a pull request. A head or merge commit that is not given stays.
pub(super) async fn write_pull_request(
    connection: &mut PgConnection,
    repository: Uuid,
    pull: &PullColumns<'_>,
) -> Result<(), AppError> {
    sqlx::query(
        "INSERT INTO github_pull_requests AS stored
             (repository_id, number, title, state, draft, source_branch, target_branch,
              author, reviews, created_at, updated_at, merged_at, head_id,
              head_repository_id, merge_commit_id)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15)
         ON CONFLICT (repository_id, number) DO UPDATE SET
             title = $3, state = $4, draft = $5, source_branch = $6, target_branch = $7,
             author = $8, reviews = $9, created_at = $10, updated_at = $11,
             merged_at = $12, head_id = COALESCE($13, stored.head_id),
             head_repository_id = COALESCE($14, stored.head_repository_id),
             merge_commit_id = COALESCE($15, stored.merge_commit_id)",
    )
    .bind(repository)
    .bind(pull.number)
    .bind(pull.title)
    .bind(pull.state)
    .bind(pull.draft)
    .bind(pull.source_branch)
    .bind(pull.target_branch)
    .bind(pull.author)
    .bind(Json(pull.reviews))
    .bind(pull.created_at)
    .bind(pull.updated_at)
    .bind(pull.merged_at)
    .bind(pull.head_id)
    .bind(pull.head_repository_id)
    .bind(pull.merge_commit_id)
    .execute(connection)
    .await?;
    Ok(())
}

/// What is stored about a branch to tell whether a message is older.
#[derive(sqlx::FromRow, Clone, Copy)]
pub(super) struct StoredBranch {
    pub(super) first_seen_at: DateTime<Utc>,
    pub(super) deleted_at: Option<DateTime<Utc>>,
    pub(super) pushed_at: Option<DateTime<Utc>>,
    pub(super) applied_sequence: i64,
}

impl StoredBranch {
    /// Whether a message was made before the newest one applied. GitHub may deliver late, so
    /// its push time counts first; the sequence number only tells the order of arrival. No two
    /// messages share one: a message that finds its own was received before the listing that
    /// stored it was asked for.
    pub(super) fn is_newer_than(&self, pushed_at: Option<DateTime<Utc>>, sequence: i64) -> bool {
        match (self.pushed_at, pushed_at) {
            (Some(stored), Some(pushed_at)) if stored != pushed_at => stored > pushed_at,
            _ => self.applied_sequence >= sequence,
        }
    }

    /// Whether a message about an existing branch leaves a deleted one deleted. The push time
    /// has to be newer: deleting on GitHub's website may leave it as it was.
    pub(super) fn stays_deleted(&self, pushed_at: Option<DateTime<Utc>>, sequence: i64) -> bool {
        self.deleted_at.is_some()
            && match (self.pushed_at, pushed_at) {
                (Some(stored), Some(pushed_at)) => pushed_at <= stored,
                _ => sequence <= self.applied_sequence,
            }
    }
}

/// A branch that exists, as it is written.
pub(super) struct BranchWrite<'a> {
    pub(super) name: &'a str,
    pub(super) commit_id: Option<&'a str>,
    pub(super) commit_title: Option<&'a str>,
    pub(super) commit_at: Option<DateTime<Utc>>,
    pub(super) commit_author: Option<&'a str>,
    pub(super) first_seen_at: DateTime<Utc>,
    pub(super) sequence: i64,
    /// It was deleted: nothing of the deleted one is kept.
    pub(super) back: bool,
    pub(super) pushed_at: Option<DateTime<Utc>>,
}

/// Inserts or renews a branch. Without a commit id the stored commit stays, unless the branch
/// comes back.
pub(super) async fn write_branch(
    connection: &mut PgConnection,
    repository: Uuid,
    branch: &BranchWrite<'_>,
) -> Result<(), AppError> {
    sqlx::query(
        "INSERT INTO github_branches AS stored
             (repository_id, name, commit_id, commit_title, commit_at, commit_author,
              first_seen_at, applied_sequence, pushed_at)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $10)
         ON CONFLICT (repository_id, name) DO UPDATE SET
             commit_id = CASE WHEN $3 IS NULL AND NOT $9 THEN stored.commit_id ELSE $3 END,
             commit_title = CASE WHEN $3 IS NULL AND NOT $9 THEN stored.commit_title ELSE $4 END,
             commit_at = CASE WHEN $3 IS NULL AND NOT $9 THEN stored.commit_at ELSE $5 END,
             commit_author = CASE WHEN $3 IS NULL AND NOT $9 THEN stored.commit_author ELSE $6 END,
             first_seen_at = $7, deleted_at = NULL,
             applied_sequence = CASE WHEN stored.applied_sequence > $8
                 THEN stored.applied_sequence ELSE $8 END,
             pushed_at = COALESCE($10, stored.pushed_at)",
    )
    .bind(repository)
    .bind(branch.name)
    .bind(branch.commit_id)
    .bind(branch.commit_title)
    .bind(branch.commit_at)
    .bind(branch.commit_author)
    .bind(branch.first_seen_at)
    .bind(branch.sequence)
    .bind(branch.back)
    .bind(branch.pushed_at)
    .execute(connection)
    .await?;
    Ok(())
}

/// Marks a branch deleted, at `at` unless it already is.
pub(super) async fn write_deletion(
    connection: &mut PgConnection,
    repository: Uuid,
    name: &str,
    at: DateTime<Utc>,
    sequence: i64,
    pushed_at: Option<DateTime<Utc>>,
) -> Result<(), AppError> {
    sqlx::query(
        "INSERT INTO github_branches AS stored
             (repository_id, name, first_seen_at, deleted_at, applied_sequence, pushed_at)
         VALUES ($1, $2, $3, $3, $4, $5)
         ON CONFLICT (repository_id, name) DO UPDATE SET
             deleted_at = COALESCE(stored.deleted_at, $3),
             applied_sequence = CASE WHEN stored.applied_sequence > $4
                 THEN stored.applied_sequence ELSE $4 END,
             pushed_at = COALESCE($5, stored.pushed_at)",
    )
    .bind(repository)
    .bind(name)
    .bind(at)
    .bind(sequence)
    .bind(pushed_at)
    .execute(connection)
    .await?;
    Ok(())
}

/// Each key once, in order of its first appearance.
pub(super) fn once(keys: Vec<IssueKey>) -> Vec<IssueKey> {
    let mut seen = HashSet::new();
    keys.into_iter()
        .filter(|key| seen.insert(key.clone()))
        .collect()
}

fn place_name(place: KeyPlace) -> &'static str {
    match place {
        KeyPlace::Branch => "branch",
        KeyPlace::Title => "title",
        KeyPlace::Description => "description",
    }
}

impl Item<'_> {
    pub(super) async fn keys(
        &self,
        connection: &mut PgConnection,
    ) -> Result<Vec<StoredKey>, AppError> {
        Ok(sqlx::query_as(
            "SELECT project_key, number, place FROM github_named_keys
             WHERE repository_id = $1 AND kind = $2 AND item = $3
             ORDER BY project_key, number",
        )
        .bind(self.repository)
        .bind(self.kind)
        .bind(self.name)
        .fetch_all(connection)
        .await?)
    }

    /// Stores a key with its place. `redate` also gives a stored key the date.
    pub(super) async fn name_key(
        &self,
        connection: &mut PgConnection,
        key: &IssueKey,
        place: KeyPlace,
        written_at: DateTime<Utc>,
        redate: bool,
    ) -> Result<(), AppError> {
        sqlx::query(
            "INSERT INTO github_named_keys AS stored
                 (workspace_id, project_key, number, repository_id, kind, item, place, written_at)
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8)
             ON CONFLICT (repository_id, kind, item, project_key, number) DO UPDATE SET
                 place = $7, written_at = CASE WHEN $9 THEN $8 ELSE stored.written_at END",
        )
        .bind(self.workspace)
        .bind(&key.project_key)
        .bind(key.number)
        .bind(self.repository)
        .bind(self.kind)
        .bind(self.name)
        .bind(place_name(place))
        .bind(written_at)
        .bind(redate)
        .execute(connection)
        .await?;
        Ok(())
    }

    /// Moves the date of a stored key forward to `written_at`. False when nothing changed.
    pub(super) async fn date_key(
        &self,
        connection: &mut PgConnection,
        key: &IssueKey,
        written_at: DateTime<Utc>,
    ) -> Result<bool, AppError> {
        let updated = sqlx::query(
            "UPDATE github_named_keys SET written_at = $6
             WHERE repository_id = $1 AND kind = $2 AND item = $3
               AND project_key = $4 AND number = $5 AND written_at < $6",
        )
        .bind(self.repository)
        .bind(self.kind)
        .bind(self.name)
        .bind(&key.project_key)
        .bind(key.number)
        .bind(written_at)
        .execute(connection)
        .await?;
        Ok(updated.rows_affected() > 0)
    }

    pub(super) async fn remove(
        &self,
        connection: &mut PgConnection,
        key: &IssueKey,
    ) -> Result<(), AppError> {
        sqlx::query(
            "DELETE FROM github_named_keys
             WHERE repository_id = $1 AND kind = $2 AND item = $3
               AND project_key = $4 AND number = $5",
        )
        .bind(self.repository)
        .bind(self.kind)
        .bind(self.name)
        .bind(&key.project_key)
        .bind(key.number)
        .execute(connection)
        .await?;
        Ok(())
    }
}

/// Takes the moment of a listing. To be called before GitHub is asked.
pub async fn snapshot_of(
    connection: &mut PgConnection,
    workspace: Uuid,
    repository: Uuid,
    pushed_at: Option<DateTime<Utc>>,
) -> Result<Snapshot, AppError> {
    let asked_at = Utc::now();
    // Received messages, handled or not.
    let received: Option<i64> = sqlx::query_scalar(
        "SELECT MAX(d.sequence) FROM github_deliveries d
         JOIN github_repositories r
           ON r.connection_id = d.connection_id AND r.github_id = d.github_repository_id
         WHERE r.id = $1",
    )
    .bind(repository)
    .fetch_one(&mut *connection)
    .await?;
    // Handled messages are deleted after a while; the branches keep their numbers.
    let applied: Option<i64> = sqlx::query_scalar(
        "SELECT MAX(applied_sequence) FROM github_branches WHERE repository_id = $1",
    )
    .bind(repository)
    .fetch_one(connection)
    .await?;
    Ok(Snapshot {
        workspace,
        repository,
        asked_at,
        sequence: received.max(applied).unwrap_or_default(),
        pushed_at,
    })
}

/// A text without the NUL characters, which the database cannot hold.
pub(super) fn clean(text: &str) -> String {
    text.replace('\0', "")
}

fn author_name(name: &str) -> String {
    clean(name).chars().take(MAX_AUTHOR_CHARS).collect()
}

fn id_that_fits(id: &str) -> Option<&str> {
    Some(id).filter(|id| id.chars().count() <= MAX_ID_CHARS && !id.contains('\0'))
}

/// Whether a branch name can be stored. One that cannot is left out, as `apply` refuses its
/// message.
fn name_fits(name: &str) -> bool {
    name.chars().count() <= MAX_BRANCH_CHARS && !name.contains('\0')
}

/// The columns of a stored pull request.
#[derive(sqlx::FromRow)]
struct StoredPull {
    title: String,
    state: String,
    draft: bool,
    source_branch: String,
    target_branch: String,
    author: String,
    reviews: Json<Vec<Reviewer>>,
    created_at: DateTime<Utc>,
    updated_at: DateTime<Utc>,
    merged_at: Option<DateTime<Utc>>,
    head_id: Option<String>,
    head_repository_id: Option<i64>,
    merge_commit_id: Option<String>,
}

impl StoredPull {
    /// Whether writing `pull` would leave the row as it is.
    fn holds(&self, pull: &PullColumns<'_>) -> bool {
        self.title == pull.title
            && self.state == pull.state
            && self.draft == pull.draft
            && self.source_branch == pull.source_branch
            && self.target_branch == pull.target_branch
            && self.author == pull.author
            && self.reviews.0 == pull.reviews
            && self.created_at == pull.created_at
            && self.updated_at == pull.updated_at
            && self.merged_at == pull.merged_at
            && pull
                .head_id
                .is_none_or(|id| self.head_id.as_deref() == Some(id))
            && pull
                .head_repository_id
                .is_none_or(|id| self.head_repository_id == Some(id))
            && pull
                .merge_commit_id
                .is_none_or(|id| self.merge_commit_id.as_deref() == Some(id))
    }
}

/// Whether a message about a pull request of the repository was received after the question.
async fn told_since(connection: &mut PgConnection, snapshot: &Snapshot) -> Result<bool, AppError> {
    let told: Option<i64> = sqlx::query_scalar(
        "SELECT d.sequence FROM github_deliveries d
         JOIN github_repositories r
           ON r.connection_id = d.connection_id AND r.github_id = d.github_repository_id
         WHERE r.id = $1 AND d.sequence > $2
           AND d.event IN ('pull_request', 'pull_request_review')
         LIMIT 1",
    )
    .bind(snapshot.repository)
    .bind(snapshot.sequence)
    .fetch_optional(connection)
    .await?;
    Ok(told.is_some())
}

/// What storing the pull requests of one page needs to know, read once for all of them.
pub struct PageFacts {
    projects: Vec<String>,
    /// A message about a pull request of the repository was received after the question.
    told_since: bool,
}

/// To be read in the transaction that stores the page, under the lock of the repository's row,
/// so that no message can be received meanwhile.
pub async fn page_facts(
    connection: &mut PgConnection,
    snapshot: &Snapshot,
) -> Result<PageFacts, AppError> {
    Ok(PageFacts {
        told_since: told_since(connection, snapshot).await?,
        projects: project_keys(connection, snapshot.workspace).await?,
    })
}

/// Stores a pull request of an answer. The caller holds the lock of the repository's row. One
/// whose branch names cannot be stored is left out.
pub async fn store_pull_request(
    connection: &mut PgConnection,
    snapshot: &Snapshot,
    facts: &PageFacts,
    pull: &PullRequestState,
) -> Result<Stored, AppError> {
    if !name_fits(&pull.source_branch) || !name_fits(&pull.target_branch) {
        return Ok(Stored::default());
    }
    let stored: Option<StoredPull> = sqlx::query_as(
        "SELECT title, state, draft, source_branch, target_branch, author, reviews, created_at,
                updated_at, merged_at, head_id, head_repository_id, merge_commit_id
         FROM github_pull_requests WHERE repository_id = $1 AND number = $2",
    )
    .bind(snapshot.repository)
    .bind(pull.number)
    .fetch_optional(&mut *connection)
    .await?;
    let state = match pull.state {
        PullState::Open => "open",
        PullState::Merged => "merged",
        PullState::Closed => "closed",
    };
    // As for messages: a merge is final, and a state from before closing can look as new as the
    // closing. An answer never counts as a reopening.
    let mut current = stored.as_ref().is_none_or(|stored| {
        let unmerges = state != "merged" && stored.state == "merged";
        let unclosed =
            state == "open" && stored.state == "closed" && stored.updated_at == pull.updated_at;
        !unmerges && !unclosed && stored.updated_at <= pull.updated_at
    });
    // Times have whole seconds. A message received after the question may tell of a change in
    // the second of the answer, one that the answer does not know. Its description is not
    // stored, so the row alone does not show whether they differ.
    if current
        && stored
            .as_ref()
            .is_some_and(|stored| stored.updated_at == pull.updated_at)
    {
        current = !facts.told_since;
    }

    let requested: Option<Vec<String>> = pull
        .requested
        .as_ref()
        .map(|names| names.iter().map(|name| clean(name)).collect());
    let requested: Option<Vec<&str>> = requested
        .as_ref()
        .map(|names| names.iter().map(String::as_str).collect());
    // The author's own reviews count for nothing.
    let reviews: Vec<Review> = pull
        .reviews
        .iter()
        .filter(|review| !review.reviewer.is_empty() && review.reviewer != pull.author)
        .map(|review| Review {
            reviewer: clean(&review.reviewer),
            ..*review
        })
        .collect();
    let before = stored
        .as_ref()
        .map_or(&[][..], |stored| stored.reviews.0.as_slice());
    let reviewers = merge_reviewers(before, requested.as_deref().filter(|_| current), &reviews);
    let reviewed = reviewers != before;

    let title = clean(&pull.title);
    let author = author_name(&pull.author);
    let columns = PullColumns {
        number: pull.number,
        title: &title,
        state,
        draft: pull.draft,
        source_branch: &pull.source_branch,
        target_branch: &pull.target_branch,
        author: &author,
        reviews: &reviewers,
        created_at: pull.created_at,
        updated_at: pull.updated_at,
        merged_at: pull.merged_at,
        head_id: pull.head_id.as_deref().and_then(id_that_fits),
        head_repository_id: pull.head_repository_id,
        merge_commit_id: pull
            .merged_at
            .and(pull.merge_commit_id.as_deref())
            .and_then(id_that_fits),
    };
    let mut changed = false;
    if current {
        if stored.as_ref().is_none_or(|stored| !stored.holds(&columns)) {
            write_pull_request(connection, snapshot.repository, &columns).await?;
            changed = true;
        }
    } else if reviewed {
        sqlx::query(
            "UPDATE github_pull_requests SET reviews = $3
             WHERE repository_id = $1 AND number = $2",
        )
        .bind(snapshot.repository)
        .bind(pull.number)
        .bind(Json(&reviewers))
        .execute(&mut *connection)
        .await?;
        changed = true;
    }

    let number = pull.number.to_string();
    let item = Item {
        workspace: snapshot.workspace,
        repository: snapshot.repository,
        kind: PULL_REQUEST,
        name: &number,
    };
    let stored_keys = item.keys(connection).await?;
    let mut named: Vec<IssueKey> = stored_keys.iter().map(StoredKey::key).collect();
    if current {
        let projects = &facts.projects;
        let links = links_of(&pull.source_branch, &title, Some(&pull.body), projects);
        // The keys that the former branch or title held have been there since the start.
        let former: Option<HashSet<IssueKey>> = stored.as_ref().map(|stored| {
            links_of(&stored.source_branch, &stored.title, None, projects)
                .into_iter()
                .map(|(key, _)| key)
                .collect()
        });
        let found: HashSet<&IssueKey> = links.iter().map(|(key, _)| key).collect();
        for stored in &stored_keys {
            if !found.contains(&stored.key()) {
                item.remove(connection, &stored.key()).await?;
                changed = true;
            }
        }
        for (key, place) in &links {
            let known = stored_keys.iter().find(|stored| stored.key() == *key);
            if known.is_some_and(|known| known.place == place_name(*place)) {
                continue;
            }
            let written_at = match &former {
                Some(former) if !former.contains(key) => pull.updated_at,
                _ => pull.created_at,
            };
            // A key that is stored keeps its date.
            item.name_key(connection, key, *place, written_at, false)
                .await?;
            named.push(key.clone());
            changed = true;
        }
    }
    Ok(Stored {
        keys: if changed { once(named) } else { Vec::new() },
        changed,
    })
}

/// A stored branch.
#[derive(sqlx::FromRow)]
struct ListedBranch {
    name: String,
    commit_id: Option<String>,
    commit_title: Option<String>,
    commit_at: Option<DateTime<Utc>>,
    commit_author: Option<String>,
    #[sqlx(flatten)]
    order: StoredBranch,
}

/// A stored key of one of the repository's branches.
#[derive(sqlx::FromRow)]
struct BranchKey {
    item: String,
    #[sqlx(flatten)]
    stored: StoredKey,
}

/// What `store_branches` knows of a repository while it writes.
struct Listing<'a> {
    snapshot: &'a Snapshot,
    pushed_at: Option<DateTime<Utc>>,
    projects: Vec<String>,
    keys: HashMap<String, Vec<StoredKey>>,
    stored: Stored,
}

impl Listing<'_> {
    /// Whether a message has made the branch newer than this listing.
    fn is_older_than(&self, branch: &StoredBranch) -> bool {
        // A message received after the listing was asked for has a higher number.
        branch.is_newer_than(self.pushed_at, self.snapshot.sequence + 1)
    }

    /// Stores a branch that the list holds, when it or its keys differ.
    async fn keep(
        &mut self,
        connection: &mut PgConnection,
        branch: &BranchState,
        stored: Option<&ListedBranch>,
    ) -> Result<(), AppError> {
        if stored.is_some_and(|stored| self.is_older_than(&stored.order)) {
            return Ok(());
        }
        let back = stored.is_some_and(|stored| stored.order.deleted_at.is_some());
        let asked_at = self.snapshot.asked_at;
        let committed_at = branch.commit_at.map_or(asked_at, |at| at.min(asked_at));
        // A key's date tells which issue it means, so a branch that comes back is not older
        // than its deletion.
        let first_seen_at = match stored {
            Some(stored) if !back => stored.order.first_seen_at,
            _ => stored
                .and_then(|stored| stored.order.deleted_at)
                .map_or(committed_at, |deleted_at| deleted_at.max(committed_at)),
        };
        let id = id_that_fits(&branch.commit_id);
        let title = clean(&branch.commit_title);
        let author = branch.commit_author.as_deref().map(author_name);
        // GitHub may cut the title in a list, so what is stored of the same commit stays.
        let same =
            stored.filter(|stored| !back && id.is_some() && stored.commit_id.as_deref() == id);
        let title = same
            .and_then(|stored| stored.commit_title.clone())
            .unwrap_or(title);
        let commit_at = same
            .and_then(|stored| stored.commit_at)
            .or(branch.commit_at);
        let author = same
            .and_then(|stored| stored.commit_author.clone())
            .or(author);
        let differs = stored.is_none_or(|stored| {
            back || stored.commit_id.as_deref() != id
                || stored.commit_title.as_deref() != Some(title.as_str())
                || stored.commit_at != commit_at
                || stored.commit_author != author
        });

        let links = links_of(&branch.name, "", None, &self.projects);
        let known = self.keys.get(&branch.name).map_or(&[][..], Vec::as_slice);
        let renamed = links.len() != known.len()
            || links
                .iter()
                .any(|(key, _)| !known.iter().any(|stored| stored.key() == *key));
        if !differs && !renamed {
            return Ok(());
        }
        let write = BranchWrite {
            name: &branch.name,
            commit_id: id,
            commit_title: Some(&title),
            commit_at,
            commit_author: author.as_deref(),
            first_seen_at,
            sequence: self.snapshot.sequence,
            back,
            pushed_at: self.pushed_at,
        };
        write_branch(connection, self.snapshot.repository, &write).await?;
        let item = Item {
            workspace: self.snapshot.workspace,
            repository: self.snapshot.repository,
            kind: BRANCH,
            name: &branch.name,
        };
        for stored in known {
            let key = stored.key();
            if !links.iter().any(|(link, _)| *link == key) {
                item.remove(connection, &key).await?;
            }
            self.stored.keys.push(key);
        }
        for (key, place) in links {
            item.name_key(connection, &key, place, first_seen_at, true)
                .await?;
            self.stored.keys.push(key);
        }
        self.stored.changed = true;
        Ok(())
    }

    /// Marks a branch that the list lacks as deleted.
    async fn delete(
        &mut self,
        connection: &mut PgConnection,
        stored: &ListedBranch,
    ) -> Result<(), AppError> {
        if stored.order.deleted_at.is_some() || self.is_older_than(&stored.order) {
            return Ok(());
        }
        write_deletion(
            connection,
            self.snapshot.repository,
            &stored.name,
            self.snapshot.asked_at,
            self.snapshot.sequence,
            self.pushed_at,
        )
        .await?;
        let known = self.keys.get(&stored.name).into_iter().flatten();
        self.stored.keys.extend(known.map(StoredKey::key));
        self.stored.changed = true;
        Ok(())
    }
}

/// The branches that are as a list says take its moment too, so that no older message changes
/// them. One statement for all of them, or for those of `names`: it leaves alone those that a
/// message made newer.
async fn take_moment(
    connection: &mut PgConnection,
    snapshot: &Snapshot,
    pushed_at: Option<DateTime<Utc>>,
    names: Option<&[&str]>,
) -> Result<(), AppError> {
    let mut update = QueryBuilder::new(
        "UPDATE github_branches SET
             applied_sequence = CASE WHEN applied_sequence > ",
    );
    update
        .push_bind(snapshot.sequence)
        .push(" THEN applied_sequence ELSE ")
        .push_bind(snapshot.sequence)
        .push(" END, pushed_at = COALESCE(")
        .push_bind(pushed_at)
        .push(", pushed_at) WHERE repository_id = ")
        .push_bind(snapshot.repository)
        .push(" AND deleted_at IS NULL AND (pushed_at < ")
        .push_bind(pushed_at)
        .push(" OR ((pushed_at IS NULL OR ")
        .push_bind(pushed_at)
        .push(" IS NULL OR pushed_at = ")
        .push_bind(pushed_at)
        .push(") AND applied_sequence <= ")
        .push_bind(snapshot.sequence)
        .push(")) AND (applied_sequence < ")
        .push_bind(snapshot.sequence)
        .push(" OR pushed_at IS NULL OR pushed_at < ")
        .push_bind(pushed_at)
        .push(")");
    if let Some(names) = names {
        // A list of values, not an array, which the MariaDB bridge does not translate.
        update.push(" AND name IN (");
        let mut list = update.separated(", ");
        for name in names {
            list.push_bind(*name);
        }
        list.push_unseparated(")");
    }
    update.build().execute(connection).await?;
    Ok(())
}

/// Stores a list of the branches of a repository. A `complete` one holds all of them, so a
/// stored branch that it lacks is deleted; else such a branch stays as it is. The caller holds
/// the lock of the repository's row.
pub async fn store_branches(
    connection: &mut PgConnection,
    snapshot: &Snapshot,
    branches: &[BranchState],
    complete: bool,
) -> Result<Stored, AppError> {
    let rows: Vec<ListedBranch> = sqlx::query_as(
        "SELECT name, commit_id, commit_title, commit_at, commit_author, first_seen_at,
                deleted_at, pushed_at, applied_sequence
         FROM github_branches WHERE repository_id = $1 ORDER BY name",
    )
    .bind(snapshot.repository)
    .fetch_all(&mut *connection)
    .await?;
    let named: Vec<BranchKey> = sqlx::query_as(
        "SELECT item, project_key, number, place FROM github_named_keys
         WHERE repository_id = $1 AND kind = $2
         ORDER BY item, project_key, number",
    )
    .bind(snapshot.repository)
    .bind(BRANCH)
    .fetch_all(&mut *connection)
    .await?;
    let mut keys: HashMap<String, Vec<StoredKey>> = HashMap::new();
    for key in named {
        keys.entry(key.item).or_default().push(key.stored);
    }
    let mut listing = Listing {
        snapshot,
        pushed_at: snapshot
            .pushed_at
            .filter(|&time| time - snapshot.asked_at <= PUSH_TIME_AHEAD),
        projects: project_keys(connection, snapshot.workspace).await?,
        keys,
        stored: Stored::default(),
    };
    let known: HashMap<&str, &ListedBranch> = rows
        .iter()
        .map(|branch| (branch.name.as_str(), branch))
        .collect();
    // A list read in pages may hold a branch twice.
    let mut listed = HashSet::new();
    for branch in branches {
        if name_fits(&branch.name) && listed.insert(branch.name.as_str()) {
            let stored = known.get(branch.name.as_str()).copied();
            listing.keep(connection, branch, stored).await?;
        }
    }
    if complete {
        for row in &rows {
            if !listed.contains(row.name.as_str()) {
                listing.delete(connection, row).await?;
            }
        }
        take_moment(connection, snapshot, listing.pushed_at, None).await?;
    } else {
        // Only those that the list holds: it says nothing about the others.
        let names: Vec<&str> = rows
            .iter()
            .filter(|row| row.order.deleted_at.is_none() && listed.contains(row.name.as_str()))
            .map(|row| row.name.as_str())
            .collect();
        for names in names.chunks(NAMES_PER_STATEMENT) {
            take_moment(connection, snapshot, listing.pushed_at, Some(names)).await?;
        }
    }
    let mut stored = listing.stored;
    stored.keys = once(stored.keys);
    Ok(stored)
}
