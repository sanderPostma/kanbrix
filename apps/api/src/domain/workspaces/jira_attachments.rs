//! Copies the attachments of a Jira issue into Kanbrix.

use crate::common::auth::AuthenticatedUser;
use crate::common::error::AppError;
use crate::common::state::AppState;
use crate::domain::issues::attachments::{guess_content_type, store_attachment, MAX_BYTES};
use crate::domain::workspaces::jira_content::{
    ensure_imported_from, jira_get, jira_get_accepting, load_issue_source, read_capped,
    require_integration_admin, retry_after, transport_error, JiraAuth, JiraFetchError,
};
use crate::domain::workspaces::sync::{approved_jira_url, jira_base, pinned_jira_download_client};
use axum::{
    extract::{Path, State},
    Json,
};
use bytes::Bytes;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sqlx::PgPool;
use std::collections::{HashMap, HashSet};
use std::future::Future;
use uuid::Uuid;

/// A file attached to a Jira issue, listed in the import preview so it can be copied.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq, Hash)]
pub struct SourceAttachment {
    pub id: String,
    pub filename: String,
    #[serde(default)]
    pub size: i64,
    pub mime_type: Option<String>,
}

/// The id given to an entry of Jira's list that has no usable one (see
/// `valid_attachment_id`), followed by its position in the list. The colon is
/// not allowed in an id of Jira's, so nothing Jira lists can look like it.
const NO_ID_PREFIX: &str = "missing:";
/// The id given to every entry of an id that is listed with different data,
/// followed by its position: nobody can tell which of them the file is.
const REPEATED_ID_PREFIX: &str = "conflict:";
/// What a file without a name is called in a report.
const NO_NAME: &str = "a file without a name";
const NO_ID_TEXT: &str = "Jira gave no id for this file";
const REPEATED_ID_TEXT: &str = "Jira listed this file twice with different data";
/// What a download that brought fewer bytes than Jira lists is reported as.
pub(crate) const PARTIAL_TEXT: &str = "Jira delivered only part of this file";

/// Why an entry of Jira's list cannot be copied, from the id the preview gave it:
/// no usable id was listed, or the same id was listed with different data.
pub(crate) fn listing_problem(id: &str) -> Option<&'static str> {
    if id.starts_with(NO_ID_PREFIX) {
        Some(NO_ID_TEXT)
    } else if id.starts_with(REPEATED_ID_PREFIX) {
        Some(REPEATED_ID_TEXT)
    } else {
        None
    }
}

/// Whether a download brought fewer bytes than the size Jira lists. A size that
/// is zero or missing says nothing; more bytes than listed are fine.
pub(crate) fn is_partial(listed_size: i64, received: usize) -> bool {
    listed_size > 0 && usize::try_from(listed_size).is_ok_and(|listed| received < listed)
}

