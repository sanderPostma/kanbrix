use crate::common::{
    auth::{hash_token, AuthenticatedUser},
    error::AppError,
    state::AppState,
};
use axum::{
    extract::{Path, Query, State},
    Json,
};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use sqlx::FromRow;
use uuid::Uuid;

#[derive(Debug, Serialize, FromRow)]
pub struct ProjectRoadmapSettings {
    pub project_id: Uuid,
    pub roadmap_enabled: bool,
    pub roadmap_slug: Option<String>,
    pub roadmap_title: Option<String>,
    pub roadmap_description: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct UpdateRoadmapSettingsRequest {
    pub roadmap_enabled: Option<bool>,
    pub roadmap_slug: Option<String>,
    pub roadmap_title: Option<String>,
    pub roadmap_description: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct PublicRoadmapQuery {
    pub voter_key: Option<String>,
}

#[derive(Debug, Serialize, FromRow)]
pub struct PublicRoadmapIssue {
    pub id: Uuid,
    pub identifier: String,
    pub title: String,
    pub issue_type: String,
    pub priority: String,
    pub status_name: String,
    pub status_category: String,
    pub vote_count: i64,
    pub voted_by_me: bool,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Serialize)]
pub struct PublicRoadmapResponse {
    pub project_name: String,
    pub slug: String,
    pub title: String,
    pub description: Option<String>,
    pub intake_form_slug: Option<String>,
    pub issues: Vec<PublicRoadmapIssue>,
}

#[derive(Debug, Deserialize)]
pub struct ToggleVoteRequest {
    pub voter_key: String,
}

#[derive(Debug, Serialize)]
pub struct ToggleVoteResponse {
    pub issue_id: Uuid,
    pub vote_count: i64,
    pub voted: bool,
}

fn sanitize_slug(raw: &str) -> Result<String, AppError> {
    let cleaned: String = raw
        .trim()
        .to_ascii_lowercase()
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' {
                c
            } else {
                '-'
            }
        })
        .collect();
    let trimmed = cleaned.trim_matches('-').to_string();
    if trimmed.len() < 2 || trimmed.len() > 100 {
        return Err(AppError::ValidationError(
            "Roadmap slug must be between 2 and 100 alphanumeric/hyphen characters".into(),
        ));
    }
    Ok(trimmed)
}

