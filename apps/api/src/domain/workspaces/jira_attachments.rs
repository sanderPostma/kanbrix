//! Copies the attachments of a Jira issue into Kanbrix and links the embedded
//! media of its description and comments to them.

use crate::common::auth::AuthenticatedUser;
use crate::common::error::AppError;
use crate::common::state::AppState;
use crate::common::storage;
use crate::domain::issues::attachments::{
    guess_content_type, is_active_content, store_attachment, MAX_BYTES,
};
use crate::domain::workspaces::jira_adf;
use crate::domain::workspaces::jira_content::{
    ensure_imported_from, jira_get, jira_get_accepting, load_issue_source, lock_active_issue,
    read_capped, require_integration_admin, retry_after, transport_error, CommentCounts, JiraAuth,
    JiraFetchError,
};
use crate::domain::workspaces::sync::{approved_jira_url, jira_base, pinned_jira_download_client};
use axum::{
    extract::{Path, State},
    Json,
};
use bytes::Bytes;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sqlx::{PgPool, Postgres, Transaction};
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

/// What the comments request reported about files embedded in restricted
/// comments, passed on by the panel. See `CommentCounts`.
#[derive(Deserialize, Default, Clone, Debug)]
pub struct CommentFiles {
    #[serde(default)]
    pub restricted: Vec<String>,
    #[serde(default)]
    pub also_public: Vec<String>,
    /// A restricted comment embeds a file without a usable name.
    #[serde(default)]
    pub restricted_unnamed: bool,
    /// Names used publicly (description, public comments); only sent with
    /// `restricted_unnamed`.
    #[serde(default)]
    pub public: Vec<String>,
}

/// Unknown fields (an older panel still sends `all_attachments`) are ignored.
#[derive(Deserialize)]
pub struct ImportJiraAttachmentsRequest {
    pub base_url: Option<String>,
    pub email: Option<String>,
    pub token: String,
    pub issue_id: Uuid,
    pub attachments: Vec<RequestedFile>,
    /// What the comments request said about files in restricted comments. A page
    /// that does not send it cannot have asked, so nothing is copied for it; `{}`
    /// means there are none.
    pub comment_files: Option<CommentFiles>,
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
    /// Files not copied because they are embedded in restricted comments.
    pub left_out: Vec<String>,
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
    // Before anything is read or requested: without the answer of the comments
    // request nobody has said which files belong to restricted comments.
    let comment_files = req.comment_files.as_ref().ok_or_else(|| {
        AppError::BadRequest("This page is out of date. Reload it and run the import again.".into())
    })?;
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
        comment_files,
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
#[allow(clippy::too_many_arguments)]
pub async fn copy_attachments_from_jira(
    pool: &PgPool,
    target: &AttachmentTarget<'_>,
    requested: &[RequestedFile],
    comment_files: &CommentFiles,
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
            comment_files,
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
    pub comment_files: &'a CommentFiles,
    pub max_bytes: usize,
}

/// Downloads and stores the requested files that are not on the issue yet, then
/// links the placeholders in its description and imported comments.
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
    let copies: Vec<(String, String)> = sqlx::query_as(
        "SELECT external_id, filename FROM attachments
         WHERE issue_id = $1 AND external_id IS NOT NULL",
    )
    .bind(issue_id)
    .fetch_all(pool)
    .await?;
    let restriction = Restriction::new(job.listed, &copies, job.comment_files);
    let mut known: HashSet<String> = copies.into_iter().map(|(id, _)| id).collect();
    let too_large = format!("File is larger than {} MiB", max_bytes / (1024 * 1024));
    let (mut imported, mut skipped) = (0, 0);
    let mut failed = Vec::new();
    let mut left_out = Vec::new();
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
        if restriction.leaves_out(&attachment.filename) {
            left_out.push(attachment.filename.clone());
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
    relink_placeholders(pool, job.workspace_id, issue_id, job.listed).await?;
    Ok(ImportAttachmentsResponse {
        imported,
        skipped,
        failed,
        left_out,
    })
}

/// Which files of an issue may be embedded in a restricted comment and so are not
/// copied: the one rule for copying files and for removing copies. A name used
/// only there leaves out every file with that name. A name a public comment or
/// the description uses as well leaves out files only when several files of the
/// issue share it: the name cannot tell them apart, and one of them may be the
/// one the restricted comment embeds. A file counts under its listed name and
/// under the original name Jira's text uses for it. The files of the issue that
/// can share a name are those Jira lists and the copies it no longer does.
///
/// A restricted comment names its file by text that people can change in Jira.
/// A name that matches none of the files Jira lists therefore counts like a file
/// without a name: nobody knows which file it is, so any file might be it. The
/// names of an id that is listed with different data match nothing: they do not
/// say which file they belong to.
///
/// Not covered: when that text was changed to the exact name of another file of
/// the issue, it names that other file and the embedded one is copied. The text
/// is all Jira gives.
struct Restriction<'a> {
    comment_files: &'a CommentFiles,
    /// The names that more than one file of the issue has.
    shared: HashSet<String>,
    /// A restricted comment embeds a file that nobody can tell.
    unknown: bool,
}

