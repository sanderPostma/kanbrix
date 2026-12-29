use crate::common::{auth::AuthenticatedUser, error::AppError, state::AppState};
use crate::domain::notifications::mentions::{notify_new_mentions, MentionTarget};
use axum::{
    extract::{Path, State},
    http::StatusCode,
    Json,
};
use chrono::{DateTime, Utc};
use rand::RngCore;
use serde::{Deserialize, Serialize};
use sqlx::FromRow;
use uuid::Uuid;

#[derive(Debug, Serialize, Deserialize, FromRow)]
pub struct DocPage {
    pub id: Uuid,
    pub project_id: Uuid,
    pub parent_id: Option<Uuid>,
    pub title: String,
    pub content: String,
    pub position: f64,
    pub share_enabled: bool,
    pub share_token: Option<String>,
    pub share_access: String,
    pub created_by: Option<Uuid>,
    pub created_by_name: Option<String>,
    pub updated_by: Option<Uuid>,
    pub updated_by_name: Option<String>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Serialize, FromRow)]
pub struct DocComment {
    pub id: Uuid,
    pub doc_id: Uuid,
    pub project_id: Uuid,
    pub author_user_id: Option<Uuid>,
    pub author_name: String,
    pub quote: Option<String>,
    pub body: String,
    pub resolved: bool,
    pub resolved_by: Option<Uuid>,
    pub resolved_at: Option<DateTime<Utc>>,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Serialize, FromRow)]
pub struct PublicDocVersionSummary {
    pub id: Uuid,
    pub version_number: i32,
    pub title: String,
    pub created_by_name: Option<String>,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Serialize)]
pub struct PublicDocResponse {
    pub id: Uuid,
    pub project_name: String,
    pub title: String,
    pub content: String,
    pub share_access: String,
    pub updated_by_name: Option<String>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    pub comments: Vec<DocComment>,
    pub versions: Vec<PublicDocVersionSummary>,
}

#[derive(Debug, Serialize, FromRow)]
pub struct DocVersion {
    pub id: Uuid,
    pub doc_id: Uuid,
    pub project_id: Uuid,
    pub version_number: i32,
    pub title: String,
    pub content: String,
    pub created_by: Option<Uuid>,
    pub created_by_name: Option<String>,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Deserialize)]
pub struct CreateDocRequest {
    pub title: String,
    #[serde(default)]
    pub content: String,
    #[serde(default)]
    pub parent_id: Option<Uuid>,
}

#[derive(Debug, Deserialize)]
pub struct UpdateDocRequest {
    pub title: Option<String>,
    pub content: Option<String>,
    #[serde(default)]
    pub parent_id: Option<Option<Uuid>>,
    #[serde(default)]
    pub expected_updated_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Deserialize)]
pub struct MoveDocRequest {
    pub target_project_id: Uuid,
}

#[derive(Debug, Deserialize)]
pub struct UpdateDocShareRequest {
    pub share_enabled: Option<bool>,
    pub share_access: Option<String>,
    #[serde(default)]
    pub regenerate_token: bool,
}

#[derive(Debug, Deserialize)]
pub struct CreateDocCommentRequest {
    pub body: String,
    #[serde(default)]
    pub quote: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct UpdateDocCommentRequest {
    pub resolved: Option<bool>,
    pub body: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct UpdatePublicDocRequest {
    pub title: Option<String>,
    pub content: Option<String>,
    pub author_name: String,
    #[serde(default)]
    pub expected_updated_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Deserialize)]
pub struct CreatePublicDocCommentRequest {
    pub author_name: String,
    pub body: String,
    #[serde(default)]
    pub quote: Option<String>,
}

fn generate_share_token() -> String {
    let mut bytes = [0u8; 24];
    rand::thread_rng().fill_bytes(&mut bytes);
    hex::encode(bytes)
}

fn validate_share_access(access: &str) -> Result<&'static str, AppError> {
    match access.trim().to_ascii_lowercase().as_str() {
        "view" => Ok("view"),
        "comment" => Ok("comment"),
        "edit" => Ok("edit"),
        _ => Err(AppError::ValidationError(
            "share_access must be one of: view, comment, edit".into(),
        )),
    }
}

fn validate_guest_name(raw: &str) -> Result<String, AppError> {
    let name = raw.trim();
    if name.is_empty() {
        return Err(AppError::ValidationError(
            "Please enter your name before submitting".into(),
        ));
    }
    if name.chars().count() > 120 {
        return Err(AppError::ValidationError(
            "Name must be at most 120 characters".into(),
        ));
    }
    Ok(name.to_string())
}

fn validate_comment_body(raw: &str) -> Result<String, AppError> {
    let body = raw.trim();
    if body.is_empty() {
        return Err(AppError::ValidationError("Comment cannot be empty".into()));
    }
    if body.len() > 10_000 {
        return Err(AppError::ValidationError(
            "Comment exceeds 10,000 characters".into(),
        ));
    }
    Ok(body.to_string())
}

