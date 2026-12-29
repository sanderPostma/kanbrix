use crate::common::cache::Cache;
use crate::common::quiet::Writes;
use crate::common::storage::{self, Storage, StorageError};
use crate::common::{
    auth::AuthenticatedUser, byte_range::ByteRange, error::AppError, state::AppState,
};
use crate::domain::workspaces::import_runs::store::FileGuard;
use crate::domain::workspaces::jira_content::lock_active_issue;
use axum::{
    body::Body,
    extract::{Multipart, Path, Query, State},
    http::{header, HeaderMap, HeaderName, HeaderValue, Method, StatusCode},
    response::Response,
    Json,
};
use futures_util::TryStreamExt;
use serde::{Deserialize, Serialize};
use sqlx::PgPool;
use std::time::Duration;
use uuid::Uuid;

pub const MAX_BYTES: usize = 100 * 1024 * 1024;

#[derive(Serialize, Deserialize, sqlx::FromRow, utoipa::ToSchema)]
pub struct Attachment {
    pub id: Uuid,
    pub filename: String,
    pub size: i64,
    #[serde(default)]
    pub content_type: Option<String>,
}

#[derive(Deserialize)]
pub struct DownloadQuery {
    /// Accepts true/false/1/0 from query strings.
    #[serde(default, deserialize_with = "deserialize_inline_flag")]
    inline: bool,
}

fn deserialize_inline_flag<'de, D>(deserializer: D) -> Result<bool, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let value = Option::<String>::deserialize(deserializer)?;
    Ok(matches!(
        value.as_deref().map(str::trim).unwrap_or(""),
        "1" | "true" | "TRUE" | "True" | "yes" | "on"
    ))
}

async fn access(s: &AppState, issue: Uuid, user: Uuid) -> Result<(Uuid, String), AppError> {
    sqlx::query_as(
        "SELECT p.workspace_id, m.role
         FROM issues i
         JOIN projects p ON p.id = i.project_id
         JOIN workspace_members m ON m.workspace_id = p.workspace_id AND m.user_id = $2
         WHERE i.id = $1
           AND i.archived_at IS NULL
           AND (
               NOT p.is_private
               OR m.role IN ('Owner', 'Admin')
               OR EXISTS (
                   SELECT 1 FROM project_members pm
                   WHERE pm.project_id = p.id AND pm.user_id = $2
               )
           )",
    )
    .bind(issue)
    .bind(user)
    .fetch_optional(&s.pool)
    .await?
    .ok_or_else(|| AppError::NotFound("Issue unavailable".into()))
}
fn storage_error(e: StorageError) -> AppError {
    tracing::error!("Attachment storage: {e}");
    AppError::Internal("Attachment storage unavailable".into())
}

fn read_error(e: StorageError) -> AppError {
    match e {
        StorageError::NotFound => AppError::NotFound("Attachment unavailable".into()),
        other => storage_error(other),
    }
}

pub(crate) fn guess_content_type(filename: &str, declared: Option<&str>) -> String {
    let declared = declared.unwrap_or("").trim();
    if !declared.is_empty() && !declared.eq_ignore_ascii_case("application/octet-stream") {
        return declared.to_ascii_lowercase();
    }
    match filename
        .rsplit('.')
        .next()
        .unwrap_or("")
        .to_ascii_lowercase()
        .as_str()
    {
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "svg" => "image/svg+xml",
        "bmp" => "image/bmp",
        "mp4" | "m4v" => "video/mp4",
        "webm" => "video/webm",
        "mov" => "video/quicktime",
        "ogv" | "ogg" => "video/ogg",
        "avi" => "video/x-msvideo",
        "mkv" => "video/x-matroska",
        "pdf" => "application/pdf",
        "txt" | "log" => "text/plain",
        "md" | "markdown" => "text/markdown",
        "csv" => "text/csv",
        "json" => "application/json",
        "xml" => "application/xml",
        "html" | "htm" => "text/html",
        _ => "application/octet-stream",
    }
    .into()
}

