use crate::common::{auth::AuthenticatedUser, error::AppError, state::AppState};
use axum::{
    extract::{Path, Query, State},
    Json,
};
use serde::{Deserialize, Serialize};
use uuid::Uuid;
#[derive(Deserialize)]
pub struct Filter {
    sprint_id: Option<Uuid>,
}
#[derive(Serialize, sqlx::FromRow, utoipa::ToSchema)]
pub struct ReportDay {
    day: String,
    backlog: i64,
    todo: i64,
    active: i64,
    review: i64,
    done: i64,
    lead_days: Option<f64>,
    cycle_days: Option<f64>,
}
#[utoipa::path(get,path="/api/v1/projects/{project}/report",params(("project"=Uuid,Path,description="Project ID"),("sprint_id"=Option<Uuid>,Query,description="Sprint filter")),responses((status=200,body=[ReportDay])))]
pub async fn report(
    user: AuthenticatedUser,
    State(s): State<AppState>,
    Path(project): Path<Uuid>,
    Query(q): Query<Filter>,
) -> Result<Json<Vec<ReportDay>>, AppError> {
    let permitted: bool = sqlx::query_scalar(
        "SELECT EXISTS(
             SELECT 1 FROM projects p
             JOIN workspace_members m ON m.workspace_id = p.workspace_id
             WHERE p.id = $1
               AND m.user_id = $2
               AND (
                   NOT p.is_private
                   OR m.role IN ('Owner', 'Admin')
                   OR EXISTS (
                       SELECT 1 FROM project_members pm
                       WHERE pm.project_id = p.id AND pm.user_id = $2
                   )
               )
               AND ($3::uuid IS NULL OR EXISTS(SELECT 1 FROM sprints WHERE id = $3 AND project_id = p.id))
         )",
    )
    .bind(project)
    .bind(user.id)
    .bind(q.sprint_id)
    .fetch_one(&s.pool)
    .await?;
    if !permitted {
        return Err(AppError::NotFound("Project or sprint unavailable".into()));
    }
    Ok(Json(
        sqlx::query_as(include_str!("report.sql"))
            .bind(project)
            .bind(q.sprint_id)
            .fetch_all(&s.pool)
            .await?,
    ))
}

#[derive(Serialize, sqlx::FromRow, utoipa::ToSchema)]
pub struct SprintVelocity {
    pub sprint_id: Uuid,
    pub sprint_name: String,
    pub status: String,
    pub committed_points: i64,
    pub completed_points: i64,
    pub total_issues: i64,
    pub completed_issues: i64,
}

pub async fn velocity(
    user: AuthenticatedUser,
    State(s): State<AppState>,
    Path(project): Path<Uuid>,
) -> Result<Json<Vec<SprintVelocity>>, AppError> {
    let permitted: bool = sqlx::query_scalar(
        "SELECT EXISTS(
             SELECT 1 FROM projects p
             JOIN workspace_members m ON m.workspace_id = p.workspace_id
             WHERE p.id = $1
               AND m.user_id = $2
               AND (
                   NOT p.is_private
                   OR m.role IN ('Owner', 'Admin')
                   OR EXISTS (
                       SELECT 1 FROM project_members pm
                       WHERE pm.project_id = p.id AND pm.user_id = $2
                   )
               )
         )",
    )
    .bind(project)
    .bind(user.id)
    .fetch_one(&s.pool)
    .await?;
    if !permitted {
        return Err(AppError::NotFound("Project unavailable".into()));
    }
    let rows = sqlx::query_as::<_, SprintVelocity>(
        r#"
        WITH latest AS (
            SELECT id, project_id, name, status, created_at,
                   COALESCE(start_date, created_at) AS starts
            FROM sprints WHERE project_id = $1
            ORDER BY starts DESC, created_at DESC
            LIMIT 20
        )
        SELECT sp.id AS sprint_id,
               sp.name AS sprint_name,
               sp.status,
               COALESCE(SUM(COALESCE(i.story_points, 0)), 0)::bigint AS committed_points,
               COALESCE(SUM(COALESCE(i.story_points, 0)) FILTER (
                   WHERE workflow_category_bucket(sp.project_id, st.category) = 'Done'
               ), 0)::bigint AS completed_points,
               COUNT(i.id)::bigint AS total_issues,
               COUNT(i.id) FILTER (
                   WHERE workflow_category_bucket(sp.project_id, st.category) = 'Done'
               )::bigint AS completed_issues
        FROM latest sp
        LEFT JOIN issues i ON i.sprint_id = sp.id AND i.archived_at IS NULL
        LEFT JOIN issue_statuses st ON st.id = i.status_id
        GROUP BY sp.id, sp.project_id, sp.name, sp.status, sp.starts, sp.created_at
        ORDER BY sp.starts ASC, sp.created_at ASC
        "#,
    )
    .bind(project)
    .fetch_all(&s.pool)
    .await?;
    Ok(Json(rows))
}

#[derive(Serialize, sqlx::FromRow, utoipa::ToSchema)]
pub struct CreatedResolvedDay {
    pub day: String,
    pub created: i64,
    pub resolved: i64,
}

pub async fn created_vs_resolved(
    user: AuthenticatedUser,
    State(s): State<AppState>,
    Path(project): Path<Uuid>,
) -> Result<Json<Vec<CreatedResolvedDay>>, AppError> {
    let permitted: bool = sqlx::query_scalar(
        "SELECT EXISTS(
             SELECT 1 FROM projects p
             JOIN workspace_members m ON m.workspace_id = p.workspace_id
             WHERE p.id = $1
               AND m.user_id = $2
               AND (
                   NOT p.is_private
                   OR m.role IN ('Owner', 'Admin')
                   OR EXISTS (
                       SELECT 1 FROM project_members pm
                       WHERE pm.project_id = p.id AND pm.user_id = $2
                   )
               )
         )",
    )
    .bind(project)
    .bind(user.id)
    .fetch_one(&s.pool)
    .await?;
    if !permitted {
        return Err(AppError::NotFound("Project unavailable".into()));
    }
    let rows = sqlx::query_as::<_, CreatedResolvedDay>(
        r#"
        WITH days AS (
            SELECT generate_series(
                (CURRENT_DATE - INTERVAL '29 days')::date,
                CURRENT_DATE::date,
                INTERVAL '1 day'
            )::date AS d
        )
        SELECT to_char(days.d, 'YYYY-MM-DD') AS day,
               COALESCE((
                   SELECT COUNT(*)::bigint
                   FROM issues i
                   WHERE i.project_id = $1
                     AND i.archived_at IS NULL
                     AND (i.created_at AT TIME ZONE 'UTC')::date = days.d
               ), 0) AS created,
               COALESCE((
                   SELECT COUNT(*)::bigint
                   FROM issues i
                   JOIN issue_statuses st ON st.id = i.status_id
                   WHERE i.project_id = $1
                     AND i.archived_at IS NULL
                     AND workflow_category_bucket(i.project_id, st.category) = 'Done'
                     AND (i.updated_at AT TIME ZONE 'UTC')::date = days.d
               ), 0) AS resolved
        FROM days
        ORDER BY days.d ASC
        "#,
    )
    .bind(project)
    .fetch_all(&s.pool)
    .await?;
    Ok(Json(rows))
}