fn normalize_quote(raw: Option<String>) -> Result<Option<String>, AppError> {
    let Some(text) = raw else {
        return Ok(None);
    };
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    if trimmed.len() > 2_000 {
        return Err(AppError::ValidationError(
            "Highlighted quote exceeds 2,000 characters".into(),
        ));
    }
    Ok(Some(trimmed.to_string()))
}

async fn project_role(
    conn: &mut sqlx::PgConnection,
    project_id: Uuid,
    user_id: Uuid,
) -> Result<String, AppError> {
    sqlx::query_scalar::<_, String>(
        "SELECT m.role
         FROM projects p
         JOIN workspace_members m ON m.workspace_id = p.workspace_id AND m.user_id = $2
         WHERE p.id = $1
           AND (
               NOT p.is_private
               OR m.role IN ('Owner', 'Admin')
               OR EXISTS (
                   SELECT 1 FROM project_members pm
                   WHERE pm.project_id = p.id AND pm.user_id = $2
               )
           )",
    )
    .bind(project_id)
    .bind(user_id)
    .fetch_optional(conn)
    .await?
    .ok_or_else(|| AppError::NotFound("Project unavailable".into()))
}

async fn record_version(
    conn: &mut sqlx::PgConnection,
    doc_id: Uuid,
    project_id: Uuid,
    title: &str,
    content: &str,
    user_id: Option<Uuid>,
    guest_author_name: Option<&str>,
) -> Result<(), AppError> {
    let next_version: i32 = sqlx::query_scalar(
        "SELECT COALESCE(MAX(version_number), 0) + 1 FROM project_doc_versions WHERE doc_id = $1",
    )
    .bind(doc_id)
    .fetch_one(&mut *conn)
    .await?;

    sqlx::query(
        "INSERT INTO project_doc_versions
            (doc_id, project_id, version_number, title, content, created_by, created_by_guest_name)
         VALUES ($1, $2, $3, $4, $5, $6, $7)",
    )
    .bind(doc_id)
    .bind(project_id)
    .bind(next_version)
    .bind(title)
    .bind(content)
    .bind(user_id)
    .bind(guest_author_name)
    .execute(&mut *conn)
    .await?;

    Ok(())
}

async fn fetch_doc(
    conn: &mut sqlx::PgConnection,
    project_id: Uuid,
    doc_id: Uuid,
    for_update: bool,
) -> Result<DocPage, AppError> {
    let mut query = sqlx::QueryBuilder::<sqlx::Postgres>::new(
        "SELECT d.id, d.project_id, d.parent_id, d.title, d.content, d.position,
                d.share_enabled, d.share_token, d.share_access,
                d.created_by, uc.name AS created_by_name,
                d.updated_by, COALESCE(uu.name, d.updated_by_guest_name) AS updated_by_name,
                d.created_at, d.updated_at
         FROM project_docs d
         LEFT JOIN users uc ON uc.id = d.created_by
         LEFT JOIN users uu ON uu.id = d.updated_by
         WHERE d.project_id = $1 AND d.id = $2",
    );
    if for_update {
        query.push(" FOR UPDATE OF d");
    }
    query
        .build_query_as::<DocPage>()
        .bind(project_id)
        .bind(doc_id)
        .fetch_optional(conn)
        .await?
        .ok_or_else(|| AppError::NotFound("Document not found".into()))
}

pub async fn list(
    user: AuthenticatedUser,
    State(state): State<AppState>,
    Path(project_id): Path<Uuid>,
) -> Result<Json<Vec<DocPage>>, AppError> {
    let mut conn = state.pool.acquire().await?;
    project_role(&mut conn, project_id, user.id).await?;
    let stamp: (i64, Option<DateTime<Utc>>) =
        sqlx::query_as("SELECT COUNT(*), MAX(updated_at) FROM project_docs WHERE project_id = $1")
            .bind(project_id)
            .fetch_one(&mut *conn)
            .await?;
    let cache_key = format!(
        "kanbrix:v1:docs:{}:{}:{}",
        project_id,
        stamp.0,
        stamp.1.map(|ts| ts.timestamp_micros()).unwrap_or(0)
    );
    if let Some(cached) = state.cache.get::<Vec<DocPage>>(&cache_key).await {
        return Ok(Json(cached));
    }
    let docs = sqlx::query_as::<_, DocPage>(
        "SELECT d.id, d.project_id, d.parent_id, d.title, d.content, d.position,
                d.share_enabled, d.share_token, d.share_access,
                d.created_by, uc.name AS created_by_name,
                d.updated_by, COALESCE(uu.name, d.updated_by_guest_name) AS updated_by_name,
                d.created_at, d.updated_at
         FROM project_docs d
         LEFT JOIN users uc ON uc.id = d.created_by
         LEFT JOIN users uu ON uu.id = d.updated_by
         WHERE d.project_id = $1
         ORDER BY d.position ASC, d.created_at ASC",
    )
    .bind(project_id)
    .fetch_all(&mut *conn)
    .await?;
    state.cache.put(&cache_key, &docs).await;
    Ok(Json(docs))
}

