use axum::{
    extract::{Path, State},
    http::StatusCode,
    Json,
};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::common::{
    auth::{AuthenticatedUser, WorkspaceRole},
    error::AppError,
    state::AppState,
};

#[derive(Debug, Serialize, sqlx::FromRow)]
pub struct BoardResponse {
    pub id: Uuid,
    pub project_id: Uuid,
    pub name: String,
    pub description: Option<String>,
    pub position: f64,
    pub filter_params: serde_json::Value,
    pub is_default: bool,
    pub created_at: chrono::DateTime<chrono::Utc>,
    pub updated_at: chrono::DateTime<chrono::Utc>,
}

#[derive(Debug, Deserialize)]
pub struct CreateBoardRequest {
    pub name: String,
    pub description: Option<String>,
    pub filter_params: Option<serde_json::Value>,
    pub position: Option<f64>,
    pub is_default: Option<bool>,
}

fn deserialize_optional_nullable_string<'de, D>(
    deserializer: D,
) -> Result<Option<Option<String>>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    Ok(Some(Option::<String>::deserialize(deserializer)?))
}

#[derive(Debug, Deserialize)]
pub struct UpdateBoardRequest {
    pub name: Option<String>,
    #[serde(default, deserialize_with = "deserialize_optional_nullable_string")]
    pub description: Option<Option<String>>,
    pub filter_params: Option<serde_json::Value>,
    pub position: Option<f64>,
    pub is_default: Option<bool>,
}

