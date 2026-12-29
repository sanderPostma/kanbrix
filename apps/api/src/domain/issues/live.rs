use crate::common::{auth::AuthenticatedUser, error::AppError, live, state::AppState};
use axum::{
    extract::{ws::WebSocketUpgrade, Path, State},
    http::HeaderMap,
    response::Response,
};
use uuid::Uuid;

#[utoipa::path(get, path="/api/v1/projects/{project}/live", params(("project"=Uuid,Path,description="Project ID")), responses((status=101,description="Board WebSocket connection established")))]
pub async fn board(
    user: AuthenticatedUser,
    State(state): State<AppState>,
    Path(project): Path<Uuid>,
    headers: HeaderMap,
    ws: WebSocketUpgrade,
) -> Result<Response, AppError> {
    live::require_origin(
        &headers,
        &state.config.client_origin,
        state.config.app_env == "development",
    )?;
    let allowed: bool = sqlx::query_scalar(
        "SELECT EXISTS(
             SELECT 1 FROM projects p
             JOIN workspace_members m ON p.workspace_id = m.workspace_id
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
    .fetch_one(&state.pool)
    .await?;
    if !allowed {
        return Err(AppError::NotFound("Project unavailable".into()));
    }
    Ok(live::board_socket(
        ws,
        state.events.clone(),
        state.presence.clone(),
        project,
        live::PresenceUser {
            id: user.id,
            name: user.name,
            avatar_url: user.avatar_url,
        },
    ))
}