pub async fn create(
    user: AuthenticatedUser,
    State(state): State<AppState>,
    Path(project_id): Path<Uuid>,
    Json(payload): Json<CreateDocRequest>,
) -> Result<(StatusCode, Json<DocPage>), AppError> {
    let title = payload.title.trim();
    if title.is_empty() || title.len() > 255 {
        return Err(AppError::BadRequest(
            "Title must be between 1 and 255 characters".into(),
        ));
    }

    let mut tx = state.pool.begin().await?;
    let role = project_role(&mut tx, project_id, user.id).await?;
    if role == "Viewer" {
        return Err(AppError::Forbidden(
            "Viewers cannot create project documentation".into(),
        ));
    }

    if let Some(parent_id) = payload.parent_id {
        let parent_exists = sqlx::query_scalar::<_, bool>(
            "SELECT EXISTS(SELECT 1 FROM project_docs WHERE id = $1 AND project_id = $2)",
        )
        .bind(parent_id)
        .bind(project_id)
        .fetch_one(&mut *tx)
        .await?;
        if !parent_exists {
            return Err(AppError::BadRequest(
                "Parent page not found in project".into(),
            ));
        }
    }

    let next_pos: f64 = sqlx::query_scalar(
        "SELECT COALESCE(MAX(position), 0)::float8 + 1000.0 FROM project_docs WHERE project_id = $1",
    )
    .bind(project_id)
    .fetch_one(&mut *tx)
    .await?;

    let id: Uuid = sqlx::query_scalar(
        "INSERT INTO project_docs (project_id, parent_id, title, content, position, created_by, updated_by)
         VALUES ($1, $2, $3, $4, $5, $6, $6)
         RETURNING id",
    )
    .bind(project_id)
    .bind(payload.parent_id)
    .bind(title)
    .bind(&payload.content)
    .bind(next_pos)
    .bind(user.id)
    .fetch_one(&mut *tx)
    .await?;

    record_version(
        &mut tx,
        id,
        project_id,
        title,
        &payload.content,
        Some(user.id),
        None,
    )
    .await?;

    notify_new_mentions(
        &mut tx,
        user.id,
        project_id,
        MentionTarget::Doc { id, title },
        "",
        &payload.content,
    )
    .await?;
    let doc = fetch_doc(&mut tx, project_id, id, false).await?;
    tx.commit().await?;
    Ok((StatusCode::CREATED, Json(doc)))
}

pub async fn update(
    user: AuthenticatedUser,
    State(state): State<AppState>,
    Path((project_id, doc_id)): Path<(Uuid, Uuid)>,
    Json(payload): Json<UpdateDocRequest>,
) -> Result<Json<DocPage>, AppError> {
    let mut tx = state.pool.begin().await?;
    let role = project_role(&mut tx, project_id, user.id).await?;
    if role == "Viewer" {
        return Err(AppError::Forbidden(
            "Viewers cannot edit project documentation".into(),
        ));
    }

    let existing = fetch_doc(&mut tx, project_id, doc_id, true).await?;

    if let Some(expected) = payload.expected_updated_at {
        if existing.updated_at.timestamp_millis() != expected.timestamp_millis() {
            return Err(AppError::Conflict(
                "This document was modified by someone else. Reload to see the latest version before saving."
                    .into(),
            ));
        }
    }

    let title = match payload.title {
        Some(t) => {
            let trimmed = t.trim().to_string();
            if trimmed.is_empty() || trimmed.len() > 255 {
                return Err(AppError::BadRequest(
                    "Title must be between 1 and 255 characters".into(),
                ));
            }
            trimmed
        }
        None => existing.title,
    };

    let content = payload.content.as_deref().unwrap_or(&existing.content);
    let parent_id = match payload.parent_id {
        Some(Some(pid)) => {
            if pid == doc_id {
                return Err(AppError::BadRequest(
                    "A page cannot be its own parent".into(),
                ));
            }
            let parent_exists = sqlx::query_scalar::<_, bool>(
                "SELECT EXISTS(SELECT 1 FROM project_docs WHERE id = $1 AND project_id = $2)",
            )
            .bind(pid)
            .bind(project_id)
            .fetch_one(&mut *tx)
            .await?;
            if !parent_exists {
                return Err(AppError::BadRequest(
                    "Parent page not found in project".into(),
                ));
            }
            let creates_cycle = sqlx::query_scalar::<_, bool>(
                r#"
                WITH RECURSIVE ancestors AS (
                    SELECT id, parent_id FROM project_docs WHERE id = $1 AND project_id = $2
                    UNION ALL
                    SELECT d.id, d.parent_id FROM project_docs d
                    JOIN ancestors a ON d.id = a.parent_id
                    WHERE d.project_id = $2
                )
                SELECT EXISTS(SELECT 1 FROM ancestors WHERE id = $3)
                "#,
            )
            .bind(pid)
            .bind(project_id)
            .bind(doc_id)
            .fetch_one(&mut *tx)
            .await?;
            if creates_cycle {
                return Err(AppError::BadRequest(
                    "A page cannot be moved under one of its descendants".into(),
                ));
            }
            Some(pid)
        }
        Some(None) => None,
        None => existing.parent_id,
    };

    sqlx::query(
        "UPDATE project_docs
         SET title = $1, content = $2, parent_id = $3, updated_by = $4, updated_by_guest_name = NULL, updated_at = NOW()
         WHERE project_id = $5 AND id = $6",
    )
    .bind(&title)
    .bind(content)
    .bind(parent_id)
    .bind(user.id)
    .bind(project_id)
    .bind(doc_id)
    .execute(&mut *tx)
    .await?;

    record_version(
        &mut tx,
        doc_id,
        project_id,
        &title,
        content,
        Some(user.id),
        None,
    )
    .await?;

    notify_new_mentions(
        &mut tx,
        user.id,
        project_id,
        MentionTarget::Doc {
            id: doc_id,
            title: &title,
        },
        &existing.content,
        content,
    )
    .await?;
    let updated = fetch_doc(&mut tx, project_id, doc_id, false).await?;
    tx.commit().await?;
    Ok(Json(updated))
}