/// An id that can safely be put into the download URL.
fn valid_attachment_id(id: &str) -> bool {
    !id.is_empty()
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

/// Reads `fields.attachment`. Every entry is kept so it can be counted and
/// reported: one without a usable id gets the id `missing:<position>`, and when
/// an id is listed with different data each of its entries gets
/// `conflict:<position>`; none of these can be copied (see `listing_problem`). A
/// repeat that equals an earlier entry is the same file and is left out, so no
/// two entries of the result have the same id. One without a filename is kept
/// under a name made from its id.
pub(crate) fn jira_attachments(fields: &Value) -> Vec<SourceAttachment> {
    let mut listed: Vec<(usize, SourceAttachment)> = Vec::new();
    let entries = fields
        .get("attachment")
        .and_then(Value::as_array)
        .into_iter()
        .flatten();
    for (position, item) in entries.enumerate() {
        let id = item
            .get("id")
            .and_then(Value::as_str)
            .filter(|id| valid_attachment_id(id));
        let name = item
            .get("filename")
            .and_then(Value::as_str)
            .filter(|name| !name.is_empty());
        let filename = match (name, id) {
            (Some(name), _) => name.to_owned(),
            (None, Some(id)) => format!("attachment-{id}"),
            (None, None) => NO_NAME.to_owned(),
        };
        let entry = SourceAttachment {
            id: id.map_or_else(|| format!("{NO_ID_PREFIX}{position}"), str::to_owned),
            filename,
            size: item.get("size").and_then(Value::as_i64).unwrap_or(0),
            mime_type: item
                .get("mimeType")
                .and_then(Value::as_str)
                .filter(|m| !m.is_empty())
                .map(str::to_owned),
        };
        listed.push((position, entry));
    }
    // What is left of an id after its equal repeats are gone: more than one entry
    // means that its data differs.
    let mut seen: HashSet<SourceAttachment> = HashSet::new();
    listed.retain(|(_, entry)| seen.insert(entry.clone()));
    let mut entries_of: HashMap<String, usize> = HashMap::new();
    for (_, entry) in &listed {
        *entries_of.entry(entry.id.clone()).or_default() += 1;
    }
    listed
        .into_iter()
        .map(|(position, mut entry)| {
            if entries_of[&entry.id] > 1 {
                entry.id = format!("{REPEATED_ID_PREFIX}{position}");
            }
            entry
        })
        .collect()
}

/// A file the panel asks for. Only the id counts: name, size, type and order
/// come from the issue's list in Jira.
#[derive(Deserialize, Clone, Debug)]
pub struct RequestedFile {
    pub id: String,
}

/// Unknown fields (an older panel still sends `all_attachments`) are ignored.
#[derive(Deserialize)]
pub struct ImportJiraAttachmentsRequest {
    pub base_url: Option<String>,
    pub email: Option<String>,
    pub token: String,
    pub issue_id: Uuid,
    pub attachments: Vec<RequestedFile>,
}

#[derive(Serialize, Debug)]
pub struct AttachmentFailure {
    pub filename: String,
    pub reason: String,
}

#[derive(Serialize, Debug)]
pub struct ImportAttachmentsResponse {
    pub imported: usize,
    pub skipped: usize,
    pub failed: Vec<AttachmentFailure>,
}

/// Copies the Jira attachments of one imported issue into Kanbrix and links the
/// placeholders that stand in for embedded media.
pub async fn import_attachments(
    user: AuthenticatedUser,
    State(state): State<AppState>,
    Path(ws): Path<Uuid>,
    Json(req): Json<ImportJiraAttachmentsRequest>,
) -> Result<Json<ImportAttachmentsResponse>, AppError> {
    require_integration_admin(&state, ws, user.id).await?;
    let token = req.token.trim();
    if token.is_empty() {
        return Err(AppError::BadRequest("API token is required".into()));
    }
    let source = load_issue_source(&state.pool, ws, req.issue_id).await?;
    // An issue without the Jira key it was imported under cannot be asked about:
    // refused here, before the destination is looked up or anything is requested.
    let issue_key = source
        .external_id
        .as_deref()
        .map(str::trim)
        .filter(|key| !key.is_empty())
        .ok_or_else(|| {
            AppError::BadRequest("This issue was not imported from that Jira issue".into())
        })?;

    let allowed_origins: Vec<String> = sqlx::query_scalar(
        "SELECT jira_allowed_origins FROM integration_settings WHERE workspace_id = $1",
    )
    .bind(ws)
    .fetch_optional(&state.pool)
    .await?
    .unwrap_or_default();
    let url = approved_jira_url(req.base_url.as_deref(), &allowed_origins)?;
    let base = jira_base(&url);
    // Only the issue this site's import created gets the files; nothing is
    // requested from Jira before this passes.
    ensure_imported_from(&source, &base, Some(issue_key))?;
    let client = pinned_jira_download_client(&url).await?;
    let auth = JiraAuth {
        email: req.email.as_deref(),
        token,
    };
    let response = copy_attachments_from_jira(
        &state.pool,
        &AttachmentTarget {
            workspace_id: ws,
            issue_id: req.issue_id,
            importer: user.id,
            issue_key,
        },
        &req.attachments,
        &client,
        &base,
        &auth,
        MAX_BYTES,
    )
    .await?;
    Ok(Json(response))
}

/// The Kanbrix issue a Jira issue's files are copied to.
pub struct AttachmentTarget<'a> {
    pub workspace_id: Uuid,
    pub issue_id: Uuid,
    pub importer: Uuid,
    /// The Jira key the issue was imported under.
    pub issue_key: &'a str,
}

/// Reads the issue's attachment list from Jira once, then copies the requested
/// files that are on it.
pub async fn copy_attachments_from_jira(
    pool: &PgPool,
    target: &AttachmentTarget<'_>,
    requested: &[RequestedFile],
    client: &reqwest::Client,
    base: &str,
    auth: &JiraAuth<'_>,
    max_bytes: usize,
) -> Result<ImportAttachmentsResponse, AppError> {
    let listed = fetch_issue_attachments(client, base, auth, target.issue_key).await?;
    let requested: Vec<String> = requested.iter().map(|file| file.id.clone()).collect();
    copy_attachments_of_issue(
        pool,
        &CopyJob {
            workspace_id: target.workspace_id,
            issue_id: target.issue_id,
            importer: target.importer,
            listed: &listed,
            requested: &requested,
            max_bytes,
        },
        |id: String| async move { download_attachment(client, base, auth, &id, max_bytes).await },
    )
    .await
}