async fn project_workspace(
    pool: &sqlx::PgPool,
    project_id: Uuid,
    user_id: Uuid,
) -> Result<(Uuid, WorkspaceRole), AppError> {
    let row = sqlx::query_as::<_, (Uuid, String)>(
        r#"
        SELECT p.workspace_id, wm.role
        FROM projects p
        JOIN workspace_members wm ON wm.workspace_id = p.workspace_id
        WHERE p.id = $1
          AND wm.user_id = $2
          AND p.archived_at IS NULL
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
    .map_err(AppError::DatabaseError)?
    .ok_or_else(|| AppError::NotFound("Project not found".into()))?;

    let role = WorkspaceRole::parse(&row.1)
        .ok_or_else(|| AppError::Internal("Invalid workspace role".into()))?;
    Ok((row.0, role))
}

fn validate_name(name: &str) -> Result<&str, AppError> {
    let trimmed = name.trim();
    if trimmed.is_empty() || trimmed.len() > 120 {
        return Err(AppError::BadRequest(
            "Board name must be between 1 and 120 characters".into(),
        ));
    }
    Ok(trimmed)
}

fn normalize_filter_params(
    value: Option<serde_json::Value>,
) -> Result<serde_json::Value, AppError> {
    match value {
        None => Ok(serde_json::json!({})),
        Some(serde_json::Value::Object(map)) => {
            let mut out = serde_json::Map::new();
            for (key, val) in map {
                match val {
                    serde_json::Value::String(s) if !s.is_empty() => {
                        out.insert(key, serde_json::Value::String(s));
                    }
                    serde_json::Value::Null | serde_json::Value::String(_) => {}
                    _ => {
                        return Err(AppError::BadRequest(format!(
                            "filter_params.{key} must be a string"
                        )));
                    }
                }
            }
            Ok(serde_json::Value::Object(out))
        }
        Some(_) => Err(AppError::BadRequest(
            "filter_params must be a JSON object".into(),
        )),
    }
}

fn validate_position(position: f64) -> Result<f64, AppError> {
    if !position.is_finite() {
        return Err(AppError::BadRequest(
            "Board position must be a finite number".into(),
        ));
    }
    Ok(position)
}

pub async fn list_boards(
    auth_user: AuthenticatedUser,
    Path(project_id): Path<Uuid>,
    State(state): State<AppState>,
) -> Result<Json<Vec<BoardResponse>>, AppError> {
    project_workspace(&state.pool, project_id, auth_user.id).await?;

    let mut boards = sqlx::query_as::<_, BoardResponse>(
        r#"
        SELECT id, project_id, name, description, position, filter_params, is_default, created_at, updated_at
        FROM project_boards
        WHERE project_id = $1
        ORDER BY position ASC, created_at ASC
        "#,
    )
    .bind(project_id)
    .fetch_all(&state.pool)
    .await
    .map_err(AppError::DatabaseError)?;

    // Self-heal projects that were seeded or imported without a default board row.
    if boards.is_empty() {
        let mut tx = state.pool.begin().await.map_err(AppError::DatabaseError)?;
        sqlx::query("SELECT id FROM projects WHERE id = $1 FOR UPDATE")
            .bind(project_id)
            .execute(&mut *tx)
            .await
            .map_err(AppError::DatabaseError)?;

        boards = sqlx::query_as::<_, BoardResponse>(
            r#"
            SELECT id, project_id, name, description, position, filter_params, is_default, created_at, updated_at
            FROM project_boards
            WHERE project_id = $1
            ORDER BY position ASC, created_at ASC
            "#,
        )
        .bind(project_id)
        .fetch_all(&mut *tx)
        .await
        .map_err(AppError::DatabaseError)?;

        if boards.is_empty() {
            let default_board = sqlx::query_as::<_, BoardResponse>(
                r#"
                INSERT INTO project_boards (project_id, name, position, filter_params, is_default, created_by)
                VALUES ($1, 'Board', 1000, '{}'::jsonb, true, $2)
                RETURNING id, project_id, name, description, position, filter_params, is_default, created_at, updated_at
                "#,
            )
            .bind(project_id)
            .bind(auth_user.id)
            .fetch_one(&mut *tx)
            .await
            .map_err(AppError::DatabaseError)?;
            boards.push(default_board);
        }

        tx.commit().await.map_err(AppError::DatabaseError)?;
    }

    Ok(Json(boards))
}

pub async fn create_board(
    auth_user: AuthenticatedUser,
    Path(project_id): Path<Uuid>,
    State(state): State<AppState>,
    Json(req): Json<CreateBoardRequest>,
) -> Result<(StatusCode, Json<BoardResponse>), AppError> {
    let (_, role) = project_workspace(&state.pool, project_id, auth_user.id).await?;
    if !role.can_manage_workspace() {
        return Err(AppError::Forbidden(
            "Only workspace owners and admins can create boards".into(),
        ));
    }

    let name = validate_name(&req.name)?.to_string();
    let filter_params = normalize_filter_params(req.filter_params)?;
    let requested_position = req.position.map(validate_position).transpose()?;
    let description = req
        .description
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);

    let mut tx = state.pool.begin().await.map_err(AppError::DatabaseError)?;
    sqlx::query("SELECT id FROM projects WHERE id = $1 FOR UPDATE")
        .bind(project_id)
        .execute(&mut *tx)
        .await
        .map_err(AppError::DatabaseError)?;

    let (existing_count, max_position): (i64, f64) = sqlx::query_as(
        "SELECT COUNT(*), COALESCE(MAX(position), 0.0)::double precision FROM project_boards WHERE project_id = $1",
    )
    .bind(project_id)
    .fetch_one(&mut *tx)
    .await
    .map_err(AppError::DatabaseError)?;

    let make_default = req.is_default.unwrap_or(false) || existing_count == 0;
    let position = requested_position.unwrap_or(max_position + 1000.0);

    if make_default {
        sqlx::query("UPDATE project_boards SET is_default = false WHERE project_id = $1")
            .bind(project_id)
            .execute(&mut *tx)
            .await
            .map_err(AppError::DatabaseError)?;
    }

    let board = sqlx::query_as::<_, BoardResponse>(
        r#"
        INSERT INTO project_boards (project_id, name, description, position, filter_params, is_default, created_by)
        VALUES ($1, $2, $3, $4, $5, $6, $7)
        RETURNING id, project_id, name, description, position, filter_params, is_default, created_at, updated_at
        "#,
    )
    .bind(project_id)
    .bind(&name)
    .bind(&description)
    .bind(position)
    .bind(&filter_params)
    .bind(make_default)
    .bind(auth_user.id)
    .fetch_one(&mut *tx)
    .await
    .map_err(AppError::DatabaseError)?;

    tx.commit().await.map_err(AppError::DatabaseError)?;
    Ok((StatusCode::CREATED, Json(board)))
}