/// Active content that can execute script when served from the app origin.
pub fn is_active_content(content_type: &str) -> bool {
    let base = content_type
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    matches!(
        base.as_str(),
        "text/html" | "application/xhtml+xml" | "image/svg+xml" | "application/xml" | "text/xml"
    ) || base.ends_with("+xml")
}

fn allows_inline(content_type: &str) -> bool {
    !is_active_content(content_type)
}

#[utoipa::path(get,path="/api/v1/issues/{issue}/attachments",params(("issue"=Uuid,Path,description="Issue ID")),responses((status=200,body=[Attachment])))]
pub async fn list(
    u: AuthenticatedUser,
    State(s): State<AppState>,
    Path(issue): Path<Uuid>,
) -> Result<Json<Vec<Attachment>>, AppError> {
    access(&s, issue, u.id).await?;
    Ok(Json(
        sqlx::query_as(
            "SELECT id,filename,size,content_type FROM attachments WHERE issue_id=$1 ORDER BY created_at,id",
        )
        .bind(issue)
        .fetch_all(&s.pool)
        .await?,
    ))
}
#[utoipa::path(post,operation_id="upload_issue_attachment",path="/api/v1/issues/{issue}/attachments",params(("issue"=Uuid,Path,description="Issue ID")),request_body(content=String,content_type="multipart/form-data",description="One binary file in the file form field"),responses((status=201,body=Attachment)))]
pub async fn upload(
    u: AuthenticatedUser,
    State(s): State<AppState>,
    Path(issue): Path<Uuid>,
    mut form: Multipart,
) -> Result<(StatusCode, Json<Attachment>), AppError> {
    let (ws, role) = access(&s, issue, u.id).await?;
    if role == "Viewer" {
        return Err(AppError::Forbidden("Edit access required".into()));
    }
    crate::domain::workspaces::configuration::permit(&s.pool, ws, &role, "edit_issues").await?;
    let mut field = form
        .next_field()
        .await
        .map_err(|_| AppError::BadRequest("Invalid multipart upload".into()))?
        .ok_or_else(|| AppError::BadRequest("Select a file".into()))?;
    let name = field
        .file_name()
        .unwrap_or("")
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or("")
        .to_owned();
    if field.name() != Some("file")
        || name.is_empty()
        || name.len() > 255
        || name.chars().any(char::is_control)
    {
        return Err(AppError::BadRequest("Invalid filename".into()));
    }
    let content_type = guess_content_type(&name, field.content_type());
    let mut buf = Vec::new();
    while let Some(chunk) = field
        .chunk()
        .await
        .map_err(|_| AppError::BadRequest("Upload exceeds 100 MiB or is incomplete".into()))?
    {
        if buf.len().saturating_add(chunk.len()) > MAX_BYTES {
            return Err(AppError::BadRequest(
                "Select a nonempty file up to 100 MiB".into(),
            ));
        }
        buf.extend_from_slice(&chunk);
    }
    if buf.is_empty() {
        return Err(AppError::BadRequest(
            "Select a nonempty file up to 100 MiB".into(),
        ));
    }
    drop(field);
    let data = bytes::Bytes::from(buf);
    if form
        .next_field()
        .await
        .map_err(|_| AppError::BadRequest("Invalid upload".into()))?
        .is_some()
    {
        return Err(AppError::BadRequest("Upload one file per request".into()));
    }
    let attachment = store_attachment(
        &s.pool,
        issue,
        u.id,
        &name,
        &content_type,
        data,
        None,
        None,
        Writes::Normal,
        None,
    )
    .await?;
    Ok((StatusCode::CREATED, Json(attachment)))
}

