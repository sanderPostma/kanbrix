use crate::common::{auth::AuthenticatedUser, error::AppError, state::AppState};
use axum::{
    extract::{Path, State},
    http::StatusCode,
    Json,
};
use chrono::{DateTime, Duration, Utc};
use serde::{Deserialize, Serialize};
use sqlx::{FromRow, PgPool};
use uuid::Uuid;

#[derive(Debug, Serialize, FromRow)]
pub struct RecurringIssueRule {
    pub id: Uuid,
    pub project_id: Uuid,
    pub status_id: Uuid,
    pub title: String,
    pub description: Option<String>,
    pub issue_type: String,
    pub priority: String,
    pub assignee_id: Option<Uuid>,
    pub cadence: String,
    pub next_run_at: DateTime<Utc>,
    pub last_run_at: Option<DateTime<Utc>>,
    pub enabled: bool,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Deserialize)]
pub struct CreateRecurringRequest {
    pub title: String,
    pub description: Option<String>,
    pub issue_type: Option<String>,
    pub priority: Option<String>,
    pub status_id: Uuid,
    pub assignee_id: Option<Uuid>,
    pub cadence: String,
    pub next_run_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Deserialize)]
pub struct UpdateRecurringRequest {
    pub title: Option<String>,
    pub description: Option<String>,
    pub issue_type: Option<String>,
    pub priority: Option<String>,
    pub status_id: Option<Uuid>,
    pub assignee_id: Option<Option<Uuid>>,
    pub cadence: Option<String>,
    pub enabled: Option<bool>,
    pub next_run_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Serialize)]
pub struct RunRecurringResponse {
    pub issue_id: Uuid,
    pub identifier: String,
    pub next_run_at: DateTime<Utc>,
}

fn validate_cadence(raw: &str) -> Result<&'static str, AppError> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "daily" => Ok("daily"),
        "weekly" => Ok("weekly"),
        "monthly" => Ok("monthly"),
        _ => Err(AppError::ValidationError(
            "Cadence must be one of: daily, weekly, monthly".into(),
        )),
    }
}

fn advance_next_run(from: DateTime<Utc>, cadence: &str) -> DateTime<Utc> {
    match cadence {
        "daily" => from + Duration::days(1),
        "weekly" => from + Duration::days(7),
        "monthly" => from + Duration::days(30),
        _ => from + Duration::days(7),
    }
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

async fn spawn_issue_for_rule(
    tx: &mut sqlx::PgConnection,
    rule: &RecurringIssueRule,
) -> Result<(Uuid, String, DateTime<Utc>), AppError> {
    let (project_key, next_num): (String, i32) = sqlx::query_as(
        "UPDATE projects
         SET issue_counter = issue_counter + 1, updated_at = NOW()
         WHERE id = $1
         RETURNING project_key, issue_counter",
    )
    .bind(rule.project_id)
    .fetch_one(&mut *tx)
    .await?;

    let identifier = format!("{project_key}-{next_num}");
    let next_pos: f64 = sqlx::query_scalar(
        "SELECT COALESCE(MAX(position), 0)::float8 + 1000.0
         FROM issues
         WHERE project_id = $1 AND status_id = $2",
    )
    .bind(rule.project_id)
    .bind(rule.status_id)
    .fetch_one(&mut *tx)
    .await?;

    let issue_id: Uuid = sqlx::query_scalar(
        "INSERT INTO issues
            (project_id, status_id, issue_number, title, description, type, priority, position, assignee_id, reporter_id)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10)
         RETURNING id",
    )
    .bind(rule.project_id)
    .bind(rule.status_id)
    .bind(next_num)
    .bind(&rule.title)
    .bind(&rule.description)
    .bind(&rule.issue_type)
    .bind(&rule.priority)
    .bind(next_pos)
    .bind(rule.assignee_id)
    .bind(rule.assignee_id)
    .fetch_one(&mut *tx)
    .await?;

    let now = Utc::now();
    let next_run = advance_next_run(now, &rule.cadence);
    sqlx::query(
        "UPDATE recurring_issues
         SET last_run_at = $1, next_run_at = $2, updated_at = NOW()
         WHERE id = $3",
    )
    .bind(now)
    .bind(next_run)
    .bind(rule.id)
    .execute(&mut *tx)
    .await?;

    Ok((issue_id, identifier, next_run))
}

