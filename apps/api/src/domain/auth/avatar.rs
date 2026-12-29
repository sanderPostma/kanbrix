use crate::common::{auth::AuthenticatedUser, error::AppError, state::AppState};
use axum::{
    body::Body,
    extract::{Multipart, Path, State},
    http::header,
    response::{IntoResponse, Response},
    Json,
};
use uuid::Uuid;

use super::dto::UserResponse;

pub const MAX_BYTES: usize = 2 * 1024 * 1024;

fn uploads_root() -> std::path::PathBuf {
    std::env::var_os("STORAGE_LOCAL_PATH")
        .unwrap_or_else(|| "uploads".into())
        .into()
}

fn avatar_dir() -> std::path::PathBuf {
    uploads_root().join("avatars")
}

fn avatar_path(user_id: Uuid) -> std::path::PathBuf {
    avatar_dir().join(user_id.to_string())
}

fn storage_error(e: std::io::Error) -> AppError {
    tracing::error!("Avatar storage: {e}");
    AppError::Internal("Avatar storage unavailable".into())
}

fn detect_image(data: &[u8]) -> Option<&'static str> {
    if data.starts_with(&[0x89, b'P', b'N', b'G', b'\r', b'\n', 0x1a, b'\n']) {
        Some("image/png")
    } else if data.starts_with(&[0xff, 0xd8, 0xff]) {
        Some("image/jpeg")
    } else if data.starts_with(b"GIF87a") || data.starts_with(b"GIF89a") {
        Some("image/gif")
    } else if data.len() >= 12 && data.starts_with(b"RIFF") && &data[8..12] == b"WEBP" {
        Some("image/webp")
    } else {
        None
    }
}

fn public_url(user_id: Uuid) -> String {
    format!("/api/v1/auth/avatars/{}?v={}", user_id, Uuid::new_v4())
}

async fn user_response(state: &AppState, user_id: Uuid) -> Result<UserResponse, AppError> {
    let row: (
        Uuid,
        String,
        String,
        Option<String>,
        chrono::DateTime<chrono::Utc>,
    ) = sqlx::query_as("SELECT id, name, email, avatar_url, created_at FROM users WHERE id = $1")
        .bind(user_id)
        .fetch_one(&state.pool)
        .await?;
    Ok(UserResponse {
        id: row.0,
        can_manage_instance_backups: state.config.can_manage_instance_backups(user_id),
        name: row.1,
        email: row.2,
        avatar_url: row.3,
        created_at: row.4,
    })
}

#[utoipa::path(
    post,
    operation_id = "upload_user_avatar",
    path = "/api/v1/auth/avatar",
    request_body(content = String, content_type = "multipart/form-data", description = "Image file in the file form field (PNG, JPEG, GIF, or WebP, max 2 MiB)"),
    responses((status = 200, body = UserResponse))
)]
pub async fn upload(
    user: AuthenticatedUser,
    State(state): State<AppState>,
    mut form: Multipart,
) -> Result<Json<UserResponse>, AppError> {
    let field = form
        .next_field()
        .await
        .map_err(|_| AppError::BadRequest("Invalid multipart upload".into()))?
        .ok_or_else(|| AppError::BadRequest("Select an image".into()))?;
    if field.name() != Some("file") {
        return Err(AppError::BadRequest("Use the file form field".into()));
    }
    let data = field
        .bytes()
        .await
        .map_err(|_| AppError::BadRequest("Upload exceeds 2 MiB or is incomplete".into()))?;
    if data.is_empty() || data.len() > MAX_BYTES {
        return Err(AppError::BadRequest(
            "Select a nonempty image up to 2 MiB".into(),
        ));
    }
    if detect_image(&data).is_none() {
        return Err(AppError::BadRequest(
            "Avatar must be a PNG, JPEG, GIF, or WebP image".into(),
        ));
    }
    if form
        .next_field()
        .await
        .map_err(|_| AppError::BadRequest("Invalid upload".into()))?
        .is_some()
    {
        return Err(AppError::BadRequest("Upload one file per request".into()));
    }

    let dir = avatar_dir();
    let path = avatar_path(user.id);
    tokio::fs::create_dir_all(&dir)
        .await
        .map_err(storage_error)?;
    let tmp = dir.join(format!("{}.tmp", user.id));
    if let Err(e) = tokio::fs::write(&tmp, &data).await {
        let _ = tokio::fs::remove_file(&tmp).await;
        return Err(storage_error(e));
    }
    if let Err(e) = tokio::fs::rename(&tmp, &path).await {
        let _ = tokio::fs::remove_file(&tmp).await;
        return Err(storage_error(e));
    }

    let url = public_url(user.id);
    if let Err(e) = sqlx::query("UPDATE users SET avatar_url = $1 WHERE id = $2")
        .bind(&url)
        .bind(user.id)
        .execute(&state.pool)
        .await
    {
        let _ = tokio::fs::remove_file(&path).await;
        return Err(e.into());
    }

    let cache_key = format!("kanbrix:v1:avatar:user:{}", user.id);
    state.cache.del_bytes(&cache_key).await;

    Ok(Json(user_response(&state, user.id).await?))
}

