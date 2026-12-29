use axum::{
    extract::{Path, State},
    http::StatusCode,
    Json,
};
use uuid::Uuid;
use validator::Validate;

use crate::{
    common::{
        auth::{AuthenticatedUser, WorkspaceRole},
        error::AppError,
        state::AppState,
    },
    domain::comments::dto::{CommentResponse, CreateCommentRequest, UpdateCommentRequest},
    domain::notifications::mentions::{notify_new_mentions, MentionTarget},
};

#[utoipa::path(get,path="/api/v1/issues/{issue_id}/comments",params(("issue_id"=Uuid,Path,description="issue id")),responses((status=200,body=[CommentResponse])))]
pub async fn list_comments(
    auth_user: AuthenticatedUser,
    Path(issue_id): Path<Uuid>,
    State(state): State<AppState>,
) -> Result<Json<Vec<CommentResponse>>, AppError> {
    // Verify membership
    let has_access = sqlx::query_scalar::<_, i32>(
        r#"
        SELECT 1
        FROM issues i
        JOIN projects p ON i.project_id = p.id
        JOIN workspace_members wm ON p.workspace_id = wm.workspace_id
        WHERE i.id = $1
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
    .bind(issue_id)
    .bind(auth_user.id)
    .fetch_optional(&state.pool)
    .await
    .map_err(AppError::DatabaseError)?
    .is_some();

    if !has_access {
        return Err(AppError::NotFound(
            "Issue not found or access denied".into(),
        ));
    }

    let rows = sqlx::query!(
        r#"
        SELECT c.id, c.issue_id, c.author_id, u.name as author_name, u.avatar_url as author_avatar_url,
               c.body, c.created_at, c.updated_at
        FROM comments c
        JOIN users u ON c.author_id = u.id
        WHERE c.issue_id = $1
        ORDER BY c.created_at ASC
        "#,
        issue_id
    )
    .fetch_all(&state.pool)
    .await
    .map_err(AppError::DatabaseError)?;

    let comments = rows
        .into_iter()
        .map(|r| CommentResponse {
            id: r.id,
            issue_id: r.issue_id,
            author_id: r.author_id,
            author_name: r.author_name,
            author_avatar_url: r.author_avatar_url,
            body: r.body,
            created_at: r.created_at,
            updated_at: r.updated_at,
        })
        .collect();

    Ok(Json(comments))
}

fn authorize_comment_creation(role: &WorkspaceRole) -> Result<(), AppError> {
    if role.can_edit_project() {
        Ok(())
    } else {
        Err(AppError::Forbidden(
            "Edit access required to comment".into(),
        ))
    }
}

fn authorize_comment_edit(
    role: &WorkspaceRole,
    author_id: Uuid,
    actor_id: Uuid,
) -> Result<(), AppError> {
    if role.can_edit_project() && author_id == actor_id {
        Ok(())
    } else {
        Err(AppError::Forbidden(
            "Only the comment author can edit this comment".into(),
        ))
    }
}

fn authorize_comment_delete(
    role: &WorkspaceRole,
    author_id: Uuid,
    actor_id: Uuid,
) -> Result<(), AppError> {
    if role.can_manage_workspace() || (role.can_edit_project() && author_id == actor_id) {
        Ok(())
    } else {
        Err(AppError::Forbidden(
            "Only the comment author or a workspace admin can delete this comment".into(),
        ))
    }
}

#[cfg(test)]
mod permission_tests {
    use super::{authorize_comment_creation, authorize_comment_delete, authorize_comment_edit};
    use crate::common::auth::WorkspaceRole;
    use axum::{http::StatusCode, response::IntoResponse};
    use uuid::Uuid;

    #[test]
    fn comment_creation_requires_edit_role() {
        for role in [
            WorkspaceRole::Owner,
            WorkspaceRole::Admin,
            WorkspaceRole::Member,
        ] {
            assert!(authorize_comment_creation(&role).is_ok());
        }
        let response = authorize_comment_creation(&WorkspaceRole::Viewer)
            .unwrap_err()
            .into_response();
        assert_eq!(response.status(), StatusCode::FORBIDDEN);
    }

    #[test]
    fn comment_edit_allows_only_author_with_edit_role() {
        let author = Uuid::new_v4();
        let other = Uuid::new_v4();
        assert!(authorize_comment_edit(&WorkspaceRole::Member, author, author).is_ok());
        assert!(authorize_comment_edit(&WorkspaceRole::Admin, author, author).is_ok());
        assert!(authorize_comment_edit(&WorkspaceRole::Viewer, author, author).is_err());
        assert!(authorize_comment_edit(&WorkspaceRole::Owner, author, other).is_err());
    }

    #[test]
    fn comment_delete_allows_author_or_workspace_admin() {
        let author = Uuid::new_v4();
        let other = Uuid::new_v4();
        assert!(authorize_comment_delete(&WorkspaceRole::Member, author, author).is_ok());
        assert!(authorize_comment_delete(&WorkspaceRole::Admin, author, other).is_ok());
        assert!(authorize_comment_delete(&WorkspaceRole::Owner, author, other).is_ok());
        assert!(authorize_comment_delete(&WorkspaceRole::Member, author, other).is_err());
        assert!(authorize_comment_delete(&WorkspaceRole::Viewer, author, author).is_err());
    }
}

#[utoipa::path(post,path="/api/v1/issues/{issue_id}/comments",params(("issue_id"=Uuid,Path,description="issue id")),request_body=CreateCommentRequest,responses((status=201,body=CommentResponse)))]
pub async fn create_comment(
    auth_user: AuthenticatedUser,
    Path(issue_id): Path<Uuid>,
    State(state): State<AppState>,
    Json(payload): Json<CreateCommentRequest>,
) -> Result<(StatusCode, Json<CommentResponse>), AppError> {
    payload
        .validate()
        .map_err(|e| AppError::ValidationError(e.to_string()))?;

    // Verify membership
    let (workspace_id, membership, project_id, issue_title): (Uuid, String, Uuid, String) =
        sqlx::query_as(
            r#"
        SELECT p.workspace_id, wm.role, p.id, i.title
        FROM issues i
        JOIN projects p ON i.project_id = p.id
        JOIN workspace_members wm ON p.workspace_id = wm.workspace_id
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
        .bind(auth_user.id)
        .fetch_optional(&state.pool)
        .await
        .map_err(AppError::DatabaseError)?
        .ok_or_else(|| AppError::NotFound("Issue not found or access denied".into()))?;
    let role = WorkspaceRole::parse(&membership)
        .ok_or_else(|| AppError::Internal("Unknown workspace role in database".into()))?;
    authorize_comment_creation(&role)?;
    crate::domain::workspaces::configuration::permit(
        &state.pool,
        workspace_id,
        &membership,
        "edit_issues",
    )
    .await?;

    let mut tx = state.pool.begin().await?;
    let row = sqlx::query!(
        r#"
        INSERT INTO comments (issue_id, author_id, body)
        VALUES ($1, $2, $3)
        RETURNING id, issue_id, author_id, body, created_at, updated_at
        "#,
        issue_id,
        auth_user.id,
        payload.body
    )
    .fetch_one(&mut *tx)
    .await
    .map_err(AppError::DatabaseError)?;

    notify_new_mentions(
        &mut tx,
        auth_user.id,
        project_id,
        MentionTarget::Comment {
            issue_id,
            id: row.id,
            title: &issue_title,
        },
        "",
        &row.body,
    )
    .await?;
    tx.commit().await?;

    crate::domain::workspaces::ai_bot::maybe_spawn_mention_reply(
        state.pool.clone(),
        workspace_id,
        issue_id,
        auth_user.id,
        row.body.clone(),
    );

    Ok((
        StatusCode::CREATED,
        Json(CommentResponse {
            id: row.id,
            issue_id: row.issue_id,
            author_id: row.author_id,
            author_name: auth_user.name,
            author_avatar_url: auth_user.avatar_url,
            body: row.body,
            created_at: row.created_at,
            updated_at: row.updated_at,
        }),
    ))
}

#[derive(sqlx::FromRow)]
struct CommentAccessRow {
    workspace_id: Uuid,
    membership: String,
    project_id: Uuid,
    issue_title: String,
    author_id: Uuid,
    author_name: String,
    author_avatar_url: Option<String>,
    body: String,
    created_at: chrono::DateTime<chrono::Utc>,
}

#[utoipa::path(
    patch,
    path = "/api/v1/issues/{issue_id}/comments/{comment_id}",
    params(
        ("issue_id" = Uuid, Path, description = "issue id"),
        ("comment_id" = Uuid, Path, description = "comment id")
    ),
    request_body = UpdateCommentRequest,
    responses((status = 200, body = CommentResponse)),
    tag = "comments"
)]
pub async fn update_comment(
    auth_user: AuthenticatedUser,
    Path((issue_id, comment_id)): Path<(Uuid, Uuid)>,
    State(state): State<AppState>,
    Json(payload): Json<UpdateCommentRequest>,
) -> Result<Json<CommentResponse>, AppError> {
    payload
        .validate()
        .map_err(|e| AppError::ValidationError(e.to_string()))?;

    let body = payload.body.trim().to_string();
    if body.is_empty() {
        return Err(AppError::ValidationError(
            "Comment body cannot be empty".into(),
        ));
    }

    let existing = sqlx::query_as::<_, CommentAccessRow>(
        r#"
        SELECT p.workspace_id, wm.role AS membership, p.id AS project_id, i.title AS issue_title,
               c.author_id, u.name AS author_name, u.avatar_url AS author_avatar_url,
               c.body, c.created_at
        FROM comments c
        JOIN issues i ON c.issue_id = i.id
        JOIN projects p ON i.project_id = p.id
        JOIN workspace_members wm ON p.workspace_id = wm.workspace_id
        JOIN users u ON c.author_id = u.id
        WHERE c.id = $1
          AND c.issue_id = $2
          AND wm.user_id = $3
          AND i.archived_at IS NULL
          AND (
              NOT p.is_private
              OR wm.role IN ('Owner', 'Admin')
              OR EXISTS (
                  SELECT 1 FROM project_members pm
                  WHERE pm.project_id = p.id AND pm.user_id = $3
              )
          )
        "#,
    )
    .bind(comment_id)
    .bind(issue_id)
    .bind(auth_user.id)
    .fetch_optional(&state.pool)
    .await
    .map_err(AppError::DatabaseError)?
    .ok_or_else(|| AppError::NotFound("Comment not found or access denied".into()))?;

    let role = WorkspaceRole::parse(&existing.membership)
        .ok_or_else(|| AppError::Internal("Unknown workspace role in database".into()))?;
    authorize_comment_edit(&role, existing.author_id, auth_user.id)?;
    crate::domain::workspaces::configuration::permit(
        &state.pool,
        existing.workspace_id,
        &existing.membership,
        "edit_issues",
    )
    .await?;

    let mut tx = state.pool.begin().await?;
    let updated_at: chrono::DateTime<chrono::Utc> = sqlx::query_scalar(
        r#"
        UPDATE comments
        SET body = $1, updated_at = NOW()
        WHERE id = $2 AND issue_id = $3
        RETURNING updated_at
        "#,
    )
    .bind(&body)
    .bind(comment_id)
    .bind(issue_id)
    .fetch_one(&mut *tx)
    .await
    .map_err(AppError::DatabaseError)?;

    notify_new_mentions(
        &mut tx,
        auth_user.id,
        existing.project_id,
        MentionTarget::Comment {
            issue_id,
            id: comment_id,
            title: &existing.issue_title,
        },
        &existing.body,
        &body,
    )
    .await?;
    tx.commit().await?;

    Ok(Json(CommentResponse {
        id: comment_id,
        issue_id,
        author_id: existing.author_id,
        author_name: existing.author_name,
        author_avatar_url: existing.author_avatar_url,
        body,
        created_at: existing.created_at,
        updated_at,
    }))
}

