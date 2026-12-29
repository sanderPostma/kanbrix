use axum::{
    extract::{Path, State},
    Json,
};
use chrono::{DateTime, Utc};
use serde::Serialize;
use sqlx::FromRow;
use uuid::Uuid;

use crate::common::{auth::AuthenticatedUser, error::AppError, state::AppState};

#[derive(Serialize, FromRow)]
pub struct AutomationExecution {
    id: i64,
    event: String,
    status: String,
    created_at: DateTime<Utc>,
}

pub async fn list_executions(
    user: AuthenticatedUser,
    State(state): State<AppState>,
    Path(issue_id): Path<Uuid>,
) -> Result<Json<Vec<AutomationExecution>>, AppError> {
    let workspace_id: Uuid = sqlx::query_scalar(
        "SELECT project.workspace_id
         FROM issues issue
         JOIN projects project ON project.id = issue.project_id
         JOIN workspace_members member ON member.workspace_id = project.workspace_id
         WHERE issue.id = $1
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
    .bind(user.id)
    .fetch_optional(&state.pool)
    .await?
    .ok_or_else(|| AppError::NotFound("Issue not found or access denied".into()))?;

    let rows = sqlx::query_as(
        "SELECT id, event, created_at,
                CASE WHEN delivered THEN 'delivered'
                     WHEN attempts >= 5 THEN 'failed'
                     WHEN destination = '' AND attempts = 0 THEN 'feed'
                     ELSE 'pending' END AS status
         FROM integration_events
         WHERE workspace_id = $1 AND issue_id = $2
         ORDER BY id DESC LIMIT 20",
    )
    .bind(workspace_id)
    .bind(issue_id)
    .fetch_all(&state.pool)
    .await?;
    Ok(Json(rows))
}