pub async fn remove(
    user: AuthenticatedUser,
    State(state): State<AppState>,
    Path((project_id, doc_id)): Path<(Uuid, Uuid)>,
) -> Result<StatusCode, AppError> {
    let mut tx = state.pool.begin().await?;
    let role = project_role(&mut tx, project_id, user.id).await?;
    let existing = fetch_doc(&mut tx, project_id, doc_id, false).await?;

    let is_project_admin = sqlx::query_scalar::<_, bool>(
        "SELECT EXISTS(SELECT 1 FROM project_members WHERE project_id = $1 AND user_id = $2 AND role = 'Admin')",
    )
    .bind(project_id)
    .bind(user.id)
    .fetch_one(&mut *tx)
    .await?;

    let can_delete = matches!(role.as_str(), "Owner" | "Admin")
        || is_project_admin
        || (role != "Viewer" && existing.created_by == Some(user.id));
    if !can_delete {
        return Err(AppError::Forbidden(
            "Only workspace owners, admins, or the page author can delete this page".into(),
        ));
    }

    sqlx::query("DELETE FROM project_docs WHERE project_id = $1 AND id = $2")
        .bind(project_id)
        .bind(doc_id)
        .execute(&mut *tx)
        .await?;

    tx.commit().await?;
    Ok(StatusCode::NO_CONTENT)
}

pub async fn list_versions(
    user: AuthenticatedUser,
    State(state): State<AppState>,
    Path((project_id, doc_id)): Path<(Uuid, Uuid)>,
) -> Result<Json<Vec<DocVersion>>, AppError> {
    let mut conn = state.pool.acquire().await?;
    project_role(&mut conn, project_id, user.id).await?;
    fetch_doc(&mut conn, project_id, doc_id, false).await?;

    let versions = sqlx::query_as::<_, DocVersion>(
        "SELECT v.id, v.doc_id, v.project_id, v.version_number, v.title, v.content,
                v.created_by, COALESCE(u.name, v.created_by_guest_name) AS created_by_name, v.created_at
         FROM project_doc_versions v
         LEFT JOIN users u ON u.id = v.created_by
         WHERE v.project_id = $1 AND v.doc_id = $2
         ORDER BY v.version_number DESC",
    )
    .bind(project_id)
    .bind(doc_id)
    .fetch_all(&mut *conn)
    .await?;

    Ok(Json(versions))
}

pub async fn restore_version(
    user: AuthenticatedUser,
    State(state): State<AppState>,
    Path((project_id, doc_id, version_id)): Path<(Uuid, Uuid, Uuid)>,
) -> Result<Json<DocPage>, AppError> {
    let mut tx = state.pool.begin().await?;
    let role = project_role(&mut tx, project_id, user.id).await?;
    if role == "Viewer" {
        return Err(AppError::Forbidden(
            "Viewers cannot restore documentation versions".into(),
        ));
    }

    fetch_doc(&mut tx, project_id, doc_id, true).await?;

    let version = sqlx::query_as::<_, DocVersion>(
        "SELECT v.id, v.doc_id, v.project_id, v.version_number, v.title, v.content,
                v.created_by, COALESCE(u.name, v.created_by_guest_name) AS created_by_name, v.created_at
         FROM project_doc_versions v
         LEFT JOIN users u ON u.id = v.created_by
         WHERE v.project_id = $1 AND v.doc_id = $2 AND v.id = $3",
    )
    .bind(project_id)
    .bind(doc_id)
    .bind(version_id)
    .fetch_optional(&mut *tx)
    .await?
    .ok_or_else(|| AppError::NotFound("Document version not found".into()))?;

    sqlx::query(
        "UPDATE project_docs
         SET title = $1, content = $2, updated_by = $3, updated_by_guest_name = NULL, updated_at = NOW()
         WHERE project_id = $4 AND id = $5",
    )
    .bind(&version.title)
    .bind(&version.content)
    .bind(user.id)
    .bind(project_id)
    .bind(doc_id)
    .execute(&mut *tx)
    .await?;

    record_version(
        &mut tx,
        doc_id,
        project_id,
        &version.title,
        &version.content,
        Some(user.id),
        None,
    )
    .await?;

    let updated = fetch_doc(&mut tx, project_id, doc_id, false).await?;
    tx.commit().await?;
    Ok(Json(updated))
}

