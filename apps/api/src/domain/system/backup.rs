use crate::common::{auth::AuthenticatedUser, error::AppError, state::AppState};
use axum::{
    body::Body,
    extract::{Path, State},
    http::{header, StatusCode},
    response::{IntoResponse, Response},
    routing::get,
    Json, Router,
};
use chrono::{DateTime, Duration, Utc};
use serde::{Deserialize, Serialize};
use sqlx::{
    pool::PoolConnection,
    postgres::{PgAdvisoryLock, PgAdvisoryLockGuard},
    PgPool, Postgres,
};
use std::path::PathBuf;
use tokio::process::Command;
use uuid::Uuid;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BackupSettings {
    pub enabled: bool,
    pub interval_hours: i32,
    pub retention_count: i32,
    pub next_run_at: Option<DateTime<Utc>>,
    pub updated_at: DateTime<Utc>,
    pub cloud_provider: String,
    pub cloud_folder: String,
    pub has_cloud_access_token: bool,
}

#[derive(Debug, sqlx::FromRow)]
struct BackupSettingsRow {
    enabled: bool,
    interval_hours: i32,
    retention_count: i32,
    next_run_at: Option<DateTime<Utc>>,
    updated_at: DateTime<Utc>,
    cloud_provider: String,
    cloud_folder: String,
    cloud_access_token: Option<String>,
}

impl From<BackupSettingsRow> for BackupSettings {
    fn from(row: BackupSettingsRow) -> Self {
        Self {
            enabled: row.enabled,
            interval_hours: row.interval_hours,
            retention_count: row.retention_count,
            next_run_at: row.next_run_at,
            updated_at: row.updated_at,
            cloud_provider: row.cloud_provider,
            cloud_folder: row.cloud_folder,
            has_cloud_access_token: row
                .cloud_access_token
                .as_deref()
                .is_some_and(|t| !t.trim().is_empty()),
        }
    }
}

#[derive(Debug, Deserialize)]
pub struct UpdateBackupSettings {
    pub enabled: bool,
    pub interval_hours: i32,
    pub retention_count: i32,
    pub cloud_provider: Option<String>,
    pub cloud_folder: Option<String>,
    pub cloud_access_token: Option<String>,
    pub clear_cloud_token: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize, sqlx::FromRow)]
pub struct BackupRecord {
    pub id: Uuid,
    pub created_at: DateTime<Utc>,
    pub finished_at: Option<DateTime<Utc>>,
    pub created_by: Option<Uuid>,
    pub trigger: String,
    pub status: String,
    pub filename: Option<String>,
    pub size_bytes: Option<i64>,
    pub error: Option<String>,
    pub cloud_provider: Option<String>,
    pub cloud_status: Option<String>,
    pub cloud_remote_id: Option<String>,
    pub cloud_web_url: Option<String>,
    pub cloud_error: Option<String>,
}

fn backup_root() -> PathBuf {
    std::env::var_os("BACKUP_LOCAL_PATH")
        .unwrap_or_else(|| "backups".into())
        .into()
}

fn uploads_root() -> PathBuf {
    std::env::var_os("STORAGE_LOCAL_PATH")
        .unwrap_or_else(|| "uploads".into())
        .into()
}

fn require_admin(state: &AppState, user_id: Uuid) -> Result<(), AppError> {
    if state.config.can_manage_instance_backups(user_id) {
        Ok(())
    } else {
        Err(AppError::Forbidden(
            "Instance backup administrator access required".into(),
        ))
    }
}

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/settings", get(read_settings).put(update_settings))
        .route("/", get(list_backups).post(run_backup))
        .route("/{id}/download", get(download_backup))
        .route(
            "/{id}/upload-cloud",
            axum::routing::post(upload_backup_to_cloud),
        )
}

pub async fn run(pool: PgPool, database_url: String) {
    let mut tick = tokio::time::interval(std::time::Duration::from_secs(60));
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        tick.tick().await;
        if let Err(error) = maybe_run_scheduled(&pool, &database_url).await {
            tracing::warn!("Scheduled backup check failed: {error}");
        }
    }
}

