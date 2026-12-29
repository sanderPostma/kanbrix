use axum::{
    extract::{Path, State},
    Json,
};
use chrono::{DateTime, Utc};
use serde::Serialize;
use sqlx::{FromRow, PgPool, Postgres, Transaction};
use uuid::Uuid;

use crate::common::{auth::AuthenticatedUser, error::AppError, state::AppState};

#[derive(Serialize, FromRow)]
pub struct TicketTime {
    original_estimate_minutes: Option<i32>,
    logged_seconds: i64,
    started_at: Option<DateTime<Utc>>,
    server_time: DateTime<Utc>,
}

async fn require_access(
    pool: &PgPool,
    issue_id: Uuid,
    user_id: Uuid,
    write: bool,
) -> Result<(), AppError> {
    let (workspace, role): (Uuid, String) = sqlx::query_as(
        "SELECT project.workspace_id, member.role
         FROM issues issue
         JOIN projects project ON project.id = issue.project_id
         JOIN workspace_members member ON member.workspace_id = project.workspace_id
         WHERE issue.id = $1
           AND issue.archived_at IS NULL
           AND project.archived_at IS NULL
           AND member.user_id = $2
           AND (
               NOT project.is_private
               OR member.role IN ('Owner', 'Admin')
               OR EXISTS (
                   SELECT 1 FROM project_members pm
                   WHERE pm.project_id = project.id AND pm.user_id = $2
               )
           )",
    )
    .bind(issue_id)
    .bind(user_id)
    .fetch_optional(pool)
    .await?
    .ok_or_else(|| AppError::NotFound("Issue not found or access denied".into()))?;

    if write {
        if role == "Viewer" {
            return Err(AppError::Forbidden(
                "Edit access required to track time".into(),
            ));
        }
        crate::domain::workspaces::configuration::permit(pool, workspace, &role, "edit_issues")
            .await?;
    }
    Ok(())
}

async fn current(
    pool: &PgPool,
    issue_id: Uuid,
    user_id: Uuid,
) -> Result<Json<TicketTime>, AppError> {
    Ok(Json(
        sqlx::query_as(
            "SELECT (SELECT original_minutes FROM issue_time_estimates WHERE issue_id = $1) AS original_estimate_minutes,
                    COALESCE(FLOOR(SUM(EXTRACT(EPOCH FROM (stopped_at - started_at)))), 0)::bigint AS logged_seconds,
                    MAX(started_at) FILTER (WHERE user_id = $2 AND stopped_at IS NULL) AS started_at,
                    clock_timestamp() AS server_time
             FROM issue_time_entries WHERE issue_id = $1",
        )
        .bind(issue_id)
        .bind(user_id)
        .fetch_one(pool)
        .await?,
    ))
}

pub async fn read(
    user: AuthenticatedUser,
    State(state): State<AppState>,
    Path(issue_id): Path<Uuid>,
) -> Result<Json<TicketTime>, AppError> {
    require_access(&state.pool, issue_id, user.id, false).await?;
    current(&state.pool, issue_id, user.id).await
}

pub async fn set_estimate(
    user: AuthenticatedUser,
    State(state): State<AppState>,
    Path(issue_id): Path<Uuid>,
    Json(minutes): Json<Option<i32>>,
) -> Result<Json<TicketTime>, AppError> {
    require_access(&state.pool, issue_id, user.id, true).await?;
    if let Some(minutes) = minutes {
        if minutes < 0 {
            return Err(AppError::BadRequest(
                "Estimate must be zero or more minutes".into(),
            ));
        }
        sqlx::query(
            "INSERT INTO issue_time_estimates (issue_id, original_minutes) VALUES ($1, $2)
             ON CONFLICT (issue_id) DO UPDATE SET original_minutes = EXCLUDED.original_minutes",
        )
        .bind(issue_id)
        .bind(minutes)
        .execute(&state.pool)
        .await?;
    } else {
        sqlx::query("DELETE FROM issue_time_estimates WHERE issue_id = $1")
            .bind(issue_id)
            .execute(&state.pool)
            .await?;
    }
    current(&state.pool, issue_id, user.id).await
}