pub async fn move_doc(
    user: AuthenticatedUser,
    State(state): State<AppState>,
    Path((project_id, doc_id)): Path<(Uuid, Uuid)>,
    Json(payload): Json<MoveDocRequest>,
) -> Result<Json<DocPage>, AppError> {
    if payload.target_project_id == project_id {
        return Err(AppError::BadRequest(
            "Document is already in the selected project".into(),
        ));
    }

    let mut tx = state.pool.begin().await?;
    let (workspace_id, role): (Uuid, String) = sqlx::query_as(
        "SELECT p.workspace_id, m.role
         FROM projects p
         JOIN workspace_members m ON m.workspace_id = p.workspace_id AND m.user_id = $2
         WHERE p.id = $1",
    )
    .bind(project_id)
    .bind(user.id)
    .fetch_optional(&mut *tx)
    .await?
    .ok_or_else(|| AppError::NotFound("Project unavailable".into()))?;

    if role == "Viewer" {
        return Err(AppError::Forbidden(
            "Viewers cannot move project documentation".into(),
        ));
    }

    let target_exists = sqlx::query_scalar::<_, bool>(
        "SELECT EXISTS(
            SELECT 1 FROM projects
            WHERE id = $1 AND workspace_id = $2 AND archived_at IS NULL
        )",
    )
    .bind(payload.target_project_id)
    .bind(workspace_id)
    .fetch_one(&mut *tx)
    .await?;
    if !target_exists {
        return Err(AppError::NotFound(
            "Target project not found in this workspace".into(),
        ));
    }

    fetch_doc(&mut tx, project_id, doc_id, true).await?;

    // Detach child pages in the source project so no cross-project parent links remain.
    sqlx::query(
        "UPDATE project_docs SET parent_id = NULL, updated_at = NOW()
         WHERE project_id = $1 AND parent_id = $2",
    )
    .bind(project_id)
    .bind(doc_id)
    .execute(&mut *tx)
    .await?;

    let next_pos: f64 = sqlx::query_scalar(
        "SELECT COALESCE(MAX(position), 0)::float8 + 1000.0 FROM project_docs WHERE project_id = $1",
    )
    .bind(payload.target_project_id)
    .fetch_one(&mut *tx)
    .await?;

    sqlx::query(
        "UPDATE project_docs
         SET project_id = $1, parent_id = NULL, position = $2, updated_by = $3, updated_at = NOW()
         WHERE id = $4 AND project_id = $5",
    )
    .bind(payload.target_project_id)
    .bind(next_pos)
    .bind(user.id)
    .bind(doc_id)
    .bind(project_id)
    .execute(&mut *tx)
    .await?;

    sqlx::query("UPDATE project_doc_versions SET project_id = $1 WHERE doc_id = $2")
        .bind(payload.target_project_id)
        .bind(doc_id)
        .execute(&mut *tx)
        .await?;

    sqlx::query("UPDATE project_doc_comments SET project_id = $1 WHERE doc_id = $2")
        .bind(payload.target_project_id)
        .bind(doc_id)
        .execute(&mut *tx)
        .await?;

    let moved = fetch_doc(&mut tx, payload.target_project_id, doc_id, false).await?;
    tx.commit().await?;
    Ok(Json(moved))
}

pub async fn update_share(
    user: AuthenticatedUser,
    State(state): State<AppState>,
    Path((project_id, doc_id)): Path<(Uuid, Uuid)>,
    Json(payload): Json<UpdateDocShareRequest>,
) -> Result<Json<DocPage>, AppError> {
    let mut tx = state.pool.begin().await?;
    let role = project_role(&mut tx, project_id, user.id).await?;
    if role == "Viewer" {
        return Err(AppError::Forbidden(
            "Viewers cannot manage public sharing settings".into(),
        ));
    }

    let existing = fetch_doc(&mut tx, project_id, doc_id, true).await?;
    let share_enabled = payload.share_enabled.unwrap_or(existing.share_enabled);
    let share_access = match payload.share_access.as_deref() {
        Some(value) => validate_share_access(value)?.to_string(),
        None => existing.share_access,
    };
    let share_token =
        if payload.regenerate_token || (share_enabled && existing.share_token.is_none()) {
            Some(generate_share_token())
        } else {
            existing.share_token
        };

    sqlx::query(
        "UPDATE project_docs
         SET share_enabled = $1, share_access = $2, share_token = $3, updated_at = NOW()
         WHERE project_id = $4 AND id = $5",
    )
    .bind(share_enabled)
    .bind(&share_access)
    .bind(&share_token)
    .bind(project_id)
    .bind(doc_id)
    .execute(&mut *tx)
    .await?;

    let updated = fetch_doc(&mut tx, project_id, doc_id, false).await?;
    tx.commit().await?;
    Ok(Json(updated))
}