/// Writes the file to storage and records it on the issue. Shared by uploads and
/// the Jira import; deliberately emits no notifications or activity.
/// `external_id` marks files copied from another system so a re-run can skip them.
/// With `workspace`, the issue and its project are locked and checked again when
/// the row is written, after the file reached storage: if either was archived in
/// the meantime the file is removed again and the call fails with 404.
/// `writes` is how the row is written: quiet for an import run, like the rest of its writes.
/// `guard` is the claim of an import run's file: the row is then written only in a transaction that
/// holds the run and the file's row (see `FileGuard`), else the bytes are removed again and the
/// call fails with `ImportStopped`.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn store_attachment(
    pool: &PgPool,
    issue: Uuid,
    uploader: Uuid,
    filename: &str,
    content_type: &str,
    data: bytes::Bytes,
    external_id: Option<&str>,
    workspace: Option<Uuid>,
    writes: Writes,
    guard: Option<FileGuard>,
) -> Result<Attachment, AppError> {
    let id = Uuid::new_v4();
    let store = storage::from_env().map_err(storage_error)?;
    let key = id.to_string();
    let size = data.len() as i64;
    put_within(&*store, &key, data, PUT_LIMIT).await?;
    let result = insert_attachment(
        pool,
        workspace,
        id,
        issue,
        uploader,
        &key,
        filename,
        content_type,
        size,
        external_id,
        writes,
        guard,
    )
    .await;
    match result {
        Ok(row) => Ok(row),
        Err(e) => settle_failed_insert(pool, &*store, id, &key, e, REMOVE_LIMIT).await,
    }
}

/// The insert failed. When nobody knows whether the row was committed, that is looked up (see
/// `settle_unknown_commit`). Otherwise there is no row, and the bytes are removed.
async fn settle_failed_insert(
    pool: &PgPool,
    store: &dyn Storage,
    id: Uuid,
    key: &str,
    error: AppError,
    remove_limit: Duration,
) -> Result<Attachment, AppError> {
    if commit_outcome_unknown(&error) {
        return settle_unknown_commit(pool, id, key, error).await;
    }
    remove_bytes(store, key, remove_limit).await;
    Err(error)
}

/// The longest the storage may take to write one file. Without a limit a storage that stops
/// answering would hold the request, or the job of an import run, for ever.
const PUT_LIMIT: Duration = Duration::from_secs(600);
/// The longest the removal of bytes that no row points to is waited for.
pub(crate) const REMOVE_LIMIT: Duration = Duration::from_secs(10);
/// The longest the lookup after an unknown commit may take.
const LOOKUP_LIMIT: Duration = Duration::from_secs(10);

/// Removes bytes that no row points to, waiting at most `limit`. What cannot be removed stays in
/// storage, and the log names its key.
pub(crate) async fn remove_bytes(store: &dyn Storage, key: &str, limit: Duration) {
    match tokio::time::timeout(limit, store.delete(key)).await {
        Ok(Ok(())) => {}
        Ok(Err(error)) => {
            tracing::error!("Bytes without an attachment stay in storage under {key}: {error}");
        }
        Err(_) => {
            tracing::error!(
                "Bytes without an attachment may stay in storage under {key}: removing them took \
                 longer than {limit:?}"
            );
        }
    }
}

/// Writes the bytes to storage, for at most `limit`. When that fails or takes longer, what was
/// written is removed as far as the storage allows and the call fails: no row points to it yet.
async fn put_within(
    store: &dyn Storage,
    key: &str,
    data: bytes::Bytes,
    limit: Duration,
) -> Result<(), AppError> {
    let error = match tokio::time::timeout(limit, store.put(key, data)).await {
        Ok(Ok(())) => return Ok(()),
        Ok(Err(error)) => error,
        Err(_) => StorageError::Backend(format!(
            "writing {key} took longer than {} seconds",
            limit.as_secs()
        )),
    };
    remove_bytes(store, key, REMOVE_LIMIT.min(limit)).await;
    Err(storage_error(error))
}

