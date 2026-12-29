use axum::{
    extract::{Path, State},
    Json,
};
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use uuid::Uuid;

use crate::common::{auth::AuthenticatedUser, error::AppError, state::AppState};

const MAX_BULK_ISSUES: usize = 100;

fn explicit_nullable<'de, D, T>(deserializer: D) -> Result<Option<Option<T>>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Deserialize<'de>,
{
    Option::<T>::deserialize(deserializer).map(Some)
}

#[derive(Debug, Deserialize, ToSchema)]
pub struct BulkUpdateIssuesRequest {
    pub issue_ids: Vec<Uuid>,
    pub status_id: Option<Uuid>,
    pub priority: Option<String>,
    #[serde(default, deserialize_with = "explicit_nullable")]
    pub assignee_id: Option<Option<Uuid>>,
    #[serde(default, deserialize_with = "explicit_nullable")]
    pub sprint_id: Option<Option<Uuid>>,
    #[serde(default, deserialize_with = "explicit_nullable")]
    pub release_id: Option<Option<Uuid>>,
    #[serde(default, deserialize_with = "explicit_nullable")]
    pub board_id: Option<Option<Uuid>>,
    #[serde(default)]
    pub add_label_ids: Vec<Uuid>,
    #[serde(default)]
    pub remove_label_ids: Vec<Uuid>,
    #[serde(default)]
    pub archive: bool,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct BulkUpdateIssuesResponse {
    pub updated_count: u64,
}

pub async fn bulk_update_issues(
    auth_user: AuthenticatedUser,
    Path(project_id): Path<Uuid>,
    State(state): State<AppState>,
    Json(req): Json<BulkUpdateIssuesRequest>,
) -> Result<Json<BulkUpdateIssuesResponse>, AppError> {
    if req.issue_ids.is_empty() || req.issue_ids.len() > MAX_BULK_ISSUES {
        return Err(AppError::ValidationError(format!(
            "Select between 1 and {MAX_BULK_ISSUES} issues"
        )));
    }

    let (workspace_id, role): (Uuid, String) = sqlx::query_as(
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
    .bind(auth_user.id)
    .fetch_optional(&state.pool)
    .await
    .map_err(AppError::DatabaseError)?
    .ok_or_else(|| AppError::NotFound("Project not found or access denied".into()))?;

    crate::domain::workspaces::configuration::permit(
        &state.pool,
        workspace_id,
        &role,
        "edit_issues",
    )
    .await?;
    if role == "Viewer" {
        return Err(AppError::Forbidden(
            "Viewers cannot bulk edit issues".into(),
        ));
    }
    if req.archive && role != "Owner" {
        return Err(AppError::Forbidden(
            "Only workspace owners can delete issues".into(),
        ));
    }

    if let Some(ref priority) = req.priority {
        if !matches!(
            priority.as_str(),
            "Lowest" | "Low" | "Medium" | "High" | "Urgent"
        ) {
            return Err(AppError::ValidationError("Invalid priority".into()));
        }
    }

    let mut tx = state.pool.begin().await.map_err(AppError::DatabaseError)?;
    // The project is locked before any issue, as an import does: otherwise the two could wait for
    // each other.
    sqlx::query_scalar::<_, Uuid>(
        "SELECT id FROM projects WHERE id = $1 AND archived_at IS NULL FOR SHARE",
    )
    .bind(project_id)
    .fetch_optional(&mut *tx)
    .await
    .map_err(AppError::DatabaseError)?
    .ok_or_else(|| AppError::NotFound("Project not found or access denied".into()))?;

    if let Some(status_id) = req.status_id {
        let valid: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM issue_statuses WHERE id = $1 AND project_id = $2)",
        )
        .bind(status_id)
        .bind(project_id)
        .fetch_one(&mut *tx)
        .await
        .map_err(AppError::DatabaseError)?;
        if !valid {
            return Err(AppError::BadRequest(
                "Invalid status for this project".into(),
            ));
        }
    }