impl<'a> Restriction<'a> {
    /// `copies` are the issue's copied files as (Jira id, stored name).
    fn new(
        listed: &[SourceAttachment],
        copies: &[(String, String)],
        comment_files: &'a CommentFiles,
    ) -> Self {
        let listed_ids: HashSet<&str> = listed.iter().map(|file| file.id.as_str()).collect();
        let unlisted = copies
            .iter()
            .filter(|(id, _)| !listed_ids.contains(id.as_str()))
            .map(|(_, filename)| filename);
        let (mut seen, mut shared) = (HashSet::new(), HashSet::new());
        for filename in listed.iter().map(|file| &file.filename).chain(unlisted) {
            let original = original_filename(filename);
            let renamed = (original != *filename).then(|| filename.clone());
            for name in std::iter::once(original).chain(renamed) {
                if !seen.insert(name.clone()) {
                    shared.insert(name);
                }
            }
        }
        let known: HashSet<String> = listed
            .iter()
            .filter(|file| !file.id.starts_with(REPEATED_ID_PREFIX))
            .flat_map(|file| [file.filename.clone(), original_filename(&file.filename)])
            .collect();
        let unknown = comment_files.restricted_unnamed
            || comment_files
                .restricted
                .iter()
                .chain(&comment_files.also_public)
                .any(|name| !known.contains(name));
        Self {
            comment_files,
            shared,
            unknown,
        }
    }

    fn leaves_out(&self, filename: &str) -> bool {
        let original = original_filename(filename);
        let named = |name: &&String| **name == filename || **name == original;
        let shared = |name: &String| self.shared.contains(name);
        if self
            .comment_files
            .restricted
            .iter()
            .any(|name| named(&name))
        {
            return true;
        }
        if self.unknown {
            // A restricted comment embeds a file nobody can name, so any file might
            // be that one. Only a file whose name is used publicly, and by it alone,
            // is known to be shown there.
            return !self
                .comment_files
                .public
                .iter()
                .filter(named)
                .any(|name| !shared(name));
        }
        self.comment_files
            .also_public
            .iter()
            .filter(named)
            .any(shared)
    }
}

/// Removes the issue's copied files that `Restriction` leaves out now, names
/// them in `counts.removed_files` and returns the storage keys of their objects,
/// to be deleted once the transaction is committed. Files uploaded in Kanbrix
/// (no `external_id`) are never touched. A copy whose id is not on Jira's list is
/// judged by its stored name.
///
/// `listed` is Jira's list of the issue's files. Without it no name is known to
/// belong to one file only, so when a restricted comment embeds a file every
/// copy goes; a later run copies the public ones again.
///
/// The caller holds the lock of `lock_active_issue`, so no file is copied to
/// the issue meanwhile.
pub(crate) async fn revoke_restricted_copies(
    tx: &mut Transaction<'_, Postgres>,
    issue_id: Uuid,
    listed: Option<&[SourceAttachment]>,
    counts: &mut CommentCounts,
) -> Result<Vec<String>, AppError> {
    let comment_files = CommentFiles {
        restricted: counts.restricted_files.clone(),
        also_public: counts.restricted_files_also_public.clone(),
        restricted_unnamed: counts.restricted_unnamed,
        public: match listed {
            Some(_) => counts.public_files.clone(),
            None => Vec::new(),
        },
    };
    let listed = listed.unwrap_or_default();
    let rows: Vec<(Uuid, String, String)> = sqlx::query_as(
        "SELECT id, external_id, filename FROM attachments
         WHERE issue_id = $1 AND external_id IS NOT NULL",
    )
    .bind(issue_id)
    .fetch_all(&mut **tx)
    .await?;
    let (ids, copies): (Vec<Uuid>, Vec<(String, String)>) = rows
        .into_iter()
        .map(|(id, external_id, filename)| (id, (external_id, filename)))
        .unzip();
    let restriction = Restriction::new(listed, &copies, &comment_files);
    let restricted: Vec<Uuid> = ids
        .into_iter()
        .zip(&copies)
        .filter(|(_, (external_id, filename))| {
            // Jira's name of the file, when it still lists it.
            let name = listed
                .iter()
                .find(|file| file.id == *external_id)
                .map_or(filename, |file| &file.filename);
            restriction.leaves_out(name)
        })
        .map(|(id, _)| id)
        .collect();
    let removed: Vec<(String, String)> = sqlx::query_as(
        "DELETE FROM attachments WHERE issue_id = $1 AND id = ANY($2)
         RETURNING filename, storage_key",
    )
    .bind(issue_id)
    .bind(&restricted)
    .fetch_all(&mut **tx)
    .await?;
    let (mut names, keys): (Vec<String>, Vec<String>) = removed.into_iter().unzip();
    names.sort();
    counts.removed_files = names;
    Ok(keys)
}