#[utoipa::path(
    delete,
    operation_id = "remove_user_avatar",
    path = "/api/v1/auth/avatar",
    responses((status = 200, body = UserResponse))
)]
pub async fn remove(
    user: AuthenticatedUser,
    State(state): State<AppState>,
) -> Result<Json<UserResponse>, AppError> {
    sqlx::query("UPDATE users SET avatar_url = NULL WHERE id = $1")
        .bind(user.id)
        .execute(&state.pool)
        .await?;
    match tokio::fs::remove_file(avatar_path(user.id)).await {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(storage_error(e)),
    }
    let cache_key = format!("kanbrix:v1:avatar:user:{}", user.id);
    state.cache.del_bytes(&cache_key).await;
    Ok(Json(user_response(&state, user.id).await?))
}

#[utoipa::path(
    get,
    operation_id = "download_user_avatar",
    path = "/api/v1/auth/avatars/{user_id}",
    params(("user_id" = Uuid, Path, description = "User ID")),
    responses((status = 200, content_type = "image/*"))
)]
pub async fn download(
    user: AuthenticatedUser,
    State(state): State<AppState>,
    Path(user_id): Path<Uuid>,
) -> Result<Response, AppError> {
    if user.id != user_id {
        let shares_workspace: bool = sqlx::query_scalar(
            r#"
            SELECT EXISTS(
                SELECT 1
                FROM workspace_members a
                JOIN workspace_members b ON a.workspace_id = b.workspace_id
                WHERE a.user_id = $1 AND b.user_id = $2
            )
            "#,
        )
        .bind(user.id)
        .bind(user_id)
        .fetch_one(&state.pool)
        .await
        .map_err(AppError::DatabaseError)?;
        if !shares_workspace {
            return Err(AppError::Forbidden(
                "You do not have access to this avatar".into(),
            ));
        }
    }
    let cache_key = format!("kanbrix:v1:avatar:user:{user_id}");
    let data = if let Some(cached) = state.cache.get_bytes(&cache_key).await {
        cached
    } else {
        let raw = match tokio::fs::read(avatar_path(user_id)).await {
            Ok(bytes) => bytes,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                return Err(AppError::NotFound("Avatar unavailable".into()));
            }
            Err(e) => return Err(storage_error(e)),
        };
        let bytes = bytes::Bytes::from(raw);
        state.cache.put_bytes(&cache_key, bytes.clone()).await;
        bytes
    };
    let content_type = detect_image(&data).unwrap_or("application/octet-stream");
    Ok((
        [
            (header::CONTENT_TYPE, content_type),
            (header::CACHE_CONTROL, "private, max-age=86400"),
            (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
        ],
        Body::from(data),
    )
        .into_response())
}
