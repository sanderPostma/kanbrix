use crate::{
    common::{auth::AuthenticatedUser, error::AppError, state::AppState},
    domain::issues::key_history,
};
use axum::{
    extract::{Path, State},
    http::StatusCode,
    Json,
};
use rand::RngCore;
use serde::{Deserialize, Serialize};
use sqlx::FromRow;
use uuid::Uuid;

#[derive(Debug, Serialize, FromRow)]
pub struct InboundEmailSettings {
    pub project_id: Uuid,
    pub inbound_email_enabled: bool,
    pub inbound_email_token: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct UpdateInboundEmailRequest {
    pub inbound_email_enabled: Option<bool>,
    #[serde(default)]
    pub regenerate_token: bool,
}

#[derive(Debug, Deserialize)]
pub struct InboundEmailPayload {
    pub from: Option<String>,
    pub subject: Option<String>,
    pub text: Option<String>,
    pub body: Option<String>,
    pub html: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct InboundEmailResult {
    pub action: String,
    pub issue_id: Uuid,
    pub identifier: String,
}

fn generate_token() -> String {
    let mut bytes = [0u8; 24];
    rand::thread_rng().fill_bytes(&mut bytes);
    hex::encode(bytes)
}

/// Extracts an issue identifier matching `{PROJECT_KEY}-{DIGITS}` from an email subject.
fn extract_issue_key(project_key: &str, subject: &str) -> Option<String> {
    let prefix = format!("{}-", project_key.to_ascii_uppercase());
    let upper = subject.to_ascii_uppercase();
    let mut search_from = 0;
    while let Some(rel) = upper[search_from..].find(&prefix) {
        let start = search_from + rel;
        let boundary_ok = start == 0 || !upper.as_bytes()[start - 1].is_ascii_alphanumeric();
        let digits_start = start + prefix.len();
        let digits_len = upper[digits_start..]
            .bytes()
            .take_while(|b| b.is_ascii_digit())
            .count();
        if boundary_ok && digits_len > 0 {
            let end = digits_start + digits_len;
            let after_ok = end == upper.len() || !upper.as_bytes()[end].is_ascii_alphanumeric();
            if after_ok {
                return Some(upper[start..end].to_string());
            }
        }
        search_from = start + prefix.len();
    }
    None
}

async fn require_project_role(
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
) -> Result<Json<InboundEmailSettings>, AppError> {
    let mut conn = state.pool.acquire().await?;
    let role = require_project_role(&mut conn, project_id, user.id).await?;

    let mut settings = sqlx::query_as::<_, InboundEmailSettings>(
        "SELECT id AS project_id, inbound_email_enabled, inbound_email_token
         FROM projects
         WHERE id = $1",
    )
    .bind(project_id)
    .fetch_one(&mut *conn)
    .await?;

    if !matches!(role.as_str(), "Owner" | "Admin") {
        settings.inbound_email_token = None;
    }

    Ok(Json(settings))
}

pub async fn update_settings(
    user: AuthenticatedUser,
    State(state): State<AppState>,
    Path(project_id): Path<Uuid>,
    Json(payload): Json<UpdateInboundEmailRequest>,
) -> Result<Json<InboundEmailSettings>, AppError> {
    let mut tx = state.pool.begin().await?;
    let role = require_project_role(&mut tx, project_id, user.id).await?;
    if !matches!(role.as_str(), "Owner" | "Admin") {
        return Err(AppError::Forbidden(
            "Only workspace owners and admins can configure inbound email".into(),
        ));
    }

    let (existing_enabled, existing_token): (bool, Option<String>) = sqlx::query_as(
        "SELECT inbound_email_enabled, inbound_email_token FROM projects WHERE id = $1 FOR UPDATE",
    )
    .bind(project_id)
    .fetch_one(&mut *tx)
    .await?;

    let enabled = payload.inbound_email_enabled.unwrap_or(existing_enabled);
    let token = if payload.regenerate_token || (enabled && existing_token.is_none()) {
        Some(generate_token())
    } else {
        existing_token
    };

    let updated = sqlx::query_as::<_, InboundEmailSettings>(
        "UPDATE projects
         SET inbound_email_enabled = $1, inbound_email_token = $2, updated_at = NOW()
         WHERE id = $3
         RETURNING id AS project_id, inbound_email_enabled, inbound_email_token",
    )
    .bind(enabled)
    .bind(&token)
    .bind(project_id)
    .fetch_one(&mut *tx)
    .await?;

    tx.commit().await?;
    Ok(Json(updated))
}

pub async fn receive_inbound_email(
    State(state): State<AppState>,
    Path(token): Path<String>,
    Json(payload): Json<InboundEmailPayload>,
) -> Result<(StatusCode, Json<InboundEmailResult>), AppError> {
    let mut tx = state.pool.begin().await?;
    let project: Option<(Uuid, Uuid, String, Uuid)> = sqlx::query_as(
        "SELECT p.id, p.workspace_id, p.project_key, w.owner_id
         FROM projects p
         JOIN workspaces w ON w.id = p.workspace_id
         WHERE p.inbound_email_token = $1
           AND p.inbound_email_enabled = TRUE
           AND p.archived_at IS NULL",
    )
    .bind(token.trim())
    .fetch_optional(&mut *tx)
    .await?;

    let Some((project_id, workspace_id, project_key, owner_id)) = project else {
        return Err(AppError::NotFound(
            "Inbound email webhook not found or disabled".into(),
        ));
    };

    let sender = payload
        .from
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("External sender");
    let subject = payload
        .subject
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("Inbound email ticket");
    let raw_body = payload
        .text
        .as_deref()
        .or(payload.body.as_deref())
        .or(payload.html.as_deref())
        .map(str::trim)
        .unwrap_or("");
    let body_excerpt: String = raw_body.chars().take(50_000).collect();

    if let Some(key) = extract_issue_key(&project_key, subject) {
        if let Some(issue_num) = key
            .rsplit_once('-')
            .and_then(|(_, num)| num.parse::<i32>().ok())
        {
            let existing_issue: Option<Uuid> = sqlx::query_scalar(
                "SELECT id FROM issues
                 WHERE project_id = $1 AND issue_number = $2 AND archived_at IS NULL",
            )
            .bind(project_id)
            .bind(issue_num)
            .fetch_optional(&mut *tx)
            .await?;

            // An email carries no date, so a key that changed hands is never trusted.
            let holder = match existing_issue {
                Some(issue_id)
                    if key_history::is_trusted(
                        &mut tx,
                        workspace_id,
                        &format!("{project_key}-{issue_num}"),
                        issue_id,
                        None,
                    )
                    .await? =>
                {
                    Some(issue_id)
                }
                _ => None,
            };

            if let Some(issue_id) = holder {
                let comment_body = format!("📧 **Email reply from {sender}**\n\n{body_excerpt}");
                sqlx::query("INSERT INTO comments (issue_id, author_id, body) VALUES ($1, $2, $3)")
                    .bind(issue_id)
                    .bind(owner_id)
                    .bind(&comment_body)
                    .execute(&mut *tx)
                    .await?;
                tx.commit().await?;
                return Ok((
                    StatusCode::CREATED,
                    Json(InboundEmailResult {
                        action: "comment_added".into(),
                        issue_id,
                        identifier: key,
                    }),
                ));
            }
        }
    }

    let status_id: Uuid = sqlx::query_scalar(
        "SELECT id FROM issue_statuses
         WHERE project_id = $1
         ORDER BY CASE WHEN category IN ('Todo', 'Backlog') THEN 0 ELSE 1 END, position ASC
         LIMIT 1",
    )
    .bind(project_id)
    .fetch_optional(&mut *tx)
    .await?
    .ok_or_else(|| AppError::BadRequest("Project has no workflow statuses".into()))?;

    let next_num: i32 = sqlx::query_scalar(
        "UPDATE projects SET issue_counter = issue_counter + 1, updated_at = NOW()
         WHERE id = $1
         RETURNING issue_counter",
    )
    .bind(project_id)
    .fetch_one(&mut *tx)
    .await?;

    let identifier = format!("{project_key}-{next_num}");
    let title: String = subject.chars().take(255).collect();
    let description = format!("**From:** {sender}\n\n{body_excerpt}");
    let next_pos: f64 = sqlx::query_scalar(
        "SELECT COALESCE(MAX(position), 0)::float8 + 1000.0
         FROM issues WHERE project_id = $1 AND status_id = $2",
    )
    .bind(project_id)
    .bind(status_id)
    .fetch_one(&mut *tx)
    .await?;

    let issue_id: Uuid = sqlx::query_scalar(
        "INSERT INTO issues
            (project_id, status_id, issue_number, title, description, type, priority, position, reporter_id)
         VALUES ($1, $2, $3, $4, $5, 'Task', 'Medium', $6, $7)
         RETURNING id",
    )
    .bind(project_id)
    .bind(status_id)
    .bind(next_num)
    .bind(&title)
    .bind(&description)
    .bind(next_pos)
    .bind(owner_id)
    .fetch_one(&mut *tx)
    .await?;

    tx.commit().await?;
    Ok((
        StatusCode::CREATED,
        Json(InboundEmailResult {
            action: "issue_created".into(),
            issue_id,
            identifier,
        }),
    ))
}

#[cfg(test)]
mod tests {
    use super::extract_issue_key;

    #[test]
    fn extracts_matching_issue_key_from_email_subject() {
        assert_eq!(
            extract_issue_key("CP", "Re: [CP-42] Login timeout"),
            Some("CP-42".into())
        );
        assert_eq!(
            extract_issue_key("app", "Fwd: app-108 follow up"),
            Some("APP-108".into())
        );
        assert_eq!(extract_issue_key("CP", "XCP-42 unrelated"), None);
        assert_eq!(extract_issue_key("CP", "New support request"), None);
    }
}
