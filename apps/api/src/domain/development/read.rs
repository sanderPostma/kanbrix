//! The development of one issue: what both sources hold, without what people removed.

use std::collections::HashMap;

use axum::{
    extract::{ws::WebSocketUpgrade, Path, State},
    http::HeaderMap,
    response::Response,
    Json,
};
use chrono::{DateTime, Utc};
use serde::Serialize;
use sqlx::PgConnection;
use uuid::Uuid;

use super::{
    builds, local, owner::Keys, shown_state, Branch, Commit, Found, Origin, Place, PullRequest,
    Reviewer, Source,
};
use crate::common::{auth::AuthenticatedUser, error::AppError, live, state::AppState};
use crate::domain::issues::interactions::ensure_issue_access;

/// Who reads or corrects which issue.
pub struct Access {
    pub issue: Uuid,
    pub user: Uuid,
    pub workspace: Uuid,
    pub role: String,
}

impl Access {
    /// The access that reading the issue itself takes, its security level included.
    pub async fn to(conn: &mut PgConnection, issue: Uuid, user: Uuid) -> Result<Self, AppError> {
        let (workspace, _, role) = ensure_issue_access(&mut *conn, issue, user).await?;
        let allowed: bool = sqlx::query_scalar(
            "SELECT CASE security_level
                        WHEN 'admins' THEN $2 IN ('Owner', 'Admin')
                        WHEN 'members' THEN $2 <> 'Viewer'
                        ELSE TRUE
                    END
             FROM issues WHERE id = $1",
        )
        .bind(issue)
        .bind(&role)
        .fetch_one(conn)
        .await?;
        if !allowed {
            return Err(AppError::NotFound(
                "Issue not found or access denied".into(),
            ));
        }
        Ok(Self {
            issue,
            user,
            workspace,
            role,
        })
    }
}

#[derive(Debug, Serialize)]
pub struct Development {
    last_heard_at: Option<DateTime<Utc>>,
    branches: Vec<Branch>,
    pull_requests: Vec<PullRequest>,
    mentioned: Vec<PullRequest>,
    removed: Vec<Removed>,
    /// The Kanbrix repositories whose branches could not be read.
    unread: Vec<String>,
    /// Of the linked branches and pull requests, newest first.
    builds: Vec<builds::Build>,
    builds_missing: Vec<builds::Missing>,
}

#[derive(Debug, Serialize)]
struct Removed {
    source: String,
    repository: String,
    repository_ref: String,
    kind: String,
    item: String,
    title: Option<String>,
}

pub async fn get(
    user: AuthenticatedUser,
    Path(issue): Path<Uuid>,
    State(state): State<AppState>,
) -> Result<Json<Development>, AppError> {
    // Git reads first, while no connection is held, and only for somebody who may read the
    // issue.
    let (workspace, repositories) = {
        let mut conn = state.pool.acquire().await?;
        let access = Access::to(&mut conn, issue, user.id).await?;
        let repositories = local::repositories(&mut conn, &access).await?;
        (access.workspace, repositories)
    };
    let listed = local::read_branches(&state, workspace, &repositories).await;

    // Everything else is read from one state of the database, the access included: an edit
    // or a move in between cannot show what belongs to another issue.
    let mut snapshot = state.pool.begin().await?;
    sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ, READ ONLY")
        .execute(&mut *snapshot)
        .await?;
    let development = read(&mut snapshot, issue, user.id, listed).await?;
    snapshot.commit().await?;
    Ok(Json(development))
}