/// The most the answer to an issue request may be; a list of files is far smaller.
const MAX_LIST_BYTES: usize = 8 * 1024 * 1024;

/// Reads the files Jira lists on an issue, in Jira's order. The answer must be
/// for the key asked for: an issue that moved answers under its new key and is
/// refused, because the copy was made for the old one.
pub(crate) async fn fetch_issue_attachments(
    client: &reqwest::Client,
    base: &str,
    auth: &JiraAuth<'_>,
    issue_key: &str,
) -> Result<Vec<SourceAttachment>, JiraFetchError> {
    if issue_key.is_empty()
        || !issue_key
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    {
        return Err(JiraFetchError::Http(
            400,
            "invalid Jira issue key".to_string(),
        ));
    }
    let base = base.trim_end_matches('/');
    let url = format!("{base}/rest/api/3/issue/{issue_key}?fields=attachment");
    let response = jira_get(client, &url, auth)
        .send()
        .await
        .map_err(transport_error)?;
    let status = response.status();
    if status == reqwest::StatusCode::TOO_MANY_REQUESTS {
        return Err(JiraFetchError::RateLimited {
            retry_after_secs: retry_after(&response),
        });
    }
    if !status.is_success() {
        // Jira's response text is never read or passed on; the hint is ours.
        let hint = match status.as_u16() {
            401 => "Check the email and API token.",
            403 => "The account may not be allowed to see this issue.",
            404 => "Jira could not find this issue.",
            _ => "",
        };
        return Err(JiraFetchError::Http(status.as_u16(), hint.to_string()));
    }
    let Some(bytes) = read_capped(response, MAX_LIST_BYTES).await? else {
        return Err(JiraFetchError::Http(
            status.as_u16(),
            "the attachment list is too large".into(),
        ));
    };
    let issue: Value = serde_json::from_slice(&bytes)
        .map_err(|_| JiraFetchError::Http(status.as_u16(), "invalid issue response".into()))?;
    if issue.get("key").and_then(Value::as_str) != Some(issue_key) {
        return Err(JiraFetchError::IssueMoved);
    }
    Ok(issue
        .get("fields")
        .map(jira_attachments)
        .unwrap_or_default())
}

/// What `copy_attachments_of_issue` copies.
pub struct CopyJob<'a> {
    pub workspace_id: Uuid,
    pub issue_id: Uuid,
    pub importer: Uuid,
    /// Every file Jira lists on the issue, in Jira's order.
    pub listed: &'a [SourceAttachment],
    /// Ids of the files asked for.
    pub requested: &'a [String],
    pub max_bytes: usize,
}