/// Whether the database may have committed the row although the call failed: the connection broke
/// (or the answer never arrived) after the commit was sent. An error the database itself answers
/// with, and a pool that gave no connection at all, are definite: nothing was committed.
pub(crate) fn commit_outcome_unknown(error: &AppError) -> bool {
    matches!(
        error,
        AppError::DatabaseError(
            sqlx::Error::Io(_)
                | sqlx::Error::Tls(_)
                | sqlx::Error::Protocol(_)
                | sqlx::Error::WorkerCrashed
        )
    )
}

/// The insert or its commit failed in a way that does not say whether the row was committed. The
/// row is looked up by the id generated for it, on a connection of its own: found, the call
/// succeeded. Otherwise the call fails with the original error, which callers treat as a passing
/// one, and the bytes stay: a commit that is still on its way to the database takes effect after
/// the lookup, so a row that is not there proves nothing. Bytes that no row ever points to are the
/// price of that; the log names their key.
async fn settle_unknown_commit(
    pool: &PgPool,
    id: Uuid,
    key: &str,
    error: AppError,
) -> Result<Attachment, AppError> {
    let looked_up = tokio::time::timeout(LOOKUP_LIMIT, async {
        let mut conn = pool.acquire().await?;
        sqlx::query_as::<_, Attachment>(
            "SELECT id, filename, size, content_type FROM attachments WHERE id = $1",
        )
        .bind(id)
        .fetch_optional(&mut *conn)
        .await
    })
    .await;
    if let Ok(Ok(Some(row))) = looked_up {
        tracing::warn!("The answer of a commit was lost, but attachment {id} is stored");
        return Ok(row);
    }
    tracing::error!(
        "Nobody knows whether attachment {id} was committed, so its bytes stay in storage under \
         the key {key}: {error:?}"
    );
    Err(error)
}

