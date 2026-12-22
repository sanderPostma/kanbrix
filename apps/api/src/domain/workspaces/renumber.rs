//! Renumbering a project so that its issues imported from Jira have their Jira numbers.
//! A preview lists every change, and applying takes the `plan_id` of that list.

use crate::common::auth::{verify_workspace_membership, AuthenticatedUser};
use crate::common::error::AppError;
use crate::common::state::AppState;
use crate::domain::issues::key_history::KeyChange;
use crate::domain::workspaces::configuration::permit;
use crate::domain::workspaces::import_runs::start::importing_run;
use crate::domain::workspaces::renumber_plan::{plan, ExistingIssue, Move, Plan};
use axum::{
    extract::{Path, State},
    Json,
};
use serde::{Deserialize, Serialize};
use serde_json::json;
use sha2::{Digest, Sha256};
use sqlx::PgConnection;
use std::collections::HashMap;
use uuid::Uuid;

#[derive(Deserialize)]
pub struct RenumberRequest {
    pub plan_id: String,
}

#[derive(Serialize)]
pub struct RenumberResponse {
    pub project_key: String,
    pub plan_id: String,
    pub moves: Vec<RenumberMove>,
    pub conflicts: Vec<RenumberConflict>,
}

#[derive(Serialize)]
pub struct RenumberMove {
    pub issue_id: Uuid,
    pub title: String,
    pub external_id: Option<String>,
    pub from: i32,
    pub to: i32,
    /// `jira_id` (moved onto its Jira number) or `moved_for_jira_id` (made room).
    pub reason: &'static str,
}

/// An issue whose Jira number another issue claims too and gets.
#[derive(Serialize)]
pub struct RenumberConflict {
    pub issue_id: Uuid,
    pub title: String,
    pub external_id: Option<String>,
    pub number: i32,
}

pub async fn preview(
    user: AuthenticatedUser,
    State(state): State<AppState>,
    Path((ws, project)): Path<(Uuid, Uuid)>,
) -> Result<Json<RenumberResponse>, AppError> {
    authorize(&state, ws, user.id).await?;
    // One snapshot, so the issues, the counter and the history belong together.
    let mut tx = state.pool.begin().await?;
    sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ, READ ONLY")
        .execute(&mut *tx)
        .await?;
    let checked = check(&mut tx, ws, project, false).await?;
    tx.commit().await?;
    Ok(Json(checked.response))
}

pub async fn apply(
    user: AuthenticatedUser,
    State(state): State<AppState>,
    Path((ws, project)): Path<(Uuid, Uuid)>,
    Json(req): Json<RenumberRequest>,
) -> Result<Json<RenumberResponse>, AppError> {
    authorize(&state, ws, user.id).await?;
    let mut tx = state.pool.begin().await?;
    let Checked {
        mut response,
        moves,
    } = check(&mut tx, ws, project, true).await?;
    if response.plan_id != req.plan_id {
        return Err(changed());
    }
    if !moves.is_empty() {
        write(&mut tx, ws, project, user.id, &response.project_key, &moves)
            .await
            .map_err(deadlock_as_changed)?;
        tx.commit().await?;
    }
    // The answer tells what was done, so a losing claim that made room has its new number.
    let targets: HashMap<Uuid, i32> = moves.iter().map(|m| (m.issue_id, m.to)).collect();
    for conflict in &mut response.conflicts {
        if let Some(number) = targets.get(&conflict.issue_id) {
            conflict.number = *number;
        }
    }
    Ok(Json(response))
}

/// Refuses while a run is importing into the project: it planned the numbers of its new issues at
/// its start and creates them later. Call it after the project row is locked, which a start needs
/// too before it plans, so no run can begin to import until the renumbering is over.
async fn refuse_unfinished_import(conn: &mut PgConnection, project: Uuid) -> Result<(), AppError> {
    if importing_run(conn, project, None).await?.is_some() {
        return Err(AppError::BadRequest(
            "An import into this project has not finished. Finish or stop it, then renumber."
                .into(),
        ));
    }
    Ok(())
}

