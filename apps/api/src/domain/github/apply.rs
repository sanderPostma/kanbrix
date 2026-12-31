//! What a message of GitHub says about the branches and pull requests of a repository, and the
//! issue keys they name.
//!
//! GitHub promises no order and may send a message again. A branch does not take a message with
//! an older `pushed_at`; without a difference there, the one received last counts. A deleted
//! branch comes back only by a message with a newer `pushed_at`, or, without one on either side,
//! by one received later. A `pushed_at` more than a day after the message was received counts as
//! none. A pull request takes a message only when it is not older by GitHub's `updated_at`, a
//! merge is final, and a closed one opens again at the same time only by being reopened. A review
//! counts by its own `submitted_at`.

use std::collections::HashSet;

use chrono::{DateTime, TimeDelta, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sqlx::{types::Json, PgConnection};
use uuid::Uuid;

use crate::{
    common::error::AppError,
    domain::development::keys::{links_of, IssueKey, KeyPlace},
};

/// The length of the columns for the name of a branch.
const MAX_BRANCH_CHARS: usize = 255;

/// The length of the column for the author of a commit.
const MAX_AUTHOR_CHARS: usize = 255;

/// How far a push time may lie after the message was received, as clocks differ. A time further
/// ahead would make every later message of the branch look older.
const PUSH_TIME_AHEAD: TimeDelta = TimeDelta::days(1);

const PULL_REQUEST: &str = "pull_request";
const BRANCH: &str = "branch";

/// A stored message of a ticked repository.
pub struct Delivery {
    pub workspace: Uuid,
    /// The id of the repository's row. The caller holds its lock.
    pub repository: Uuid,
    pub sequence: i64,
    pub event: String,
    pub payload: Value,
    pub received_at: DateTime<Utc>,
}

#[derive(Serialize, Deserialize, Clone, Copy, PartialEq)]
#[serde(rename_all = "snake_case")]
enum Verdict {
    Approved,
    ChangesRequested,
    Commented,
    Dismissed,
}

/// One entry of the column `reviews`.
#[derive(Serialize, Deserialize, Clone, PartialEq)]
struct Reviewer {
    name: String,
    verdict: Option<Verdict>,
    requested: bool,
    /// When the review of the verdict was submitted.
    at: Option<DateTime<Utc>>,
}

/// The `pull_request` object of a message.
struct PullRequest<'a> {
    number: i64,
    title: &'a str,
    state: &'static str,
    draft: bool,
    source_branch: &'a str,
    target_branch: &'a str,
    author: &'a str,
    /// `None` when the message leaves the description out, which is not an empty one.
    body: Option<&'a str>,
    created_at: DateTime<Utc>,
    updated_at: DateTime<Utc>,
    merged_at: Option<DateTime<Utc>>,
    head_id: Option<&'a str>,
    /// `None` also when the repository of the source branch is gone.
    head_repository_id: Option<i64>,
    /// GitHub names a commit of a trial merge while the pull request is open.
    merge_commit_id: Option<&'a str>,
    requested: Option<Vec<&'a str>>,
}

struct Review<'a> {
    reviewer: &'a str,
    verdict: Verdict,
    at: DateTime<Utc>,
}

#[derive(sqlx::FromRow)]
struct StoredKey {
    project_key: String,
    number: i32,
    place: String,
}

impl StoredKey {
    fn key(&self) -> IssueKey {
        IssueKey {
            project_key: self.project_key.clone(),
            number: self.number,
        }
    }
}

/// The branch or pull request whose keys are written.
struct Item<'a> {
    delivery: &'a Delivery,
    kind: &'static str,
    name: &'a str,
}