/// Commits the transaction that removed copies and then deletes their stored
/// objects. Both run in a task of their own: a request that is dropped, because
/// the client disconnects, must not leave objects behind. Nothing is deleted
/// when the commit fails.
pub(crate) async fn commit_and_delete_copies(
    tx: Transaction<'static, Postgres>,
    keys: Vec<String>,
) -> Result<(), AppError> {
    tokio::spawn(async move {
        tx.commit().await?;
        delete_stored_copies(&keys).await;
        Ok::<_, AppError>(())
    })
    .await
    .map_err(|error| AppError::Internal(format!("Storing the comments failed: {error}")))?
}

/// Access ended with the rows, so a failure is only logged.
async fn delete_stored_copies(keys: &[String]) {
    if keys.is_empty() {
        return;
    }
    let store = match storage::from_env() {
        Ok(store) => store,
        Err(error) => {
            tracing::warn!("Removed Jira attachments stay in storage {keys:?}: {error}");
            return;
        }
    };
    for key in keys {
        if let Err(error) = store.delete(key).await {
            tracing::warn!("Removed Jira attachment stays in storage {key}: {error}");
        }
    }
}

/// The name a file is stored under: only the last path component, like an upload,
/// with control characters replaced and at most the 255 characters the
/// `attachments.filename` column holds. Placeholders are still matched by the
/// name Jira lists.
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

/// Rewrites the description and imported comments of the issue so placeholders of
/// attachments that exist on the issue become links. `attachments` is the issue's
/// list in the order Jira gave it.
async fn relink_placeholders(
    pool: &PgPool,
    workspace_id: Uuid,
    issue_id: Uuid,
    attachments: &[SourceAttachment],
) -> Result<(), AppError> {
    let ids: Vec<&str> = attachments.iter().map(|a| a.id.as_str()).collect();
    let rows: Vec<(String, Uuid, String)> = sqlx::query_as(
        "SELECT external_id, id, content_type FROM attachments
         WHERE issue_id = $1 AND external_id = ANY($2)",
    )
    .bind(issue_id)
    .bind(&ids)
    .fetch_all(pool)
    .await?;
    let stored: HashMap<&str, (Uuid, &str)> = rows
        .iter()
        .map(|(external, id, content_type)| (external.as_str(), (*id, content_type.as_str())))
        .collect();
    if stored.is_empty() {
        return Ok(());
    }
    let files: Vec<ListedFile> = attachments
        .iter()
        .map(|a| ListedFile {
            filename: a.filename.clone(),
            stored: stored
                .get(a.id.as_str())
                .map(|(id, content_type)| StoredFile {
                    url: format!("/api/v1/issues/{issue_id}/attachments/{id}?inline=true"),
                    content_type: (*content_type).to_owned(),
                }),
        })
        .collect();

    let mut tx = pool.begin().await?;
    lock_active_issue(&mut tx, workspace_id, issue_id).await?;
    let description: Option<String> =
        sqlx::query_scalar("SELECT description FROM issues WHERE id = $1")
            .bind(issue_id)
            .fetch_optional(&mut *tx)
            .await?
            .flatten();
    let comments: Vec<(Uuid, String)> = sqlx::query_as(
        "SELECT id, body FROM comments
         WHERE issue_id = $1 AND external_id IS NOT NULL
         ORDER BY created_at, id FOR NO KEY UPDATE",
    )
    .bind(issue_id)
    .fetch_all(&mut *tx)
    .await?;
    // Description first, then the comments oldest first: the order Jira shows them.
    let original: Vec<String> = description
        .iter()
        .cloned()
        .chain(comments.iter().map(|(_, body)| body.clone()))
        .collect();
    let mut linked = original.clone();
    link_placeholders(&mut linked, &files);
    let mut rows = linked.iter().zip(&original);
    if description.is_some() {
        let (new, old) = rows.next().expect("description row");
        if new != old {
            sqlx::query("UPDATE issues SET description = $2 WHERE id = $1")
                .bind(issue_id)
                .bind(new)
                .execute(&mut *tx)
                .await?;
        }
    }
    for ((id, _), (new, old)) in comments.iter().zip(rows) {
        if new != old {
            sqlx::query("UPDATE comments SET body = $2 WHERE id = $1")
                .bind(id)
                .bind(new)
                .execute(&mut *tx)
                .await?;
        }
    }
    tx.commit().await?;
    Ok(())
}

/// Where a copied attachment can be read and how to show it.
pub(crate) struct StoredFile {
    pub url: String,
    pub content_type: String,
}

