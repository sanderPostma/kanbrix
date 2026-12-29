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
pub struct ComponentResponse {
    pub id: Uuid,
    pub project_id: Uuid,
    pub name: String,
    pub description: Option<String>,
    pub lead_user_id: Option<Uuid>,
    pub lead_name: Option<String>,
    pub issue_count: i64,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct CreateComponentRequest {
    pub name: String,
    pub description: Option<String>,
    pub lead_user_id: Option<Uuid>,
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct UpdateComponentRequest {
    pub name: Option<String>,
    pub description: Option<String>,
    pub lead_user_id: Option<Option<Uuid>>,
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

pub async fn list_components(
    user: AuthenticatedUser,
    Path(project_id): Path<Uuid>,
    State(state): State<AppState>,
) -> Result<Json<Vec<ComponentResponse>>, AppError> {
    project_access(&state.pool, project_id, user.id).await?;
    let rows = sqlx::query_as::<_, ComponentResponse>(
        r#"
        SELECT c.id, c.project_id, c.name, c.description, c.lead_user_id,
               u.name AS lead_name,
               COUNT(i.id)::bigint AS issue_count,
               c.created_at, c.updated_at
        FROM project_components c
        LEFT JOIN users u ON u.id = c.lead_user_id
        LEFT JOIN issues i ON i.component_id = c.id AND i.archived_at IS NULL
        WHERE c.project_id = $1
        GROUP BY c.id, u.name
        ORDER BY c.name ASC
        "#,
    )
    .bind(project_id)
    .fetch_all(&state.pool)
    .await
    .map_err(AppError::DatabaseError)?;
    Ok(Json(rows))
}

pub async fn create_component(
    user: AuthenticatedUser,
    Path(project_id): Path<Uuid>,
    State(state): State<AppState>,
    Json(req): Json<CreateComponentRequest>,
) -> Result<(StatusCode, Json<ComponentResponse>), AppError> {
    let (workspace_id, role) = project_access(&state.pool, project_id, user.id).await?;
    if role == WorkspaceRole::Viewer {
        return Err(AppError::Forbidden(
            "Viewers cannot create components".into(),
        ));
    }
    let name = req.name.trim();
    if name.is_empty() || name.len() > 120 {
        return Err(AppError::ValidationError(
            "Component name must be 1-120 characters".into(),
        ));
    }
    if let Some(lead_id) = req.lead_user_id {
        let member: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM workspace_members WHERE workspace_id = $1 AND user_id = $2)",
        )
        .bind(workspace_id)
        .bind(lead_id)
        .fetch_one(&state.pool)
        .await
        .map_err(AppError::DatabaseError)?;
        if !member {
            return Err(AppError::BadRequest(
                "Component lead must be a member of this workspace".into(),
            ));
        }
    }
    let description = req
        .description
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);

    let id: Uuid = sqlx::query_scalar(
        r#"
        INSERT INTO project_components (project_id, name, description, lead_user_id)
        VALUES ($1, $2, $3, $4)
        RETURNING id
        "#,
    )
    .bind(project_id)
    .bind(name)
    .bind(description)
    .bind(req.lead_user_id)
    .fetch_one(&state.pool)
    .await
    .map_err(|e| match e {
        sqlx::Error::Database(ref db) if db.is_unique_violation() => {
            AppError::Conflict("A component with this name already exists".into())
        }
        other => AppError::DatabaseError(other),
    })?;

    let row = sqlx::query_as::<_, ComponentResponse>(
        r#"
        SELECT c.id, c.project_id, c.name, c.description, c.lead_user_id,
               u.name AS lead_name, 0::bigint AS issue_count, c.created_at, c.updated_at
        FROM project_components c
        LEFT JOIN users u ON u.id = c.lead_user_id
        WHERE c.id = $1
        "#,
    )
    .bind(id)
    .fetch_one(&state.pool)
    .await
    .map_err(AppError::DatabaseError)?;

    Ok((StatusCode::CREATED, Json(row)))
}

pub async fn update_component(
    user: AuthenticatedUser,
    Path((project_id, component_id)): Path<(Uuid, Uuid)>,
    State(state): State<AppState>,
    Json(req): Json<UpdateComponentRequest>,
) -> Result<Json<ComponentResponse>, AppError> {
    let (workspace_id, role) = project_access(&state.pool, project_id, user.id).await?;
    if role == WorkspaceRole::Viewer {
        return Err(AppError::Forbidden(
            "Viewers cannot update components".into(),
        ));
    }
    if let Some(Some(lead_id)) = req.lead_user_id {
        let member: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM workspace_members WHERE workspace_id = $1 AND user_id = $2)",
        )
        .bind(workspace_id)
        .bind(lead_id)
        .fetch_one(&state.pool)
        .await
        .map_err(AppError::DatabaseError)?;
        if !member {
            return Err(AppError::BadRequest(
                "Component lead must be a member of this workspace".into(),
            ));
        }
    }
    let updated: Option<Uuid> = sqlx::query_scalar(
        r#"
        UPDATE project_components
        SET name = COALESCE($3, name),
            description = COALESCE($4, description),
            lead_user_id = CASE WHEN $5 THEN $6 ELSE lead_user_id END,
            updated_at = NOW()
        WHERE id = $1 AND project_id = $2
        RETURNING id
        "#,
    )
    .bind(component_id)
    .bind(project_id)
    .bind(req.name.as_deref().map(str::trim).filter(|s| !s.is_empty()))
    .bind(req.description.as_deref().map(str::trim))
    .bind(req.lead_user_id.is_some())
    .bind(req.lead_user_id.flatten())
    .fetch_optional(&state.pool)
    .await
    .map_err(AppError::DatabaseError)?;
    if updated.is_none() {
        return Err(AppError::NotFound("Component not found".into()));
    }

    let row = sqlx::query_as::<_, ComponentResponse>(
        r#"
        SELECT c.id, c.project_id, c.name, c.description, c.lead_user_id,
               u.name AS lead_name,
               COUNT(i.id)::bigint AS issue_count,
               c.created_at, c.updated_at
        FROM project_components c
        LEFT JOIN users u ON u.id = c.lead_user_id
        LEFT JOIN issues i ON i.component_id = c.id AND i.archived_at IS NULL
        WHERE c.id = $1
        GROUP BY c.id, u.name
        "#,
    )
    .bind(component_id)
    .fetch_one(&state.pool)
    .await
    .map_err(AppError::DatabaseError)?;

    Ok(Json(row))
}

pub async fn delete_component(
    user: AuthenticatedUser,
    Path((project_id, component_id)): Path<(Uuid, Uuid)>,
    State(state): State<AppState>,
) -> Result<StatusCode, AppError> {
    let (_, role) = project_access(&state.pool, project_id, user.id).await?;
    if !role.can_manage_workspace() {
        return Err(AppError::Forbidden(
            "Only workspace owners and admins can delete components".into(),
        ));
    }
    let deleted = sqlx::query("DELETE FROM project_components WHERE id = $1 AND project_id = $2")
        .bind(component_id)
        .bind(project_id)
        .execute(&state.pool)
        .await
        .map_err(AppError::DatabaseError)?;
    if deleted.rows_affected() == 0 {
        return Err(AppError::NotFound("Component not found".into()));
    }
    Ok(StatusCode::NO_CONTENT)
}