async fn maybe_run_scheduled(pool: &PgPool, database_url: &str) -> Result<(), AppError> {
    let Some(_lock) = acquire_backup_lock(pool).await? else {
        return Ok(());
    };
    recover_interrupted_backups(pool).await?;
    let settings = load_settings(pool).await?;
    let Some(next_run_at) = settings.next_run_at else {
        return Ok(());
    };
    if !settings.enabled || next_run_at > Utc::now() {
        return Ok(());
    }
    let retry_hours = match create_backup(pool, database_url, None, "scheduled").await {
        Ok(_) => i64::from(settings.interval_hours),
        Err(error) => {
            tracing::error!("Scheduled backup failed: {error}");
            1
        }
    };
    sqlx::query(
        "UPDATE system_backup_settings
         SET next_run_at = $1, updated_at = NOW()
         WHERE id = TRUE AND enabled AND next_run_at = $2",
    )
    .bind(Utc::now() + Duration::hours(retry_hours))
    .bind(next_run_at)
    .execute(pool)
    .await?;
    Ok(())
}

async fn acquire_backup_lock(
    pool: &PgPool,
) -> Result<Option<PgAdvisoryLockGuard<PoolConnection<Postgres>>>, AppError> {
    let mut connection = pool.acquire().await?;
    // Close the session if lock acquisition is cancelled before its result is known.
    connection.close_on_drop();
    Ok(PgAdvisoryLock::new("kanbrix.instance-backup")
        .try_acquire(connection)
        .await?
        .left())
}

async fn recover_interrupted_backups(pool: &PgPool) -> Result<(), AppError> {
    // The caller holds the instance lock, so no worker can own these records.
    let interrupted: Vec<Uuid> = sqlx::query_scalar(
        "UPDATE system_backups SET status = 'failed', finished_at = NOW(),
             error = 'Backup was interrupted'
         WHERE status = 'running' RETURNING id",
    )
    .fetch_all(pool)
    .await?;
    for id in interrupted {
        let root = backup_root();
        let _ = tokio::fs::remove_dir_all(root.join(format!(".work-{id}"))).await;
        let _ = tokio::fs::remove_file(root.join(format!("{id}.tar.gz"))).await;
    }
    Ok(())
}

async fn load_settings_row(pool: &PgPool) -> Result<BackupSettingsRow, AppError> {
    Ok(sqlx::query_as(
        "SELECT enabled, interval_hours, retention_count, next_run_at, updated_at,
                cloud_provider, cloud_folder, cloud_access_token
         FROM system_backup_settings
         WHERE id = TRUE",
    )
    .fetch_one(pool)
    .await?)
}

async fn load_settings(pool: &PgPool) -> Result<BackupSettings, AppError> {
    Ok(load_settings_row(pool).await?.into())
}

fn validate_cloud_provider(raw: &str) -> Result<&'static str, AppError> {
    match raw.trim() {
        "none" => Ok("none"),
        "google_drive" => Ok("google_drive"),
        "onedrive" => Ok("onedrive"),
        _ => Err(AppError::BadRequest(
            "Cloud backup provider must be none, google_drive, or onedrive".into(),
        )),
    }
}

fn validate_cloud_folder(raw: &str) -> Result<String, AppError> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.len() > 120
        || trimmed.contains(['/', '\\', '\0'])
        || trimmed == "."
        || trimmed == ".."
    {
        return Err(AppError::BadRequest(
            "Cloud folder name must be 1 to 120 characters without path separators".into(),
        ));
    }
    Ok(trimmed.to_owned())
}

async fn read_settings(
    user: AuthenticatedUser,
    State(state): State<AppState>,
) -> Result<Json<BackupSettings>, AppError> {
    require_admin(&state, user.id)?;
    Ok(Json(load_settings(&state.pool).await?))
}