/// Downloads and stores the requested files that are not on the issue yet.
///
/// `download` fetches one Jira attachment by id. A failure to read or store a
/// single file is reported in `failed` and the next file is tried; a Jira rate
/// limit aborts the whole call (files already copied are skipped on a retry).
/// Imports create no notifications or activity.
pub async fn copy_attachments_of_issue<F, Fut>(
    pool: &PgPool,
    job: &CopyJob<'_>,
    mut download: F,
) -> Result<ImportAttachmentsResponse, AppError>
where
    F: FnMut(String) -> Fut,
    Fut: Future<Output = Result<(Bytes, Option<String>), JiraFetchError>>,
{
    let (issue_id, importer, max_bytes) = (job.issue_id, job.importer, job.max_bytes);
    // Only files on the issue's list are copied, in the list's order, with the
    // name, size and type of the list.
    let attachments: Vec<&SourceAttachment> = job
        .listed
        .iter()
        .filter(|file| job.requested.contains(&file.id))
        .collect();
    let mut known: HashSet<String> = sqlx::query_scalar(
        "SELECT external_id FROM attachments WHERE issue_id = $1 AND external_id IS NOT NULL",
    )
    .bind(issue_id)
    .fetch_all(pool)
    .await?
    .into_iter()
    .collect();
    let too_large = format!("File is larger than {} MiB", max_bytes / (1024 * 1024));
    let (mut imported, mut skipped) = (0, 0);
    let mut failed = Vec::new();
    let mut asked: HashSet<&str> = HashSet::new();
    for id in job.requested {
        if asked.insert(id) && !job.listed.iter().any(|file| file.id == *id) {
            failed.push(AttachmentFailure {
                filename: id.clone(),
                reason: "Not attached to this issue in Jira".into(),
            });
        }
    }
    for attachment in attachments {
        if let Some(problem) = listing_problem(&attachment.id) {
            failed.push(AttachmentFailure {
                filename: attachment.filename.clone(),
                reason: problem.into(),
            });
            continue;
        }
        if known.contains(&attachment.id) {
            skipped += 1;
            continue;
        }
        let mut fail = |reason: String| {
            failed.push(AttachmentFailure {
                filename: attachment.filename.clone(),
                reason,
            })
        };
        if !valid_attachment_id(&attachment.id) {
            fail("Jira gave an invalid attachment id".into());
            continue;
        }
        if attachment.size > max_bytes as i64 {
            fail(too_large.clone());
            continue;
        }
        let (data, response_type) = match download(attachment.id.clone()).await {
            Ok(file) => file,
            Err(JiraFetchError::RateLimited { retry_after_secs }) => {
                return Err(AppError::RateLimited { retry_after_secs });
            }
            Err(JiraFetchError::Http(413, _)) => {
                fail(too_large.clone());
                continue;
            }
            Err(JiraFetchError::Http(206, _)) => {
                fail(PARTIAL_TEXT.into());
                continue;
            }
            Err(JiraFetchError::Http(404, _)) => {
                fail("Not found in Jira (HTTP 404)".into());
                continue;
            }
            Err(JiraFetchError::Http(status, _)) => {
                fail(format!("Jira refused the download (HTTP {status})"));
                continue;
            }
            Err(JiraFetchError::Timeout) => {
                fail("Download from Jira timed out".into());
                continue;
            }
            Err(JiraFetchError::Network(_)) => {
                fail("Could not reach Jira".into());
                continue;
            }
            Err(_) => {
                fail("Could not read the file".into());
                continue;
            }
        };
        if is_partial(attachment.size, data.len()) {
            fail(PARTIAL_TEXT.into());
            continue;
        }
        let content_type = stored_content_type(
            &attachment.filename,
            response_type.as_deref(),
            attachment.mime_type.as_deref(),
        );
        let stored = store_attachment(
            pool,
            issue_id,
            importer,
            &stored_filename(&attachment.filename),
            &content_type,
            data,
            Some(&attachment.id),
            Some(job.workspace_id),
        )
        .await;
        match stored {
            Ok(_) => {
                known.insert(attachment.id.clone());
                imported += 1;
            }
            // The target was archived after the first check: nothing more is written.
            Err(e @ AppError::NotFound(_)) => return Err(e),
            Err(e) => {
                tracing::warn!("Jira attachment {} was not stored: {e}", attachment.id);
                fail("Could not store the file".into());
            }
        }
    }
    Ok(ImportAttachmentsResponse {
        imported,
        skipped,
        failed,
    })
}

/// The name a file is stored under: only the last path component, like an upload,
/// with control characters replaced and at most the 255 characters the
/// `attachments.filename` column holds.
fn stored_filename(filename: &str) -> String {
    let cleaned: String = filename
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or("")
        .chars()
        .map(|c| if c.is_control() { '_' } else { c })
        .take(255)
        .collect();
    if cleaned.trim().is_empty() {
        "attachment".into()
    } else {
        cleaned
    }
}

/// Prefers the type Jira served, then the type Jira listed, then the file
/// extension. An empty type and `application/octet-stream` count as no type.
fn stored_content_type(filename: &str, served: Option<&str>, listed: Option<&str>) -> String {
    let real = |value: Option<&str>| {
        value
            .and_then(|v| v.split(';').next())
            .map(str::trim)
            .filter(|v| !v.is_empty() && !v.eq_ignore_ascii_case("application/octet-stream"))
            .map(str::to_ascii_lowercase)
    };
    let chosen = real(served)
        .or_else(|| real(listed))
        .unwrap_or_else(|| guess_content_type(filename, None));
    if chosen.len() > 128 {
        "application/octet-stream".into()
    } else {
        chosen
    }
}