/// One file the Jira issue lists, in Jira's order, and its copy if there is one.
pub(crate) struct ListedFile {
    pub filename: String,
    pub stored: Option<StoredFile>,
}

/// Replaces the "[Attachment in Jira: name]" placeholders with the stored media.
///
/// `bodies` are the description and then the imported comments, in reading order.
/// `files` is every attachment Jira lists, in Jira's order, whether or not it was
/// copied.
///
/// A filename with a single file links every placeholder of that name, in all
/// bodies: Jira often shows the same file in the description and again in a
/// comment. When several files share a name, the n-th placeholder of that name
/// in reading order belongs to the n-th file of that name. A file that was not
/// copied leaves its placeholder as text for a later run. Links made by an
/// earlier run count as used slots, so the placeholders never shift, and a file
/// already linked somewhere is not linked again. Placeholders beyond the number
/// of files stay as text. Images and videos are embedded; other types become a
/// link.
///
/// A file that Jira renamed because its name was taken counts under its original
/// name; a placeholder with the new name is unique and links that file directly.
///
/// Such an exact-name placeholder belongs to its own file and is linked first. A
/// renamed file that has one in the text, or a link made for it earlier, is
/// claimed by it: it takes no slot of the shared original name, whether or not
/// the file was copied, so the order in which the files arrive does not change
/// where any of them ends up.
pub(crate) fn link_placeholders(bodies: &mut [String], files: &[ListedFile]) {
    let names: Vec<String> = files
        .iter()
        .map(|file| original_filename(&file.filename))
        .collect();
    let claimed: Vec<bool> = files
        .iter()
        .zip(&names)
        .map(|(file, name)| {
            file.filename != *name
                && bodies.iter().any(|body| {
                    body.contains(&jira_adf::attachment_placeholder(&file.filename))
                        || file
                            .stored
                            .as_ref()
                            .is_some_and(|stored| body.contains(&stored.url))
                })
        })
        .collect();
    for (file, name) in files.iter().zip(&names) {
        if file.filename != *name {
            link_everywhere(bodies, &file.filename, file);
        }
    }
    let mut done: HashSet<&str> = HashSet::new();
    for name in &names {
        if !done.insert(name) {
            continue;
        }
        let group: Vec<usize> = (0..files.len()).filter(|&i| names[i] == *name).collect();
        match group.as_slice() {
            [only] => link_everywhere(bodies, name, &files[*only]),
            _ => {
                let takers: Vec<&ListedFile> = group
                    .iter()
                    .filter(|&&i| !claimed[i])
                    .map(|&i| &files[i])
                    .collect();
                link_shared_name(bodies, &jira_adf::attachment_placeholder(name), &takers);
            }
        }
    }
}

/// Links every placeholder with this name to the file, if it was copied.
fn link_everywhere(bodies: &mut [String], name: &str, file: &ListedFile) {
    if let Some(stored) = &file.stored {
        let placeholder = jira_adf::attachment_placeholder(name);
        let element = media_element(&file.filename, stored);
        for body in bodies.iter_mut() {
            *body = body.replace(&placeholder, &element);
        }
    }
}

/// The name a file had when it was added. When an issue already has a file of that
/// name, Jira stores the new one as `name (uuid).ext`, while the text that embeds it
/// keeps `name.ext`.
pub(crate) fn original_filename(filename: &str) -> String {
    let (stem, extension) = match filename.rfind('.') {
        Some(dot) if !filename[dot..].contains(')') => filename.split_at(dot),
        _ => (filename, ""),
    };
    let original = stem
        .strip_suffix(')')
        .and_then(|rest| rest.rsplit_once(" ("))
        .filter(|(name, id)| !name.is_empty() && id.len() == 36 && Uuid::try_parse(id).is_ok());
    match original {
        Some((name, _)) => format!("{name}{extension}"),
        None => filename.to_owned(),
    }
}

/// Gives the n-th placeholder of a filename several files share to the n-th file.
fn link_shared_name(bodies: &mut [String], placeholder: &str, same: &[&ListedFile]) {
    // Every placeholder and every link already made for one of the files, as
    // (body, offset, is a placeholder), in reading order.
    let urls: Vec<&str> = same
        .iter()
        .filter_map(|file| file.stored.as_ref().map(|stored| stored.url.as_str()))
        .collect();
    let mut slots: Vec<(usize, usize, bool)> = Vec::new();
    for (index, body) in bodies.iter().enumerate() {
        slots.extend(
            body.match_indices(placeholder)
                .map(|(at, _)| (index, at, true)),
        );
        for url in &urls {
            slots.extend(body.match_indices(url).map(|(at, _)| (index, at, false)));
        }
    }
    slots.sort_unstable();
    let mut edits: Vec<(usize, usize, String)> = Vec::new();
    for (position, (index, at, is_placeholder)) in slots.into_iter().enumerate() {
        let Some(file) = same.get(position) else {
            break;
        };
        let Some(stored) = file.stored.as_ref().filter(|_| is_placeholder) else {
            continue;
        };
        if bodies.iter().any(|body| body.contains(&stored.url)) {
            continue;
        }
        edits.push((index, at, media_element(&file.filename, stored)));
    }
    // Later offsets first, so earlier ones stay valid.
    for (index, at, element) in edits.into_iter().rev() {
        bodies[index].replace_range(at..at + placeholder.len(), &element);
    }
}