async fn update_settings(
    user: AuthenticatedUser,
    State(state): State<AppState>,
    Json(body): Json<UpdateBackupSettings>,
) -> Result<Json<BackupSettings>, AppError> {
    require_admin(&state, user.id)?;
    if ![6, 12, 24, 168].contains(&body.interval_hours) {
        return Err(AppError::BadRequest(
            "Interval must be 6, 12, 24, or 168 hours".into(),
        ));
    }
    if !(1..=30).contains(&body.retention_count) {
        return Err(AppError::BadRequest(
            "Retention must be between 1 and 30 backups".into(),
        ));
    }
    let current = load_settings_row(&state.pool).await?;
    let cloud_provider = match body.cloud_provider.as_deref() {
        Some(value) => validate_cloud_provider(value)?,
        None => current.cloud_provider.as_str(),
    };
    let cloud_folder = match body.cloud_folder.as_deref() {
        Some(value) => validate_cloud_folder(value)?,
        None => current.cloud_folder.clone(),
    };
    let cloud_access_token = if body.clear_cloud_token.unwrap_or(false) {
        None
    } else if let Some(token) = body
        .cloud_access_token
        .as_deref()
        .map(str::trim)
        .filter(|t| !t.is_empty())
    {
        Some(token.to_owned())
    } else {
        current.cloud_access_token
    };
    let next_run_at = if body.enabled {
        Some(Utc::now() + Duration::hours(body.interval_hours as i64))
    } else {
        None
    };
    sqlx::query(
        "UPDATE system_backup_settings
         SET enabled = $1,
             interval_hours = $2,
             retention_count = $3,
             next_run_at = $4,
             cloud_provider = $5,
             cloud_folder = $6,
             cloud_access_token = $7,
             updated_at = NOW(),
             updated_by = $8
         WHERE id = TRUE",
    )
    .bind(body.enabled)
    .bind(body.interval_hours)
    .bind(body.retention_count)
    .bind(next_run_at)
    .bind(cloud_provider)
    .bind(&cloud_folder)
    .bind(cloud_access_token)
    .bind(user.id)
    .execute(&state.pool)
    .await?;
    Ok(Json(load_settings(&state.pool).await?))
}

async fn list_backups(
    user: AuthenticatedUser,
    State(state): State<AppState>,
) -> Result<Json<Vec<BackupRecord>>, AppError> {
    require_admin(&state, user.id)?;
    let rows = sqlx::query_as(
        "SELECT id, created_at, finished_at, created_by, trigger, status, filename, size_bytes, error,
                cloud_provider, cloud_status, cloud_remote_id, cloud_web_url, cloud_error
         FROM system_backups
         ORDER BY created_at DESC
         LIMIT 50",
    )
    .fetch_all(&state.pool)
    .await?;
    Ok(Json(rows))
}

async fn run_backup(
    user: AuthenticatedUser,
    State(state): State<AppState>,
) -> Result<(StatusCode, Json<BackupRecord>), AppError> {
    require_admin(&state, user.id)?;
    let Some(_lock) = acquire_backup_lock(&state.pool).await? else {
        return Err(AppError::Conflict("A backup is already running".into()));
    };
    recover_interrupted_backups(&state.pool).await?;
    let record = create_backup(
        &state.pool,
        &state.config.database_url,
        Some(user.id),
        "manual",
    )
    .await?;
    Ok((StatusCode::CREATED, Json(record)))
}

async fn download_backup(
    user: AuthenticatedUser,
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
) -> Result<Response, AppError> {
    require_admin(&state, user.id)?;
    let row: (String, Option<String>, Option<String>) = sqlx::query_as(
        "SELECT status, filename, storage_key
         FROM system_backups
         WHERE id = $1",
    )
    .bind(id)
    .fetch_optional(&state.pool)
    .await?
    .ok_or_else(|| AppError::NotFound("Backup unavailable".into()))?;
    let (status, filename, storage_key) = row;
    if status != "ready" {
        return Err(AppError::BadRequest(
            "Backup is not ready to download".into(),
        ));
    }
    let (Some(filename), Some(storage_key)) = (filename, storage_key) else {
        return Err(AppError::NotFound("Backup file metadata missing".into()));
    };
    let path = backup_root().join(storage_key);
    let file = tokio::fs::File::open(&path)
        .await
        .map_err(|_| AppError::NotFound("Backup file missing".into()))?;
    let stream = tokio_util::io::ReaderStream::new(file);
    let encoded: String = filename.bytes().map(|b| format!("%{b:02X}")).collect();
    Ok((
        [
            (header::CONTENT_TYPE, "application/gzip".to_owned()),
            (
                header::CONTENT_DISPOSITION,
                format!("attachment; filename*=UTF-8''{encoded}"),
            ),
            (header::CACHE_CONTROL, "private, no-store".into()),
            (header::X_CONTENT_TYPE_OPTIONS, "nosniff".into()),
        ],
        Body::from_stream(stream),
    )
        .into_response())
}