pub async fn list_comments(
    user: AuthenticatedUser,
    State(state): State<AppState>,
    Path((project_id, doc_id)): Path<(Uuid, Uuid)>,
) -> Result<Json<Vec<DocComment>>, AppError> {
    let mut conn = state.pool.acquire().await?;
    project_role(&mut conn, project_id, user.id).await?;
    fetch_doc(&mut conn, project_id, doc_id, false).await?;

    let comments = sqlx::query_as::<_, DocComment>(
        "SELECT id, doc_id, project_id, author_user_id, author_name, quote, body,
                resolved, resolved_by, resolved_at, created_at
         FROM project_doc_comments
         WHERE project_id = $1 AND doc_id = $2
         ORDER BY created_at ASC",
    )
    .bind(project_id)
    .bind(doc_id)
    .fetch_all(&mut *conn)
    .await?;
    Ok(Json(comments))
}

pub async fn create_comment(
    user: AuthenticatedUser,
    State(state): State<AppState>,
    Path((project_id, doc_id)): Path<(Uuid, Uuid)>,
    Json(payload): Json<CreateDocCommentRequest>,
) -> Result<(StatusCode, Json<DocComment>), AppError> {
    let body = validate_comment_body(&payload.body)?;
    let quote = normalize_quote(payload.quote)?;

    let mut tx = state.pool.begin().await?;
    project_role(&mut tx, project_id, user.id).await?;
    fetch_doc(&mut tx, project_id, doc_id, false).await?;

    let author_name: String = sqlx::query_scalar("SELECT name FROM users WHERE id = $1")
        .bind(user.id)
        .fetch_one(&mut *tx)
        .await?;

    let comment = sqlx::query_as::<_, DocComment>(
        "INSERT INTO project_doc_comments (doc_id, project_id, author_user_id, author_name, quote, body)
         VALUES ($1, $2, $3, $4, $5, $6)
         RETURNING id, doc_id, project_id, author_user_id, author_name, quote, body,
                   resolved, resolved_by, resolved_at, created_at",
    )
    .bind(doc_id)
    .bind(project_id)
    .bind(user.id)
    .bind(&author_name)
    .bind(&quote)
    .bind(&body)
    .fetch_one(&mut *tx)
    .await?;

    tx.commit().await?;
    Ok((StatusCode::CREATED, Json(comment)))
}

pub async fn update_comment(
    user: AuthenticatedUser,
    State(state): State<AppState>,
    Path((project_id, doc_id, comment_id)): Path<(Uuid, Uuid, Uuid)>,
    Json(payload): Json<UpdateDocCommentRequest>,
) -> Result<Json<DocComment>, AppError> {
    let mut tx = state.pool.begin().await?;
    let role = project_role(&mut tx, project_id, user.id).await?;
    if role == "Viewer" {
        return Err(AppError::Forbidden(
            "Viewers cannot modify documentation comments".into(),
        ));
    }

    let existing = sqlx::query_as::<_, DocComment>(
        "SELECT id, doc_id, project_id, author_user_id, author_name, quote, body,
                resolved, resolved_by, resolved_at, created_at
         FROM project_doc_comments
         WHERE project_id = $1 AND doc_id = $2 AND id = $3",
    )
    .bind(project_id)
    .bind(doc_id)
    .bind(comment_id)
    .fetch_optional(&mut *tx)
    .await?
    .ok_or_else(|| AppError::NotFound("Comment not found".into()))?;

    let next_body = match payload.body {
        Some(raw) => {
            if existing.author_user_id != Some(user.id) {
                return Err(AppError::Forbidden(
                    "Only the comment author can edit comment text".into(),
                ));
            }
            validate_comment_body(&raw)?
        }
        None => existing.body,
    };

    let (next_resolved, next_resolved_by, next_resolved_at) = match payload.resolved {
        Some(true) => (true, Some(user.id), Some(Utc::now())),
        Some(false) => (false, None, None),
        None => (
            existing.resolved,
            existing.resolved_by,
            existing.resolved_at,
        ),
    };

    let updated = sqlx::query_as::<_, DocComment>(
        "UPDATE project_doc_comments
         SET body = $1, resolved = $2, resolved_by = $3, resolved_at = $4
         WHERE project_id = $5 AND doc_id = $6 AND id = $7
         RETURNING id, doc_id, project_id, author_user_id, author_name, quote, body,
                   resolved, resolved_by, resolved_at, created_at",
    )
    .bind(&next_body)
    .bind(next_resolved)
    .bind(next_resolved_by)
    .bind(next_resolved_at)
    .bind(project_id)
    .bind(doc_id)
    .bind(comment_id)
    .fetch_one(&mut *tx)
    .await?;

    tx.commit().await?;
    Ok(Json(updated))
}