    if let Some(Some(sprint_id)) = req.sprint_id {
        let valid: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM sprints WHERE id = $1 AND project_id = $2)",
        )
        .bind(sprint_id)
        .bind(project_id)
        .fetch_one(&mut *tx)
        .await
        .map_err(AppError::DatabaseError)?;
        if !valid {
            return Err(AppError::BadRequest(
                "Invalid sprint for this project".into(),
            ));
        }
    }

    if let Some(Some(release_id)) = req.release_id {
        let valid: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM project_releases WHERE id = $1 AND project_id = $2)",
        )
        .bind(release_id)
        .bind(project_id)
        .fetch_one(&mut *tx)
        .await
        .map_err(AppError::DatabaseError)?;
        if !valid {
            return Err(AppError::BadRequest(
                "Invalid release for this project".into(),
            ));
        }
    }

    if let Some(Some(assignee_id)) = req.assignee_id {
        let valid: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM workspace_members WHERE workspace_id = $1 AND user_id = $2)",
        )
        .bind(workspace_id)
        .bind(assignee_id)
        .fetch_one(&mut *tx)
        .await
        .map_err(AppError::DatabaseError)?;
        if !valid {
            return Err(AppError::BadRequest(
                "Assignee is not a member of this workspace".into(),
            ));
        }
    }

    if let Some(Some(board_id)) = req.board_id {
        let valid: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM project_boards WHERE id = $1 AND project_id = $2)",
        )
        .bind(board_id)
        .bind(project_id)
        .fetch_one(&mut *tx)
        .await
        .map_err(AppError::DatabaseError)?;
        if !valid {
            return Err(AppError::BadRequest(
                "Invalid board for this project".into(),
            ));
        }
    }

    // All issues are locked in id order before the first one changes: two edits of the same issues
    // then queue, and no trigger locks a sprint while an issue is still waited for.
    sqlx::query(
        "SELECT id FROM issues
         WHERE project_id = $1 AND id = ANY($2) AND archived_at IS NULL
         ORDER BY id FOR NO KEY UPDATE",
    )
    .bind(project_id)
    .bind(&req.issue_ids)
    .execute(&mut *tx)
    .await
    .map_err(AppError::DatabaseError)?;

    let affected_ids: Vec<Uuid> = sqlx::query_scalar(
        r#"
        UPDATE issues
        SET status_id = COALESCE($3, status_id),
            priority = COALESCE($4, priority),
            assignee_id = CASE WHEN $5 THEN $6 ELSE assignee_id END,
            sprint_id = CASE WHEN $7 THEN $8 ELSE sprint_id END,
            release_id = CASE WHEN $9 THEN $10 ELSE release_id END,
            archived_at = CASE WHEN $11 THEN NOW() ELSE archived_at END,
            board_id = CASE WHEN $12 THEN $13 ELSE board_id END,
            updated_at = NOW()
        WHERE project_id = $1
          AND id = ANY($2)
          AND archived_at IS NULL
        RETURNING id
        "#,
    )
    .bind(project_id)
    .bind(&req.issue_ids)
    .bind(req.status_id)
    .bind(req.priority.as_deref())
    .bind(req.assignee_id.is_some())
    .bind(req.assignee_id.flatten())
    .bind(req.sprint_id.is_some())
    .bind(req.sprint_id.flatten())
    .bind(req.release_id.is_some())
    .bind(req.release_id.flatten())
    .bind(req.archive)
    .bind(req.board_id.is_some())
    .bind(req.board_id.flatten())
    .fetch_all(&mut *tx)
    .await
    .map_err(AppError::DatabaseError)?;

    if !affected_ids.is_empty() && req.assignee_id.is_some() {
        sqlx::query("DELETE FROM issue_assignees WHERE issue_id = ANY($1)")
            .bind(&affected_ids)
            .execute(&mut *tx)
            .await
            .map_err(AppError::DatabaseError)?;
        if let Some(assignee_id) = req.assignee_id.flatten() {
            sqlx::query(
                r#"
                INSERT INTO issue_assignees (issue_id, user_id, position)
                SELECT i_id, $2, 0
                FROM UNNEST($1::uuid[]) AS i_id
                ON CONFLICT DO NOTHING
                "#,
            )
            .bind(&affected_ids)
            .bind(assignee_id)
            .execute(&mut *tx)
            .await
            .map_err(AppError::DatabaseError)?;
        }
    }

    if !affected_ids.is_empty() && !req.add_label_ids.is_empty() {
        sqlx::query(
            r#"
            INSERT INTO issue_labels (issue_id, label_id)
            SELECT i_id, l.id
            FROM UNNEST($1::uuid[]) AS i_id
            CROSS JOIN labels l
            WHERE l.workspace_id = $2 AND l.id = ANY($3)
            ON CONFLICT DO NOTHING
            "#,
        )
        .bind(&affected_ids)
        .bind(workspace_id)
        .bind(&req.add_label_ids)
        .execute(&mut *tx)
        .await
        .map_err(AppError::DatabaseError)?;
    }

    if !affected_ids.is_empty() && !req.remove_label_ids.is_empty() {
        sqlx::query("DELETE FROM issue_labels WHERE issue_id = ANY($1) AND label_id = ANY($2)")
            .bind(&affected_ids)
            .bind(&req.remove_label_ids)
            .execute(&mut *tx)
            .await
            .map_err(AppError::DatabaseError)?;
    }

    tx.commit().await.map_err(AppError::DatabaseError)?;

    Ok(Json(BulkUpdateIssuesResponse {
        updated_count: affected_ids.len() as u64,
    }))
}