/// Downloads one attachment, stopping as soon as it turns out to exceed `max_bytes`.
/// Returns the bytes and the content type Jira served. No part of a file is ever
/// asked for, so an answer with part of one (206) is refused.
pub(crate) async fn download_attachment(
    client: &reqwest::Client,
    base: &str,
    auth: &JiraAuth<'_>,
    id: &str,
    max_bytes: usize,
) -> Result<(Bytes, Option<String>), JiraFetchError> {
    if !valid_attachment_id(id) {
        return Err(JiraFetchError::Http(
            400,
            "invalid Jira attachment id".to_string(),
        ));
    }
    let base = base.trim_end_matches('/');
    let url = format!("{base}/rest/api/3/attachment/content/{id}?redirect=false");
    let mut response = jira_get_accepting(client, &url, auth, "*/*")
        .send()
        .await
        .map_err(transport_error)?;
    let status = response.status();
    if status == reqwest::StatusCode::TOO_MANY_REQUESTS {
        return Err(JiraFetchError::RateLimited {
            retry_after_secs: retry_after(&response),
        });
    }
    if !status.is_success() || status == reqwest::StatusCode::PARTIAL_CONTENT {
        // Jira's response text is never read or passed on.
        return Err(JiraFetchError::Http(status.as_u16(), String::new()));
    }
    let too_large = || JiraFetchError::Http(413, "attachment exceeds the size limit".into());
    if response
        .content_length()
        .is_some_and(|len| len > max_bytes as u64)
    {
        return Err(too_large());
    }
    let content_type = response
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned);
    let mut data = Vec::with_capacity(download_buffer_capacity(
        response.content_length(),
        max_bytes,
    ));
    while let Some(chunk) = response.chunk().await.map_err(transport_error)? {
        if data.len().saturating_add(chunk.len()) > max_bytes {
            return Err(too_large());
        }
        data.extend_from_slice(&chunk);
    }
    Ok((Bytes::from(data), content_type))
}

/// Most room reserved before the first chunk arrives; the length Jira announces
/// is not trusted, so a large file grows the buffer as it is read.
const MAX_INITIAL_BUFFER: usize = 1024 * 1024;