async fn require_project_member(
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

pub async fn get_settings(
    user: AuthenticatedUser,
    State(state): State<AppState>,
    Path(project_id): Path<Uuid>,
) -> Result<Json<ProjectRoadmapSettings>, AppError> {
    let mut conn = state.pool.acquire().await?;
    require_project_member(&mut conn, project_id, user.id).await?;

    let settings = sqlx::query_as::<_, ProjectRoadmapSettings>(
        "SELECT id AS project_id, roadmap_enabled, roadmap_slug, roadmap_title, roadmap_description
         FROM projects
         WHERE id = $1",
    )
    .bind(project_id)
    .fetch_one(&mut *conn)
    .await?;

    Ok(Json(settings))
}

pub async fn update_settings(
    user: AuthenticatedUser,
    State(state): State<AppState>,
    Path(project_id): Path<Uuid>,
    Json(payload): Json<UpdateRoadmapSettingsRequest>,
) -> Result<Json<ProjectRoadmapSettings>, AppError> {
    let mut tx = state.pool.begin().await?;
    let role = require_project_member(&mut tx, project_id, user.id).await?;
    if !matches!(role.as_str(), "Owner" | "Admin") {
        return Err(AppError::Forbidden(
            "Only workspace owners and admins can configure the public roadmap".into(),
        ));
    }

    let (project_key, existing_enabled, existing_slug, existing_title, existing_desc): (
        String,
        bool,
        Option<String>,
        Option<String>,
        Option<String>,
    ) = sqlx::query_as(
        "SELECT project_key, roadmap_enabled, roadmap_slug, roadmap_title, roadmap_description
         FROM projects
         WHERE id = $1
         FOR UPDATE",
    )
    .bind(project_id)
    .fetch_one(&mut *tx)
    .await?;

    let roadmap_enabled = payload.roadmap_enabled.unwrap_or(existing_enabled);
    let roadmap_slug = match payload.roadmap_slug {
        Some(raw) if !raw.trim().is_empty() => Some(sanitize_slug(&raw)?),
        Some(_) => existing_slug,
        None => match existing_slug {
            Some(slug) => Some(slug),
            None if roadmap_enabled => Some(format!(
                "{}-{}",
                project_key.to_ascii_lowercase(),
                &project_id.to_string()[..6]
            )),
            None => None,
        },
    };
    let roadmap_title = match payload.roadmap_title {
        Some(raw) => {
            let t = raw.trim();
            if t.is_empty() {
                None
            } else {
                Some(t.chars().take(200).collect())
            }
        }
        None => existing_title,
    };
    let roadmap_description = match payload.roadmap_description {
        Some(raw) => {
            let d = raw.trim();
            if d.is_empty() {
                None
            } else {
                Some(d.chars().take(2000).collect())
            }
        }
        None => existing_desc,
    };

    let updated = sqlx::query_as::<_, ProjectRoadmapSettings>(
        "UPDATE projects
         SET roadmap_enabled = $1, roadmap_slug = $2, roadmap_title = $3, roadmap_description = $4, updated_at = NOW()
         WHERE id = $5
         RETURNING id AS project_id, roadmap_enabled, roadmap_slug, roadmap_title, roadmap_description",
    )
    .bind(roadmap_enabled)
    .bind(&roadmap_slug)
    .bind(&roadmap_title)
    .bind(&roadmap_description)
    .bind(project_id)
    .fetch_one(&mut *tx)
    .await
    .map_err(|e| {
        if let sqlx::Error::Database(ref db_err) = e {
            if db_err.code().as_deref() == Some("23505") {
                return AppError::Conflict("This roadmap slug is already in use".into());
            }
        }
        AppError::DatabaseError(e)
    })?;

    tx.commit().await?;
    Ok(Json(updated))
}

pub async fn get_public_roadmap(
    State(state): State<AppState>,
    Path(slug): Path<String>,
    Query(query): Query<PublicRoadmapQuery>,
) -> Result<Json<PublicRoadmapResponse>, AppError> {
    let slug = slug.trim().to_ascii_lowercase();
    let voter_hash = query
        .voter_key
        .as_deref()
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .map(hash_token)
        .unwrap_or_default();

    let mut conn = state.pool.acquire().await?;
    let project: Option<(Uuid, String, Option<String>, Option<String>)> = sqlx::query_as(
        "SELECT id, name, roadmap_title, roadmap_description
         FROM projects
         WHERE roadmap_slug = $1 AND roadmap_enabled = TRUE AND archived_at IS NULL",
    )
    .bind(&slug)
    .fetch_optional(&mut *conn)
    .await?;

    let Some((project_id, project_name, roadmap_title, roadmap_description)) = project else {
        return Err(AppError::NotFound(
            "Public roadmap not found or disabled".into(),
        ));
    };

    let intake_form_slug: Option<String> = sqlx::query_scalar(
        "SELECT slug FROM intake_forms
         WHERE project_id = $1 AND enabled = TRUE AND is_public = TRUE
         ORDER BY created_at ASC
         LIMIT 1",
    )
    .bind(project_id)
    .fetch_optional(&mut *conn)
    .await?;

    let issues = sqlx::query_as::<_, PublicRoadmapIssue>(
        "SELECT i.id, pr.project_key || '-' || i.issue_number::text AS identifier,
                i.title, i.type AS issue_type, i.priority,
                s.name AS status_name, s.category AS status_category,
                COUNT(v.id)::bigint AS vote_count,
                BOOL_OR(v.voter_key = $2) IS TRUE AS voted_by_me,
                i.updated_at
         FROM issues i
         JOIN projects pr ON pr.id = i.project_id
         JOIN issue_statuses s ON s.id = i.status_id
         LEFT JOIN issue_public_votes v ON v.issue_id = i.id
         WHERE i.project_id = $1 AND i.archived_at IS NULL
         GROUP BY i.id, pr.project_key, s.name, s.category
         ORDER BY COUNT(v.id) DESC, i.updated_at DESC
         LIMIT 250",
    )
    .bind(project_id)
    .bind(&voter_hash)
    .fetch_all(&mut *conn)
    .await?;

    Ok(Json(PublicRoadmapResponse {
        title: roadmap_title.unwrap_or_else(|| format!("{project_name} Roadmap")),
        project_name,
        slug,
        description: roadmap_description,
        intake_form_slug,
        issues,
    }))
}

pub async fn toggle_public_vote(
    State(state): State<AppState>,
    Path((slug, issue_id)): Path<(String, Uuid)>,
    Json(payload): Json<ToggleVoteRequest>,
) -> Result<Json<ToggleVoteResponse>, AppError> {
    let raw_key = payload.voter_key.trim();
    if raw_key.len() < 8 || raw_key.len() > 128 {
        return Err(AppError::ValidationError("Invalid voter key".into()));
    }
    let voter_hash = hash_token(raw_key);
    let slug = slug.trim().to_ascii_lowercase();

    let mut tx = state.pool.begin().await?;
    let project_id: Option<Uuid> = sqlx::query_scalar(
        "SELECT p.id
         FROM projects p
         JOIN issues i ON i.project_id = p.id
         WHERE p.roadmap_slug = $1 AND p.roadmap_enabled = TRUE AND p.archived_at IS NULL
           AND i.id = $2 AND i.archived_at IS NULL",
    )
    .bind(&slug)
    .bind(issue_id)
    .fetch_optional(&mut *tx)
    .await?;

    let Some(project_id) = project_id else {
        return Err(AppError::NotFound("Roadmap item not found".into()));
    };

    let deleted =
        sqlx::query("DELETE FROM issue_public_votes WHERE issue_id = $1 AND voter_key = $2")
            .bind(issue_id)
            .bind(&voter_hash)
            .execute(&mut *tx)
            .await?;

    let voted = if deleted.rows_affected() > 0 {
        false
    } else {
        sqlx::query(
            "INSERT INTO issue_public_votes (issue_id, project_id, voter_key)
             VALUES ($1, $2, $3)
             ON CONFLICT (issue_id, voter_key) DO NOTHING",
        )
        .bind(issue_id)
        .bind(project_id)
        .bind(&voter_hash)
        .execute(&mut *tx)
        .await?;
        true
    };

    let vote_count: i64 =
        sqlx::query_scalar("SELECT COUNT(*)::bigint FROM issue_public_votes WHERE issue_id = $1")
            .bind(issue_id)
            .fetch_one(&mut *tx)
            .await?;

    tx.commit().await?;
    Ok(Json(ToggleVoteResponse {
        issue_id,
        vote_count,
        voted,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitize_slug_normalizes_and_validates() {
        assert_eq!(sanitize_slug(" My Product! ").unwrap(), "my-product");
        assert_eq!(sanitize_slug("Core-V2").unwrap(), "core-v2");
        assert!(sanitize_slug("a").is_err());
        assert!(sanitize_slug("---").is_err());
    }
}
