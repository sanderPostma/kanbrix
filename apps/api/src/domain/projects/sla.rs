use crate::common::{auth::AuthenticatedUser, error::AppError, state::AppState};
use axum::{
    extract::{Path, State},
    Json,
};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use sqlx::FromRow;
use uuid::Uuid;

#[derive(Debug, Serialize, FromRow)]
pub struct SlaPolicy {
    pub id: Uuid,
    pub project_id: Uuid,
    pub priority: String,
    pub first_response_minutes: i32,
    pub resolution_minutes: i32,
    pub enabled: bool,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Deserialize)]
pub struct SlaPolicyInput {
    pub priority: String,
    pub first_response_minutes: i32,
    pub resolution_minutes: i32,
    #[serde(default = "default_true")]
    pub enabled: bool,
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Deserialize)]
pub struct SaveSlaPoliciesRequest {
    pub policies: Vec<SlaPolicyInput>,
}

#[derive(Debug, Serialize)]
pub struct SlaIssueStatus {
    pub issue_id: Uuid,
    pub identifier: String,
    pub title: String,
    pub priority: String,
    pub target_minutes: i32,
    pub elapsed_minutes: i64,
    pub remaining_minutes: i64,
    pub state: String,
}

#[derive(Debug, Serialize)]
pub struct SlaSummaryResponse {
    pub total_tracked: usize,
    pub on_track: usize,
    pub at_risk: usize,
    pub breached: usize,
    pub compliance_percent: f64,
    pub items: Vec<SlaIssueStatus>,
}

fn normalize_priority(raw: &str) -> Result<&'static str, AppError> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "lowest" => Ok("Lowest"),
        "low" => Ok("Low"),
        "medium" => Ok("Medium"),
        "high" => Ok("High"),
        "urgent" => Ok("Urgent"),
        _ => Err(AppError::ValidationError(
            "Priority must be one of: Lowest, Low, Medium, High, Urgent".into(),
        )),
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

pub async fn list_policies(
    user: AuthenticatedUser,
    State(state): State<AppState>,
    Path(project_id): Path<Uuid>,
) -> Result<Json<Vec<SlaPolicy>>, AppError> {
    let mut conn = state.pool.acquire().await?;
    require_project_role(&mut conn, project_id, user.id).await?;

    let policies = sqlx::query_as::<_, SlaPolicy>(
        "SELECT id, project_id, priority, first_response_minutes, resolution_minutes, enabled, updated_at
         FROM project_sla_policies
         WHERE project_id = $1
         ORDER BY CASE priority
             WHEN 'Urgent' THEN 1
             WHEN 'High' THEN 2
             WHEN 'Medium' THEN 3
             WHEN 'Low' THEN 4
             ELSE 5
         END",
    )
    .bind(project_id)
    .fetch_all(&mut *conn)
    .await?;

    Ok(Json(policies))
}

