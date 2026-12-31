use axum::{
    extract::{Path, State},
    http::StatusCode,
    Json,
};
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use uuid::Uuid;

use crate::common::{auth::AuthenticatedUser, error::AppError, state::AppState};
use crate::domain::issues::key_history::{self, KeyChange};

#[derive(Debug, Serialize, sqlx::FromRow, ToSchema)]
pub struct WatcherInfo {
    pub user_id: Uuid,
    pub name: String,
    pub avatar_url: Option<String>,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct IssueInteractionsResponse {
    pub watcher_count: i64,
    pub watching: bool,
    pub vote_count: i64,
    pub voted: bool,
    pub watchers: Vec<WatcherInfo>,
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct CloneIssueRequest {
    pub title: Option<String>,
    #[serde(default)]
    pub include_subtasks: bool,
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct MoveIssueRequest {
    pub target_project_id: Uuid,
    pub target_status_id: Uuid,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct IssueKeySummary {
    pub id: Uuid,
    pub project_id: Uuid,
    pub identifier: String,
}

pub(crate) async fn ensure_issue_access(
    executor: impl sqlx::PgExecutor<'_>,
    issue_id: Uuid,
    user_id: Uuid,
) -> Result<(Uuid, Uuid, String), AppError> {
    let row: Option<(Uuid, Uuid, String)> = sqlx::query_as(
        r#"
        SELECT p.workspace_id, i.project_id, wm.role
        FROM issues i
        JOIN projects p ON p.id = i.project_id
        JOIN workspace_members wm ON wm.workspace_id = p.workspace_id
        WHERE i.id = $1
          AND wm.user_id = $2
          AND i.archived_at IS NULL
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
    .bind(issue_id)
    .bind(user_id)
    .fetch_optional(executor)
    .await
    .map_err(AppError::DatabaseError)?;
    row.ok_or_else(|| AppError::NotFound("Issue not found or access denied".into()))
}

pub async fn get_interactions(
    user: AuthenticatedUser,
    Path(issue_id): Path<Uuid>,
    State(state): State<AppState>,
) -> Result<Json<IssueInteractionsResponse>, AppError> {
    ensure_issue_access(&state.pool, issue_id, user.id).await?;
    let watchers = sqlx::query_as::<_, WatcherInfo>(
        r#"
        SELECT u.id AS user_id, u.name, u.avatar_url
        FROM issue_watchers w
        JOIN users u ON u.id = w.user_id
        WHERE w.issue_id = $1
        ORDER BY w.created_at ASC
        "#,
    )
    .bind(issue_id)
    .fetch_all(&state.pool)
    .await
    .map_err(AppError::DatabaseError)?;

    let vote_count: i64 =
        sqlx::query_scalar("SELECT COUNT(*)::bigint FROM issue_votes WHERE issue_id = $1")
            .bind(issue_id)
            .fetch_one(&state.pool)
            .await
            .map_err(AppError::DatabaseError)?;
    let voted: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM issue_votes WHERE issue_id = $1 AND user_id = $2)",
    )
    .bind(issue_id)
    .bind(user.id)
    .fetch_one(&state.pool)
    .await
    .map_err(AppError::DatabaseError)?;

    let watching = watchers.iter().any(|w| w.user_id == user.id);
    Ok(Json(IssueInteractionsResponse {
        watcher_count: watchers.len() as i64,
        watching,
        vote_count,
        voted,
        watchers,
    }))
}

pub async fn watch(
    user: AuthenticatedUser,
    Path(issue_id): Path<Uuid>,
    State(state): State<AppState>,
) -> Result<StatusCode, AppError> {
    ensure_issue_access(&state.pool, issue_id, user.id).await?;
    sqlx::query(
        "INSERT INTO issue_watchers (issue_id, user_id) VALUES ($1, $2) ON CONFLICT DO NOTHING",
    )
    .bind(issue_id)
    .bind(user.id)
    .execute(&state.pool)
    .await
    .map_err(AppError::DatabaseError)?;
    Ok(StatusCode::NO_CONTENT)
}

pub async fn unwatch(
    user: AuthenticatedUser,
    Path(issue_id): Path<Uuid>,
    State(state): State<AppState>,
) -> Result<StatusCode, AppError> {
    ensure_issue_access(&state.pool, issue_id, user.id).await?;
    sqlx::query("DELETE FROM issue_watchers WHERE issue_id = $1 AND user_id = $2")
        .bind(issue_id)
        .bind(user.id)
        .execute(&state.pool)
        .await
        .map_err(AppError::DatabaseError)?;
    Ok(StatusCode::NO_CONTENT)
}

pub async fn vote(
    user: AuthenticatedUser,
    Path(issue_id): Path<Uuid>,
    State(state): State<AppState>,
) -> Result<StatusCode, AppError> {
    ensure_issue_access(&state.pool, issue_id, user.id).await?;
    sqlx::query(
        "INSERT INTO issue_votes (issue_id, user_id) VALUES ($1, $2) ON CONFLICT DO NOTHING",
    )
    .bind(issue_id)
    .bind(user.id)
    .execute(&state.pool)
    .await
    .map_err(AppError::DatabaseError)?;
    Ok(StatusCode::NO_CONTENT)
}

pub async fn unvote(
    user: AuthenticatedUser,
    Path(issue_id): Path<Uuid>,
    State(state): State<AppState>,
) -> Result<StatusCode, AppError> {
    ensure_issue_access(&state.pool, issue_id, user.id).await?;
    sqlx::query("DELETE FROM issue_votes WHERE issue_id = $1 AND user_id = $2")
        .bind(issue_id)
        .bind(user.id)
        .execute(&state.pool)
        .await
        .map_err(AppError::DatabaseError)?;
    Ok(StatusCode::NO_CONTENT)
}

pub async fn clone_issue(
    user: AuthenticatedUser,
    Path(issue_id): Path<Uuid>,
    State(state): State<AppState>,
    Json(req): Json<CloneIssueRequest>,
) -> Result<(StatusCode, Json<IssueKeySummary>), AppError> {
    let (workspace_id, project_id, role) =
        ensure_issue_access(&state.pool, issue_id, user.id).await?;
    crate::domain::workspaces::configuration::permit(
        &state.pool,
        workspace_id,
        &role,
        "edit_issues",
    )
    .await?;
    if role == "Viewer" {
        return Err(AppError::Forbidden("Viewers cannot clone issues".into()));
    }

    let mut tx = state.pool.begin().await.map_err(AppError::DatabaseError)?;
    let (project_key, next_num): (String, i32) = sqlx::query_as(
        "UPDATE projects SET issue_counter = issue_counter + 1 WHERE id = $1 RETURNING project_key, issue_counter",
    )
    .bind(project_id)
    .fetch_one(&mut *tx)
    .await
    .map_err(AppError::DatabaseError)?;

    #[derive(sqlx::FromRow)]
    struct CloneSourceRow {
        title: String,
        description: Option<String>,
        r#type: String,
        priority: String,
        status_id: Uuid,
        assignee_id: Option<Uuid>,
        component_id: Option<Uuid>,
        release_id: Option<Uuid>,
        story_points: Option<i32>,
        custom_values: serde_json::Value,
        security_level: String,
    }

    let src = sqlx::query_as::<_, CloneSourceRow>(
        r#"
        SELECT title, description, type, priority, status_id, assignee_id,
               component_id, release_id, story_points, custom_values, security_level
        FROM issues
        WHERE id = $1 AND archived_at IS NULL
        "#,
    )
    .bind(issue_id)
    .fetch_one(&mut *tx)
    .await
    .map_err(AppError::DatabaseError)?;

    let cloned_title = req
        .title
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| format!("Copy of {}", src.title));

    let max_pos: f64 = sqlx::query_scalar(
        "SELECT COALESCE(MAX(position), 0)::float8 FROM issues WHERE project_id = $1 AND status_id = $2",
    )
    .bind(project_id)
    .bind(src.status_id)
    .fetch_one(&mut *tx)
    .await
    .map_err(AppError::DatabaseError)?;

    let new_id: Uuid = sqlx::query_scalar(
        r#"
        INSERT INTO issues (
            project_id, issue_number, title, description, type, priority, status_id,
            assignee_id, reporter_id, component_id, release_id, story_points,
            position, custom_values, security_level
        )
        VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15)
        RETURNING id
        "#,
    )
    .bind(project_id)
    .bind(next_num)
    .bind(&cloned_title)
    .bind(&src.description)
    .bind(&src.r#type)
    .bind(&src.priority)
    .bind(src.status_id)
    .bind(src.assignee_id)
    .bind(user.id)
    .bind(src.component_id)
    .bind(src.release_id)
    .bind(src.story_points)
    .bind(max_pos + 1000.0)
    .bind(&src.custom_values)
    .bind(&src.security_level)
    .fetch_one(&mut *tx)
    .await
    .map_err(AppError::DatabaseError)?;

    // Copy labels
    sqlx::query(
        "INSERT INTO issue_labels (issue_id, label_id) SELECT $1, label_id FROM issue_labels WHERE issue_id = $2 ON CONFLICT DO NOTHING",
    )
    .bind(new_id)
    .bind(issue_id)
    .execute(&mut *tx)
    .await
    .map_err(AppError::DatabaseError)?;

    if req.include_subtasks {
        let subtasks: Vec<(String, String, String, Uuid)> = sqlx::query_as(
            "SELECT title, type, priority, status_id FROM issues WHERE parent_issue_id = $1 AND archived_at IS NULL ORDER BY position, id",
        )
        .bind(issue_id)
        .fetch_all(&mut *tx)
        .await
        .map_err(AppError::DatabaseError)?;

        if !subtasks.is_empty() {
            let count = subtasks.len() as i32;
            let end_num: i32 = sqlx::query_scalar(
                "UPDATE projects SET issue_counter = issue_counter + $1 WHERE id = $2 RETURNING issue_counter",
            )
            .bind(count)
            .bind(project_id)
            .fetch_one(&mut *tx)
            .await
            .map_err(AppError::DatabaseError)?;
            let start_num = end_num - count + 1;

            let mut nums = Vec::with_capacity(subtasks.len());
            let mut titles = Vec::with_capacity(subtasks.len());
            let mut types = Vec::with_capacity(subtasks.len());
            let mut priorities = Vec::with_capacity(subtasks.len());
            let mut status_ids = Vec::with_capacity(subtasks.len());
            let mut positions = Vec::with_capacity(subtasks.len());

            for (idx, (st_title, st_type, st_priority, st_status)) in
                subtasks.into_iter().enumerate()
            {
                nums.push(start_num + idx as i32);
                titles.push(st_title);
                types.push(st_type);
                priorities.push(st_priority);
                status_ids.push(st_status);
                positions.push(((idx + 1) as f64) * 1000.0);
            }

            sqlx::query(
                r#"
                INSERT INTO issues (
                    project_id, issue_number, title, type, priority, status_id,
                    reporter_id, parent_issue_id, position
                )
                SELECT $1, u.issue_number, u.title, u.type, u.priority, u.status_id,
                       $2, $3, u.position
                FROM unnest(
                    $4::int4[],
                    $5::text[],
                    $6::text[],
                    $7::text[],
                    $8::uuid[],
                    $9::float8[]
                ) AS u(issue_number, title, type, priority, status_id, position)
                "#,
            )
            .bind(project_id)
            .bind(user.id)
            .bind(new_id)
            .bind(&nums)
            .bind(&titles)
            .bind(&types)
            .bind(&priorities)
            .bind(&status_ids)
            .bind(&positions)
            .execute(&mut *tx)
            .await
            .map_err(AppError::DatabaseError)?;
        }
    }

    tx.commit().await.map_err(AppError::DatabaseError)?;

    Ok((
        StatusCode::CREATED,
        Json(IssueKeySummary {
            id: new_id,
            project_id,
            identifier: format!("{project_key}-{next_num}"),
        }),
    ))
}

pub async fn move_issue(
    user: AuthenticatedUser,
    Path(issue_id): Path<Uuid>,
    State(state): State<AppState>,
    Json(req): Json<MoveIssueRequest>,
) -> Result<Json<IssueKeySummary>, AppError> {
    let (workspace_id, current_project_id, role) =
        ensure_issue_access(&state.pool, issue_id, user.id).await?;
    crate::domain::workspaces::configuration::permit(
        &state.pool,
        workspace_id,
        &role,
        "edit_issues",
    )
    .await?;
    if role == "Viewer" {
        return Err(AppError::Forbidden("Viewers cannot move issues".into()));
    }
    if req.target_project_id == current_project_id {
        return Err(AppError::BadRequest(
            "Issue is already in the selected project".into(),
        ));
    }

    let mut tx = state.pool.begin().await.map_err(AppError::DatabaseError)?;

    // Both projects are locked, in id order so that opposite moves cannot deadlock, before
    // the issue's key is read. FOR NO KEY UPDATE lets a concurrent issue change take the
    // key-share lock its history row needs, which would otherwise deadlock with this move.
    sqlx::query(
        "SELECT id FROM projects WHERE id = ANY($1) AND workspace_id = $2
         ORDER BY id FOR NO KEY UPDATE",
    )
    .bind([current_project_id, req.target_project_id])
    .bind(workspace_id)
    .execute(&mut *tx)
    .await
    .map_err(AppError::DatabaseError)?;
    let current: Option<(Uuid, String, i32)> = sqlx::query_as(
        "SELECT i.project_id, p.project_key, i.issue_number
         FROM issues i JOIN projects p ON p.id = i.project_id WHERE i.id = $1",
    )
    .bind(issue_id)
    .fetch_optional(&mut *tx)
    .await
    .map_err(AppError::DatabaseError)?;
    let (old_key, old_number) = current
        .filter(|(project_id, ..)| *project_id == current_project_id)
        .map(|(_, key, number)| (key, number))
        .ok_or_else(|| AppError::Conflict("Issue was changed meanwhile; try again".into()))?;

    // Verify target project is in the same workspace, accessible, and not archived
    let target_ok: Option<(String, i32)> = sqlx::query_as(
        r#"
        UPDATE projects
        SET issue_counter = issue_counter + 1
        WHERE id = $1
          AND workspace_id = $2
          AND archived_at IS NULL
          AND (
              NOT is_private
              OR $3 IN ('Owner', 'Admin')
              OR EXISTS (
                  SELECT 1 FROM project_members pm
                  WHERE pm.project_id = projects.id AND pm.user_id = $4
              )
          )
        RETURNING project_key, issue_counter
        "#,
    )
    .bind(req.target_project_id)
    .bind(workspace_id)
    .bind(&role)
    .bind(user.id)
    .fetch_optional(&mut *tx)
    .await
    .map_err(AppError::DatabaseError)?;
    let (target_key, new_number) = target_ok
        .ok_or_else(|| AppError::NotFound("Target project not found in workspace".into()))?;

    let status_valid: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM issue_statuses WHERE id = $1 AND project_id = $2)",
    )
    .bind(req.target_status_id)
    .bind(req.target_project_id)
    .fetch_one(&mut *tx)
    .await
    .map_err(AppError::DatabaseError)?;
    if !status_valid {
        return Err(AppError::BadRequest(
            "Target status does not belong to target project".into(),
        ));
    }

