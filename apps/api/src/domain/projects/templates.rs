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
pub struct IssueTemplateResponse {
    pub id: Uuid,
    pub project_id: Uuid,
    pub name: String,
    pub description: Option<String>,
    pub issue_type: String,
    pub priority: String,
    pub default_title: String,
    pub default_description: String,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct CreateIssueTemplateRequest {
    pub name: String,
    pub description: Option<String>,
    pub issue_type: Option<String>,
    pub priority: Option<String>,
    pub default_title: Option<String>,
    pub default_description: Option<String>,
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct UpdateIssueTemplateRequest {
    pub name: Option<String>,
    pub description: Option<String>,
    pub issue_type: Option<String>,
    pub priority: Option<String>,
    pub default_title: Option<String>,
    pub default_description: Option<String>,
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

pub async fn list_templates(
    user: AuthenticatedUser,
    Path(project_id): Path<Uuid>,
    State(state): State<AppState>,
) -> Result<Json<Vec<IssueTemplateResponse>>, AppError> {
    project_access(&state.pool, project_id, user.id).await?;
    let rows = sqlx::query_as::<_, IssueTemplateResponse>(
        r#"
        SELECT id, project_id, name, description, issue_type, priority,
               default_title, default_description, created_at, updated_at
        FROM project_issue_templates
        WHERE project_id = $1
        ORDER BY name ASC
        "#,
    )
    .bind(project_id)
    .fetch_all(&state.pool)
    .await
    .map_err(AppError::DatabaseError)?;
    Ok(Json(rows))
}

pub async fn create_template(
    user: AuthenticatedUser,
    Path(project_id): Path<Uuid>,
    State(state): State<AppState>,
    Json(req): Json<CreateIssueTemplateRequest>,
) -> Result<(StatusCode, Json<IssueTemplateResponse>), AppError> {
    let (_, role) = project_access(&state.pool, project_id, user.id).await?;
    if role == WorkspaceRole::Viewer {
        return Err(AppError::Forbidden(
            "Viewers cannot create issue templates".into(),
        ));
    }
    let name = req.name.trim();
    if name.is_empty() || name.len() > 120 {
        return Err(AppError::ValidationError(
            "Template name must be between 1 and 120 characters".into(),
        ));
    }
    let issue_type = req.issue_type.unwrap_or_else(|| "Task".into());
    let priority = req.priority.unwrap_or_else(|| "Medium".into());
    let default_title = req.default_title.unwrap_or_default();
    let default_description = req.default_description.unwrap_or_default();
    let description = req
        .description
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);

    let row = sqlx::query_as::<_, IssueTemplateResponse>(
        r#"
        INSERT INTO project_issue_templates (
            project_id, name, description, issue_type, priority,
            default_title, default_description, created_by
        )
        VALUES ($1, $2, $3, $4, $5, $6, $7, $8)
        RETURNING id, project_id, name, description, issue_type, priority,
                  default_title, default_description, created_at, updated_at
        "#,
    )
    .bind(project_id)
    .bind(name)
    .bind(description)
    .bind(&issue_type)
    .bind(&priority)
    .bind(&default_title)
    .bind(&default_description)
    .bind(user.id)
    .fetch_one(&state.pool)
    .await
    .map_err(|e| match e {
        sqlx::Error::Database(ref db) if db.is_unique_violation() => {
            AppError::Conflict("A template with this name already exists".into())
        }
        other => AppError::DatabaseError(other),
    })?;

    Ok((StatusCode::CREATED, Json(row)))
}

pub async fn update_template(
    user: AuthenticatedUser,
    Path((project_id, template_id)): Path<(Uuid, Uuid)>,
    State(state): State<AppState>,
    Json(req): Json<UpdateIssueTemplateRequest>,
) -> Result<Json<IssueTemplateResponse>, AppError> {
    let (_, role) = project_access(&state.pool, project_id, user.id).await?;
    if role == WorkspaceRole::Viewer {
        return Err(AppError::Forbidden(
            "Viewers cannot update issue templates".into(),
        ));
    }
    if let Some(ref name) = req.name {
        let trimmed = name.trim();
        if trimmed.is_empty() || trimmed.len() > 120 {
            return Err(AppError::ValidationError(
                "Template name must be between 1 and 120 characters".into(),
            ));
        }
    }

    let row = sqlx::query_as::<_, IssueTemplateResponse>(
        r#"
        UPDATE project_issue_templates
        SET name = COALESCE($3, name),
            description = COALESCE($4, description),
            issue_type = COALESCE($5, issue_type),
            priority = COALESCE($6, priority),
            default_title = COALESCE($7, default_title),
            default_description = COALESCE($8, default_description),
            updated_at = NOW()
        WHERE id = $1 AND project_id = $2
        RETURNING id, project_id, name, description, issue_type, priority,
                  default_title, default_description, created_at, updated_at
        "#,
    )
    .bind(template_id)
    .bind(project_id)
    .bind(req.name.as_deref().map(str::trim))
    .bind(req.description.as_deref().map(str::trim))
    .bind(req.issue_type.as_deref())
    .bind(req.priority.as_deref())
    .bind(req.default_title.as_deref())
    .bind(req.default_description.as_deref())
    .fetch_optional(&state.pool)
    .await
    .map_err(AppError::DatabaseError)?
    .ok_or_else(|| AppError::NotFound("Template not found".into()))?;

    Ok(Json(row))
}

pub async fn delete_template(
    user: AuthenticatedUser,
    Path((project_id, template_id)): Path<(Uuid, Uuid)>,
    State(state): State<AppState>,
) -> Result<StatusCode, AppError> {
    let (_, role) = project_access(&state.pool, project_id, user.id).await?;
    if role == WorkspaceRole::Viewer {
        return Err(AppError::Forbidden(
            "Viewers cannot delete issue templates".into(),
        ));
    }
    let deleted =
        sqlx::query("DELETE FROM project_issue_templates WHERE id = $1 AND project_id = $2")
            .bind(template_id)
            .bind(project_id)
            .execute(&state.pool)
            .await
            .map_err(AppError::DatabaseError)?;
    if deleted.rows_affected() == 0 {
        return Err(AppError::NotFound("Template not found".into()));
    }
    Ok(StatusCode::NO_CONTENT)
}