async fn create_backup(
    pool: &PgPool,
    database_url: &str,
    created_by: Option<Uuid>,
    trigger: &str,
) -> Result<BackupRecord, AppError> {
    let id = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO system_backups (id, created_by, trigger, status)
         VALUES ($1, $2, $3, 'running')",
    )
    .bind(id)
    .bind(created_by)
    .bind(trigger)
    .execute(pool)
    .await?;

    match build_backup_archive(id, database_url).await {
        Ok((filename, storage_key, size_bytes)) => {
            sqlx::query(
                "UPDATE system_backups
                 SET status = 'ready',
                     finished_at = NOW(),
                     filename = $2,
                     storage_key = $3,
                     size_bytes = $4,
                     error = NULL
                 WHERE id = $1",
            )
            .bind(id)
            .bind(&filename)
            .bind(&storage_key)
            .bind(size_bytes)
            .execute(pool)
            .await?;
            if let Err(error) = prune_backups(pool).await {
                tracing::warn!("Backup prune failed: {error}");
            }
            if let Err(error) = sync_backup_to_cloud(pool, id).await {
                tracing::warn!("Cloud backup sync failed: {error}");
            }
        }
        Err(error) => {
            let message = error.to_string();
            sqlx::query(
                "UPDATE system_backups
                 SET status = 'failed',
                     finished_at = NOW(),
                     error = $2
                 WHERE id = $1",
            )
            .bind(id)
            .bind(&message)
            .execute(pool)
            .await?;
            return Err(error);
        }
    }

    fetch_backup_record(pool, id).await
}

async fn fetch_backup_record(pool: &PgPool, id: Uuid) -> Result<BackupRecord, AppError> {
    Ok(sqlx::query_as(
        "SELECT id, created_at, finished_at, created_by, trigger, status, filename, size_bytes, error,
                cloud_provider, cloud_status, cloud_remote_id, cloud_web_url, cloud_error
         FROM system_backups
         WHERE id = $1",
    )
    .bind(id)
    .fetch_one(pool)
    .await?)
}

async fn upload_backup_to_cloud(
    user: AuthenticatedUser,
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
) -> Result<Json<BackupRecord>, AppError> {
    require_admin(&state, user.id)?;
    let settings = load_settings_row(&state.pool).await?;
    if settings.cloud_provider == "none" {
        return Err(AppError::BadRequest(
            "Select Google Drive or OneDrive in backup settings first".into(),
        ));
    }
    if settings
        .cloud_access_token
        .as_deref()
        .is_none_or(|t| t.trim().is_empty())
    {
        return Err(AppError::BadRequest(
            "Save a cloud access token before uploading".into(),
        ));
    }
    sync_backup_to_cloud(&state.pool, id).await?;
    Ok(Json(fetch_backup_record(&state.pool, id).await?))
}

async fn sync_backup_to_cloud(pool: &PgPool, id: Uuid) -> Result<(), AppError> {
    let settings = load_settings_row(pool).await?;
    if settings.cloud_provider == "none" {
        return Ok(());
    }
    let Some(token) = settings
        .cloud_access_token
        .as_deref()
        .map(str::trim)
        .filter(|t| !t.is_empty())
    else {
        return Ok(());
    };

    let row: (String, Option<String>, Option<String>) =
        sqlx::query_as("SELECT status, filename, storage_key FROM system_backups WHERE id = $1")
            .bind(id)
            .fetch_optional(pool)
            .await?
            .ok_or_else(|| AppError::NotFound("Backup unavailable".into()))?;
    if row.0 != "ready" {
        return Err(AppError::BadRequest("Backup is not ready to upload".into()));
    }
    let (Some(filename), Some(storage_key)) = (row.1, row.2) else {
        return Err(AppError::NotFound("Backup file metadata missing".into()));
    };
    let bytes = tokio::fs::read(backup_root().join(&storage_key))
        .await
        .map_err(|e| AppError::Internal(format!("Could not read backup archive: {e}")))?;

    let upload_result = match settings.cloud_provider.as_str() {
        "google_drive" => {
            upload_to_google_drive(token, &settings.cloud_folder, &filename, bytes).await
        }
        "onedrive" => upload_to_onedrive(token, &settings.cloud_folder, &filename, bytes).await,
        _ => return Ok(()),
    };

    match upload_result {
        Ok((remote_id, web_url)) => {
            sqlx::query(
                "UPDATE system_backups
                 SET cloud_provider = $2,
                     cloud_status = 'uploaded',
                     cloud_remote_id = $3,
                     cloud_web_url = $4,
                     cloud_error = NULL
                 WHERE id = $1",
            )
            .bind(id)
            .bind(&settings.cloud_provider)
            .bind(&remote_id)
            .bind(web_url.as_deref())
            .execute(pool)
            .await?;
            Ok(())
        }
        Err(err) => {
            let message = err.to_string();
            sqlx::query(
                "UPDATE system_backups
                 SET cloud_provider = $2,
                     cloud_status = 'failed',
                     cloud_error = $3
                 WHERE id = $1",
            )
            .bind(id)
            .bind(&settings.cloud_provider)
            .bind(&message)
            .execute(pool)
            .await?;
            Err(err)
        }
    }
}