/// What the issue has for this reader, without what people removed.
async fn read(
    conn: &mut PgConnection,
    issue: Uuid,
    user: Uuid,
    listed: local::Listed,
) -> Result<Development, AppError> {
    let access = Access::to(conn, issue, user).await?;
    let keys = Keys::load(conn, access.workspace, access.issue).await?;
    let mut found = github(conn, access.workspace, &keys, None).await?;
    let repositories = local::repositories(conn, &access).await?;
    let local = local::find(conn, &access, &keys, &repositories, listed).await?;
    found.branches.extend(local.found.branches);
    found.pull_requests.extend(local.found.pull_requests);

    let corrections: Vec<(String, String, String, String)> = sqlx::query_as(
        "SELECT source, repository, kind, item FROM development_corrections
         WHERE issue_id = $1 ORDER BY created_at DESC, source, repository, kind, item",
    )
    .bind(issue)
    .fetch_all(&mut *conn)
    .await?;

    let mut removed = Vec::new();
    for (source, repository_ref, kind, item) in &corrections {
        let repository = if source == Source::Github.as_str() {
            Some(github_name(conn, access.workspace, repository_ref).await?)
        } else {
            // One that the reader may not open is left out.
            local::name_of(&repositories, repository_ref)
        };
        let Some(repository) = repository else {
            continue;
        };
        removed.push(Removed {
            source: source.clone(),
            repository,
            repository_ref: repository_ref.clone(),
            kind: kind.clone(),
            item: item.clone(),
            title: found
                .listed(source, repository_ref, kind, item)
                .flatten()
                .map(String::from),
        });
    }

    // A branch that is removed still keeps its builds from the pull request.
    let without_pull = builds::without_pull(&found.branches);
    let corrected = |origin: &Origin, kind: &str, item: &str| {
        corrections.iter().any(|(source, repository, of, name)| {
            origin.is(source, repository) && of == kind && name == item
        })
    };
    found
        .branches
        .retain(|branch| !corrected(&branch.origin, "branch", &branch.name));
    found
        .pull_requests
        .retain(|pull| !corrected(&pull.origin, "pull_request", &pull.number.to_string()));

    // Branches without a commit go last.
    found.branches.sort_by(|a, b| {
        let at = |branch: &Branch| branch.last_commit.as_ref().map(|commit| commit.at);
        at(b)
            .cmp(&at(a))
            .then_with(|| a.origin.repository.cmp(&b.origin.repository))
            .then_with(|| a.name.cmp(&b.name))
    });
    found.pull_requests.sort_by(|a, b| {
        b.updated_at
            .cmp(&a.updated_at)
            .then_with(|| a.origin.repository.cmp(&b.origin.repository))
            .then_with(|| b.number.cmp(&a.number))
    });
    let (mentioned, mut pull_requests): (Vec<_>, Vec<_>) = found
        .pull_requests
        .into_iter()
        .partition(|pull| pull.place == Place::Description);

    let builds = builds::add(
        conn,
        access.workspace,
        &repositories,
        &mut found.branches,
        &mut pull_requests,
        &without_pull,
    )
    .await?;

    let shown: Vec<String> = found
        .branches
        .iter()
        .map(|branch| &branch.origin)
        .chain(
            pull_requests
                .iter()
                .chain(&mentioned)
                .map(|pull| &pull.origin),
        )
        .filter(|origin| origin.source == Source::Github)
        .map(|origin| origin.repository_ref.clone())
        .collect();
    let last_heard_at = last_heard(conn, access.workspace, &shown).await?;
    Ok(Development {
        last_heard_at,
        branches: found.branches,
        pull_requests,
        mentioned,
        removed,
        unread: local.unread,
        builds: builds.builds,
        builds_missing: builds.missing,
    })
}

/// The oldest of the times when the connections of the shown GitHub repositories were last
/// heard from, so that one that has gone quiet is not hidden by another; without any, the newest
/// of the workspace. A repository is heard from with a message of its connection or when GitHub
/// answers about it.
async fn last_heard(
    conn: &mut PgConnection,
    workspace: Uuid,
    shown: &[String],
) -> Result<Option<DateTime<Utc>>, AppError> {
    // MariaDB's GREATEST is NULL as soon as one of its values is.
    macro_rules! heard {
        () => {
            "COALESCE(GREATEST(c.last_event_at, r.synced_at), c.last_event_at, r.synced_at)"
        };
    }
    let query = if shown.is_empty() {
        concat!(
            "SELECT max(",
            heard!(),
            ") FROM github_connections c
             LEFT JOIN github_repositories r ON r.connection_id = c.id
             WHERE c.workspace_id = $1"
        )
    } else {
        concat!(
            "SELECT min(",
            heard!(),
            ") FROM github_repositories r JOIN github_connections c ON c.id = r.connection_id
             WHERE r.workspace_id = $1 AND r.github_id::text = ANY($2)"
        )
    };
    let mut query = sqlx::query_scalar(query).bind(workspace);
    if !shown.is_empty() {
        query = query.bind(shown);
    }
    Ok(query.fetch_one(conn).await?)
}

#[derive(sqlx::FromRow)]
struct NamedRow {
    project_key: String,
    number: i32,
    repository_id: Uuid,
    kind: String,
    item: String,
    place: String,
    written_at: Option<DateTime<Utc>>,
    github_id: i64,
    full_name: String,
    url: String,
}

#[derive(sqlx::FromRow)]
struct PullRow {
    repository_id: Uuid,
    number: i64,
    title: String,
    state: String,
    draft: bool,
    source_branch: String,
    target_branch: String,
    author: String,
    reviews: sqlx::types::Json<serde_json::Value>,
    updated_at: DateTime<Utc>,
    head_id: Option<String>,
    head_repository_id: Option<i64>,
    merge_commit_id: Option<String>,
    merged_at: Option<DateTime<Utc>>,
}