#[allow(clippy::too_many_arguments)]
async fn insert_attachment(
    pool: &PgPool,
    workspace: Option<Uuid>,
    id: Uuid,
    issue: Uuid,
    uploader: Uuid,
    key: &str,
    filename: &str,
    content_type: &str,
    size: i64,
    external_id: Option<&str>,
    writes: Writes,
    guard: Option<FileGuard>,
) -> Result<Attachment, AppError> {
    let mut tx = match guard {
        Some(guard) => guard.begin(pool).await?,
        None => writes.begin(pool).await?,
    };
    if let Some(workspace) = workspace {
        lock_active_issue(&mut tx, workspace, issue).await?;
    }
    let row = sqlx::query_as(
        "INSERT INTO attachments(id,issue_id,uploader_id,storage_key,filename,content_type,size,external_id) VALUES($1,$2,$3,$4,$5,$6,$7,$8) RETURNING id,filename,size,content_type",
    )
    .bind(id)
    .bind(issue)
    .bind(uploader)
    .bind(key)
    .bind(filename)
    .bind(content_type)
    .bind(size)
    .bind(external_id)
    .fetch_one(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(row)
}
#[utoipa::path(delete,operation_id="remove_issue_attachment",path="/api/v1/issues/{issue}/attachments/{id}",params(("issue"=Uuid,Path,description="Issue ID"),("id"=Uuid,Path,description="Attachment ID")),responses((status=204,description="Attachment removed")))]
pub async fn remove(
    u: AuthenticatedUser,
    State(s): State<AppState>,
    Path((issue, id)): Path<(Uuid, Uuid)>,
) -> Result<StatusCode, AppError> {
    let (ws, role) = access(&s, issue, u.id).await?;
    if role == "Viewer" {
        return Err(AppError::Forbidden("Edit access required".into()));
    }
    crate::domain::workspaces::configuration::permit(&s.pool, ws, &role, "edit_issues").await?;
    let key: String = sqlx::query_scalar(
        "DELETE FROM attachments WHERE id=$1 AND issue_id=$2 RETURNING storage_key",
    )
    .bind(id)
    .bind(issue)
    .fetch_optional(&s.pool)
    .await?
    .ok_or_else(|| AppError::NotFound("Attachment unavailable".into()))?;
    storage::from_env()
        .map_err(storage_error)?
        .delete(&key)
        .await
        .map_err(storage_error)?;
    let meta_key = format!("kanbrix:v1:attachment:meta:{issue}:{id}");
    let blob_prefix = format!("kanbrix:v1:attachment:blob:{key}:");
    s.cache.del(&meta_key).await;
    s.cache.del_prefix(&blob_prefix).await;
    Ok(StatusCode::NO_CONTENT)
}

/// Serve a stored file, or the part of it that the request asks for. Browsers need parts to
/// seek in media, and to play MP4 files whose index is at the end.
async fn file_response(
    cache: &Cache,
    key: &str,
    method: &Method,
    request_headers: &HeaderMap,
) -> Result<Response, StorageError> {
    let store = storage::from_env()?;
    let (total, mtime_nanos) = if let Some(path) = store.local_path(key) {
        let meta = tokio::fs::metadata(&path).await.map_err(|e| {
            if e.kind() == std::io::ErrorKind::NotFound {
                StorageError::NotFound
            } else {
                StorageError::Io(e)
            }
        })?;
        let nanos = match meta.modified() {
            Ok(modified) => modified
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0),
            Err(_) => 0,
        };
        (meta.len(), nanos)
    } else {
        (store.size(key).await?, 0)
    };
    // HTTP defines ranges for GET only.
    let range = if method == Method::GET {
        ByteRange::from_headers(request_headers, total)
    } else {
        ByteRange::Full
    };
    let blob_key = format!("kanbrix:v1:attachment:blob:{key}:{total}:{mtime_nanos}");
    let cached = if total <= cache.max_file_bytes() as u64 {
        cache
            .get_bytes(&blob_key)
            .await
            .filter(|data| data.len() as u64 == total)
    } else {
        None
    };
    let (status, content_range, length, body) = match range {
        ByteRange::Full if method == Method::HEAD => (StatusCode::OK, None, total, Body::empty()),
        ByteRange::Full => {
            if let Some(data) = cached {
                (StatusCode::OK, None, total, Body::from(data))
            } else if total <= cache.max_file_bytes() as u64 {
                let mut stream = store.get_stream(key).await?.stream;
                let mut buf = Vec::with_capacity(total as usize);
                while let Some(chunk) = stream.try_next().await? {
                    buf.extend_from_slice(&chunk);
                }
                let data = bytes::Bytes::from(buf);
                cache.put_bytes(&blob_key, data.clone()).await;
                (StatusCode::OK, None, total, Body::from(data))
            } else {
                let body = Body::from_stream(store.get_stream(key).await?.stream);
                (StatusCode::OK, None, total, body)
            }
        }
        ByteRange::Partial(range) => {
            let content_range = format!("bytes {}-{}/{total}", range.start, range.end - 1);
            let length = range.end - range.start;
            let body = if let Some(data) = cached {
                Body::from(data.slice(range.start as usize..range.end as usize))
            } else {
                Body::from_stream(store.get_range_stream(key, range).await?.stream)
            };
            (
                StatusCode::PARTIAL_CONTENT,
                Some(content_range),
                length,
                body,
            )
        }
        ByteRange::Unsatisfiable => (
            StatusCode::RANGE_NOT_SATISFIABLE,
            Some(format!("bytes */{total}")),
            0,
            Body::empty(),
        ),
    };

    let mut response = Response::new(body);
    *response.status_mut() = status;
    let headers = response.headers_mut();
    headers.insert(header::ACCEPT_RANGES, HeaderValue::from_static("bytes"));
    headers.insert(header::CONTENT_LENGTH, HeaderValue::from(length));
    if let Some(value) = content_range.and_then(|v| HeaderValue::from_str(&v).ok()) {
        headers.insert(header::CONTENT_RANGE, value);
    }
    Ok(response)
}