fn cloud_http_client() -> Result<reqwest::Client, AppError> {
    reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(120))
        .build()
        .map_err(|e| AppError::Internal(format!("HTTP client error: {e}")))
}

async fn upload_to_google_drive(
    token: &str,
    folder_name: &str,
    filename: &str,
    bytes: Vec<u8>,
) -> Result<(String, Option<String>), AppError> {
    let client = cloud_http_client()?;
    let escaped_folder = folder_name.replace('\\', "\\\\").replace('\'', "\\'");
    let query = format!(
        "name = '{escaped_folder}' and mimeType = 'application/vnd.google-apps.folder' and trashed = false"
    );
    let search_res = client
        .get("https://www.googleapis.com/drive/v3/files")
        .bearer_auth(token)
        .query(&[("q", query.as_str()), ("fields", "files(id)")])
        .send()
        .await
        .map_err(|e| AppError::Internal(format!("Google Drive request failed: {e}")))?;
    if !search_res.status().is_success() {
        let status = search_res.status();
        let body = search_res.text().await.unwrap_or_default();
        return Err(AppError::BadRequest(format!(
            "Google Drive folder lookup failed ({status}): {body}"
        )));
    }
    let search_json: serde_json::Value = search_res
        .json()
        .await
        .map_err(|e| AppError::Internal(format!("Google Drive response error: {e}")))?;
    let folder_id = if let Some(id) = search_json["files"]
        .as_array()
        .and_then(|arr| arr.first())
        .and_then(|f| f["id"].as_str())
    {
        id.to_owned()
    } else {
        let create_res = client
            .post("https://www.googleapis.com/drive/v3/files")
            .bearer_auth(token)
            .json(&serde_json::json!({
                "name": folder_name,
                "mimeType": "application/vnd.google-apps.folder",
            }))
            .send()
            .await
            .map_err(|e| AppError::Internal(format!("Google Drive folder create failed: {e}")))?;
        if !create_res.status().is_success() {
            let status = create_res.status();
            let body = create_res.text().await.unwrap_or_default();
            return Err(AppError::BadRequest(format!(
                "Google Drive folder create failed ({status}): {body}"
            )));
        }
        let created: serde_json::Value = create_res
            .json()
            .await
            .map_err(|e| AppError::Internal(format!("Google Drive response error: {e}")))?;
        created["id"]
            .as_str()
            .ok_or_else(|| AppError::Internal("Google Drive folder response missing id".into()))?
            .to_owned()
    };

    let boundary = format!("kanbrix_{}", Uuid::new_v4().simple());
    let metadata = serde_json::json!({
        "name": filename,
        "parents": [folder_id],
    });
    let mut body = Vec::with_capacity(bytes.len() + 512);
    body.extend_from_slice(
        format!(
            "--{boundary}\r\nContent-Type: application/json; charset=UTF-8\r\n\r\n{}\r\n--{boundary}\r\nContent-Type: application/gzip\r\n\r\n",
            metadata
        )
        .as_bytes(),
    );
    body.extend_from_slice(&bytes);
    body.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());

    let upload_res = client
        .post("https://www.googleapis.com/upload/drive/v3/files?uploadType=multipart&fields=id,webViewLink")
        .bearer_auth(token)
        .header(
            header::CONTENT_TYPE,
            format!("multipart/related; boundary={boundary}"),
        )
        .body(body)
        .send()
        .await
        .map_err(|e| AppError::Internal(format!("Google Drive upload failed: {e}")))?;
    if !upload_res.status().is_success() {
        let status = upload_res.status();
        let err_body = upload_res.text().await.unwrap_or_default();
        return Err(AppError::BadRequest(format!(
            "Google Drive upload failed ({status}): {err_body}"
        )));
    }
    let uploaded: serde_json::Value = upload_res
        .json()
        .await
        .map_err(|e| AppError::Internal(format!("Google Drive upload response error: {e}")))?;
    let remote_id = uploaded["id"]
        .as_str()
        .ok_or_else(|| AppError::Internal("Google Drive upload missing file id".into()))?
        .to_owned();
    let web_url = uploaded["webViewLink"].as_str().map(str::to_owned);
    Ok((remote_id, web_url))
}