#[derive(sqlx::FromRow)]
struct BranchRow {
    repository_id: Uuid,
    name: String,
    commit_id: Option<String>,
    commit_title: Option<String>,
    commit_at: Option<DateTime<Utc>>,
    commit_author: Option<String>,
    pull_request: Option<i64>,
}

/// One branch or pull request of a GitHub repository.
pub(super) struct Item<'a> {
    pub repository_ref: &'a str,
    pub kind: &'a str,
    pub name: &'a str,
}

/// The branches and pull requests of the ticked GitHub repositories that name a key which
/// means the issue, or only `item` when it is one of them.
pub(super) async fn github(
    conn: &mut PgConnection,
    workspace: Uuid,
    keys: &Keys,
    item: Option<Item<'_>>,
) -> Result<Found, AppError> {
    let project_keys: Vec<&str> = keys.all().map(|key| key.project_key.as_str()).collect();
    let numbers: Vec<i32> = keys.all().map(|key| key.number).collect();
    let rows: Vec<NamedRow> = sqlx::query_as(
        "SELECT n.project_key, n.number, n.repository_id, n.kind, n.item, n.place, n.written_at,
                r.github_id, r.full_name, r.url
         FROM github_named_keys n
         JOIN github_repositories r ON r.id = n.repository_id
         WHERE n.workspace_id = $1 AND r.workspace_id = $1 AND r.enabled
           AND (n.project_key, n.number) IN (SELECT * FROM unnest($2::text[], $3::int[]))
           AND ($4::text IS NULL
                OR (r.github_id::text = $4 AND n.kind = $5 AND n.item = $6))",
    )
    .bind(workspace)
    .bind(project_keys)
    .bind(numbers)
    .bind(item.as_ref().map(|item| item.repository_ref))
    .bind(item.as_ref().map(|item| item.kind))
    .bind(item.as_ref().map(|item| item.name))
    .fetch_all(&mut *conn)
    .await?;

    // Each item once, with the best place among the keys that mean the issue.
    let mut pulls: HashMap<(Uuid, i64), (Origin, String, Place)> = HashMap::new();
    let mut branches: HashMap<(Uuid, String), (Origin, String)> = HashMap::new();
    for row in rows {
        let key = super::keys::IssueKey {
            project_key: row.project_key,
            number: row.number,
        };
        if !keys.means(&key, row.written_at) {
            continue;
        }
        let origin = Origin {
            source: Source::Github,
            repository: row.full_name,
            repository_ref: row.github_id.to_string(),
            project_id: None,
        };
        if row.kind == "branch" {
            branches.insert((row.repository_id, row.item), (origin, row.url));
            continue;
        }
        let Ok(number) = row.item.parse() else {
            continue;
        };
        let place = match row.place.as_str() {
            "branch" => Place::Branch,
            "title" => Place::Title,
            _ => Place::Description,
        };
        let entry = pulls
            .entry((row.repository_id, number))
            .or_insert((origin, row.url, place));
        entry.2 = entry.2.min(place);
    }

    let mut found = Found::default();
    let (repositories, numbers): (Vec<Uuid>, Vec<i64>) = pulls.keys().copied().unzip();
    let rows: Vec<PullRow> = sqlx::query_as(
        "SELECT repository_id, number, title, state, draft, source_branch, target_branch,
                author, reviews, updated_at, head_id, head_repository_id, merge_commit_id,
                merged_at
         FROM github_pull_requests
         WHERE (repository_id, number) IN (SELECT * FROM unnest($1::uuid[], $2::bigint[]))",
    )
    .bind(repositories)
    .bind(numbers)
    .fetch_all(&mut *conn)
    .await?;
    for row in rows {
        let Some((origin, url, place)) = pulls.remove(&(row.repository_id, row.number)) else {
            continue;
        };
        found.pull_requests.push(PullRequest {
            origin,
            id: None,
            number: row.number,
            title: row.title,
            state: shown_state(&row.state, row.draft),
            source_branch: row.source_branch,
            target_branch: row.target_branch,
            url: repository_page(&url, "pull", [row.number.to_string().as_str()]),
            author: Some(row.author).filter(|author| !author.is_empty()),
            reviewers: reviewers(&row.reviews),
            place,
            updated_at: row.updated_at,
            names_key: true,
            build_state: None,
            head_commit: row.head_id,
            merge_commit: row.merge_commit_id,
            merged_at: row.merged_at,
            head_repository: row.head_repository_id,
        });
    }

    let (repositories, names): (Vec<Uuid>, Vec<String>) = branches.keys().cloned().unzip();
    let rows: Vec<BranchRow> = sqlx::query_as(
        "SELECT b.repository_id, b.name, b.commit_id, b.commit_title, b.commit_at, b.commit_author,
                -- Among those of this branch, not from a fork: an open one first, then one
                -- whose head is the branch's last commit, then the newest. A merged one
                -- with another head leaves the commits since without a pull request. When a
                -- commit is unknown, one merged before the branch was seen belongs to an
                -- earlier branch of the name; 10 minutes allow for GitHub's clock.
                (SELECT CASE WHEN p.state = 'merged' AND p.head_id <> b.commit_id
                             THEN NULL ELSE p.number END
                 FROM github_pull_requests p
                 WHERE p.repository_id = b.repository_id AND p.source_branch = b.name
                   AND (p.head_repository_id = r.github_id
                        -- One whose repository is gone, unless its head tells it is another.
                        OR (p.head_repository_id IS NULL
                            AND (p.head_id IS NULL OR p.head_id = b.commit_id)))
                   AND (p.merged_at IS NULL
                        OR (p.head_id IS NOT NULL AND b.commit_id IS NOT NULL)
                        OR p.merged_at >= b.first_seen_at - INTERVAL '10 minutes')
                 ORDER BY (p.state = 'open') DESC,
                          COALESCE(p.head_id = b.commit_id, FALSE) DESC,
                          p.created_at DESC, p.number DESC
                 LIMIT 1) AS pull_request
         FROM github_branches b
         JOIN github_repositories r ON r.id = b.repository_id
         WHERE b.deleted_at IS NULL AND b.name <> r.default_branch
           AND (b.repository_id, b.name) IN (SELECT * FROM unnest($1::uuid[], $2::text[]))",
    )
    .bind(repositories)
    .bind(names)
    .fetch_all(&mut *conn)
    .await?;
    for row in rows {
        let Some((origin, url)) = branches.remove(&(row.repository_id, row.name.clone())) else {
            continue;
        };
        found.branches.push(Branch {
            origin,
            url: repository_page(&url, "tree", row.name.split('/')),
            name: row.name,
            place: Place::Branch,
            last_commit: row
                .commit_title
                .zip(row.commit_at)
                .map(|(title, at)| Commit {
                    title,
                    at,
                    author: row.commit_author,
                }),
            pull_request: row.pull_request,
            build_state: None,
            commit: row.commit_id,
        });
    }
    Ok(found)
}