async fn authorize(state: &AppState, ws: Uuid, user: Uuid) -> Result<(), AppError> {
    let role = verify_workspace_membership(&state.pool, ws, user).await?;
    if !role.can_manage_workspace() {
        return Err(AppError::Forbidden("Administrator access required".into()));
    }
    permit(&state.pool, ws, role.to_str(), "manage_integrations").await
}

fn changed() -> AppError {
    AppError::Conflict("The issues changed since you checked. Check the numbers again.".into())
}

#[derive(sqlx::FromRow)]
struct StoredIssue {
    id: Uuid,
    issue_number: i32,
    title: String,
    external_id: Option<String>,
    external_source: Option<String>,
}

/// A transaction that holds several of the issues and then needs the project can deadlock
/// with the renumbering. PostgreSQL may abort either, and here nothing has been written.
fn deadlock_as_changed(error: AppError) -> AppError {
    const DEADLOCK: &str = "40P01";
    match &error {
        AppError::DatabaseError(sqlx::Error::Database(database))
            if database.code().as_deref() == Some(DEADLOCK) =>
        {
            changed()
        }
        _ => error,
    }
}

struct Checked {
    response: RenumberResponse,
    moves: Vec<Move>,
}

/// Plans the renumbering of the project as `conn` sees it. With `lock`, the project is
/// locked first, which keeps issues from being created, imported or moved until the
/// transaction ends. The lock is no stronger than that: a change of an issue's status
/// still takes the key-share lock its history row needs. A locked check is refused while a
/// run is importing into the project, before anything else is read.
async fn check(
    conn: &mut PgConnection,
    ws: Uuid,
    project: Uuid,
    lock: bool,
) -> Result<Checked, AppError> {
    let query = if lock {
        "SELECT project_key, issue_counter FROM projects
         WHERE id = $1 AND workspace_id = $2 AND archived_at IS NULL FOR NO KEY UPDATE"
    } else {
        "SELECT project_key, issue_counter FROM projects
         WHERE id = $1 AND workspace_id = $2 AND archived_at IS NULL"
    };
    let (project_key, counter): (String, i32) = sqlx::query_as(query)
        .bind(project)
        .bind(ws)
        .fetch_optional(&mut *conn)
        .await?
        .ok_or_else(|| AppError::NotFound("Project not found".into()))?;
    if lock {
        refuse_unfinished_import(&mut *conn, project).await?;
    }

    let rows: Vec<StoredIssue> = sqlx::query_as(
        "SELECT id, issue_number, title, external_id, external_source
         FROM issues WHERE project_id = $1",
    )
    .bind(project)
    .fetch_all(&mut *conn)
    .await?;
    let mut titles = HashMap::with_capacity(rows.len());
    let issues: Vec<ExistingIssue> = rows
        .into_iter()
        .map(|row| {
            titles.insert(row.id, row.title);
            ExistingIssue {
                id: row.id,
                number: row.issue_number,
                external_id: row.external_id,
                external_source: row.external_source,
            }
        })
        .collect();

    let prefix = format!("{project_key}-");
    let old_keys: Vec<String> = sqlx::query_scalar(
        "SELECT old_key FROM issue_key_redirects
         WHERE workspace_id = $1 AND starts_with(old_key, $2)",
    )
    .bind(ws)
    .bind(&prefix)
    .fetch_all(&mut *conn)
    .await?;
    let highest_used = old_keys
        .iter()
        .filter_map(|key| key.strip_prefix(&prefix)?.parse::<i32>().ok())
        .fold(counter, i32::max);

    let Plan { moves, conflicts } = plan(&project_key, &issues, highest_used).ok_or_else(|| {
        AppError::BadRequest(
            "This project has no issue numbers left above the highest one used.".into(),
        )
    })?;

    let by_id: HashMap<Uuid, &ExistingIssue> =
        issues.iter().map(|issue| (issue.id, issue)).collect();
    let response = RenumberResponse {
        plan_id: plan_id(project, &moves),
        moves: moves
            .iter()
            .map(|change| RenumberMove {
                issue_id: change.issue_id,
                title: titles[&change.issue_id].clone(),
                external_id: by_id[&change.issue_id].external_id.clone(),
                from: change.from,
                to: change.to,
                reason: change.reason,
            })
            .collect(),
        conflicts: conflicts
            .iter()
            .map(|id| RenumberConflict {
                issue_id: *id,
                title: titles[id].clone(),
                external_id: by_id[id].external_id.clone(),
                number: by_id[id].number,
            })
            .collect(),
        project_key,
    };
    Ok(Checked { response, moves })
}

