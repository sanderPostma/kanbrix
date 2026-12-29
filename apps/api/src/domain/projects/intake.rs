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
pub struct IntakeFormResponse {
    pub id: Uuid,
    pub project_id: Uuid,
    pub slug: String,
    pub title: String,
    pub description: Option<String>,
    pub default_status_id: Option<Uuid>,
    pub default_type: String,
    pub default_priority: String,
    pub is_public: bool,
    pub enabled: bool,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Serialize, sqlx::FromRow, ToSchema)]
pub struct PublicIntakeFormInfo {
    pub slug: String,
    pub title: String,
    pub description: Option<String>,
    pub project_name: String,
    pub project_key: String,
    pub default_type: String,
    pub default_priority: String,
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct CreateIntakeFormRequest {
    pub title: String,
    pub description: Option<String>,
    pub slug: Option<String>,
    pub default_status_id: Option<Uuid>,
    pub default_type: Option<String>,
    pub default_priority: Option<String>,
    pub is_public: Option<bool>,
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct UpdateIntakeFormRequest {
    pub title: Option<String>,
    pub description: Option<String>,
    pub default_status_id: Option<Uuid>,
    pub default_type: Option<String>,
    pub default_priority: Option<String>,
    pub is_public: Option<bool>,
    pub enabled: Option<bool>,
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct SubmitIntakeFormRequest {
    pub title: String,
    pub description: Option<String>,
    pub reporter_name: Option<String>,
    pub reporter_email: Option<String>,
    pub priority: Option<String>,
    pub r#type: Option<String>,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct SubmitIntakeFormResponse {
    pub identifier: String,
    pub issue_id: Uuid,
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

fn sanitize_slug(raw: &str) -> String {
    let base: String = raw
        .to_ascii_lowercase()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect();
    let trimmed = base
        .split('-')
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join("-");
    if trimmed.is_empty() {
        format!("form-{}", &Uuid::new_v4().to_string()[..8])
    } else {
        trimmed.chars().take(64).collect()
    }
}

pub async fn list_forms(
    user: AuthenticatedUser,
    Path(project_id): Path<Uuid>,
    State(state): State<AppState>,
) -> Result<Json<Vec<IntakeFormResponse>>, AppError> {
    project_access(&state.pool, project_id, user.id).await?;
    let rows = sqlx::query_as::<_, IntakeFormResponse>(
        r#"
        SELECT id, project_id, slug, title, description, default_status_id,
               default_type, default_priority, is_public, enabled, created_at, updated_at
        FROM project_intake_forms
        WHERE project_id = $1
        ORDER BY created_at DESC
        "#,
    )
    .bind(project_id)
    .fetch_all(&state.pool)
    .await
    .map_err(AppError::DatabaseError)?;
    Ok(Json(rows))
}

pub async fn create_form(
    user: AuthenticatedUser,
    Path(project_id): Path<Uuid>,
    State(state): State<AppState>,
    Json(req): Json<CreateIntakeFormRequest>,
) -> Result<(StatusCode, Json<IntakeFormResponse>), AppError> {
    let (_, role) = project_access(&state.pool, project_id, user.id).await?;
    if !role.can_manage_workspace() {
        return Err(AppError::Forbidden(
            "Only workspace owners and admins can create intake forms".into(),
        ));
    }
    let title = req.title.trim();
    if title.is_empty() || title.len() > 160 {
        return Err(AppError::ValidationError(
            "Form title must be 1-160 characters".into(),
        ));
    }
    let slug = req
        .slug
        .as_deref()
        .filter(|s| !s.trim().is_empty())
        .map(sanitize_slug)
        .unwrap_or_else(|| {
            format!(
                "{}-{}",
                sanitize_slug(title),
                &Uuid::new_v4().to_string()[..6]
            )
        });

    let row = sqlx::query_as::<_, IntakeFormResponse>(
        r#"
        INSERT INTO project_intake_forms (
            project_id, slug, title, description, default_status_id,
            default_type, default_priority, is_public, created_by
        )
        VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9)
        RETURNING id, project_id, slug, title, description, default_status_id,
                  default_type, default_priority, is_public, enabled, created_at, updated_at
        "#,
    )
    .bind(project_id)
    .bind(&slug)
    .bind(title)
    .bind(
        req.description
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty()),
    )
    .bind(req.default_status_id)
    .bind(req.default_type.as_deref().unwrap_or("Task"))
    .bind(req.default_priority.as_deref().unwrap_or("Medium"))
    .bind(req.is_public.unwrap_or(true))
    .bind(user.id)
    .fetch_one(&state.pool)
    .await
    .map_err(|e| match e {
        sqlx::Error::Database(ref db) if db.is_unique_violation() => {
            AppError::Conflict("An intake form with this slug already exists".into())
        }
        other => AppError::DatabaseError(other),
    })?;

    Ok((StatusCode::CREATED, Json(row)))
}

pub async fn update_form(
    user: AuthenticatedUser,
    Path((project_id, form_id)): Path<(Uuid, Uuid)>,
    State(state): State<AppState>,
    Json(req): Json<UpdateIntakeFormRequest>,
) -> Result<Json<IntakeFormResponse>, AppError> {
    let (_, role) = project_access(&state.pool, project_id, user.id).await?;
    if !role.can_manage_workspace() {
        return Err(AppError::Forbidden(
            "Only workspace owners and admins can update intake forms".into(),
        ));
    }
    let row = sqlx::query_as::<_, IntakeFormResponse>(
        r#"
        UPDATE project_intake_forms
        SET title = COALESCE($3, title),
            description = COALESCE($4, description),
            default_status_id = COALESCE($5, default_status_id),
            default_type = COALESCE($6, default_type),
            default_priority = COALESCE($7, default_priority),
            is_public = COALESCE($8, is_public),
            enabled = COALESCE($9, enabled),
            updated_at = NOW()
        WHERE id = $1 AND project_id = $2
        RETURNING id, project_id, slug, title, description, default_status_id,
                  default_type, default_priority, is_public, enabled, created_at, updated_at
        "#,
    )
    .bind(form_id)
    .bind(project_id)
    .bind(
        req.title
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty()),
    )
    .bind(req.description.as_deref().map(str::trim))
    .bind(req.default_status_id)
    .bind(req.default_type.as_deref())
    .bind(req.default_priority.as_deref())
    .bind(req.is_public)
    .bind(req.enabled)
    .fetch_optional(&state.pool)
    .await
    .map_err(AppError::DatabaseError)?
    .ok_or_else(|| AppError::NotFound("Intake form not found".into()))?;
    Ok(Json(row))
}

pub async fn delete_form(
    user: AuthenticatedUser,
    Path((project_id, form_id)): Path<(Uuid, Uuid)>,
    State(state): State<AppState>,
) -> Result<StatusCode, AppError> {
    let (_, role) = project_access(&state.pool, project_id, user.id).await?;
    if !role.can_manage_workspace() {
        return Err(AppError::Forbidden(
            "Only workspace owners and admins can delete intake forms".into(),
        ));
    }
    let deleted = sqlx::query("DELETE FROM project_intake_forms WHERE id = $1 AND project_id = $2")
        .bind(form_id)
        .bind(project_id)
        .execute(&state.pool)
        .await
        .map_err(AppError::DatabaseError)?;
    if deleted.rows_affected() == 0 {
        return Err(AppError::NotFound("Intake form not found".into()));
    }
    Ok(StatusCode::NO_CONTENT)
}

pub async fn get_public_form(
    Path(slug): Path<String>,
    State(state): State<AppState>,
) -> Result<Json<PublicIntakeFormInfo>, AppError> {
    let info = sqlx::query_as::<_, PublicIntakeFormInfo>(
        r#"
        SELECT f.slug, f.title, f.description,
               p.name AS project_name, p.project_key,
               f.default_type, f.default_priority
        FROM project_intake_forms f
        JOIN projects p ON p.id = f.project_id
        WHERE f.slug = $1 AND f.enabled AND f.is_public AND p.archived_at IS NULL
        "#,
    )
    .bind(slug.trim())
    .fetch_optional(&state.pool)
    .await
    .map_err(AppError::DatabaseError)?
    .ok_or_else(|| AppError::NotFound("Form not found or closed".into()))?;

    Ok(Json(info))
}

#[derive(sqlx::FromRow)]
struct FormSubmissionTarget {
    project_id: Uuid,
    default_status_id: Option<Uuid>,
    default_type: String,
    default_priority: String,
    created_by: Option<Uuid>,
    owner_id: Uuid,
}

pub async fn submit_public_form(
    Path(slug): Path<String>,
    State(state): State<AppState>,
    Json(req): Json<SubmitIntakeFormRequest>,
) -> Result<(StatusCode, Json<SubmitIntakeFormResponse>), AppError> {
    let title = req.title.trim();
    if title.len() < 2 || title.len() > 255 {
        return Err(AppError::ValidationError(
            "Title must be between 2 and 255 characters".into(),
        ));
    }

    let mut tx = state.pool.begin().await.map_err(AppError::DatabaseError)?;
    let form = sqlx::query_as::<_, FormSubmissionTarget>(
        r#"
        SELECT f.project_id, f.default_status_id, f.default_type, f.default_priority,
               f.created_by, w.owner_id
        FROM project_intake_forms f
        JOIN projects p ON p.id = f.project_id
        JOIN workspaces w ON w.id = p.workspace_id
        WHERE f.slug = $1 AND f.enabled AND f.is_public AND p.archived_at IS NULL
        "#,
    )
    .bind(slug.trim())
    .fetch_optional(&mut *tx)
    .await
    .map_err(AppError::DatabaseError)?
    .ok_or_else(|| AppError::NotFound("Form not found or closed".into()))?;

    let FormSubmissionTarget {
        project_id,
        default_status_id,
        default_type,
        default_priority,
        created_by,
        owner_id,
    } = form;

    let status_id: Uuid = match default_status_id {
        Some(id) => id,
        None => sqlx::query_scalar(
            "SELECT id FROM issue_statuses WHERE project_id = $1 ORDER BY position ASC LIMIT 1",
        )
        .bind(project_id)
        .fetch_one(&mut *tx)
        .await
        .map_err(AppError::DatabaseError)?,
    };

    let (project_key, next_num): (String, i32) = sqlx::query_as(
        "UPDATE projects SET issue_counter = issue_counter + 1 WHERE id = $1 RETURNING project_key, issue_counter",
    )
    .bind(project_id)
    .fetch_one(&mut *tx)
    .await
    .map_err(AppError::DatabaseError)?;

    let mut desc = req.description.unwrap_or_default().trim().to_string();
    let meta: Vec<String> = [
        req.reporter_name
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|n| format!("Submitted by: {n}")),
        req.reporter_email
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|e| format!("Contact: {e}")),
    ]
    .into_iter()
    .flatten()
    .collect();
    if !meta.is_empty() {
        if !desc.is_empty() {
            desc.push_str("\n\n---\n");
        }
        desc.push_str(&meta.join(" · "));
    }

    let max_pos: f64 = sqlx::query_scalar(
        "SELECT COALESCE(MAX(position), 0)::float8 FROM issues WHERE project_id = $1 AND status_id = $2",
    )
    .bind(project_id)
    .bind(status_id)
    .fetch_one(&mut *tx)
    .await
    .map_err(AppError::DatabaseError)?;

    let issue_type = req
        .r#type
        .as_deref()
        .filter(|t| matches!(*t, "Task" | "Bug" | "Story" | "Epic"))
        .unwrap_or(&default_type);
    let priority = req
        .priority
        .as_deref()
        .filter(|p| matches!(*p, "Lowest" | "Low" | "Medium" | "High" | "Urgent"))
        .unwrap_or(&default_priority);

    let issue_id: Uuid = sqlx::query_scalar(
        r#"
        INSERT INTO issues (
            project_id, issue_number, title, description, type, priority,
            status_id, reporter_id, position
        )
        VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9)
        RETURNING id
        "#,
    )
    .bind(project_id)
    .bind(next_num)
    .bind(title)
    .bind((!desc.is_empty()).then_some(desc))
    .bind(issue_type)
    .bind(priority)
    .bind(status_id)
    .bind(created_by.unwrap_or(owner_id))
    .bind(max_pos + 1000.0)
    .fetch_one(&mut *tx)
    .await
    .map_err(AppError::DatabaseError)?;

    tx.commit().await.map_err(AppError::DatabaseError)?;

    Ok((
        StatusCode::CREATED,
        Json(SubmitIntakeFormResponse {
            identifier: format!("{project_key}-{next_num}"),
            issue_id,
        }),
    ))
}