/// How much room to reserve before the first chunk arrives.
fn download_buffer_capacity(content_length: Option<u64>, max_bytes: usize) -> usize {
    let announced = content_length.map_or(0, |len| len.min(max_bytes as u64) as usize);
    announced.min(MAX_INITIAL_BUFFER)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::workspaces::sync::{download_client_builder, DownloadTimeouts};
    use axum::{
        extract::{Path, Query},
        http::{header::RETRY_AFTER, HeaderMap, HeaderValue, StatusCode},
        response::IntoResponse,
        routing::get,
        Router,
    };
    use std::collections::HashMap;

    async fn serve(app: Router) -> (String, tokio::task::JoinHandle<()>) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        (base, server)
    }

    const AUTH: JiraAuth = JiraAuth {
        email: None,
        token: "fixture",
    };

    #[tokio::test]
    async fn download_attachment_requests_without_redirect() {
        async fn content(
            Path(id): Path<String>,
            Query(params): Query<HashMap<String, String>>,
            headers: HeaderMap,
        ) -> impl IntoResponse {
            assert_eq!(id, "10042");
            assert_eq!(params["redirect"], "false");
            assert!(headers.contains_key("authorization"));
            let accept: Vec<_> = headers.get_all("accept").iter().collect();
            assert_eq!(accept, ["*/*"], "exactly one Accept header");
            ([("content-type", "image/png")], "PNGDATA")
        }
        let app = Router::new().route("/rest/api/3/attachment/content/{id}", get(content));
        let (base, server) = serve(app).await;
        let (data, content_type) =
            download_attachment(&reqwest::Client::new(), &base, &AUTH, "10042", 1024)
                .await
                .unwrap();
        server.abort();
        assert_eq!(&data[..], b"PNGDATA");
        assert_eq!(content_type.as_deref(), Some("image/png"));
    }

    #[tokio::test]
    async fn download_attachment_stops_past_the_cap() {
        async fn endless() -> axum::body::Body {
            let chunks = futures_util::stream::repeat_with(|| {
                Ok::<_, std::io::Error>(bytes::Bytes::from(vec![0u8; 4096]))
            });
            axum::body::Body::from_stream(chunks)
        }
        async fn declared() -> impl IntoResponse {
            ([("content-length", "5000")], vec![0u8; 5000])
        }
        let app = Router::new()
            .route("/rest/api/3/attachment/content/{id}", get(endless))
            .route("/other/rest/api/3/attachment/content/{id}", get(declared));
        let (base, server) = serve(app).await;
        let client = reqwest::Client::new();
        let err = download_attachment(&client, &base, &AUTH, "1", 10_000)
            .await
            .unwrap_err();
        assert!(matches!(err, JiraFetchError::Http(413, _)), "{err:?}");
        let err = download_attachment(&client, &format!("{base}/other"), &AUTH, "1", 4096)
            .await
            .unwrap_err();
        assert!(matches!(err, JiraFetchError::Http(413, _)), "{err:?}");
        let (data, _) = download_attachment(&client, &format!("{base}/other"), &AUTH, "1", 5000)
            .await
            .unwrap();
        server.abort();
        assert_eq!(data.len(), 5000);
    }

    #[tokio::test]
    async fn a_download_answered_with_partial_content_is_refused() {
        async fn partial() -> impl IntoResponse {
            (StatusCode::PARTIAL_CONTENT, "PNG")
        }
        let app = Router::new().route("/rest/api/3/attachment/content/{id}", get(partial));
        let (base, server) = serve(app).await;
        let answer = download_attachment(&reqwest::Client::new(), &base, &AUTH, "1", 1024).await;
        server.abort();
        assert!(
            matches!(answer, Err(JiraFetchError::Http(206, _))),
            "{answer:?}"
        );
    }

    #[tokio::test]
    async fn download_attachment_maps_errors() {
        async fn missing() -> StatusCode {
            StatusCode::NOT_FOUND
        }
        async fn limited() -> impl IntoResponse {
            let mut headers = HeaderMap::new();
            headers.insert(RETRY_AFTER, HeaderValue::from_static("3"));
            (StatusCode::TOO_MANY_REQUESTS, headers)
        }
        let app = Router::new()
            .route("/rest/api/3/attachment/content/{id}", get(missing))
            .route("/slow/rest/api/3/attachment/content/{id}", get(limited));
        let (base, server) = serve(app).await;
        let client = reqwest::Client::new();
        let err = download_attachment(&client, &base, &AUTH, "1", 10)
            .await
            .unwrap_err();
        assert!(matches!(err, JiraFetchError::Http(404, _)));
        let err = download_attachment(&client, &format!("{base}/slow"), &AUTH, "1", 10)
            .await
            .unwrap_err();
        assert!(matches!(
            err,
            JiraFetchError::RateLimited {
                retry_after_secs: Some(3)
            }
        ));
        let err = download_attachment(&client, &base, &AUTH, "../x", 10)
            .await
            .unwrap_err();
        server.abort();
        assert!(matches!(err, JiraFetchError::Http(400, _)));
    }

    #[tokio::test]
    async fn download_attachment_tolerates_slow_chunks_but_not_a_stall() {
        use std::time::Duration;
        async fn trickle() -> axum::body::Body {
            let chunks = futures_util::stream::unfold(0u8, |n| async move {
                if n == 5 {
                    return None;
                }
                tokio::time::sleep(Duration::from_millis(60)).await;
                Some((
                    Ok::<_, std::io::Error>(bytes::Bytes::from(vec![n; 10])),
                    n + 1,
                ))
            });
            axum::body::Body::from_stream(chunks)
        }
        async fn stalls() -> axum::body::Body {
            let chunks = futures_util::stream::unfold(0u8, |n| async move {
                match n {
                    0 => Some((
                        Ok::<_, std::io::Error>(bytes::Bytes::from_static(b"head")),
                        1,
                    )),
                    1 => {
                        tokio::time::sleep(Duration::from_secs(5)).await;
                        None
                    }
                    _ => None,
                }
            });
            axum::body::Body::from_stream(chunks)
        }
        let app = Router::new()
            .route("/rest/api/3/attachment/content/{id}", get(trickle))
            .route("/stall/rest/api/3/attachment/content/{id}", get(stalls));
        let (base, server) = serve(app).await;
        // The whole trickle takes about 300 ms, longer than the idle limit, so
        // success proves the limit applies to the gap between chunks.
        let client = download_client_builder(DownloadTimeouts {
            connect: Duration::from_secs(2),
            idle: Duration::from_millis(250),
            total: Duration::from_secs(10),
        })
        .build()
        .unwrap();
        let (data, _) = download_attachment(&client, &base, &AUTH, "1", 1024)
            .await
            .unwrap();
        assert_eq!(data.len(), 50);
        let err = download_attachment(&client, &format!("{base}/stall"), &AUTH, "1", 1024)
            .await
            .unwrap_err();
        server.abort();
        assert!(matches!(err, JiraFetchError::Timeout), "{err:?}");
        assert!(matches!(
            AppError::from(JiraFetchError::Timeout),
            AppError::BadRequest(_)
        ));
    }

    #[test]
    fn a_preview_entry_without_a_filename_is_kept_under_a_name_made_from_its_id() {
        let fields = serde_json::json!({"attachment": [
            {"id": "10", "filename": "a.png", "size": 3, "mimeType": "image/png"},
            {"id": "11", "size": 5},
            {"id": "12", "filename": "", "size": 7},
            {"id": "13", "filename": "b.png"}
        ]});
        let listed = jira_attachments(&fields);
        let seen: Vec<(&str, &str)> = listed
            .iter()
            .map(|f| (f.id.as_str(), f.filename.as_str()))
            .collect();
        assert_eq!(
            seen,
            [
                ("10", "a.png"),
                ("11", "attachment-11"),
                ("12", "attachment-12"),
                ("13", "b.png")
            ]
        );
    }

    #[test]
    fn an_entry_without_an_id_is_kept_under_a_generated_id_with_its_name() {
        let fields = serde_json::json!({"attachment": [
            {"id": "10", "filename": "a.png", "size": 3},
            {"filename": "no-id.png", "size": 4},
            {"id": "", "filename": "empty-id.png"},
            {"id": 7, "filename": "number-id.png"},
            {"size": 9},
            {"id": "13", "filename": "b.png"}
        ]});
        let listed = jira_attachments(&fields);
        let seen: Vec<(&str, &str, i64)> = listed
            .iter()
            .map(|f| (f.id.as_str(), f.filename.as_str(), f.size))
            .collect();
        // The generated id carries the position in Jira's list.
        assert_eq!(
            seen,
            [
                ("10", "a.png", 3),
                ("missing:1", "no-id.png", 4),
                ("missing:2", "empty-id.png", 0),
                ("missing:3", "number-id.png", 0),
                ("missing:4", "a file without a name", 9),
                ("13", "b.png", 0)
            ]
        );
    }

    /// The ids and names `jira_attachments` gives these entries.
    fn ids_and_names(entries: Vec<Value>) -> Vec<(String, String)> {
        jira_attachments(&serde_json::json!({ "attachment": entries }))
            .into_iter()
            .map(|file| (file.id, file.filename))
            .collect()
    }

    fn pairs(expected: &[(&str, &str)]) -> Vec<(String, String)> {
        expected
            .iter()
            .map(|(id, name)| (id.to_string(), name.to_string()))
            .collect()
    }

    #[test]
    fn a_repeated_id_counts_once_when_the_data_is_equal_and_is_refused_whole_when_it_is_not() {
        let seen = ids_and_names(vec![
            serde_json::json!({"id": "10", "filename": "a.png", "size": 3, "mimeType": "image/png"}),
            serde_json::json!({"id": "10", "filename": "a.png", "size": 3, "mimeType": "image/png"}),
            serde_json::json!({"id": "11", "filename": "b.png", "size": 3}),
            serde_json::json!({"id": "11", "filename": "other.png", "size": 3}),
            serde_json::json!({"id": "10", "filename": "a.png", "size": 4, "mimeType": "image/png"}),
            serde_json::json!({"id": "12", "filename": "c.png"}),
            serde_json::json!({"id": "12", "filename": "c.png"}),
        ]);
        assert_eq!(
            seen,
            pairs(&[
                ("conflict:0", "a.png"),
                ("conflict:2", "b.png"),
                ("conflict:3", "other.png"),
                ("conflict:4", "a.png"),
                ("12", "c.png")
            ])
        );
    }

    #[test]
    fn an_unusable_id_counts_as_none_and_no_two_entries_share_an_id() {
        let seen = ids_and_names(vec![
            serde_json::json!({"id": "301", "filename": "a.png"}),
            serde_json::json!({"id": "30\u{0}1", "filename": "nul.png"}),
            serde_json::json!({"id": "missing:3", "filename": "generated.png"}),
            serde_json::json!({"id": "", "filename": "empty.png"}),
            serde_json::json!({"id": "conflict:0", "filename": "repeat.png"}),
            serde_json::json!({"id": "../x"}),
        ]);
        assert_eq!(
            seen,
            pairs(&[
                ("301", "a.png"),
                ("missing:1", "nul.png"),
                ("missing:2", "generated.png"),
                ("missing:3", "empty.png"),
                ("missing:4", "repeat.png"),
                ("missing:5", "a file without a name")
            ])
        );
    }

    #[test]
    fn a_generated_id_is_a_problem_and_never_a_valid_id() {
        assert_eq!(
            listing_problem("missing:3"),
            Some("Jira gave no id for this file")
        );
        assert_eq!(
            listing_problem("conflict:3"),
            Some("Jira listed this file twice with different data")
        );
        assert_eq!(listing_problem("10042"), None);
        assert!(!valid_attachment_id("missing:3"));
        assert!(!valid_attachment_id("conflict:3"));
    }

    #[test]
    fn a_download_is_partial_only_when_a_positive_listed_size_is_not_reached() {
        assert!(is_partial(1024, 4));
        assert!(is_partial(5, 4));
        assert!(!is_partial(4, 4));
        assert!(!is_partial(2, 4));
        assert!(!is_partial(0, 0));
        assert!(!is_partial(-1, 0));
    }

    #[test]
    fn content_type_prefers_the_served_type_then_the_listed_type_then_the_extension() {
        let pick = |name, served, listed| stored_content_type(name, served, listed);
        // The served type wins, parameters dropped.
        assert_eq!(
            pick(
                "a.png",
                Some("image/gif; charset=binary"),
                Some("image/jpeg")
            ),
            "image/gif"
        );
        // No type from Jira: the listed type beats the extension.
        assert_eq!(
            pick(
                "a.png",
                Some("application/octet-stream"),
                Some("image/jpeg")
            ),
            "image/jpeg"
        );
        assert_eq!(pick("a.png", None, Some("image/jpeg")), "image/jpeg");
        assert_eq!(pick("a.png", Some(""), Some("image/jpeg")), "image/jpeg");
        assert_eq!(
            pick(
                "a.png",
                Some("Application/Octet-Stream"),
                Some("IMAGE/JPEG")
            ),
            "image/jpeg"
        );
        // Neither is a real type: the extension decides.
        assert_eq!(
            pick(
                "a.png",
                Some("application/octet-stream"),
                Some("application/octet-stream")
            ),
            "image/png"
        );
        assert_eq!(pick("a.png", Some(""), None), "image/png");
        assert_eq!(pick("a.png", None, Some("  ")), "image/png");
        assert_eq!(pick("README", None, None), "application/octet-stream");
        // A type that does not fit the column is not stored.
        let long = format!("image/{}", "x".repeat(130));
        assert_eq!(pick("a.png", Some(&long), None), "application/octet-stream");
    }

    #[test]
    fn stored_filename_keeps_only_the_last_path_component() {
        assert_eq!(stored_filename("shot.png"), "shot.png");
        assert_eq!(stored_filename("docs/images/shot.png"), "shot.png");
        assert_eq!(stored_filename("..\\..\\etc\\shot.png"), "shot.png");
        assert_eq!(stored_filename("../x.png"), "x.png");
        assert_eq!(stored_filename("folder/"), "attachment");
        assert_eq!(stored_filename("  "), "attachment");
        assert_eq!(stored_filename("a\tb.png"), "a_b.png");
        let long = "n".repeat(300);
        assert_eq!(stored_filename(&long).chars().count(), 255);
    }

    #[tokio::test]
    async fn download_attachment_neither_reads_nor_passes_on_an_error_body() {
        use std::time::Duration;
        async fn broken() -> impl IntoResponse {
            // A body that never ends: reading it would never finish.
            let chunks = futures_util::stream::unfold(0u8, |n| async move {
                tokio::time::sleep(Duration::from_millis(20)).await;
                Some((
                    Ok::<_, std::io::Error>(bytes::Bytes::from("secret detail")),
                    n,
                ))
            });
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                axum::body::Body::from_stream(chunks),
            )
        }
        let app = Router::new().route("/rest/api/3/attachment/content/{id}", get(broken));
        let (base, server) = serve(app).await;
        let client = reqwest::Client::new();
        let result = tokio::time::timeout(
            Duration::from_secs(3),
            download_attachment(&client, &base, &AUTH, "1", 10),
        )
        .await;
        server.abort();
        let err = result.expect("the error body was read").unwrap_err();
        match err {
            JiraFetchError::Http(500, detail) => assert!(!detail.contains("secret"), "{detail}"),
            other => panic!("unexpected {other:?}"),
        }
    }

    #[test]
    fn download_buffer_starts_small_whatever_jira_announces() {
        const MIB: usize = 1024 * 1024;
        let max = 100 * MIB;
        assert_eq!(download_buffer_capacity(None, max), 0);
        assert_eq!(download_buffer_capacity(Some(10), max), 10);
        assert_eq!(download_buffer_capacity(Some(MIB as u64), max), MIB);
        assert_eq!(download_buffer_capacity(Some(50 * MIB as u64), max), MIB);
        assert_eq!(download_buffer_capacity(Some(u64::MAX), max), MIB);
        assert_eq!(download_buffer_capacity(Some(500), 100), 100);
    }
}