async fn upload_to_onedrive(
    token: &str,
    folder_name: &str,
    filename: &str,
    bytes: Vec<u8>,
) -> Result<(String, Option<String>), AppError> {
    let client = cloud_http_client()?;
    let mut url = reqwest::Url::parse("https://graph.microsoft.com/v1.0/me/drive/root:")
        .map_err(|e| AppError::Internal(format!("Invalid OneDrive URL: {e}")))?;
    {
        let mut segments = url
            .path_segments_mut()
            .map_err(|_| AppError::Internal("Invalid OneDrive base URL".into()))?;
        segments.push(folder_name);
        segments.push(&format!("{filename}:"));
        segments.push("content");
    }
    let res = client
        .put(url)
        .bearer_auth(token)
        .header(header::CONTENT_TYPE, "application/gzip")
        .body(bytes)
        .send()
        .await
        .map_err(|e| AppError::Internal(format!("OneDrive upload failed: {e}")))?;
    if !res.status().is_success() {
        let status = res.status();
        let err_body = res.text().await.unwrap_or_default();
        return Err(AppError::BadRequest(format!(
            "OneDrive upload failed ({status}): {err_body}"
        )));
    }
    let uploaded: serde_json::Value = res
        .json()
        .await
        .map_err(|e| AppError::Internal(format!("OneDrive response error: {e}")))?;
    let remote_id = uploaded["id"]
        .as_str()
        .ok_or_else(|| AppError::Internal("OneDrive upload missing item id".into()))?
        .to_owned();
    let web_url = uploaded["webUrl"].as_str().map(str::to_owned);
    Ok((remote_id, web_url))
}

async fn build_backup_archive(
    id: Uuid,
    database_url: &str,
) -> Result<(String, String, i64), AppError> {
    let root = backup_root();
    let work = root.join(format!(".work-{id}"));
    let filename = format!(
        "kanbrix-backup-{}.tar.gz",
        Utc::now().format("%Y%m%dT%H%M%SZ")
    );
    let storage_key = format!("{id}.tar.gz");
    let archive_path = root.join(&storage_key);

    tokio::fs::create_dir_all(&root)
        .await
        .map_err(|e| AppError::Internal(format!("Backup directory unavailable: {e}")))?;
    if tokio::fs::try_exists(&work).await.unwrap_or(false) {
        tokio::fs::remove_dir_all(&work)
            .await
            .map_err(|e| AppError::Internal(format!("Could not reset backup workspace: {e}")))?;
    }
    tokio::fs::create_dir_all(&work)
        .await
        .map_err(|e| AppError::Internal(format!("Could not create backup workspace: {e}")))?;

    let dump_path = work.join("database.dump");
    let uploads_archive = work.join("uploads.tar.gz");
    let meta_path = work.join("meta.json");

    let mut pg_dump = Command::new("pg_dump");
    pg_dump
        .kill_on_drop(true)
        .arg("--format=custom")
        .arg("--no-owner")
        .arg("--no-acl")
        .arg("--file")
        .arg(&dump_path);
    if let Ok(mut parsed) = reqwest::Url::parse(database_url) {
        if let Some(password) = parsed.password().map(str::to_owned) {
            let _ = parsed.set_password(None);
            pg_dump.env("PGPASSWORD", password);
        }
        pg_dump.arg("--dbname").arg(parsed.as_str());
    } else {
        pg_dump.arg("--dbname").arg(database_url);
    }
    let dump_status = pg_dump.status().await.map_err(|e| {
        AppError::Internal(format!(
            "pg_dump is unavailable. Install PostgreSQL client tools: {e}"
        ))
    })?;
    if !dump_status.success() {
        let _ = tokio::fs::remove_dir_all(&work).await;
        return Err(AppError::Internal(
            "pg_dump failed while creating the database backup".into(),
        ));
    }

    let uploads = uploads_root();
    let uploads_source = if tokio::fs::try_exists(&uploads).await.unwrap_or(false) {
        uploads
    } else {
        let empty = work.join("empty-uploads");
        tokio::fs::create_dir_all(&empty)
            .await
            .map_err(|e| AppError::Internal(format!("Could not stage empty uploads: {e}")))?;
        empty
    };
    let status = Command::new("tar")
        .kill_on_drop(true)
        .arg("-czf")
        .arg(&uploads_archive)
        .arg("-C")
        .arg(&uploads_source)
        .arg(".")
        .status()
        .await
        .map_err(|e| AppError::Internal(format!("tar is unavailable: {e}")))?;
    if !status.success() {
        let _ = tokio::fs::remove_dir_all(&work).await;
        return Err(AppError::Internal(
            "Could not archive attachment uploads".into(),
        ));
    }

    let meta = serde_json::json!({
        "id": id,
        "created_at": Utc::now(),
        "format": "kanbrix-instance-v1",
        "contains": ["database.dump", "uploads.tar.gz"],
    });
    let meta_bytes = serde_json::to_vec_pretty(&meta)
        .map_err(|e| AppError::Internal(format!("Could not serialize backup metadata: {e}")))?;
    tokio::fs::write(&meta_path, meta_bytes)
        .await
        .map_err(|e| AppError::Internal(format!("Could not write backup metadata: {e}")))?;

    let status = Command::new("tar")
        .kill_on_drop(true)
        .arg("-czf")
        .arg(&archive_path)
        .arg("-C")
        .arg(&work)
        .arg("database.dump")
        .arg("uploads.tar.gz")
        .arg("meta.json")
        .status()
        .await
        .map_err(|e| AppError::Internal(format!("tar is unavailable: {e}")))?;
    let _ = tokio::fs::remove_dir_all(&work).await;
    if !status.success() {
        let _ = tokio::fs::remove_file(&archive_path).await;
        return Err(AppError::Internal(
            "Could not package the backup archive".into(),
        ));
    }

    let size_bytes = tokio::fs::metadata(&archive_path)
        .await
        .map_err(|e| AppError::Internal(format!("Could not read backup size: {e}")))?
        .len() as i64;

    Ok((filename, storage_key, size_bytes))
}