/// The address of a page of a repository on GitHub, when the repository's address is known.
/// The address of the repository is the present one, so that of the page follows a rename.
pub(super) fn repository_page<'a>(
    repository: &str,
    kind: &str,
    item: impl IntoIterator<Item = &'a str>,
) -> Option<String> {
    let mut url = reqwest::Url::parse(repository).ok()?;
    url.path_segments_mut()
        .ok()?
        .pop_if_empty()
        .push(kind)
        .extend(item);
    Some(url.into())
}

/// The reviewers as stored for a pull request. One who is asked for a review shows as
/// requested; one who is not and has no verdict is left out.
fn reviewers(reviews: &serde_json::Value) -> Vec<Reviewer> {
    reviews
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|review| {
            let verdict = if review["requested"].as_bool() == Some(true) {
                "requested"
            } else {
                review["verdict"].as_str()?
            };
            Some(Reviewer {
                name: review["name"].as_str()?.to_string(),
                verdict: verdict.to_string(),
            })
        })
        .collect()
}

/// The name of a GitHub repository, or its id when it is not ticked or not connected any more:
/// it can have been renamed since, and nobody chose to share that name.
async fn github_name(
    conn: &mut PgConnection,
    workspace: Uuid,
    repository_ref: &str,
) -> Result<String, AppError> {
    let name: Option<String> = sqlx::query_scalar(
        "SELECT full_name FROM github_repositories
         WHERE workspace_id = $1 AND github_id::text = $2 AND enabled",
    )
    .bind(workspace)
    .bind(repository_ref)
    .fetch_optional(conn)
    .await?;
    Ok(name.unwrap_or_else(|| repository_ref.to_string()))
}

pub async fn live(
    user: AuthenticatedUser,
    State(state): State<AppState>,
    Path(issue): Path<Uuid>,
    headers: HeaderMap,
    ws: WebSocketUpgrade,
) -> Result<Response, AppError> {
    live::require_origin(
        &headers,
        &state.config.client_origin,
        state.config.app_env == "development",
    )?;
    Access::to(&mut *state.pool.acquire().await?, issue, user.id).await?;
    Ok(live::refresh_socket(
        ws,
        state.events.subscribe(),
        live::LiveEvent::Development(issue),
    ))
}