pub async fn update_board(
    auth_user: AuthenticatedUser,
    Path((project_id, board_id)): Path<(Uuid, Uuid)>,
    State(state): State<AppState>,
    Json(req): Json<UpdateBoardRequest>,
) -> Result<Json<BoardResponse>, AppError> {
    let (_, role) = project_workspace(&state.pool, project_id, auth_user.id).await?;
    if !role.can_manage_workspace() {
        return Err(AppError::Forbidden(
            "Only workspace owners and admins can update boards".into(),
        ));
    }

    let requested_name = req
        .name
        .as_deref()
        .map(validate_name)
        .transpose()?
        .map(str::to_string);
    let requested_filter_params = match req.filter_params {
        Some(value) => Some(normalize_filter_params(Some(value))?),
        None => None,
    };
    let requested_position = req.position.map(validate_position).transpose()?;

    let mut tx = state.pool.begin().await.map_err(AppError::DatabaseError)?;
    sqlx::query("SELECT id FROM projects WHERE id = $1 FOR UPDATE")
        .bind(project_id)
        .execute(&mut *tx)
        .await
        .map_err(AppError::DatabaseError)?;

    let existing = sqlx::query_as::<_, BoardResponse>(
        r#"
        SELECT id, project_id, name, description, position, filter_params, is_default, created_at, updated_at
        FROM project_boards
        WHERE id = $1 AND project_id = $2
        "#,
    )
    .bind(board_id)
    .bind(project_id)
    .fetch_optional(&mut *tx)
    .await
    .map_err(AppError::DatabaseError)?
    .ok_or_else(|| AppError::NotFound("Board not found".into()))?;

    let name = requested_name.unwrap_or_else(|| existing.name.clone());
    let description = match &req.description {
        Some(Some(value)) => {
            let trimmed = value.trim();
            if trimmed.is_empty() {
                None
            } else {
                Some(trimmed.to_string())
            }
        }
        Some(None) => None,
        None => existing.description.clone(),
    };
    let filter_params = requested_filter_params.unwrap_or_else(|| existing.filter_params.clone());
    let position = requested_position.unwrap_or(existing.position);
    let make_default = req.is_default.unwrap_or(existing.is_default);
    if existing.is_default && req.is_default == Some(false) {
        return Err(AppError::BadRequest(
            "Set another board as default instead of unsetting the current default".into(),
        ));
    }

    if make_default && !existing.is_default {
        sqlx::query("UPDATE project_boards SET is_default = false WHERE project_id = $1")
            .bind(project_id)
            .execute(&mut *tx)
            .await
            .map_err(AppError::DatabaseError)?;
    }

    let board = sqlx::query_as::<_, BoardResponse>(
        r#"
        UPDATE project_boards
        SET name = $3,
            description = $4,
            position = $5,
            filter_params = $6,
            is_default = $7,
            updated_at = NOW()
        WHERE id = $1 AND project_id = $2
        RETURNING id, project_id, name, description, position, filter_params, is_default, created_at, updated_at
        "#,
    )
    .bind(board_id)
    .bind(project_id)
    .bind(&name)
    .bind(&description)
    .bind(position)
    .bind(&filter_params)
    .bind(make_default)
    .fetch_one(&mut *tx)
    .await
    .map_err(AppError::DatabaseError)?;

    tx.commit().await.map_err(AppError::DatabaseError)?;
    Ok(Json(board))
}