    key_history::record(
        &mut tx,
        workspace_id,
        &format!("{old_key}-{old_number}"),
        Some(issue_id),
        KeyChange::Moved,
    )
    .await?;

    let max_pos: f64 = sqlx::query_scalar(
        "SELECT COALESCE(MAX(position), 0)::float8 FROM issues WHERE project_id = $1 AND status_id = $2",
    )
    .bind(req.target_project_id)
    .bind(req.target_status_id)
    .fetch_one(&mut *tx)
    .await
    .map_err(AppError::DatabaseError)?;

    sqlx::query(
        r#"
        UPDATE issues
        SET project_id = $2,
            issue_number = $3,
            status_id = $4,
            sprint_id = NULL,
            release_id = NULL,
            component_id = NULL,
            parent_issue_id = NULL,
            position = $5,
            updated_at = NOW()
        WHERE id = $1
        "#,
    )
    .bind(issue_id)
    .bind(req.target_project_id)
    .bind(new_number)
    .bind(req.target_status_id)
    .bind(max_pos + 1000.0)
    .execute(&mut *tx)
    .await
    .map_err(AppError::DatabaseError)?;

    tx.commit().await.map_err(AppError::DatabaseError)?;

    Ok(Json(IssueKeySummary {
        id: issue_id,
        project_id: req.target_project_id,
        identifier: format!("{target_key}-{new_number}"),
    }))
}