pub async fn save_policies(
    user: AuthenticatedUser,
    State(state): State<AppState>,
    Path(project_id): Path<Uuid>,
    Json(payload): Json<SaveSlaPoliciesRequest>,
) -> Result<Json<Vec<SlaPolicy>>, AppError> {
    let mut tx = state.pool.begin().await?;
    let role = require_project_role(&mut tx, project_id, user.id).await?;
    if !matches!(role.as_str(), "Owner" | "Admin") {
        return Err(AppError::Forbidden(
            "Only workspace owners and admins can configure SLA policies".into(),
        ));
    }

    let mut deduped: Vec<(&'static str, i32, i32, bool)> =
        Vec::with_capacity(payload.policies.len());
    for item in &payload.policies {
        let priority = normalize_priority(&item.priority)?;
        if item.first_response_minutes <= 0 || item.resolution_minutes <= 0 {
            return Err(AppError::ValidationError(
                "SLA durations must be positive numbers of minutes".into(),
            ));
        }
        if let Some(existing) = deduped.iter_mut().find(|(p, _, _, _)| *p == priority) {
            *existing = (
                priority,
                item.first_response_minutes,
                item.resolution_minutes,
                item.enabled,
            );
        } else {
            deduped.push((
                priority,
                item.first_response_minutes,
                item.resolution_minutes,
                item.enabled,
            ));
        }
    }

    if !deduped.is_empty() {
        let priorities: Vec<&str> = deduped.iter().map(|(p, _, _, _)| *p).collect();
        let first_responses: Vec<i32> = deduped.iter().map(|(_, fr, _, _)| *fr).collect();
        let resolutions: Vec<i32> = deduped.iter().map(|(_, _, r, _)| *r).collect();
        let enabled_flags: Vec<bool> = deduped.iter().map(|(_, _, _, en)| *en).collect();

        sqlx::query(
            "INSERT INTO project_sla_policies
                (project_id, priority, first_response_minutes, resolution_minutes, enabled, updated_at)
             SELECT $1, u.priority, u.first_response_minutes, u.resolution_minutes, u.enabled, NOW()
             FROM unnest($2::text[], $3::int4[], $4::int4[], $5::bool[])
                 AS u(priority, first_response_minutes, resolution_minutes, enabled)
             ON CONFLICT (project_id, priority) DO UPDATE SET
                first_response_minutes = EXCLUDED.first_response_minutes,
                resolution_minutes = EXCLUDED.resolution_minutes,
                enabled = EXCLUDED.enabled,
                updated_at = NOW()",
        )
        .bind(project_id)
        .bind(&priorities)
        .bind(&first_responses)
        .bind(&resolutions)
        .bind(&enabled_flags)
        .execute(&mut *tx)
        .await?;
    }

    let policies = sqlx::query_as::<_, SlaPolicy>(
        "SELECT id, project_id, priority, first_response_minutes, resolution_minutes, enabled, updated_at
         FROM project_sla_policies
         WHERE project_id = $1
         ORDER BY CASE priority
             WHEN 'Urgent' THEN 1
             WHEN 'High' THEN 2
             WHEN 'Medium' THEN 3
             WHEN 'Low' THEN 4
             ELSE 5
         END",
    )
    .bind(project_id)
    .fetch_all(&mut *tx)
    .await?;

    tx.commit().await?;
    Ok(Json(policies))
}

#[derive(FromRow)]
struct OpenSlaIssueRow {
    id: Uuid,
    identifier: String,
    title: String,
    priority: String,
    resolution_minutes: i32,
    created_at: DateTime<Utc>,
}

pub async fn summary(
    user: AuthenticatedUser,
    State(state): State<AppState>,
    Path(project_id): Path<Uuid>,
) -> Result<Json<SlaSummaryResponse>, AppError> {
    let mut conn = state.pool.acquire().await?;
    require_project_role(&mut conn, project_id, user.id).await?;

    let rows = sqlx::query_as::<_, OpenSlaIssueRow>(
        "SELECT i.id, pr.project_key || '-' || i.issue_number::text AS identifier,
                i.title, i.priority, p.resolution_minutes, i.created_at
         FROM issues i
         JOIN projects pr ON pr.id = i.project_id
         JOIN issue_statuses s ON s.id = i.status_id
         JOIN project_sla_policies p ON p.project_id = i.project_id AND p.priority = i.priority
         WHERE i.project_id = $1
           AND i.archived_at IS NULL
           AND s.category <> 'Done'
           AND p.enabled = TRUE
         ORDER BY i.created_at ASC
         LIMIT 200",
    )
    .bind(project_id)
    .fetch_all(&mut *conn)
    .await?;

    let now = Utc::now();
    let mut on_track = 0usize;
    let mut at_risk = 0usize;
    let mut breached = 0usize;
    let mut items = Vec::with_capacity(rows.len());

    for row in rows {
        let elapsed = (now - row.created_at).num_minutes().max(0);
        let target = i64::from(row.resolution_minutes);
        let remaining = target - elapsed;
        let state_label = if remaining <= 0 {
            breached += 1;
            "breached"
        } else if remaining * 4 <= target {
            at_risk += 1;
            "at_risk"
        } else {
            on_track += 1;
            "on_track"
        };
        items.push(SlaIssueStatus {
            issue_id: row.id,
            identifier: row.identifier,
            title: row.title,
            priority: row.priority,
            target_minutes: row.resolution_minutes,
            elapsed_minutes: elapsed,
            remaining_minutes: remaining,
            state: state_label.to_string(),
        });
    }

    let total_tracked = items.len();
    let compliance_percent = if total_tracked == 0 {
        100.0
    } else {
        (((total_tracked - breached) as f64 / total_tracked as f64) * 1000.0).round() / 10.0
    };

    Ok(Json(SlaSummaryResponse {
        total_tracked,
        on_track,
        at_risk,
        breached,
        compliance_percent,
        items,
    }))
}