/// Identifies a list of moves in a project.
fn plan_id(project: Uuid, moves: &[Move]) -> String {
    let mut hash = Sha256::new();
    hash.update(project.as_bytes());
    for change in moves {
        hash.update(change.issue_id.as_bytes());
        hash.update(change.from.to_be_bytes());
        hash.update(change.to.to_be_bytes());
    }
    hex::encode(hash.finalize())
}

/// Carries out `moves` in a transaction that holds the project lock.
async fn write(
    conn: &mut PgConnection,
    ws: Uuid,
    project: Uuid,
    actor: Uuid,
    project_key: &str,
    moves: &[Move],
) -> Result<(), AppError> {
    let ids: Vec<Uuid> = moves.iter().map(|change| change.issue_id).collect();
    let targets: Vec<i32> = moves.iter().map(|change| change.to).collect();
    // Numbers are unique in a project, so every moved issue first parks on a negative one.
    let parked = sqlx::query(
        "UPDATE issues SET issue_number = -issue_number WHERE id = ANY($1) AND project_id = $2",
    )
    .bind(&ids)
    .bind(project)
    .execute(&mut *conn)
    .await?
    .rows_affected();
    let placed = sqlx::query(
        "UPDATE issues SET issue_number = moved.target
         FROM unnest($1::uuid[], $2::int[]) AS moved(id, target)
         WHERE issues.id = moved.id AND issues.project_id = $3",
    )
    .bind(&ids)
    .bind(&targets)
    .bind(project)
    .execute(&mut *conn)
    .await?
    .rows_affected();
    if parked != ids.len() as u64 || placed != ids.len() as u64 {
        return Err(changed());
    }

    sqlx::query("UPDATE projects SET issue_counter = GREATEST(issue_counter, $2) WHERE id = $1")
        .bind(project)
        .bind(targets.iter().copied().max())
        .execute(&mut *conn)
        .await?;
    sqlx::query(
        "INSERT INTO activity_logs (workspace_id, actor_id, entity_type, entity_id, action, metadata)
         VALUES ($1, $2, 'project', $3, 'issues_renumbered', $4)",
    )
    .bind(ws)
    .bind(actor)
    .bind(project)
    .bind(json!({"moves": moves.len()}))
    .execute(&mut *conn)
    .await?;
    sqlx::query("SELECT pg_notify('kanbrix_board', $1)")
        .bind(project.to_string())
        .execute(&mut *conn)
        .await?;

    // Every moved issue gives up its key. An issue that made room gets a number Jira may
    // have handed out already, so older references to its new key do not mean it either.
    let mut keys = Vec::new();
    let mut holders = Vec::new();
    let mut reasons = Vec::new();
    for change in moves {
        keys.push(format!("{project_key}-{}", change.from));
        holders.push(Some(change.issue_id));
        reasons.push(KeyChange::Renumbered.as_str());
        if change.reason == "moved_for_jira_id" {
            keys.push(format!("{project_key}-{}", change.to));
            holders.push(None);
            reasons.push(KeyChange::Assigned.as_str());
        }
    }
    // Written last: `created_at` is the moment the keys changed hands.
    sqlx::query(
        "INSERT INTO issue_key_redirects (workspace_id, old_key, issue_id, reason, created_at)
         SELECT $1, changed.key, changed.holder, changed.reason, clock_timestamp()
         FROM unnest($2::text[], $3::uuid[], $4::text[]) AS changed(key, holder, reason)",
    )
    .bind(ws)
    .bind(&keys)
    .bind(&holders)
    .bind(&reasons)
    .execute(&mut *conn)
    .await?;
    Ok(())
}
