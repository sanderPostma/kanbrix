use axum::{
    extract::{Path, State},
    http::StatusCode,
    Json,
};
use uuid::Uuid;
use validator::Validate;

use crate::{
    common::{auth::AuthenticatedUser, error::AppError, state::AppState},
    domain::sprints::dto::{CreateSprintRequest, SprintResponse},
};

#[utoipa::path(get,path="/api/v1/projects/{project_id}/sprints",params(("project_id"=Uuid,Path,description="project id")),responses((status=200,body=[SprintResponse])))]
pub async fn list_project_sprints(
    auth_user: AuthenticatedUser,
    Path(project_id): Path<Uuid>,
    State(state): State<AppState>,
) -> Result<Json<Vec<SprintResponse>>, AppError> {
    let has_access = sqlx::query_scalar::<_, i32>(
        r#"
        SELECT 1
        FROM projects p
        JOIN workspace_members wm ON p.workspace_id = wm.workspace_id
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
    .bind(auth_user.id)
    .fetch_optional(&state.pool)
    .await
    .map_err(AppError::DatabaseError)?
    .is_some();

    if !has_access {
        return Err(AppError::NotFound(
            "Project not found or access denied".into(),
        ));
    }

    let rows = sqlx::query!(
        r#"
        SELECT id, project_id, name, goal, start_date, end_date, status, created_at
        FROM sprints
        WHERE project_id = $1
        ORDER BY created_at DESC
        "#,
        project_id
    )
    .fetch_all(&state.pool)
    .await
    .map_err(AppError::DatabaseError)?;

    let sprints = rows
        .into_iter()
        .map(|r| SprintResponse {
            id: r.id,
            project_id: r.project_id,
            name: r.name,
            goal: r.goal,
            start_date: r.start_date,
            end_date: r.end_date,
            status: r.status,
            created_at: r.created_at,
        })
        .collect();

    Ok(Json(sprints))
}

#[utoipa::path(post,path="/api/v1/projects/{project_id}/sprints",params(("project_id"=Uuid,Path,description="project id")),request_body=CreateSprintRequest,responses((status=201,body=SprintResponse)))]
pub async fn create_sprint(
    auth_user: AuthenticatedUser,
    Path(project_id): Path<Uuid>,
    State(state): State<AppState>,
    Json(payload): Json<CreateSprintRequest>,
) -> Result<(StatusCode, Json<SprintResponse>), AppError> {
    payload
        .validate()
        .map_err(|e| AppError::ValidationError(e.to_string()))?;

    let (workspace_id, role, sprint_enabled): (Uuid, String, bool) = sqlx::query_as(
        r#"
        SELECT p.workspace_id, wm.role, p.sprint_enabled
        FROM projects p
        JOIN workspace_members wm ON p.workspace_id = wm.workspace_id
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
    .bind(auth_user.id)
    .fetch_optional(&state.pool)
    .await
    .map_err(AppError::DatabaseError)?
    .ok_or_else(|| AppError::NotFound("Project not found or access denied".into()))?;

    if !sprint_enabled {
        return Err(AppError::BadRequest(
            "Sprints are disabled for this project".into(),
        ));
    }
    crate::domain::workspaces::configuration::permit(
        &state.pool,
        workspace_id,
        &role,
        "manage_sprints",
    )
    .await?;
    if role == "Viewer" {
        return Err(AppError::Forbidden("Viewers cannot create sprints".into()));
    }

    let row = sqlx::query!(
        r#"
        INSERT INTO sprints (project_id, name, goal, start_date, end_date, status)
        VALUES ($1, $2, $3, $4, $5, 'planned')
        RETURNING id, project_id, name, goal, start_date, end_date, status, created_at
        "#,
        project_id,
        payload.name,
        payload.goal,
        payload.start_date,
        payload.end_date
    )
    .fetch_one(&state.pool)
    .await
    .map_err(AppError::DatabaseError)?;

    Ok((
        StatusCode::CREATED,
        Json(SprintResponse {
            id: row.id,
            project_id: row.project_id,
            name: row.name,
            goal: row.goal,
            start_date: row.start_date,
            end_date: row.end_date,
            status: row.status,
            created_at: row.created_at,
        }),
    ))
}

#[utoipa::path(post,path="/api/v1/sprints/{sprint_id}/start",params(("sprint_id"=Uuid,Path,description="sprint id")),responses((status=200)))]
pub async fn start_sprint(
    auth_user: AuthenticatedUser,
    Path(sprint_id): Path<Uuid>,
    State(state): State<AppState>,
) -> Result<StatusCode, AppError> {
    let (workspace_id, role, sprint_enabled): (Uuid, String, bool) = sqlx::query_as(
        r#"
        SELECT p.workspace_id, wm.role, p.sprint_enabled
        FROM sprints s
        JOIN projects p ON s.project_id = p.id
        JOIN workspace_members wm ON p.workspace_id = wm.workspace_id
        WHERE s.id = $1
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
    .bind(sprint_id)
    .bind(auth_user.id)
    .fetch_optional(&state.pool)
    .await
    .map_err(AppError::DatabaseError)?
    .ok_or_else(|| AppError::NotFound("Sprint not found".into()))?;

    crate::domain::workspaces::configuration::permit(
        &state.pool,
        workspace_id,
        &role,
        "manage_sprints",
    )
    .await?;
    if role == "Viewer" {
        return Err(AppError::Forbidden("Viewers cannot start sprints".into()));
    }

    if !sprint_enabled {
        return Err(AppError::BadRequest("Sprints disabled".into()));
    }
    let changed = sqlx::query!(
        r#"
        UPDATE sprints
        SET status = 'active',
            start_date = COALESCE(start_date, NOW())
        WHERE id = $1 AND status <> 'completed'
        "#,
        sprint_id
    )
    .execute(&state.pool)
    .await
    .map_err(AppError::DatabaseError)?;

    if changed.rows_affected() == 0 {
        return Err(AppError::Conflict("Sprint already completed".into()));
    }
    Ok(StatusCode::OK)
}

#[derive(Debug, Default, serde::Deserialize, utoipa::ToSchema)]
pub struct CompleteSprintRequest {
    pub move_incomplete_to: Option<String>, // "backlog" | "next_sprint" | "new_sprint"
    pub target_sprint_id: Option<Uuid>,
    pub new_sprint_name: Option<String>,
}

#[utoipa::path(post,path="/api/v1/sprints/{sprint_id}/complete",params(("sprint_id"=Uuid,Path,description="sprint id")),responses((status=200)))]
pub async fn complete_sprint(
    auth_user: AuthenticatedUser,
    Path(sprint_id): Path<Uuid>,
    State(state): State<AppState>,
    payload: Option<Json<CompleteSprintRequest>>,
) -> Result<StatusCode, AppError> {
    let (project_id, workspace_id, role, _sprint_enabled): (Uuid, Uuid, String, bool) =
        sqlx::query_as(
            r#"
            SELECT s.project_id, p.workspace_id, wm.role, p.sprint_enabled
            FROM sprints s
            JOIN projects p ON s.project_id = p.id
            JOIN workspace_members wm ON p.workspace_id = wm.workspace_id
            WHERE s.id = $1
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
        .bind(sprint_id)
        .bind(auth_user.id)
        .fetch_optional(&state.pool)
        .await
        .map_err(AppError::DatabaseError)?
        .ok_or_else(|| AppError::NotFound("Sprint not found".into()))?;

    crate::domain::workspaces::configuration::permit(
        &state.pool,
        workspace_id,
        &role,
        "manage_sprints",
    )
    .await?;
    if role == "Viewer" {
        return Err(AppError::Forbidden(
            "Viewers cannot complete sprints".into(),
        ));
    }

    let req = payload.map(|Json(p)| p).unwrap_or_default();
    let mut tx = state.pool.begin().await?;
    // An import locks the project, then issues, then sprints; start with the same lock.
    sqlx::query("SELECT id FROM projects WHERE id = $1 FOR SHARE")
        .bind(project_id)
        .execute(&mut *tx)
        .await?;
    let changed = sqlx::query!(
        r#"
        UPDATE sprints
        SET status = 'completed',
            end_date = NOW()
        WHERE id = $1 AND status <> 'completed'
        "#,
        sprint_id
    )
    .execute(&mut *tx)
    .await?;
    if changed.rows_affected() > 0 {
        let next_sprint_id: Option<Uuid> = match req.move_incomplete_to.as_deref() {
            Some("next_sprint") => {
                if let Some(tid) = req.target_sprint_id {
                    let valid: bool = sqlx::query_scalar(
                        "SELECT EXISTS(SELECT 1 FROM sprints WHERE id = $1 AND project_id = $2 AND status <> 'completed')",
                    )
                    .bind(tid)
                    .bind(project_id)
                    .fetch_one(&mut *tx)
                    .await?;
                    if !valid {
                        return Err(AppError::BadRequest(
                            "Target sprint not found or already completed".into(),
                        ));
                    }
                    Some(tid)
                } else {
                    sqlx::query_scalar(
                        "SELECT id FROM sprints WHERE project_id = $1 AND id <> $2 AND status = 'planned' ORDER BY start_date ASC NULLS LAST, created_at ASC LIMIT 1",
                    )
                    .bind(project_id)
                    .bind(sprint_id)
                    .fetch_optional(&mut *tx)
                    .await?
                }
            }
            Some("new_sprint") => {
                let name = req
                    .new_sprint_name
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .unwrap_or("Next Sprint");
                let created_id: Uuid = sqlx::query_scalar(
                    "INSERT INTO sprints (project_id, name, status) VALUES ($1, $2, 'planned') RETURNING id",
                )
                .bind(project_id)
                .bind(name)
                .fetch_one(&mut *tx)
                .await?;
                Some(created_id)
            }
            _ => None,
        };

        sqlx::query(
            "UPDATE issues i SET sprint_id = $2, updated_at = NOW()
            FROM issue_statuses s WHERE i.status_id = s.id AND i.sprint_id = $1
            AND workflow_category_bucket(i.project_id, s.category) <> 'Done' AND i.archived_at IS NULL",
        )
        .bind(sprint_id)
        .bind(next_sprint_id)
        .execute(&mut *tx)
        .await?;
    }
    tx.commit().await?;
    Ok(StatusCode::OK)
}