pub async fn delete_board(
    auth_user: AuthenticatedUser,
    Path((project_id, board_id)): Path<(Uuid, Uuid)>,
    State(state): State<AppState>,
) -> Result<StatusCode, AppError> {
    let (_, role) = project_workspace(&state.pool, project_id, auth_user.id).await?;
    if !role.can_manage_workspace() {
        return Err(AppError::Forbidden(
            "Only workspace owners and admins can delete boards".into(),
        ));
    }

    let mut tx = state.pool.begin().await.map_err(AppError::DatabaseError)?;
    sqlx::query("SELECT id FROM projects WHERE id = $1 FOR UPDATE")
        .bind(project_id)
        .execute(&mut *tx)
        .await
        .map_err(AppError::DatabaseError)?;

    let existing = sqlx::query_as::<_, BoardResponse>(
        r#"
        SELECT id, project_id, name, description, position, filter_params, is_default, created_at, updated_at
        FROM project_boards
        WHERE id = $1 AND project_id = $2
        "#,
    )
    .bind(board_id)
    .bind(project_id)
    .fetch_optional(&mut *tx)
    .await
    .map_err(AppError::DatabaseError)?
    .ok_or_else(|| AppError::NotFound("Board not found".into()))?;

    let board_count =
        sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM project_boards WHERE project_id = $1")
            .bind(project_id)
            .fetch_one(&mut *tx)
            .await
            .map_err(AppError::DatabaseError)?;

    if board_count <= 1 {
        return Err(AppError::BadRequest(
            "A project must keep at least one board".into(),
        ));
    }

    let replacement_board_id: Uuid = sqlx::query_scalar(
        r#"
        SELECT id FROM project_boards
        WHERE project_id = $1 AND id <> $2
        ORDER BY is_default DESC, position ASC, created_at ASC
        LIMIT 1
        "#,
    )
    .bind(project_id)
    .bind(board_id)
    .fetch_one(&mut *tx)
    .await
    .map_err(AppError::DatabaseError)?;

    sqlx::query(
        "UPDATE issues SET board_id = $1, updated_at = NOW() WHERE project_id = $2 AND board_id = $3",
    )
    .bind(replacement_board_id)
    .bind(project_id)
    .bind(board_id)
    .execute(&mut *tx)
    .await
    .map_err(AppError::DatabaseError)?;

    sqlx::query("DELETE FROM project_boards WHERE id = $1 AND project_id = $2")
        .bind(board_id)
        .bind(project_id)
        .execute(&mut *tx)
        .await
        .map_err(AppError::DatabaseError)?;

    if existing.is_default {
        sqlx::query(
            "UPDATE project_boards SET is_default = true, updated_at = NOW() WHERE id = $1",
        )
        .bind(replacement_board_id)
        .execute(&mut *tx)
        .await
        .map_err(AppError::DatabaseError)?;
    }

    tx.commit().await.map_err(AppError::DatabaseError)?;
    Ok(StatusCode::NO_CONTENT)
}

/// Inserts the default board for a newly created project inside an open transaction.
pub async fn insert_default_board<'e, E>(
    executor: E,
    project_id: Uuid,
    created_by: Uuid,
) -> Result<(), AppError>
where
    E: sqlx::Executor<'e, Database = sqlx::Postgres>,
{
    sqlx::query(
        r#"
        INSERT INTO project_boards (project_id, name, position, filter_params, is_default, created_by)
        VALUES ($1, 'Board', 1000, '{}'::jsonb, true, $2)
        "#,
    )
    .bind(project_id)
    .bind(created_by)
    .execute(executor)
    .await
    .map_err(AppError::DatabaseError)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn update_board_request_distinguishes_omitted_vs_null_description() {
        let omitted: UpdateBoardRequest = serde_json::from_str(r#"{"name":"Sprint"}"#).unwrap();
        assert!(omitted.description.is_none());

        let cleared: UpdateBoardRequest = serde_json::from_str(r#"{"description":null}"#).unwrap();
        assert_eq!(cleared.description, Some(None));

        let updated: UpdateBoardRequest =
            serde_json::from_str(r#"{"description":"Triage queue"}"#).unwrap();
        assert_eq!(updated.description, Some(Some("Triage queue".into())));
    }

    #[test]
    fn validate_position_rejects_non_finite_values() {
        assert!(validate_position(1000.0).is_ok());
        assert!(validate_position(f64::NAN).is_err());
        assert!(validate_position(f64::INFINITY).is_err());
    }

    #[test]
    fn normalize_filter_params_strips_empty_and_null_entries() {
        let normalized = normalize_filter_params(Some(serde_json::json!({
            "type": "Bug",
            "priority": "",
            "sprint": null,
        })))
        .unwrap();
        assert_eq!(normalized, serde_json::json!({ "type": "Bug" }));
    }
}