fn media_element(filename: &str, stored: &StoredFile) -> String {
    let url = &stored.url;
    let name = jira_adf::escape_html(filename);
    let kind = stored.content_type.to_ascii_lowercase();
    if is_active_content(&kind) {
        // Served as a download, never inline, so it cannot be an image.
        format!("<a href=\"{url}\">{name}</a>")
    } else if kind.starts_with("video/") {
        format!("<video controls src=\"{url}\"></video>")
    } else if kind.starts_with("image/") {
        format!("<img src=\"{url}\" alt=\"{name}\">")
    } else {
        format!("<a href=\"{url}\">{name}</a>")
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

    fn link(name: &str, url: &str, content_type: &str) -> ListedFile {
        ListedFile {
            filename: name.into(),
            stored: Some(StoredFile {
                url: url.into(),
                content_type: content_type.into(),
            }),
        }
    }

    /// A file Jira lists that was not copied.
    fn missing(name: &str) -> ListedFile {
        ListedFile {
            filename: name.into(),
            stored: None,
        }
    }

    fn link_one(html: &str, files: &[ListedFile]) -> String {
        let mut bodies = [html.to_owned()];
        link_placeholders(&mut bodies, files);
        let [body] = bodies;
        body
    }

    #[test]
    fn link_placeholders_embeds_images_videos_and_links() {
        let html = format!(
            "<p>{}</p><p>{}</p><p>{}</p><p>{}</p>",
            jira_adf::attachment_placeholder("a.png"),
            jira_adf::attachment_placeholder("clip.mp4"),
            jira_adf::attachment_placeholder("spec.pdf"),
            jira_adf::attachment_placeholder("gone.png"),
        );
        let out = link_one(
            &html,
            &[
                link("a.png", "/u/1?inline=true", "image/png"),
                link("clip.mp4", "/u/2?inline=true", "video/mp4"),
                link("spec.pdf", "/u/3?inline=true", "application/pdf"),
            ],
        );
        assert_eq!(
            out,
            format!(
                "<p><img src=\"/u/1?inline=true\" alt=\"a.png\"></p>\
                 <p><video controls src=\"/u/2?inline=true\"></video></p>\
                 <p><a href=\"/u/3?inline=true\">spec.pdf</a></p>\
                 <p>{}</p>",
                jira_adf::attachment_placeholder("gone.png")
            )
        );
    }

    #[test]
    fn link_placeholders_replaces_in_order_for_duplicate_filenames() {
        let ph = jira_adf::attachment_placeholder("shot.png");
        let html = format!("<p>{ph}</p><p>{ph}</p><p>{ph}</p>");
        let out = link_one(
            &html,
            &[
                link("shot.png", "/u/1", "image/png"),
                link("shot.png", "/u/2", "image/png"),
            ],
        );
        assert_eq!(
            out,
            format!(
                "<p><img src=\"/u/1\" alt=\"shot.png\"></p>\
                 <p><img src=\"/u/2\" alt=\"shot.png\"></p><p>{ph}</p>"
            )
        );
    }

    #[test]
    fn link_placeholders_handles_filenames_with_special_characters() {
        let name = "Q&A <draft> \"v2\" $1.png";
        let html = format!("<p>{}</p>", jira_adf::attachment_placeholder(name));
        let out = link_one(&html, &[link(name, "/u/1", "image/png")]);
        assert_eq!(
            out,
            "<p><img src=\"/u/1\" alt=\"Q&amp;A &lt;draft&gt; &quot;v2&quot; $1.png\"></p>"
        );
        let out = link_one(&html, &[link(name, "/u/1", "application/zip")]);
        assert_eq!(
            out,
            "<p><a href=\"/u/1\">Q&amp;A &lt;draft&gt; &quot;v2&quot; $1.png</a></p>"
        );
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

    const RENAMED: &str = "clip 1 (6d48d3a4-96aa-455b-a9e4-7a4fa2f8326c).mp4";

    #[test]
    fn a_file_jira_renamed_is_linked_by_its_original_name() {
        // Jira adds a UUID when the name is taken, but the text keeps the original name.
        let original = jira_adf::attachment_placeholder("clip 1.mp4");
        let full = jira_adf::attachment_placeholder(RENAMED);
        let video = "<video controls src=\"/u/1\"></video>";
        let files = [link(RENAMED, "/u/1", "video/mp4")];
        assert_eq!(link_one(&original, &files), video);
        assert_eq!(link_one(&full, &files), video);
    }

    #[test]
    fn a_renamed_file_shares_the_name_with_the_file_it_collided_with() {
        let ph = jira_adf::attachment_placeholder("clip 1.mp4");
        let out = link_one(
            &format!("{ph}{ph}"),
            &[
                link("clip 1.mp4", "/u/1", "video/mp4"),
                link(RENAMED, "/u/2", "video/mp4"),
            ],
        );
        assert_eq!(
            out,
            "<video controls src=\"/u/1\"></video><video controls src=\"/u/2\"></video>"
        );
    }

    #[test]
    fn exact_name_placeholders_take_no_slot_of_the_shared_name() {
        let original = jira_adf::attachment_placeholder("clip 1.mp4");
        let exact = jira_adf::attachment_placeholder(RENAMED);
        let a = |stored: bool| {
            if stored {
                link("clip 1.mp4", "/u/1", "video/mp4")
            } else {
                missing("clip 1.mp4")
            }
        };
        let b = |stored: bool| {
            if stored {
                link(RENAMED, "/u/2", "video/mp4")
            } else {
                missing(RENAMED)
            }
        };
        let video = |n: u8| format!("<video controls src=\"/u/{n}\"></video>");
        for exact_first in [true, false] {
            let text = if exact_first {
                format!("{exact}{original}")
            } else {
                format!("{original}{exact}")
            };
            let want = if exact_first {
                format!("{}{}", video(2), video(1))
            } else {
                format!("{}{}", video(1), video(2))
            };
            // Both succeed at once, either succeeds first, or the other fails
            // every time before it finally arrives: the result is the same.
            assert_eq!(link_one(&text, &[a(true), b(true)]), want);
            let mut bodies = [text.clone()];
            link_placeholders(&mut bodies, &[a(false), b(true)]);
            link_placeholders(&mut bodies, &[a(true), b(true)]);
            assert_eq!(bodies[0], want, "A arrives second");
            let mut bodies = [text.clone()];
            link_placeholders(&mut bodies, &[a(true), b(false)]);
            link_placeholders(&mut bodies, &[a(true), b(true)]);
            assert_eq!(bodies[0], want, "B arrives second");
        }
    }

    #[test]
    fn an_svg_or_other_active_content_becomes_a_link_not_an_image() {
        let file = |content_type: &str| StoredFile {
            url: "/u/1?inline=true".into(),
            content_type: content_type.into(),
        };
        for kind in [
            "image/svg+xml",
            "IMAGE/SVG+XML; charset=utf-8",
            "text/html",
            "application/xml",
        ] {
            assert_eq!(
                media_element("d<1>.svg", &file(kind)),
                "<a href=\"/u/1?inline=true\">d&lt;1&gt;.svg</a>",
                "{kind}"
            );
        }
        assert!(media_element("a.png", &file("image/png")).starts_with("<img "));
    }

    #[test]
    fn restricted_names_leave_out_files_by_listed_and_original_name() {
        let file = |name: &str| source(name);
        let listed = [
            file("plan.pdf"),
            file(RENAMED_PDF),
            file("solo.png"),
            file("dup.png"),
            file("dup.png"),
        ];
        let files = |restricted: &[&str], also_public: &[&str]| CommentFiles {
            restricted: restricted.iter().map(|n| n.to_string()).collect(),
            also_public: also_public.iter().map(|n| n.to_string()).collect(),
            ..CommentFiles::default()
        };
        let out = |cf: &CommentFiles| -> Vec<bool> {
            listed
                .iter()
                .map(|f| in_restricted_comment(f, &listed, cf))
                .collect()
        };
        // Restricted only: every file of that original name, renamed ones too.
        assert_eq!(
            out(&files(&["plan.pdf"], &[])),
            [true, true, false, false, false]
        );
        // The renamed file's own name leaves out that file alone.
        assert_eq!(
            out(&files(&[RENAMED_PDF], &[])),
            [false, true, false, false, false]
        );
        // Also public: a unique name is copied, a shared one is left out entirely.
        assert_eq!(
            out(&files(&[], &["solo.png", "dup.png"])),
            [false, false, false, true, true]
        );
        assert_eq!(out(&files(&[], &[])), [false; 5]);
    }

    const RENAMED_PDF: &str = "plan (6d48d3a4-96aa-455b-a9e4-7a4fa2f8326c).pdf";

    /// Which of `plan.pdf`, its renamed copy, `solo.png` and `other.png` are left out.
    fn left_out(restricted: &[&str], also_public: &[&str], public: &[&str]) -> [bool; 4] {
        let listed = [
            source("plan.pdf"),
            source(RENAMED_PDF),
            source("solo.png"),
            source("other.png"),
        ];
        let names = |names: &[&str]| names.iter().map(|n| n.to_string()).collect();
        let comment_files = CommentFiles {
            restricted: names(restricted),
            also_public: names(also_public),
            restricted_unnamed: false,
            public: names(public),
        };
        let out: Vec<bool> = listed
            .iter()
            .map(|f| in_restricted_comment(f, &listed, &comment_files))
            .collect();
        out.try_into().unwrap()
    }

    #[test]
    fn a_restricted_name_that_matches_no_file_counts_like_an_unnamed_file() {
        // Nobody knows which file "Quarterly numbers" is, so any file might be it.
        assert_eq!(
            left_out(&["Quarterly numbers"], &[], &[]),
            [true, true, true, true]
        );
        // The same when a public comment uses that text as well.
        assert_eq!(
            left_out(&[], &["Quarterly numbers"], &["Quarterly numbers"]),
            [true, true, true, true]
        );
    }

    #[test]
    fn with_a_restricted_name_that_matches_no_file_only_files_known_to_be_public_are_copied() {
        assert_eq!(
            left_out(&["Quarterly numbers"], &[], &["solo.png"]),
            [true, true, false, true]
        );
        // A public name that matches no file makes no file public.
        assert_eq!(
            left_out(
                &["Quarterly numbers"],
                &[],
                &["ghost.png", "Quarterly numbers"]
            ),
            [true, true, true, true]
        );
        // A public name that two files share cannot tell them apart.
        assert_eq!(
            left_out(&["Quarterly numbers"], &[], &["plan.pdf"]),
            [true, true, true, true]
        );
        // An older page sends no public names: nothing can be shown to be public.
        assert_eq!(
            left_out(&["Quarterly numbers"], &[], &[]),
            [true, true, true, true]
        );
    }

    #[test]
    fn a_restricted_name_that_matches_a_file_does_not_change_the_other_files() {
        // The listed name, the original name of a renamed file, and the name of
        // another listed file are all names of the issue.
        assert_eq!(
            left_out(&["solo.png"], &[], &[]),
            [false, false, true, false]
        );
        assert_eq!(
            left_out(&["other.png"], &[], &[]),
            [false, false, false, true]
        );
        assert_eq!(
            left_out(&["plan.pdf"], &[], &[]),
            [true, true, false, false]
        );
        assert_eq!(
            left_out(&[RENAMED_PDF], &[], &[]),
            [false, true, false, false]
        );
        assert_eq!(left_out(&[], &["other.png"], &["other.png"]), [false; 4]);
    }

    #[test]
    fn a_name_that_matches_a_file_only_through_its_original_name_is_named() {
        let listed = [source(RENAMED_PDF), source("other.png")];
        let comment_files = CommentFiles {
            restricted: vec!["plan.pdf".into()],
            ..CommentFiles::default()
        };
        assert!(in_restricted_comment(&listed[0], &listed, &comment_files));
        assert!(!in_restricted_comment(&listed[1], &listed, &comment_files));
    }

    #[test]
    fn a_name_of_an_id_listed_with_different_data_names_no_file() {
        for names in [["other.png", "private.png"], ["private.png", "other.png"]] {
            let listed = jira_attachments(&serde_json::json!({"attachment": [
                {"id": "1", "filename": names[0]},
                {"id": "1", "filename": names[1]},
                {"id": "2", "filename": "public.png"},
                {"id": "3", "filename": "unknown.png"}
            ]}));
            let comment_files = CommentFiles {
                restricted: vec!["private.png".into()],
                public: vec!["public.png".into()],
                ..CommentFiles::default()
            };
            let out: Vec<bool> = listed[2..]
                .iter()
                .map(|file| in_restricted_comment(file, &listed, &comment_files))
                .collect();
            assert_eq!(out, [false, true], "{names:?}");
        }
    }

    /// Whether a file of an issue without copies is left out.
    fn in_restricted_comment(
        file: &SourceAttachment,
        listed: &[SourceAttachment],
        comment_files: &CommentFiles,
    ) -> bool {
        Restriction::new(listed, &[], comment_files).leaves_out(&file.filename)
    }

    fn source(name: &str) -> SourceAttachment {
        SourceAttachment {
            id: name.into(),
            filename: name.into(),
            size: 1,
            mime_type: None,
        }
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

    #[test]
    fn only_a_uuid_in_brackets_counts_as_a_jira_rename() {
        assert_eq!(original_filename(RENAMED), "clip 1.mp4");
        assert_eq!(
            original_filename("notes (6D48D3A4-96AA-455B-A9E4-7A4FA2F8326C)"),
            "notes"
        );
        for name in [
            "clip (1).mp4",
            "clip (6d48d3a4).mp4",
            "clip(6d48d3a4-96aa-455b-a9e4-7a4fa2f8326c).mp4",
            " (6d48d3a4-96aa-455b-a9e4-7a4fa2f8326c).mp4",
            "é (6d48d3a496aa455ba9e47a4fa2f8326c).mp4",
            "plain.png",
            "",
        ] {
            assert_eq!(original_filename(name), name);
        }
    }

    #[test]
    fn link_placeholders_uses_one_cursor_across_description_and_comments() {
        let ph = jira_adf::attachment_placeholder("shot.png");
        let mut bodies = [
            format!("<p>{ph}</p>"),
            format!("<p>{ph}</p><p>{ph}</p>"),
            "<p>none</p>".to_owned(),
        ];
        link_placeholders(
            &mut bodies,
            &[
                link("shot.png", "/u/1", "image/png"),
                link("shot.png", "/u/2", "image/png"),
            ],
        );
        assert_eq!(bodies[0], "<p><img src=\"/u/1\" alt=\"shot.png\"></p>");
        assert_eq!(
            bodies[1],
            format!("<p><img src=\"/u/2\" alt=\"shot.png\"></p><p>{ph}</p>")
        );
        assert_eq!(bodies[2], "<p>none</p>");
    }

    #[test]
    fn link_placeholders_links_a_unique_filename_everywhere() {
        let ph = jira_adf::attachment_placeholder("a.png");
        let mut bodies = [format!("<p>{ph}</p>"), format!("<p>{ph}</p><p>{ph}</p>")];
        link_placeholders(&mut bodies, &[link("a.png", "/u/1", "image/png")]);
        let img = "<p><img src=\"/u/1\" alt=\"a.png\"></p>";
        assert_eq!(bodies[0], img);
        assert_eq!(bodies[1], format!("{img}{img}"));
    }

    #[test]
    fn a_missing_file_keeps_its_placeholder_and_later_ones_keep_their_place() {
        let ph = jira_adf::attachment_placeholder("shot.png");
        let mut bodies = [format!("<p>{ph}</p><p>{ph}</p>")];
        link_placeholders(
            &mut bodies,
            &[missing("shot.png"), link("shot.png", "/u/2", "image/png")],
        );
        assert_eq!(
            bodies[0],
            format!("<p>{ph}</p><p><img src=\"/u/2\" alt=\"shot.png\"></p>")
        );
        // The later run: the first file is there now and takes the first slot,
        // the second file's link counts as its used slot.
        link_placeholders(
            &mut bodies,
            &[
                link("shot.png", "/u/1", "image/png"),
                link("shot.png", "/u/2", "image/png"),
            ],
        );
        assert_eq!(
            bodies[0],
            "<p><img src=\"/u/1\" alt=\"shot.png\"></p>\
             <p><img src=\"/u/2\" alt=\"shot.png\"></p>"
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
    fn links_made_as_video_or_file_links_also_count_as_used_slots() {
        let ph = jira_adf::attachment_placeholder("clip.mp4");
        let mut bodies = [
            "<p><video controls src=\"/u/1\"></video></p>".to_owned(),
            format!("<p>{ph}</p>"),
        ];
        link_placeholders(
            &mut bodies,
            &[
                link("clip.mp4", "/u/1", "video/mp4"),
                link("clip.mp4", "/u/2", "video/mp4"),
            ],
        );
        assert_eq!(bodies[0], "<p><video controls src=\"/u/1\"></video></p>");
        assert_eq!(bodies[1], "<p><video controls src=\"/u/2\"></video></p>");
    }

    #[test]
    fn placeholders_beyond_the_number_of_same_named_files_stay_text() {
        let ph = jira_adf::attachment_placeholder("shot.png");
        let mut bodies = [format!("<p>{ph}</p><p>{ph}</p><p>{ph}</p>")];
        link_placeholders(
            &mut bodies,
            &[
                link("shot.png", "/u/1", "image/png"),
                link("shot.png", "/u/2", "image/png"),
            ],
        );
        assert_eq!(
            bodies[0],
            format!(
                "<p><img src=\"/u/1\" alt=\"shot.png\"></p>\
                 <p><img src=\"/u/2\" alt=\"shot.png\"></p><p>{ph}</p>"
            )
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
    fn a_file_linked_out_of_order_by_an_earlier_version_is_not_linked_again() {
        // File 2 once took the first placeholder. Its link counts as slot 1 and
        // stays; file 2 is not handed the second slot as well, and no guess is
        // made for file 1.
        let ph = jira_adf::attachment_placeholder("shot.png");
        let before = format!("<img src=\"/u/2\" alt=\"shot.png\"><p>{ph}</p>");
        let mut bodies = [before.clone()];
        link_placeholders(
            &mut bodies,
            &[
                link("shot.png", "/u/1", "image/png"),
                link("shot.png", "/u/2", "image/png"),
            ],
        );
        assert_eq!(bodies[0], before);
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