pub async fn list_rules(
    user: AuthenticatedUser,
    State(state): State<AppState>,
    Path(project_id): Path<Uuid>,
) -> Result<Json<Vec<RecurringIssueRule>>, AppError> {
    let mut conn = state.pool.acquire().await?;
    require_project_role(&mut conn, project_id, user.id).await?;

    let rules = sqlx::query_as::<_, RecurringIssueRule>(
        "SELECT id, project_id, status_id, title, description, issue_type, priority,
                assignee_id, cadence, next_run_at, last_run_at, enabled, created_at
         FROM recurring_issues
         WHERE project_id = $1
         ORDER BY created_at DESC",
    )
    .bind(project_id)
    .fetch_all(&mut *conn)
    .await?;

    Ok(Json(rules))
}

pub async fn create_rule(
    user: AuthenticatedUser,
    State(state): State<AppState>,
    Path(project_id): Path<Uuid>,
    Json(payload): Json<CreateRecurringRequest>,
) -> Result<(StatusCode, Json<RecurringIssueRule>), AppError> {
    let title = payload.title.trim();
    if title.is_empty() || title.len() > 255 {
        return Err(AppError::ValidationError(
            "Title must be between 1 and 255 characters".into(),
        ));
    }
    let cadence = validate_cadence(&payload.cadence)?;
    let issue_type = payload.issue_type.unwrap_or_else(|| "Task".into());
    let priority = payload.priority.unwrap_or_else(|| "Medium".into());
    let next_run_at = payload
        .next_run_at
        .unwrap_or_else(|| advance_next_run(Utc::now(), cadence));

    let mut tx = state.pool.begin().await?;
    let role = require_project_role(&mut tx, project_id, user.id).await?;
    if role == "Viewer" {
        return Err(AppError::Forbidden(
            "Viewers cannot create recurring issues".into(),
        ));
    }

    let rule = sqlx::query_as::<_, RecurringIssueRule>(
        "INSERT INTO recurring_issues
            (project_id, status_id, title, description, issue_type, priority, assignee_id, cadence, next_run_at, created_by)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10)
         RETURNING id, project_id, status_id, title, description, issue_type, priority,
                   assignee_id, cadence, next_run_at, last_run_at, enabled, created_at",
    )
    .bind(project_id)
    .bind(payload.status_id)
    .bind(title)
    .bind(payload.description.as_deref().map(str::trim).filter(|s| !s.is_empty()))
    .bind(&issue_type)
    .bind(&priority)
    .bind(payload.assignee_id)
    .bind(cadence)
    .bind(next_run_at)
    .bind(user.id)
    .fetch_one(&mut *tx)
    .await?;

    tx.commit().await?;
    Ok((StatusCode::CREATED, Json(rule)))
}

pub async fn update_rule(
    user: AuthenticatedUser,
    State(state): State<AppState>,
    Path((project_id, rule_id)): Path<(Uuid, Uuid)>,
    Json(payload): Json<UpdateRecurringRequest>,
) -> Result<Json<RecurringIssueRule>, AppError> {
    let mut tx = state.pool.begin().await?;
    let role = require_project_role(&mut tx, project_id, user.id).await?;
    if role == "Viewer" {
        return Err(AppError::Forbidden(
            "Viewers cannot edit recurring issues".into(),
        ));
    }

    let existing = sqlx::query_as::<_, RecurringIssueRule>(
        "SELECT id, project_id, status_id, title, description, issue_type, priority,
                assignee_id, cadence, next_run_at, last_run_at, enabled, created_at
         FROM recurring_issues
         WHERE project_id = $1 AND id = $2
         FOR UPDATE",
    )
    .bind(project_id)
    .bind(rule_id)
    .fetch_optional(&mut *tx)
    .await?
    .ok_or_else(|| AppError::NotFound("Recurring issue rule not found".into()))?;

    let title = match payload.title {
        Some(raw) => {
            let trimmed = raw.trim();
            if trimmed.is_empty() || trimmed.len() > 255 {
                return Err(AppError::ValidationError(
                    "Title must be between 1 and 255 characters".into(),
                ));
            }
            trimmed.to_string()
        }
        None => existing.title,
    };
    let cadence = match payload.cadence {
        Some(raw) => validate_cadence(&raw)?.to_string(),
        None => existing.cadence,
    };
    let assignee_id = payload.assignee_id.unwrap_or(existing.assignee_id);

    let updated = sqlx::query_as::<_, RecurringIssueRule>(
        "UPDATE recurring_issues
         SET title = $1,
             description = COALESCE($2, description),
             issue_type = COALESCE($3, issue_type),
             priority = COALESCE($4, priority),
             status_id = COALESCE($5, status_id),
             assignee_id = $6,
             cadence = $7,
             enabled = COALESCE($8, enabled),
             next_run_at = COALESCE($9, next_run_at),
             updated_at = NOW()
         WHERE project_id = $10 AND id = $11
         RETURNING id, project_id, status_id, title, description, issue_type, priority,
                   assignee_id, cadence, next_run_at, last_run_at, enabled, created_at",
    )
    .bind(&title)
    .bind(payload.description)
    .bind(payload.issue_type)
    .bind(payload.priority)
    .bind(payload.status_id)
    .bind(assignee_id)
    .bind(&cadence)
    .bind(payload.enabled)
    .bind(payload.next_run_at)
    .bind(project_id)
    .bind(rule_id)
    .fetch_one(&mut *tx)
    .await?;

    tx.commit().await?;
    Ok(Json(updated))
}