pub async fn delete_comment(
    user: AuthenticatedUser,
    State(state): State<AppState>,
    Path((project_id, doc_id, comment_id)): Path<(Uuid, Uuid, Uuid)>,
) -> Result<StatusCode, AppError> {
    let mut tx = state.pool.begin().await?;
    let role = project_role(&mut tx, project_id, user.id).await?;

    let author_user_id: Option<Option<Uuid>> = sqlx::query_scalar(
        "SELECT author_user_id FROM project_doc_comments WHERE project_id = $1 AND doc_id = $2 AND id = $3",
    )
    .bind(project_id)
    .bind(doc_id)
    .bind(comment_id)
    .fetch_optional(&mut *tx)
    .await?;

    let Some(author_user_id) = author_user_id else {
        return Err(AppError::NotFound("Comment not found".into()));
    };

    let can_delete = matches!(role.as_str(), "Owner" | "Admin") || author_user_id == Some(user.id);
    if !can_delete {
        return Err(AppError::Forbidden(
            "Only workspace owners, admins, or the comment author can delete this comment".into(),
        ));
    }

    sqlx::query(
        "DELETE FROM project_doc_comments WHERE project_id = $1 AND doc_id = $2 AND id = $3",
    )
    .bind(project_id)
    .bind(doc_id)
    .bind(comment_id)
    .execute(&mut *tx)
    .await?;

    tx.commit().await?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(FromRow)]
struct PublicDocRow {
    id: Uuid,
    project_id: Uuid,
    project_name: String,
    title: String,
    content: String,
    share_access: String,
    updated_by_name: Option<String>,
    created_at: DateTime<Utc>,
    updated_at: DateTime<Utc>,
}

async fn load_public_doc_response(
    conn: &mut sqlx::PgConnection,
    token: &str,
) -> Result<PublicDocResponse, AppError> {
    let row = sqlx::query_as::<_, PublicDocRow>(
        "SELECT d.id, d.project_id, p.name AS project_name, d.title, d.content, d.share_access,
                COALESCE(uu.name, d.updated_by_guest_name) AS updated_by_name,
                d.created_at, d.updated_at
         FROM project_docs d
         JOIN projects p ON p.id = d.project_id
         LEFT JOIN users uu ON uu.id = d.updated_by
         WHERE d.share_token = $1 AND d.share_enabled = TRUE AND p.archived_at IS NULL",
    )
    .bind(token)
    .fetch_optional(&mut *conn)
    .await?
    .ok_or_else(|| {
        AppError::NotFound("Shared document not found or link has been revoked".into())
    })?;

    let comments = sqlx::query_as::<_, DocComment>(
        "SELECT id, doc_id, project_id, author_user_id, author_name, quote, body,
                resolved, resolved_by, resolved_at, created_at
         FROM project_doc_comments
         WHERE doc_id = $1
         ORDER BY created_at ASC",
    )
    .bind(row.id)
    .fetch_all(&mut *conn)
    .await?;

    let versions = sqlx::query_as::<_, PublicDocVersionSummary>(
        "SELECT v.id, v.version_number, v.title,
                COALESCE(u.name, v.created_by_guest_name) AS created_by_name,
                v.created_at
         FROM project_doc_versions v
         LEFT JOIN users u ON u.id = v.created_by
         WHERE v.doc_id = $1
         ORDER BY v.version_number DESC
         LIMIT 50",
    )
    .bind(row.id)
    .fetch_all(&mut *conn)
    .await?;

    Ok(PublicDocResponse {
        id: row.id,
        project_name: row.project_name,
        title: row.title,
        content: row.content,
        share_access: row.share_access,
        updated_by_name: row.updated_by_name,
        created_at: row.created_at,
        updated_at: row.updated_at,
        comments,
        versions,
    })
}

pub async fn get_public_doc(
    State(state): State<AppState>,
    Path(token): Path<String>,
) -> Result<Json<PublicDocResponse>, AppError> {
    let mut conn = state.pool.acquire().await?;
    let doc = load_public_doc_response(&mut conn, token.trim()).await?;
    Ok(Json(doc))
}