#[utoipa::path(
    get,
    operation_id = "download_issue_attachment",
    path = "/api/v1/issues/{issue}/attachments/{id}",
    params(
        ("issue" = Uuid, Path, description = "Issue ID"),
        ("id" = Uuid, Path, description = "Attachment ID"),
        ("inline" = Option<bool>, Query, description = "Serve for in-browser preview when true/1; ignored for HTML/SVG/XML"),
        ("Range" = Option<String>, Header, description = "A single byte range, such as bytes=0-1023")
    ),
    responses(
        (status = 200, content_type = "application/octet-stream"),
        (status = 206, description = "The requested byte range", content_type = "application/octet-stream"),
        (status = 416, description = "The byte range lies outside the file")
    )
)]
pub async fn download(
    u: AuthenticatedUser,
    State(s): State<AppState>,
    Path((issue, id)): Path<(Uuid, Uuid)>,
    Query(query): Query<DownloadQuery>,
    method: Method,
    request_headers: HeaderMap,
) -> Result<Response, AppError> {
    access(&s, issue, u.id).await?;
    let meta_key = format!("kanbrix:v1:attachment:meta:{issue}:{id}");
    let row: (String, Option<String>) = if let Some(cached) = s.cache.get(&meta_key).await {
        cached
    } else {
        let fetched: (String, Option<String>) = sqlx::query_as(
            "SELECT filename, content_type FROM attachments WHERE id=$1 AND issue_id=$2",
        )
        .bind(id)
        .bind(issue)
        .fetch_optional(&s.pool)
        .await?
        .ok_or_else(|| AppError::NotFound("Attachment unavailable".into()))?;
        s.cache.put(&meta_key, &fetched).await;
        fetched
    };
    let (name, stored_type) = row;
    let content_type = guess_content_type(&name, stored_type.as_deref());
    let mut response = file_response(&s.cache, &id.to_string(), &method, &request_headers)
        .await
        .map_err(read_error)?;
    let encoded: String = name.bytes().map(|b| format!("%{b:02X}")).collect();
    let inline = query.inline && allows_inline(&content_type);
    let disposition = if inline {
        format!("inline; filename*=UTF-8''{encoded}")
    } else {
        format!("attachment; filename*=UTF-8''{encoded}")
    };

    let has_file = response.status() != StatusCode::RANGE_NOT_SATISFIABLE;
    let headers = response.headers_mut();
    if has_file {
        headers.insert(
            header::CONTENT_TYPE,
            HeaderValue::from_str(&content_type)
                .unwrap_or_else(|_| HeaderValue::from_static("application/octet-stream")),
        );
        headers.insert(
            header::CONTENT_DISPOSITION,
            HeaderValue::from_str(&disposition)
                .unwrap_or_else(|_| HeaderValue::from_static("attachment")),
        );
    }
    headers.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("private, no-store"),
    );
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    headers.insert(header::X_FRAME_OPTIONS, HeaderValue::from_static("DENY"));
    headers.insert(
        HeaderName::from_static("content-security-policy"),
        HeaderValue::from_static("sandbox"),
    );
    Ok(response)
}

#[cfg(test)]
mod tests {
    use super::{
        allows_inline, commit_outcome_unknown, is_active_content, put_within, settle_failed_insert,
    };
    use crate::common::error::AppError;
    use crate::common::storage::{ObjectStream, Storage, StorageError, StorageResult};
    use std::ops::Range;
    use std::path::PathBuf;
    use std::sync::Mutex;
    use std::time::Duration;

    /// A storage that never finishes a write and notes what is deleted.
    #[derive(Default)]
    struct Stalled {
        deleted: Mutex<Vec<String>>,
        /// A removal never ends either.
        deaf: bool,
    }