/// Stores what the message says, and returns the issue keys that were or are named by the
/// branch or pull request it changed. A message that changes nothing gives none.
pub async fn apply(
    connection: &mut PgConnection,
    delivery: &Delivery,
) -> Result<Vec<IssueKey>, AppError> {
    let payload = &delivery.payload;
    match delivery.event.as_str() {
        "pull_request" => apply_pull_request(connection, delivery, None).await,
        "pull_request_review" => {
            let review = review_of(payload)?;
            apply_pull_request(connection, delivery, review).await
        }
        "push" => {
            let Some(name) = text(payload, "ref")?.strip_prefix("refs/heads/") else {
                return Ok(Vec::new());
            };
            let deleted = payload["deleted"] == true
                || payload["after"]
                    .as_str()
                    .is_some_and(|id| !id.is_empty() && id.bytes().all(|digit| digit == b'0'));
            if deleted {
                delete_branch(connection, delivery, name).await
            } else {
                store_branch(connection, delivery, name, commit_of(payload)?).await
            }
        }
        "create" | "delete" if payload["ref_type"] == BRANCH => {
            let name = text(payload, "ref")?;
            if delivery.event == "create" {
                store_branch(connection, delivery, name, None).await
            } else {
                delete_branch(connection, delivery, name).await
            }
        }
        _ => Ok(Vec::new()),
    }
}

fn field<'a>(payload: &'a Value, path: &str) -> &'a Value {
    path.split('.').fold(payload, |value, name| &value[name])
}

/// The errors name the field only: they are stored and logged.
fn missing(path: &str) -> AppError {
    AppError::BadRequest(format!("missing field {path}"))
}

fn invalid(path: &str) -> AppError {
    AppError::BadRequest(format!("invalid field {path}"))
}

fn text<'a>(payload: &'a Value, path: &'static str) -> Result<&'a str, AppError> {
    field(payload, path).as_str().ok_or_else(|| missing(path))
}

fn time(payload: &Value, path: &'static str) -> Result<DateTime<Utc>, AppError> {
    DateTime::parse_from_rfc3339(text(payload, path)?)
        .map(|time| time.with_timezone(&Utc))
        .map_err(|_| invalid(path))
}

fn branch_name<'a>(name: &'a str, path: &str) -> Result<&'a str, AppError> {
    if name.chars().count() > MAX_BRANCH_CHARS {
        Err(AppError::BadRequest(format!("too long field {path}")))
    } else {
        Ok(name)
    }
}

fn pull_request_of(payload: &Value) -> Result<PullRequest<'_>, AppError> {
    let pull = &payload["pull_request"];
    let merged_at = if pull["merged_at"].is_null() {
        None
    } else {
        Some(time(payload, "pull_request.merged_at")?)
    };
    let state = match (merged_at, text(payload, "pull_request.state")?) {
        (Some(_), _) => "merged",
        (None, "open") => "open",
        (None, "closed") => "closed",
        _ => return Err(invalid("pull_request.state")),
    };
    let source = text(payload, "pull_request.head.ref")?;
    let target = text(payload, "pull_request.base.ref")?;
    Ok(PullRequest {
        number: pull["number"]
            .as_i64()
            .ok_or_else(|| missing("pull_request.number"))?,
        title: text(payload, "pull_request.title")?,
        state,
        draft: pull["draft"] == true,
        source_branch: branch_name(source, "pull_request.head.ref")?,
        target_branch: branch_name(target, "pull_request.base.ref")?,
        author: pull["user"]["login"].as_str().unwrap_or_default(),
        body: pull
            .get("body")
            .map(|body| body.as_str().unwrap_or_default()),
        created_at: time(payload, "pull_request.created_at")?,
        updated_at: time(payload, "pull_request.updated_at")?,
        merged_at,
        head_id: pull["head"]["sha"].as_str(),
        head_repository_id: pull["head"]["repo"]["id"].as_i64(),
        merge_commit_id: merged_at.and(pull["merge_commit_sha"].as_str()),
        // Teams are listed apart, in `requested_teams`.
        requested: pull["requested_reviewers"].as_array().map(|users| {
            users
                .iter()
                .filter_map(|user| user["login"].as_str())
                .collect()
        }),
    })
}