pub async fn update_public_doc(
    State(state): State<AppState>,
    Path(token): Path<String>,
    Json(payload): Json<UpdatePublicDocRequest>,
) -> Result<Json<PublicDocResponse>, AppError> {
    let author_name = validate_guest_name(&payload.author_name)?;
    let token = token.trim();

    let mut tx = state.pool.begin().await?;
    let row = sqlx::query_as::<_, PublicDocRow>(
        "SELECT d.id, d.project_id, p.name AS project_name, d.title, d.content, d.share_access,
                COALESCE(uu.name, d.updated_by_guest_name) AS updated_by_name,
                d.created_at, d.updated_at
         FROM project_docs d
         JOIN projects p ON p.id = d.project_id
         LEFT JOIN users uu ON uu.id = d.updated_by
         WHERE d.share_token = $1 AND d.share_enabled = TRUE AND p.archived_at IS NULL
         FOR UPDATE OF d",
    )
    .bind(token)
    .fetch_optional(&mut *tx)
    .await?
    .ok_or_else(|| {
        AppError::NotFound("Shared document not found or link has been revoked".into())
    })?;

    if row.share_access != "edit" {
        return Err(AppError::Forbidden(
            "This shared link does not allow editing".into(),
        ));
    }

    if let Some(expected) = payload.expected_updated_at {
        if row.updated_at.timestamp_millis() != expected.timestamp_millis() {
            return Err(AppError::Conflict(
                "This document was modified by someone else. Reload to see the latest version before saving."
                    .into(),
            ));
        }
    }

    let title = match payload.title {
        Some(raw) => {
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                return Err(AppError::ValidationError(
                    "Document title is required".into(),
                ));
            }
            if trimmed.len() > 255 {
                return Err(AppError::ValidationError(
                    "Document title must be at most 255 characters".into(),
                ));
            }
            trimmed.to_string()
        }
        None => row.title,
    };

    let content = match payload.content {
        Some(raw) => {
            if raw.len() > 500_000 {
                return Err(AppError::ValidationError(
                    "Document content exceeds 500 KB".into(),
                ));
            }
            raw
        }
        None => row.content,
    };

    sqlx::query(
        "UPDATE project_docs
         SET title = $1, content = $2, updated_by = NULL, updated_by_guest_name = $3, updated_at = NOW()
         WHERE id = $4",
    )
    .bind(&title)
    .bind(&content)
    .bind(&author_name)
    .bind(row.id)
    .execute(&mut *tx)
    .await?;

    record_version(
        &mut tx,
        row.id,
        row.project_id,
        &title,
        &content,
        None,
        Some(&author_name),
    )
    .await?;

    let updated = load_public_doc_response(&mut tx, token).await?;
    tx.commit().await?;
    Ok(Json(updated))
}

pub async fn create_public_comment(
    State(state): State<AppState>,
    Path(token): Path<String>,
    Json(payload): Json<CreatePublicDocCommentRequest>,
) -> Result<(StatusCode, Json<DocComment>), AppError> {
    let author_name = validate_guest_name(&payload.author_name)?;
    let body = validate_comment_body(&payload.body)?;
    let quote = normalize_quote(payload.quote)?;

    let mut tx = state.pool.begin().await?;
    let row: Option<(Uuid, Uuid, String)> = sqlx::query_as(
        "SELECT d.id, d.project_id, d.share_access
         FROM project_docs d
         JOIN projects p ON p.id = d.project_id
         WHERE d.share_token = $1 AND d.share_enabled = TRUE AND p.archived_at IS NULL",
    )
    .bind(token.trim())
    .fetch_optional(&mut *tx)
    .await?;

    let Some((doc_id, project_id, share_access)) = row else {
        return Err(AppError::NotFound(
            "Shared document not found or link has been revoked".into(),
        ));
    };

    if share_access != "comment" && share_access != "edit" {
        return Err(AppError::Forbidden(
            "This shared link does not allow adding comments".into(),
        ));
    }

    let comment = sqlx::query_as::<_, DocComment>(
        "INSERT INTO project_doc_comments (doc_id, project_id, author_user_id, author_name, quote, body)
         VALUES ($1, $2, NULL, $3, $4, $5)
         RETURNING id, doc_id, project_id, author_user_id, author_name, quote, body,
                   resolved, resolved_by, resolved_at, created_at",
    )
    .bind(doc_id)
    .bind(project_id)
    .bind(&author_name)
    .bind(&quote)
    .bind(&body)
    .fetch_one(&mut *tx)
    .await?;

    tx.commit().await?;
    Ok((StatusCode::CREATED, Json(comment)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn share_access_validation() {
        assert_eq!(validate_share_access("VIEW").unwrap(), "view");
        assert_eq!(validate_share_access("comment").unwrap(), "comment");
        assert_eq!(validate_share_access(" edit ").unwrap(), "edit");
        assert!(validate_share_access("admin").is_err());
    }

    #[test]
    fn guest_name_and_comment_validation() {
        assert_eq!(validate_guest_name("  Alex  ").unwrap(), "Alex");
        assert!(validate_guest_name("   ").is_err());
        assert_eq!(
            validate_comment_body("Looks great!").unwrap(),
            "Looks great!"
        );
        assert!(validate_comment_body("  ").is_err());
        assert_eq!(
            normalize_quote(Some("  hello  ".into())).unwrap(),
            Some("hello".into())
        );
        assert_eq!(normalize_quote(Some("   ".into())).unwrap(), None);
    }
}