#[utoipa::path(
    delete,
    path = "/api/v1/issues/{issue_id}/comments/{comment_id}",
    params(
        ("issue_id" = Uuid, Path, description = "issue id"),
        ("comment_id" = Uuid, Path, description = "comment id")
    ),
    responses((status = 204, description = "Comment deleted")),
    tag = "comments"
)]
pub async fn delete_comment(
    auth_user: AuthenticatedUser,
    Path((issue_id, comment_id)): Path<(Uuid, Uuid)>,
    State(state): State<AppState>,
) -> Result<StatusCode, AppError> {
    let (workspace_id, membership, author_id): (Uuid, String, Uuid) = sqlx::query_as(
        r#"
        SELECT p.workspace_id, wm.role, c.author_id
        FROM comments c
        JOIN issues i ON c.issue_id = i.id
        JOIN projects p ON i.project_id = p.id
        JOIN workspace_members wm ON p.workspace_id = wm.workspace_id
        WHERE c.id = $1
          AND c.issue_id = $2
          AND wm.user_id = $3
          AND i.archived_at IS NULL
          AND (
              NOT p.is_private
              OR wm.role IN ('Owner', 'Admin')
              OR EXISTS (
                  SELECT 1 FROM project_members pm
                  WHERE pm.project_id = p.id AND pm.user_id = $3
              )
          )
        "#,
    )
    .bind(comment_id)
    .bind(issue_id)
    .bind(auth_user.id)
    .fetch_optional(&state.pool)
    .await
    .map_err(AppError::DatabaseError)?
    .ok_or_else(|| AppError::NotFound("Comment not found or access denied".into()))?;

    let role = WorkspaceRole::parse(&membership)
        .ok_or_else(|| AppError::Internal("Unknown workspace role in database".into()))?;
    authorize_comment_delete(&role, author_id, auth_user.id)?;
    crate::domain::workspaces::configuration::permit(
        &state.pool,
        workspace_id,
        &membership,
        "edit_issues",
    )
    .await?;

    sqlx::query("DELETE FROM comments WHERE id = $1 AND issue_id = $2")
        .bind(comment_id)
        .bind(issue_id)
        .execute(&state.pool)
        .await
        .map_err(AppError::DatabaseError)?;

    Ok(StatusCode::NO_CONTENT)
}