pub async fn delete_rule(
    user: AuthenticatedUser,
    State(state): State<AppState>,
    Path((project_id, rule_id)): Path<(Uuid, Uuid)>,
) -> Result<StatusCode, AppError> {
    let mut tx = state.pool.begin().await?;
    let role = require_project_role(&mut tx, project_id, user.id).await?;
    if role == "Viewer" {
        return Err(AppError::Forbidden(
            "Viewers cannot delete recurring issues".into(),
        ));
    }

    sqlx::query("DELETE FROM recurring_issues WHERE project_id = $1 AND id = $2")
        .bind(project_id)
        .bind(rule_id)
        .execute(&mut *tx)
        .await?;

    tx.commit().await?;
    Ok(StatusCode::NO_CONTENT)
}

pub async fn run_now(
    user: AuthenticatedUser,
    State(state): State<AppState>,
    Path((project_id, rule_id)): Path<(Uuid, Uuid)>,
) -> Result<Json<RunRecurringResponse>, AppError> {
    let mut tx = state.pool.begin().await?;
    let role = require_project_role(&mut tx, project_id, user.id).await?;
    if role == "Viewer" {
        return Err(AppError::Forbidden(
            "Viewers cannot trigger recurring issues".into(),
        ));
    }

    let rule = sqlx::query_as::<_, RecurringIssueRule>(
        "SELECT id, project_id, status_id, title, description, issue_type, priority,
                assignee_id, cadence, next_run_at, last_run_at, enabled, created_at
         FROM recurring_issues
         WHERE project_id = $1 AND id = $2
         FOR UPDATE",
    )
    .bind(project_id)
    .bind(rule_id)
    .fetch_optional(&mut *tx)
    .await?
    .ok_or_else(|| AppError::NotFound("Recurring issue rule not found".into()))?;

    let (issue_id, identifier, next_run_at) = spawn_issue_for_rule(&mut tx, &rule).await?;
    tx.commit().await?;

    Ok(Json(RunRecurringResponse {
        issue_id,
        identifier,
        next_run_at,
    }))
}

/// Background worker that checks every 60s for due recurring issue rules and creates tickets.
pub async fn run(pool: PgPool) {
    let mut interval = tokio::time::interval(std::time::Duration::from_secs(60));
    loop {
        interval.tick().await;
        if let Err(err) = process_due_rules(&pool).await {
            tracing::warn!(error = ?err, "recurring issues worker tick failed");
        }
    }
}

async fn process_due_rules(pool: &PgPool) -> Result<(), AppError> {
    let due = sqlx::query_as::<_, RecurringIssueRule>(
        "SELECT r.id, r.project_id, r.status_id, r.title, r.description, r.issue_type, r.priority,
                r.assignee_id, r.cadence, r.next_run_at, r.last_run_at, r.enabled, r.created_at
         FROM recurring_issues r
         JOIN projects p ON p.id = r.project_id
         WHERE r.enabled = TRUE AND r.next_run_at <= NOW() AND p.archived_at IS NULL
         ORDER BY r.next_run_at ASC
         LIMIT 25",
    )
    .fetch_all(pool)
    .await?;

    for rule in due {
        let mut tx = pool.begin().await?;
        let locked: Option<RecurringIssueRule> = sqlx::query_as(
            "SELECT id, project_id, status_id, title, description, issue_type, priority,
                    assignee_id, cadence, next_run_at, last_run_at, enabled, created_at
             FROM recurring_issues
             WHERE id = $1 AND enabled = TRUE AND next_run_at <= NOW()
             FOR UPDATE SKIP LOCKED",
        )
        .bind(rule.id)
        .fetch_optional(&mut *tx)
        .await?;

        if let Some(active) = locked {
            if let Ok((_, identifier, _)) = spawn_issue_for_rule(&mut tx, &active).await {
                tracing::info!(%identifier, rule_id = %active.id, "created scheduled recurring issue");
            }
            tx.commit().await?;
        }
    }
    Ok(())
}