/// Locks the issue and its project against archiving for the rest of the transaction.
/// The project is locked first: an import holds the project and then updates the issue,
/// so the opposite order would deadlock with it.
async fn lock_for_timer(
    tx: &mut Transaction<'_, Postgres>,
    issue_id: Uuid,
) -> Result<(), AppError> {
    let unavailable = || AppError::NotFound("Issue is unavailable".into());
    // Which project to lock; nothing is locked by this read.
    let project: Uuid = sqlx::query_scalar("SELECT project_id FROM issues WHERE id = $1")
        .bind(issue_id)
        .fetch_optional(&mut **tx)
        .await?
        .ok_or_else(unavailable)?;
    sqlx::query_scalar::<_, Uuid>(
        "SELECT id FROM projects WHERE id = $1 AND archived_at IS NULL FOR SHARE",
    )
    .bind(project)
    .fetch_optional(&mut **tx)
    .await?
    .ok_or_else(unavailable)?;
    sqlx::query_scalar::<_, Uuid>(
        "SELECT id FROM issues
         WHERE id = $1 AND project_id = $2 AND archived_at IS NULL
         FOR SHARE",
    )
    .bind(issue_id)
    .bind(project)
    .fetch_optional(&mut **tx)
    .await?
    .ok_or_else(unavailable)?;
    Ok(())
}

pub async fn start(
    user: AuthenticatedUser,
    State(state): State<AppState>,
    Path(issue_id): Path<Uuid>,
) -> Result<Json<TicketTime>, AppError> {
    require_access(&state.pool, issue_id, user.id, true).await?;
    let mut tx = state.pool.begin().await?;
    lock_for_timer(&mut tx, issue_id).await?;

    // Close timers on tickets the user can no longer access before reserving a new one.
    sqlx::query(
        "UPDATE issue_time_entries entry SET stopped_at = GREATEST(started_at, clock_timestamp())
         WHERE entry.user_id = $1 AND entry.stopped_at IS NULL AND NOT EXISTS (
           SELECT 1 FROM issues issue
           JOIN projects project ON project.id = issue.project_id
           JOIN workspace_members member ON member.workspace_id = project.workspace_id
           WHERE issue.id = entry.issue_id AND issue.archived_at IS NULL AND project.archived_at IS NULL
             AND member.user_id = $1 AND member.role <> 'Viewer'
         )",
    )
    .bind(user.id)
    .execute(&mut *tx)
    .await?;

    let inserted = sqlx::query(
        "INSERT INTO issue_time_entries (issue_id, user_id) VALUES ($1, $2)
         ON CONFLICT (user_id) WHERE stopped_at IS NULL DO NOTHING",
    )
    .bind(issue_id)
    .bind(user.id)
    .execute(&mut *tx)
    .await?;
    if inserted.rows_affected() == 0 {
        let running = sqlx::query_scalar::<_, Uuid>(
            "SELECT issue_id FROM issue_time_entries WHERE user_id = $1 AND stopped_at IS NULL",
        )
        .bind(user.id)
        .fetch_optional(&mut *tx)
        .await?;
        if running != Some(issue_id) {
            return Err(AppError::Conflict(
                "Another ticket has a running timer. Stop it before starting a new one.".into(),
            ));
        }
    }
    tx.commit().await?;
    current(&state.pool, issue_id, user.id).await
}

pub async fn stop(
    user: AuthenticatedUser,
    State(state): State<AppState>,
    Path(issue_id): Path<Uuid>,
) -> Result<Json<TicketTime>, AppError> {
    require_access(&state.pool, issue_id, user.id, false).await?;
    sqlx::query(
        "UPDATE issue_time_entries SET stopped_at = GREATEST(started_at, clock_timestamp())
         WHERE issue_id = $1 AND user_id = $2 AND stopped_at IS NULL",
    )
    .bind(issue_id)
    .bind(user.id)
    .execute(&state.pool)
    .await?;
    current(&state.pool, issue_id, user.id).await
}