async fn prune_backups(pool: &PgPool) -> Result<(), AppError> {
    let retention: i32 =
        sqlx::query_scalar("SELECT retention_count FROM system_backup_settings WHERE id = TRUE")
            .fetch_one(pool)
            .await?;
    let stale: Vec<(Uuid, Option<String>)> = sqlx::query_as(
        "SELECT id, storage_key
         FROM system_backups
         WHERE status = 'ready'
         ORDER BY created_at DESC
         OFFSET $1",
    )
    .bind(retention)
    .fetch_all(pool)
    .await?;
    for (id, storage_key) in stale {
        if let Some(key) = storage_key {
            let _ = tokio::fs::remove_file(backup_root().join(key)).await;
        }
        sqlx::query("DELETE FROM system_backups WHERE id = $1")
            .bind(id)
            .execute(pool)
            .await?;
    }
    let failed: Vec<(Uuid, Option<String>)> = sqlx::query_as(
        "SELECT id, storage_key
         FROM system_backups
         WHERE status = 'failed'
           AND created_at < NOW() - INTERVAL '7 days'",
    )
    .fetch_all(pool)
    .await?;
    for (id, storage_key) in failed {
        if let Some(key) = storage_key {
            let _ = tokio::fs::remove_file(backup_root().join(key)).await;
        }
        sqlx::query("DELETE FROM system_backups WHERE id = $1")
            .bind(id)
            .execute(pool)
            .await?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{validate_cloud_folder, validate_cloud_provider};

    #[test]
    fn cloud_provider_and_folder_validation() {
        assert_eq!(validate_cloud_provider("none").unwrap(), "none");
        assert_eq!(
            validate_cloud_provider("google_drive").unwrap(),
            "google_drive"
        );
        assert_eq!(validate_cloud_provider("onedrive").unwrap(), "onedrive");
        assert!(validate_cloud_provider("dropbox").is_err());

        assert_eq!(
            validate_cloud_folder("  Kanbrix Backups  ").unwrap(),
            "Kanbrix Backups"
        );
        assert!(validate_cloud_folder("").is_err());
        assert!(validate_cloud_folder("nested/folder").is_err());
        assert!(validate_cloud_folder("..").is_err());
    }
}