/// The review of a message, unless it counts for nothing: a pending one, one of a deleted user
/// and one by the author of the pull request.
fn review_of(payload: &Value) -> Result<Option<Review<'_>>, AppError> {
    let state = text(payload, "review.state")?;
    let verdict = match state.to_ascii_lowercase().as_str() {
        "approved" => Verdict::Approved,
        "changes_requested" => Verdict::ChangesRequested,
        "commented" => Verdict::Commented,
        "dismissed" => Verdict::Dismissed,
        "pending" => return Ok(None),
        _ => return Err(invalid("review.state")),
    };
    let author = payload["pull_request"]["user"]["login"].as_str();
    let Some(reviewer) = payload["review"]["user"]["login"]
        .as_str()
        .filter(|&reviewer| Some(reviewer) != author)
    else {
        return Ok(None);
    };
    Ok(Some(Review {
        reviewer,
        verdict,
        at: time(payload, "review.submitted_at")?,
    }))
}

fn add_review(reviewers: &mut Vec<Reviewer>, review: &Review<'_>) {
    let index = match reviewers
        .iter()
        .position(|known| known.name == review.reviewer)
    {
        Some(index) => index,
        None => {
            reviewers.push(Reviewer {
                name: review.reviewer.into(),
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

/// The keys of all projects of the workspace, archived ones too.
async fn project_keys(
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

async fn apply_pull_request(
    connection: &mut PgConnection,
    delivery: &Delivery,
    review: Option<Review<'_>>,
) -> Result<Vec<IssueKey>, AppError> {
    let pull = pull_request_of(&delivery.payload)?;
    let stored: Option<(DateTime<Utc>, String, Json<Vec<Reviewer>>)> = sqlx::query_as(
        "SELECT updated_at, state, reviews FROM github_pull_requests
         WHERE repository_id = $1 AND number = $2",
    )
    .bind(delivery.repository)
    .bind(pull.number)
    .fetch_optional(&mut *connection)
    .await?;
    let stored_at = stored.as_ref().map(|(updated_at, _, _)| *updated_at);
    // A merge is final. `updated_at` has whole seconds, so a state from before the merge can
    // look as new as the merge.
    let unmerges = pull.merged_at.is_none()
        && stored
            .as_ref()
            .is_some_and(|(_, state, _)| state == "merged");
    // In the same way, a state from before closing can look as new as the closing.
    let reopened = delivery.event == "pull_request" && delivery.payload["action"] == "reopened";
    let unclosed = pull.state == "open"
        && !reopened
        && stored
            .as_ref()
            .is_some_and(|(at, state, _)| state == "closed" && *at == pull.updated_at);
    let before = stored.map(|(_, _, reviews)| reviews.0).unwrap_or_default();
    let current = !unmerges && !unclosed && stored_at.is_none_or(|at| at <= pull.updated_at);

    let mut reviewers = before.clone();
    // The pull request of a review message lists who is asked for a review, too.
    if let Some(requested) = pull.requested.as_deref().filter(|_| current) {
        set_requested(&mut reviewers, requested);
    }
    if let Some(review) = &review {
        add_review(&mut reviewers, review);
    }
    reviewers.retain(|known| known.requested || known.verdict.is_some());
    reviewers.sort_by(|a, b| a.name.cmp(&b.name));
    let reviewed = reviewers != before;

    if current {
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
        .bind(delivery.repository)
        .bind(pull.number)
        .bind(pull.title)
        .bind(pull.state)
        .bind(pull.draft)
        .bind(pull.source_branch)
        .bind(pull.target_branch)
        .bind(pull.author)
        .bind(Json(&reviewers))
        .bind(pull.created_at)
        .bind(pull.updated_at)
        .bind(pull.merged_at)
        .bind(pull.head_id)
        .bind(pull.head_repository_id)
        .bind(pull.merge_commit_id)
        .execute(&mut *connection)
        .await?;
    } else if reviewed {
        sqlx::query(
            "UPDATE github_pull_requests SET reviews = $3
             WHERE repository_id = $1 AND number = $2",
        )
        .bind(delivery.repository)
        .bind(pull.number)
        .bind(Json(&reviewers))
        .execute(&mut *connection)
        .await?;
    }

    let number = pull.number.to_string();
    let item = Item {
        delivery,
        kind: PULL_REQUEST,
        name: &number,
    };
    let projects = project_keys(connection, delivery.workspace).await?;
    // In a review message, `changes` is about the review.
    let added = if delivery.event == "pull_request" {
        added_by_edit(&delivery.payload, &pull, &projects)
    } else {
        Vec::new()
    };
    let stored_keys = item.keys(connection).await?;
    let mut changed = current || reviewed;
    let mut named: Vec<IssueKey> = stored_keys.iter().map(StoredKey::key).collect();
    if current {
        let links = links_of(pull.source_branch, pull.title, pull.body, &projects);
        let found: HashSet<&IssueKey> = links.iter().map(|(key, _)| key).collect();
        for stored in &stored_keys {
            let kept_description = pull.body.is_none() && stored.place == "description";
            if !kept_description && !found.contains(&stored.key()) {
                item.remove(connection, &stored.key()).await?;
            }
        }
        for (key, place) in &links {
            let written_at = if added.contains(key) {
                pull.updated_at
            } else {
                pull.created_at
            };
            // A key that is stored keeps its date, unless this edit added it again.
            item.name_key(connection, key, *place, written_at, added.contains(key))
                .await?;
            named.push(key.clone());
        }
    }
    // An edit that is handled after a later state still tells when it added a key.
    if stored_at.is_some_and(|at| at >= pull.updated_at) {
        for key in &added {
            changed |= item.date_key(connection, key, pull.updated_at).await?;
        }
    }
    Ok(if changed { once(named) } else { Vec::new() })
}

/// The keys that the message's edit of the title or description added.
fn added_by_edit(payload: &Value, pull: &PullRequest<'_>, projects: &[String]) -> Vec<IssueKey> {
    let former = |name: &str| {
        payload["changes"]
            .get(name)
            .and_then(|change| change.get("from"))
            .map(|from| from.as_str().unwrap_or_default())
    };
    let (title, body) = (former("title"), former("body"));
    if payload["action"] != "edited" || (title.is_none() && body.is_none()) {
        return Vec::new();
    }
    let before: HashSet<IssueKey> = links_of(
        pull.source_branch,
        title.unwrap_or(pull.title),
        body.or(pull.body),
        projects,
    )
    .into_iter()
    .map(|(key, _)| key)
    .collect();
    links_of(pull.source_branch, pull.title, pull.body, projects)
        .into_iter()
        .map(|(key, _)| key)
        .filter(|key| !before.contains(key))
        .collect()
}

/// The last commit of a branch. Its title, date and author are unknown when a push names
/// its id only.
struct Commit<'a> {
    id: &'a str,
    title: Option<&'a str>,
    at: Option<DateTime<Utc>>,
    author: Option<String>,
}

fn commit_of(payload: &Value) -> Result<Option<Commit<'_>>, AppError> {
    if payload["head_commit"].is_null() {
        let after = payload["after"].as_str().filter(|id| !id.is_empty());
        return Ok(after.map(|id| Commit {
            id,
            title: None,
            at: None,
            author: None,
        }));
    }
    let author = &payload["head_commit"]["author"];
    Ok(Some(Commit {
        id: text(payload, "head_commit.id")?,
        title: Some(
            text(payload, "head_commit.message")?
                .lines()
                .next()
                .unwrap_or_default(),
        ),
        at: Some(time(payload, "head_commit.timestamp")?),
        author: author["username"]
            .as_str()
            .or_else(|| author["name"].as_str())
            .map(|name| name.chars().take(MAX_AUTHOR_CHARS).collect()),
    }))
}

/// What is stored about a branch to tell whether a message is older.
#[derive(sqlx::FromRow, Clone, Copy)]
struct StoredBranch {
    first_seen_at: DateTime<Utc>,
    deleted_at: Option<DateTime<Utc>>,
    pushed_at: Option<DateTime<Utc>>,
    applied_sequence: i64,
}

impl StoredBranch {
    /// Whether a message was made before the newest one applied. GitHub may deliver late, so
    /// its push time counts first; the sequence number only tells the order of arrival.
    fn is_newer_than(&self, pushed_at: Option<DateTime<Utc>>, sequence: i64) -> bool {
        match (self.pushed_at, pushed_at) {
            (Some(stored), Some(pushed_at)) if stored != pushed_at => stored > pushed_at,
            _ => self.applied_sequence > sequence,
        }
    }

    /// Whether a message about an existing branch leaves a deleted one deleted. The push time
    /// has to be newer: deleting on GitHub's website may leave it as it was.
    fn stays_deleted(&self, pushed_at: Option<DateTime<Utc>>, sequence: i64) -> bool {
        self.deleted_at.is_some()
            && match (self.pushed_at, pushed_at) {
                (Some(stored), Some(pushed_at)) => pushed_at <= stored,
                _ => sequence <= self.applied_sequence,
            }
    }
}

/// `repository.pushed_at`, which push messages give in seconds since 1970 and others as text.
/// `None` also for a time too far after the message was received.
fn pushed_at(delivery: &Delivery) -> Option<DateTime<Utc>> {
    let value = &delivery.payload["repository"]["pushed_at"];
    let time = match value.as_i64() {
        Some(seconds) => DateTime::from_timestamp(seconds, 0),
        None => DateTime::parse_from_rfc3339(value.as_str()?)
            .ok()
            .map(|time| time.with_timezone(&Utc)),
    };
    time.filter(|&time| time - delivery.received_at <= PUSH_TIME_AHEAD)
}

async fn stored_branch(
    connection: &mut PgConnection,
    repository: Uuid,
    name: &str,
) -> Result<Option<StoredBranch>, AppError> {
    Ok(sqlx::query_as(
        "SELECT first_seen_at, deleted_at, pushed_at, applied_sequence
         FROM github_branches
         WHERE repository_id = $1 AND name = $2",
    )
    .bind(repository)
    .bind(name)
    .fetch_optional(connection)
    .await?)
}

/// A branch that exists: it is new, it got a commit or it came back.
async fn store_branch(
    connection: &mut PgConnection,
    delivery: &Delivery,
    name: &str,
    commit: Option<Commit<'_>>,
) -> Result<Vec<IssueKey>, AppError> {
    let name = branch_name(name, "ref")?;
    let stored = stored_branch(connection, delivery.repository, name).await?;
    let pushed_at = pushed_at(delivery);
    if stored.is_some_and(|branch| {
        branch.is_newer_than(pushed_at, delivery.sequence)
            || branch.stays_deleted(pushed_at, delivery.sequence)
    }) {
        return Ok(Vec::new());
    }
    // A branch that comes back is a new one: nothing of the deleted one is kept.
    let back = stored.is_some_and(|branch| branch.deleted_at.is_some());
    let first_seen_at = match stored {
        Some(branch) if !back => branch.first_seen_at,
        _ => delivery.received_at,
    };
    let (id, title, at, author) = match commit {
        Some(commit) => (Some(commit.id), commit.title, commit.at, commit.author),
        None => (None, None, None, None),
    };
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
    .bind(delivery.repository)
    .bind(name)
    .bind(id)
    .bind(title)
    .bind(at)
    .bind(author)
    .bind(first_seen_at)
    .bind(delivery.sequence)
    .bind(back)
    .bind(pushed_at)
    .execute(&mut *connection)
    .await?;
    name_branch(connection, delivery, name, first_seen_at).await
}

/// The keys that are stored for a branch.
async fn keys_of_branch(
    connection: &mut PgConnection,
    delivery: &Delivery,
    name: &str,
) -> Result<Vec<IssueKey>, AppError> {
    let item = Item {
        delivery,
        kind: BRANCH,
        name,
    };
    Ok(item
        .keys(connection)
        .await?
        .iter()
        .map(StoredKey::key)
        .collect())
}

/// Marks a branch deleted; its keys stay. A branch that is not known is stored as deleted, so
/// that an older push that is applied later does not bring it up.
async fn delete_branch(
    connection: &mut PgConnection,
    delivery: &Delivery,
    name: &str,
) -> Result<Vec<IssueKey>, AppError> {
    let name = branch_name(name, "ref")?;
    let stored = stored_branch(connection, delivery.repository, name).await?;
    let pushed_at = pushed_at(delivery);
    if stored.is_some_and(|branch| branch.is_newer_than(pushed_at, delivery.sequence)) {
        return Ok(Vec::new());
    }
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
    .bind(delivery.repository)
    .bind(name)
    .bind(delivery.received_at)
    .bind(delivery.sequence)
    .bind(pushed_at)
    .execute(&mut *connection)
    .await?;
    if stored.is_none() {
        return name_branch(connection, delivery, name, delivery.received_at).await;
    }
    keys_of_branch(connection, delivery, name).await
}

/// Renews the keys that the name of a branch holds. All are written when the branch was first
/// seen.
async fn name_branch(
    connection: &mut PgConnection,
    delivery: &Delivery,
    name: &str,
    first_seen_at: DateTime<Utc>,
) -> Result<Vec<IssueKey>, AppError> {
    let item = Item {
        delivery,
        kind: BRANCH,
        name,
    };
    let projects = project_keys(connection, delivery.workspace).await?;
    let links = links_of(name, "", None, &projects);
    let mut named = Vec::new();
    for stored in item.keys(connection).await? {
        let key = stored.key();
        if !links.iter().any(|(link, _)| *link == key) {
            item.remove(connection, &key).await?;
        }
        named.push(key);
    }
    for (key, place) in links {
        item.name_key(connection, &key, place, first_seen_at, true)
            .await?;
        named.push(key);
    }
    Ok(once(named))
}

/// Each key once, in order of its first appearance.
fn once(keys: Vec<IssueKey>) -> Vec<IssueKey> {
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
    async fn keys(&self, connection: &mut PgConnection) -> Result<Vec<StoredKey>, AppError> {
        Ok(sqlx::query_as(
            "SELECT project_key, number, place FROM github_named_keys
             WHERE repository_id = $1 AND kind = $2 AND item = $3
             ORDER BY project_key, number",
        )
        .bind(self.delivery.repository)
        .bind(self.kind)
        .bind(self.name)
        .fetch_all(connection)
        .await?)
    }

    /// Stores a key with its place. `redate` also gives a stored key the date.
    async fn name_key(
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
        .bind(self.delivery.workspace)
        .bind(&key.project_key)
        .bind(key.number)
        .bind(self.delivery.repository)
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
    async fn date_key(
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
        .bind(self.delivery.repository)
        .bind(self.kind)
        .bind(self.name)
        .bind(&key.project_key)
        .bind(key.number)
        .bind(written_at)
        .execute(connection)
        .await?;
        Ok(updated.rows_affected() > 0)
    }

    async fn remove(&self, connection: &mut PgConnection, key: &IssueKey) -> Result<(), AppError> {
        sqlx::query(
            "DELETE FROM github_named_keys
             WHERE repository_id = $1 AND kind = $2 AND item = $3
               AND project_key = $4 AND number = $5",
        )
        .bind(self.delivery.repository)
        .bind(self.kind)
        .bind(self.name)
        .bind(&key.project_key)
        .bind(key.number)
        .execute(connection)
        .await?;
        Ok(())
    }
}