    #[async_trait::async_trait]
    impl Storage for Stalled {
        async fn put(&self, _: &str, _: bytes::Bytes) -> StorageResult<()> {
            std::future::pending().await
        }
        async fn get_stream(&self, _: &str) -> StorageResult<ObjectStream> {
            Err(StorageError::NotFound)
        }
        async fn size(&self, _: &str) -> StorageResult<u64> {
            Err(StorageError::NotFound)
        }
        async fn get_range_stream(&self, _: &str, _: Range<u64>) -> StorageResult<ObjectStream> {
            Err(StorageError::NotFound)
        }
        async fn delete(&self, key: &str) -> StorageResult<()> {
            self.deleted.lock().unwrap().push(key.into());
            if self.deaf {
                std::future::pending().await
            }
            Ok(())
        }
        fn local_path(&self, _: &str) -> Option<PathBuf> {
            None
        }
    }

    #[tokio::test]
    async fn a_write_that_never_ends_fails_after_the_limit_and_its_bytes_are_removed() {
        for deaf in [false, true] {
            let store = Stalled {
                deaf,
                ..Stalled::default()
            };
            let limit = Duration::from_millis(20);
            let put = put_within(&store, "key-1", bytes::Bytes::from_static(b"x"), limit);
            let ended = tokio::time::timeout(Duration::from_secs(5), put)
                .await
                .expect("the write was not given up");
            assert!(matches!(ended, Err(AppError::Internal(_))), "{ended:?}");
            assert_eq!(*store.deleted.lock().unwrap(), ["key-1"]);
        }
    }

    #[tokio::test]
    async fn after_a_refused_insert_a_removal_that_never_ends_is_given_up() {
        let pool = sqlx::PgPool::connect_lazy("postgres://localhost/unused").unwrap();
        for deaf in [false, true] {
            let store = Stalled {
                deaf,
                ..Stalled::default()
            };
            let refused = AppError::NotFound("Issue not found".into());
            let (id, limit) = (uuid::Uuid::new_v4(), Duration::from_millis(20));
            let settled = settle_failed_insert(&pool, &store, id, "key-1", refused, limit);
            let ended = tokio::time::timeout(Duration::from_secs(5), settled)
                .await
                .expect("the removal was not given up");
            assert!(
                matches!(ended, Err(AppError::NotFound(_))),
                "the caller is told why the insert failed"
            );
            assert_eq!(*store.deleted.lock().unwrap(), ["key-1"]);
        }
    }

    #[test]
    fn active_content_types_are_detected() {
        assert!(is_active_content("text/html"));
        assert!(is_active_content("text/html; charset=utf-8"));
        assert!(is_active_content("image/svg+xml"));
        assert!(is_active_content("application/xhtml+xml"));
        assert!(is_active_content("application/xml"));
        assert!(is_active_content("text/xml"));
        assert!(is_active_content("application/atom+xml"));
        assert!(!is_active_content("image/png"));
        assert!(!is_active_content("text/plain"));
        assert!(!is_active_content("application/pdf"));
        assert!(!is_active_content("application/json"));
    }

    #[test]
    fn inline_preview_denied_for_active_content() {
        assert!(!allows_inline("text/html"));
        assert!(!allows_inline("image/svg+xml"));
        assert!(allows_inline("image/png"));
        assert!(allows_inline("application/pdf"));
    }

    #[test]
    fn only_a_broken_connection_leaves_the_outcome_of_a_commit_unknown() {
        let broken = |error: sqlx::Error| AppError::DatabaseError(error);
        for unknown in [
            sqlx::Error::Io(std::io::ErrorKind::ConnectionReset.into()),
            sqlx::Error::Protocol("unexpected end of stream".into()),
            sqlx::Error::WorkerCrashed,
        ] {
            assert!(commit_outcome_unknown(&broken(unknown)));
        }
        // The database answered, or never gave a connection: nothing was committed.
        for definite in [
            sqlx::Error::PoolTimedOut,
            sqlx::Error::PoolClosed,
            sqlx::Error::RowNotFound,
        ] {
            assert!(!commit_outcome_unknown(&broken(definite)));
        }
        assert!(!commit_outcome_unknown(&AppError::NotFound("x".into())));
        assert!(!commit_outcome_unknown(&AppError::Internal("x".into())));
    }
}
