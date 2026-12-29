use axum::{
    extract::{Path, State},
    http::StatusCode,
    Json,
};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use uuid::Uuid;

use crate::common::{
    auth::{AuthenticatedUser, WorkspaceRole},
    error::AppError,
    state::AppState,
};

#[derive(Debug, Serialize, sqlx::FromRow, ToSchema)]
pub struct MilestoneResponse {
    pub id: Uuid,
    pub project_id: Uuid,
    pub title: String,
    pub description: Option<String>,
    pub due_date: Option<DateTime<Utc>>,
    pub state: String,
    pub closed_at: Option<DateTime<Utc>>,
    pub open_issues: i64,
    pub closed_issues: i64,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct CreateMilestoneRequest {
    pub title: String,
    pub description: Option<String>,
    pub due_date: Option<DateTime<Utc>>,
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct UpdateMilestoneRequest {
    pub title: Option<String>,
    pub description: Option<String>,
    pub due_date: Option<DateTime<Utc>>,
    pub state: Option<String>,
}

async fn project_access(
    pool: &sqlx::PgPool,
    project_id: Uuid,
    user_id: Uuid,
) -> Result<(Uuid, WorkspaceRole), AppError> {
    let row: Option<(Uuid, String)> = sqlx::query_as(
        r#"
        SELECT p.workspace_id, wm.role
        FROM projects p
        JOIN workspace_members wm ON wm.workspace_id = p.workspace_id
        WHERE p.id = $1
          AND wm.user_id = $2
          AND (
              NOT p.is_private
              OR wm.role IN ('Owner', 'Admin')
              OR EXISTS (
                  SELECT 1 FROM project_members pm
                  WHERE pm.project_id = p.id AND pm.user_id = $2
              )
          )
        "#,
    )
    .bind(project_id)
    .bind(user_id)
    .fetch_optional(pool)
    .await
    .map_err(AppError::DatabaseError)?;
    let (workspace_id, role_str) =
        row.ok_or_else(|| AppError::NotFound("Project not found or access denied".into()))?;
    let role = WorkspaceRole::parse(&role_str)
        .ok_or_else(|| AppError::Internal("Unknown workspace role".into()))?;
    Ok((workspace_id, role))
}

pub async fn list_milestones(
    user: AuthenticatedUser,
    Path(project_id): Path<Uuid>,
    State(state): State<AppState>,
) -> Result<Json<Vec<MilestoneResponse>>, AppError> {
    project_access(&state.pool, project_id, user.id).await?;
    let rows = sqlx::query_as::<_, MilestoneResponse>(
        r#"
        SELECT m.id, m.project_id, m.title, m.description, m.due_date, m.state, m.closed_at,
               COUNT(i.id) FILTER (
                   WHERE workflow_category_bucket(m.project_id, s.category) <> 'Done'
               ) AS open_issues,
               COUNT(i.id) FILTER (
                   WHERE workflow_category_bucket(m.project_id, s.category) = 'Done'
               ) AS closed_issues,
               m.created_at, m.updated_at
        FROM project_milestones m
        LEFT JOIN issues i ON i.milestone_id = m.id AND i.archived_at IS NULL
        LEFT JOIN issue_statuses s ON s.id = i.status_id
        WHERE m.project_id = $1
        GROUP BY m.id
        ORDER BY
            CASE m.state WHEN 'open' THEN 0 ELSE 1 END,
            m.due_date ASC NULLS LAST,
            m.created_at DESC
        "#,
    )
    .bind(project_id)
    .fetch_all(&state.pool)
    .await
    .map_err(AppError::DatabaseError)?;
    Ok(Json(rows))
}

pub async fn create_milestone(
    user: AuthenticatedUser,
    Path(project_id): Path<Uuid>,
    State(state): State<AppState>,
    Json(req): Json<CreateMilestoneRequest>,
) -> Result<(StatusCode, Json<MilestoneResponse>), AppError> {
    let (_workspace_id, role) = project_access(&state.pool, project_id, user.id).await?;
    if !role.can_edit_project() {
        return Err(AppError::Forbidden(
            "Insufficient permissions to create milestones".into(),
        ));
    }
    let title = req.title.trim();
    if title.is_empty() || title.len() > 180 {
        return Err(AppError::ValidationError(
            "Milestone title must be between 1 and 180 characters".into(),
        ));
    }
    let description = req
        .description
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());

    let row = sqlx::query_as::<_, MilestoneResponse>(
        r#"
        INSERT INTO project_milestones (project_id, title, description, due_date)
        VALUES ($1, $2, $3, $4)
        RETURNING id, project_id, title, description, due_date, state, closed_at,
                  0::bigint AS open_issues, 0::bigint AS closed_issues, created_at, updated_at
        "#,
    )
    .bind(project_id)
    .bind(title)
    .bind(description)
    .bind(req.due_date)
    .fetch_one(&state.pool)
    .await
    .map_err(AppError::DatabaseError)?;

    Ok((StatusCode::CREATED, Json(row)))
}

pub async fn update_milestone(
    user: AuthenticatedUser,
    Path((project_id, milestone_id)): Path<(Uuid, Uuid)>,
    State(state): State<AppState>,
    Json(req): Json<UpdateMilestoneRequest>,
) -> Result<Json<MilestoneResponse>, AppError> {
    let (_workspace_id, role) = project_access(&state.pool, project_id, user.id).await?;
    if !role.can_edit_project() {
        return Err(AppError::Forbidden(
            "Insufficient permissions to update milestones".into(),
        ));
    }
    if let Some(ref title) = req.title {
        let trimmed = title.trim();
        if trimmed.is_empty() || trimmed.len() > 180 {
            return Err(AppError::ValidationError(
                "Milestone title must be between 1 and 180 characters".into(),
            ));
        }
    }
    if let Some(ref st) = req.state {
        if st != "open" && st != "closed" {
            return Err(AppError::ValidationError(
                "Milestone state must be 'open' or 'closed'".into(),
            ));
        }
    }

    let updated_id: Option<Uuid> = sqlx::query_scalar(
        r#"
        UPDATE project_milestones
        SET title = COALESCE($1, title),
            description = COALESCE($2, description),
            due_date = COALESCE($3, due_date),
            state = COALESCE($4, state),
            closed_at = CASE
                WHEN $4 = 'closed' AND closed_at IS NULL THEN NOW()
                WHEN $4 = 'open' THEN NULL
                ELSE closed_at
            END,
            updated_at = NOW()
        WHERE id = $5 AND project_id = $6
        RETURNING id
        "#,
    )
    .bind(req.title.as_deref().map(str::trim))
    .bind(req.description.as_deref().map(str::trim))
    .bind(req.due_date)
    .bind(req.state.as_deref())
    .bind(milestone_id)
    .bind(project_id)
    .fetch_optional(&state.pool)
    .await
    .map_err(AppError::DatabaseError)?;

    if updated_id.is_none() {
        return Err(AppError::NotFound("Milestone not found".into()));
    }

    let row = sqlx::query_as::<_, MilestoneResponse>(
        r#"
        SELECT m.id, m.project_id, m.title, m.description, m.due_date, m.state, m.closed_at,
               COUNT(i.id) FILTER (
                   WHERE workflow_category_bucket(m.project_id, s.category) <> 'Done'
               ) AS open_issues,
               COUNT(i.id) FILTER (
                   WHERE workflow_category_bucket(m.project_id, s.category) = 'Done'
               ) AS closed_issues,
               m.created_at, m.updated_at
        FROM project_milestones m
        LEFT JOIN issues i ON i.milestone_id = m.id AND i.archived_at IS NULL
        LEFT JOIN issue_statuses s ON s.id = i.status_id
        WHERE m.id = $1 AND m.project_id = $2
        GROUP BY m.id
        "#,
    )
    .bind(milestone_id)
    .bind(project_id)
    .fetch_one(&state.pool)
    .await
    .map_err(AppError::DatabaseError)?;

    Ok(Json(row))
}

pub async fn delete_milestone(
    user: AuthenticatedUser,
    Path((project_id, milestone_id)): Path<(Uuid, Uuid)>,
    State(state): State<AppState>,
) -> Result<StatusCode, AppError> {
    let (_workspace_id, role) = project_access(&state.pool, project_id, user.id).await?;
    if !role.can_manage_workspace() {
        return Err(AppError::Forbidden(
            "Only workspace owners and admins can delete milestones".into(),
        ));
    }
    let deleted = sqlx::query("DELETE FROM project_milestones WHERE id = $1 AND project_id = $2")
        .bind(milestone_id)
        .bind(project_id)
        .execute(&state.pool)
        .await
        .map_err(AppError::DatabaseError)?;
    if deleted.rows_affected() == 0 {
        return Err(AppError::NotFound("Milestone not found".into()));
    }
    Ok(StatusCode::NO_CONTENT)
}
