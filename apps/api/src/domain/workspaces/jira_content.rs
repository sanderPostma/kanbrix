//! Shared helpers for reading issue content (comments, ...) from Jira Cloud.

use crate::common::auth::{verify_workspace_membership, AuthenticatedUser};
use crate::common::error::AppError;
use crate::common::state::AppState;
use crate::domain::workspaces::import_people::{
    self, jira_person, originally_line, MemberIndex, SourcePerson,
};
use crate::domain::workspaces::jira_adf;
use crate::domain::workspaces::jira_attachments::{
    commit_and_delete_copies, fetch_issue_attachments, revoke_restricted_copies,
};
use crate::domain::workspaces::sync::{approved_jira_url, jira_base, pinned_jira_client};
use axum::{
    extract::{Path, State},
    Json,
};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sqlx::{PgPool, Postgres, Transaction};
use std::collections::{BTreeSet, HashMap};
use uuid::Uuid;

/// Limits of one issue's comment read. Production uses [`ReadLimits::default`];
/// tests pass smaller ones.
#[derive(Clone, Debug)]
pub struct ReadLimits {
    /// Page size asked for first (Jira's maximum).
    pub page_size: usize,
    /// Largest accepted response body of one page, in bytes.
    pub page_bytes: usize,
    /// Most converted comment text kept for one issue, in bytes.
    pub text_bytes: usize,
    /// Most comments copied from one issue.
    pub max_comments: usize,
    /// Waits for a rate-limited later page.
    pub wait: Waiter,
    /// Seconds to wait when Jira gives no `Retry-After`.
    pub default_wait_secs: u64,
    /// Longest single wait; a longer `Retry-After` goes to the caller.
    pub max_wait_secs: u64,
    /// Most waits for one request.
    pub max_waits: u32,
    /// Most seconds spent waiting in the whole read.
    pub total_wait_secs: u64,
    /// Time each request may take, from sending it to reading the last byte of its answer; `None`:
    /// the client's own limits are all there is.
    pub request_timeout: Option<std::time::Duration>,
}

/// How the read waits when Jira rate limits a later page; tests inject their own
/// so they neither sleep nor depend on the clock.
#[derive(Clone)]
pub struct Waiter(std::sync::Arc<WaitFn>);

type WaitFn = dyn Fn(std::time::Duration) -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send>>
    + Send
    + Sync;

impl Waiter {
    pub fn new<F, Fut>(wait: F) -> Self
    where
        F: Fn(std::time::Duration) -> Fut + Send + Sync + 'static,
        Fut: std::future::Future<Output = ()> + Send + 'static,
    {
        Self(std::sync::Arc::new(move |duration| {
            Box::pin(wait(duration))
        }))
    }

    async fn wait(&self, duration: std::time::Duration) {
        (self.0)(duration).await;
    }
}

impl std::fmt::Debug for Waiter {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Waiter")
    }
}

impl Default for Waiter {
    fn default() -> Self {
        Self::new(tokio::time::sleep)
    }
}

impl Default for ReadLimits {
    fn default() -> Self {
        Self {
            page_size: 100,
            page_bytes: 16 * 1024 * 1024,
            text_bytes: 64 * 1024 * 1024,
            max_comments: 10_000,
            wait: Waiter::default(),
            // A rate-limited page after the first is waited for: this many seconds when Jira
            // gives no `Retry-After`, never longer than the maximum, at most this many waits
            // for one request and this many seconds in all.
            default_wait_secs: 2,
            max_wait_secs: 10,
            max_waits: 3,
            total_wait_secs: 20,
            request_timeout: None,
        }
    }
}

/// Bytes kept in memory for one comment of a thread: converted text, the id, and
/// the author's identifiers. These count towards the text limit, so a thread of
/// many comments with little text cannot grow without bound.
fn retained_bytes(comment: &JiraComment) -> usize {
    comment.id.len()
        + comment.body_html.as_deref().map_or(0, str::len)
        + comment.media.iter().map(String::len).sum::<usize>()
        + comment.author.as_ref().map_or(0, |author| {
            author.account_id.len()
                + author.display_name.len()
                + author.email.as_deref().map_or(0, str::len)
        })
}

/// Credentials for a Jira request: basic auth when an email is set, else bearer.
pub struct JiraAuth<'a> {
    pub email: Option<&'a str>,
    pub token: &'a str,
}

/// Public (not `pub(crate)`) so integration tests can build comments for
/// `upsert_comments`, which cannot be reached through the HTTP route without a
/// real HTTPS Jira.
#[derive(Clone, Debug)]
pub struct JiraComment {
    pub id: String,
    pub author: Option<SourcePerson>,
    pub body_html: Option<String>,
    pub created: DateTime<Utc>,
    pub updated: DateTime<Utc>,
    /// Jira restricts the comment to a role or group (any `visibility` object).
    pub restricted: bool,
    /// Names of the files the comment embeds (media `alt`), also for a restricted
    /// comment whose text is not kept.
    pub media: Vec<String>,
    /// The comment embeds a file that carries no usable name.
    pub media_unnamed: bool,
}

/// Public so integration tests can simulate download failures.
#[derive(Debug)]
pub enum JiraFetchError {
    RateLimited {
        retry_after_secs: Option<u64>,
    },
    Http(u16, String),
    Network(String),
    Timeout,
    TooManyComments(usize),
    CommentTooLarge,
    TextTooLarge,
    Incomplete,
    /// The issue answers under another key than the one it was imported under.
    IssueMoved,
    /// Jira refused the page token that was sent: it is invalid or has expired.
    ExpiredCursor,
    /// An answer larger than Kanbrix reads.
    TooLarge,
}

impl From<JiraFetchError> for AppError {
    fn from(err: JiraFetchError) -> Self {
        match err {
            JiraFetchError::RateLimited { retry_after_secs } => {
                AppError::RateLimited { retry_after_secs }
            }
            JiraFetchError::Http(status, detail) if detail.is_empty() => {
                AppError::BadRequest(format!("Jira request failed (HTTP {status})"))
            }
            JiraFetchError::Http(status, detail) => {
                AppError::BadRequest(format!("Jira request failed (HTTP {status}): {detail}"))
            }
            JiraFetchError::Network(detail) => {
                AppError::BadRequest(format!("Could not reach Jira: {detail}"))
            }
            JiraFetchError::Timeout => {
                AppError::BadRequest("Jira did not respond in time. Try again later.".into())
            }
            JiraFetchError::TooManyComments(limit) => AppError::BadRequest(format!(
                "This issue has more than {limit} comments, which is more than Kanbrix copies; none of its comments were copied"
            )),
            JiraFetchError::CommentTooLarge => AppError::BadRequest(
                "A single comment of this issue is larger than Kanbrix reads in one response; none of its comments were copied".into(),
            ),
            JiraFetchError::TextTooLarge => AppError::BadRequest(
                "The comments of this issue contain more text than Kanbrix copies; none of its comments were copied".into(),
            ),
            JiraFetchError::IssueMoved => AppError::BadRequest(
                "This issue was moved or renamed in Jira after it was imported; fetch the preview and import it again".into(),
            ),
            JiraFetchError::ExpiredCursor => AppError::BadRequest(
                "Jira no longer accepts the saved page position. Start the listing again.".into(),
            ),
            JiraFetchError::TooLarge => {
                AppError::BadRequest("Jira sent a response that is too large to read".into())
            }
            JiraFetchError::Incomplete => AppError::BadRequest(
                "Jira did not return all comments of this issue (it repeated comments or returned fewer than it reported); none of its comments were copied. Run the import again".into(),
            ),
        }
    }
}

/// Adds the login to a request: basic auth when an email is set, else bearer.
fn authorize(builder: reqwest::RequestBuilder, auth: &JiraAuth) -> reqwest::RequestBuilder {
    match auth.email.map(str::trim).filter(|s| !s.is_empty()) {
        Some(mail) => builder.basic_auth(mail, Some(auth.token)),
        None => builder.bearer_auth(auth.token),
    }
}

/// Starts a GET request to Jira with authentication and `Accept: application/json`.
pub(crate) fn jira_get(
    client: &reqwest::Client,
    url: &str,
    auth: &JiraAuth,
) -> reqwest::RequestBuilder {
    jira_get_accepting(client, url, auth, "application/json")
}

/// Like `jira_get`, with a different single `Accept` header.
pub(crate) fn jira_get_accepting(
    client: &reqwest::Client,
    url: &str,
    auth: &JiraAuth,
    accept: &str,
) -> reqwest::RequestBuilder {
    authorize(client.get(url).header("Accept", accept), auth)
}

/// Starts a POST request to Jira with authentication; the caller adds the body
/// (`.json(..)`). Answers are asked for as `application/json`.
pub(crate) fn jira_post(
    client: &reqwest::Client,
    url: &str,
    auth: &JiraAuth,
) -> reqwest::RequestBuilder {
    authorize(client.post(url).header("Accept", "application/json"), auth)
}

#[derive(Deserialize)]
pub struct ImportJiraContentRequest {
    pub base_url: Option<String>,
    pub email: Option<String>,
    pub token: String,
    pub issue_id: Uuid,
    pub issue_key: String,
}

/// What `upsert_comments` did, per distinct Jira comment: rows created, rows
/// updated, restricted comments left out (a copy of one from an earlier run is
/// removed) and comments without any content (not stored). `removed` counts
/// copies deleted because Jira no longer returned them.
#[derive(Debug, Default, PartialEq, Eq, Serialize)]
pub struct CommentCounts {
    pub imported: usize,
    pub updated: usize,
    pub restricted: usize,
    pub empty: usize,
    pub removed: usize,
    /// Names of files embedded in restricted comments and in no public comment
    /// nor in the issue's description: their files are not copied.
    pub restricted_files: Vec<String>,
    /// Names of files embedded in restricted comments that a public comment or
    /// the description uses as well. Files with such a name are left out only
    /// when several files of the issue share it, because a name cannot tell
    /// them apart.
    pub restricted_files_also_public: Vec<String>,
    /// A restricted comment embeds a file without a usable name, so which files
    /// belong to restricted comments is unknown.
    pub restricted_unnamed: bool,
    /// Names the description and public comments use, whenever a restricted
    /// comment embeds a file (otherwise empty): when a name of a restricted
    /// comment matches no file of the issue, these are the files that may still
    /// be copied.
    pub public_files: Vec<String>,
    /// Filenames, sorted, of files copied by an earlier run that were removed
    /// because they may be embedded in a restricted comment.
    pub removed_files: Vec<String>,
}

/// Name used in the "Originally by" line when Jira gives no comment author.
const UNKNOWN_AUTHOR: &str = "Unknown user";

/// The import identity stored on an issue.
pub(crate) struct IssueSource {
    pub external_id: Option<String>,
    pub external_source: Option<String>,
}

/// Loads the import identity of an issue, or 404 when it is not in the workspace
/// or the issue or its project is archived.
pub(crate) async fn load_issue_source(
    pool: &PgPool,
    workspace_id: Uuid,
    issue_id: Uuid,
) -> Result<IssueSource, AppError> {
    let row: Option<(Option<String>, Option<String>)> = sqlx::query_as(
        r#"
        SELECT i.external_id, i.external_source
        FROM issues i
        JOIN projects p ON p.id = i.project_id
        WHERE i.id = $1 AND p.workspace_id = $2
          AND i.archived_at IS NULL AND p.archived_at IS NULL
        "#,
    )
    .bind(issue_id)
    .bind(workspace_id)
    .fetch_optional(pool)
    .await?;
    row.map(|(external_id, external_source)| IssueSource {
        external_id,
        external_source,
    })
    .ok_or_else(|| AppError::NotFound("Issue not found".into()))
}

/// Locks the issue and its project against archiving for the rest of the
/// transaction, and requires that both are still active (404 otherwise). Call it
/// before writing anything that was prepared with network I/O in between.
///
/// Lock order, which every caller must keep: the project first (`FOR SHARE`, so
/// archiving it waits), then the issue (`FOR NO KEY UPDATE`). That is the order
/// of the import, which locks the project and then updates its issues, so the two
/// cannot wait for each other. The issue lock is exclusive on purpose: a share
/// lock that is later raised to an update, as relinking placeholders does, would
/// let two copies of one issue wait for each other. Copies of one issue queue up
/// at the issue lock instead.
pub(crate) async fn lock_active_issue(
    tx: &mut Transaction<'_, Postgres>,
    workspace_id: Uuid,
    issue_id: Uuid,
) -> Result<(), AppError> {
    let not_found = || AppError::NotFound("Issue not found".into());
    // Which project to lock; nothing is locked by this read.
    let project: Uuid = sqlx::query_scalar("SELECT project_id FROM issues WHERE id = $1")
        .bind(issue_id)
        .fetch_optional(&mut **tx)
        .await?
        .ok_or_else(not_found)?;
    let project_found: Option<Uuid> = sqlx::query_scalar(
        "SELECT id FROM projects
         WHERE id = $1 AND workspace_id = $2 AND archived_at IS NULL
         FOR SHARE",
    )
    .bind(project)
    .bind(workspace_id)
    .fetch_optional(&mut **tx)
    .await?;
    project_found.ok_or_else(not_found)?;
    // The issue must still be in that project (it may have moved meanwhile).
    let issue_found: Option<Uuid> = sqlx::query_scalar(
        "SELECT id FROM issues
         WHERE id = $1 AND project_id = $2 AND archived_at IS NULL
         FOR NO KEY UPDATE",
    )
    .bind(issue_id)
    .bind(project)
    .fetch_optional(&mut **tx)
    .await?;
    issue_found.map(|_| ()).ok_or_else(not_found)
}

/// Requires that an issue came from a Jira import of `base` (the normalised base
/// URL stored in the import's `source_id`, `jira:{base}:{project}`) and, when
/// `issue_key` is given, that it is the imported copy of that Jira issue. The
/// source is matched literally, and only a project id may follow the base, so a
/// site on another port or path never matches.
pub(crate) fn ensure_imported_from(
    issue: &IssueSource,
    base: &str,
    issue_key: Option<&str>,
) -> Result<(), AppError> {
    let from_base = issue
        .external_source
        .as_deref()
        .and_then(|source| source.strip_prefix("jira:"))
        .and_then(|rest| rest.strip_prefix(base))
        .and_then(|rest| rest.strip_prefix(':'))
        .is_some_and(|project| !project.is_empty() && !project.contains(':'));
    let same_key = issue_key.is_none_or(|key| issue.external_id.as_deref() == Some(key.trim()));
    if from_base && same_key {
        Ok(())
    } else {
        Err(AppError::BadRequest(
            "This issue was not imported from that Jira issue".into(),
        ))
    }
}

/// The caller must administer the workspace and may manage integrations.
pub(crate) async fn require_integration_admin(
    state: &AppState,
    ws: Uuid,
    user_id: Uuid,
) -> Result<(), AppError> {
    let role = verify_workspace_membership(&state.pool, ws, user_id).await?;
    if !role.can_manage_workspace() {
        return Err(AppError::Forbidden("Administrator access required".into()));
    }
    crate::domain::workspaces::configuration::permit(
        &state.pool,
        ws,
        role.to_str(),
        "manage_integrations",
    )
    .await
}

/// Imports the Jira comments of one issue that was imported earlier.
pub async fn import_comments(
    user: AuthenticatedUser,
    State(state): State<AppState>,
    Path(ws): Path<Uuid>,
    Json(req): Json<ImportJiraContentRequest>,
) -> Result<Json<CommentCounts>, AppError> {
    require_integration_admin(&state, ws, user.id).await?;

    let token = req.token.trim();
    let issue_key = req.issue_key.trim();
    if token.is_empty() || issue_key.is_empty() {
        return Err(AppError::BadRequest(
            "API token and Jira issue key are required".into(),
        ));
    }
    let source = load_issue_source(&state.pool, ws, req.issue_id).await?;

    let allowed_origins: Vec<String> = sqlx::query_scalar(
        "SELECT jira_allowed_origins FROM integration_settings WHERE workspace_id = $1",
    )
    .bind(ws)
    .fetch_optional(&state.pool)
    .await?
    .unwrap_or_default();
    let url = approved_jira_url(req.base_url.as_deref(), &allowed_origins)?;
    let base = jira_base(&url);
    ensure_imported_from(&source, &base, Some(issue_key))?;
    let client = pinned_jira_client(&url).await?;
    let auth = JiraAuth {
        email: req.email.as_deref(),
        token,
    };
    let counts = copy_comments(
        &state.pool,
        ws,
        user.id,
        req.issue_id,
        issue_key,
        &client,
        &base,
        &auth,
        &ReadLimits::default(),
    )
    .await?;
    Ok(Json(counts))
}

/// Reads all comments of a Jira issue and stores them on `issue_id`. Nothing is
/// written unless the whole thread was read.
///
/// Files copied earlier that may now be embedded in a restricted comment are
/// removed in the same transaction. Telling which needs Jira's list of the
/// issue's files; it is only asked for when a restricted comment embeds a file
/// and the issue has a copied one, and when it cannot be read nothing is written.
#[allow(clippy::too_many_arguments)]
pub async fn copy_comments(
    pool: &PgPool,
    ws: Uuid,
    importer: Uuid,
    issue_id: Uuid,
    issue_key: &str,
    client: &reqwest::Client,
    base: &str,
    auth: &JiraAuth<'_>,
    limits: &ReadLimits,
) -> Result<CommentCounts, AppError> {
    let comments = fetch_comments_with_limits(client, base, auth, issue_key, limits).await?;
    let has_copies: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM attachments WHERE issue_id = $1 AND external_id IS NOT NULL)",
    )
    .bind(issue_id)
    .fetch_one(pool)
    .await?;
    // Asked before the transaction: no request to Jira while the issue is locked.
    let listed = if embeds_restricted_file(&comments) && has_copies {
        Some(fetch_issue_attachments(client, base, auth, issue_key).await?)
    } else {
        None
    };
    let members = import_people::workspace_members(pool, ws).await?;
    let index = MemberIndex::new(&members);
    let mut tx = pool.begin().await?;
    lock_active_issue(&mut tx, ws, issue_id).await?;
    let mut counts = upsert_comments(&mut tx, issue_id, importer, &index, &comments).await?;
    let lists = listed.as_deref();
    let revoked =
        revoke_restricted_copies(&mut tx, issue_id, lists.as_slice(), &mut counts).await?;
    commit_and_delete_copies(tx, revoked.keys).await?;
    Ok(counts)
}

/// Whether a restricted comment embeds a file. Only then can a copied file have to go.
pub(crate) fn embeds_restricted_file(comments: &[JiraComment]) -> bool {
    comments
        .iter()
        .any(|comment| comment.restricted && (comment.media_unnamed || !comment.media.is_empty()))
}

/// Folds a second occurrence of a comment id into the first. A restriction wins:
/// the comment becomes restricted, its text and author are dropped, and the
/// names of every restricted occurrence are kept (a later snapshot may embed
/// other files than an earlier one). A public occurrence changes nothing.
fn merge_duplicate(existing: &mut JiraComment, duplicate: &JiraComment) {
    if !duplicate.restricted {
        return;
    }
    if !existing.restricted {
        existing.restricted = true;
        existing.body_html = None;
        existing.author = None;
        existing.media = duplicate.media.clone();
        existing.media_unnamed = duplicate.media_unnamed;
        return;
    }
    for name in &duplicate.media {
        if !existing.media.contains(name) {
            existing.media.push(name.clone());
        }
    }
    existing.media_unnamed |= duplicate.media_unnamed;
}

/// Folds repeated ids into one comment each, in first-seen order. A restricted
/// occurrence wins over a public one and its body is dropped.
fn distinct_comments(comments: &[JiraComment]) -> Vec<JiraComment> {
    let mut out: Vec<JiraComment> = Vec::with_capacity(comments.len());
    let mut index: HashMap<&str, usize> = HashMap::new();
    for comment in comments {
        match index.get(comment.id.as_str()) {
            Some(&at) => merge_duplicate(&mut out[at], comment),
            None => {
                index.insert(comment.id.as_str(), out.len());
                let mut first = comment.clone();
                if first.restricted {
                    first.body_html = None;
                    first.author = None;
                }
                out.push(first);
            }
        }
    }
    out
}

/// What the comments say about files, for the file copy that follows.
struct FileNames {
    /// Names embedded in restricted comments and used nowhere else.
    only_restricted: Vec<String>,
    /// Names embedded in restricted comments that something public uses as well.
    also_public: Vec<String>,
    /// A restricted comment embeds a file with no usable name.
    unnamed: bool,
    /// Every name used publicly; only when a restricted comment embeds a file.
    public: Vec<String>,
}

/// Names of the files embedded in restricted comments, split into those used
/// nowhere else and those a public comment or the description uses as well (as
/// a placeholder, or as a link an earlier run made to one of this issue's
/// files). Both lists are sorted. External images are no files.
async fn file_names(
    tx: &mut Transaction<'_, Postgres>,
    comments: &[JiraComment],
    description: Option<&str>,
    issue_id: Uuid,
) -> Result<FileNames, AppError> {
    let restricted: BTreeSet<&str> = comments
        .iter()
        .filter(|comment| comment.restricted)
        .flat_map(|comment| comment.media.iter().map(String::as_str))
        .collect();
    let unnamed = comments
        .iter()
        .any(|comment| comment.restricted && comment.media_unnamed);
    // The files that may still be copied are the ones known to be public. The
    // file copy needs that whenever a restricted comment embeds any file, because
    // the name it uses may match none of the issue's files.
    let embeds_a_file = unnamed || !restricted.is_empty();
    let mut public: BTreeSet<String> = comments
        .iter()
        .filter(|comment| !comment.restricted)
        .flat_map(|comment| comment.media.iter().cloned())
        .collect();
    if let Some(html) = description {
        public.extend(placeholder_names(html));
        let linked: Vec<Uuid> = linked_attachment_ids(html, issue_id);
        if !linked.is_empty() {
            let filenames: Vec<String> = sqlx::query_scalar(
                "SELECT filename FROM attachments WHERE issue_id = $1 AND id = ANY($2)",
            )
            .bind(issue_id)
            .bind(&linked)
            .fetch_all(&mut **tx)
            .await?;
            for filename in filenames {
                // Jira's text names a renamed file by its original name.
                public.insert(super::jira_attachments::original_filename(&filename));
                public.insert(filename);
            }
        }
    }
    let (mut only_restricted, mut also_public) = (Vec::new(), Vec::new());
    for name in restricted {
        if public.contains(name) {
            also_public.push(name.to_owned());
        } else {
            only_restricted.push(name.to_owned());
        }
    }
    Ok(FileNames {
        only_restricted,
        also_public,
        unnamed,
        public: if embeds_a_file {
            public.into_iter().collect()
        } else {
            Vec::new()
        },
    })
}

/// The names of the placeholders in a description: `<em>[Attachment in Jira: name]</em>`.
fn placeholder_names(html: &str) -> Vec<String> {
    const OPEN: &str = "<em>[Attachment in Jira: ";
    const CLOSE: &str = "]</em>";
    let mut names = Vec::new();
    let mut rest = html;
    while let Some(at) = rest.find(OPEN) {
        rest = &rest[at + OPEN.len()..];
        let Some(end) = rest.find(CLOSE) else {
            break;
        };
        names.push(jira_adf::unescape_html(&rest[..end]));
        rest = &rest[end + CLOSE.len()..];
    }
    names
}

/// Ids of this issue's attachments that the text links to, whatever kind of
/// link it is (image, file link or video): every
/// `/api/v1/issues/{issue}/attachments/{id}`.
fn linked_attachment_ids(html: &str, issue_id: Uuid) -> Vec<Uuid> {
    let prefix = format!("/api/v1/issues/{issue_id}/attachments/");
    html.match_indices(&prefix)
        .filter_map(|(at, _)| {
            let id = html.get(at + prefix.len()..at + prefix.len() + 36)?;
            Uuid::try_parse(id).ok()
        })
        .collect()
}

/// Makes the issue's imported comments mirror a complete Jira read, keyed by
/// their Jira id so a repeat import updates rows in place. Call it only with the
/// whole thread; [`fetch_comments_with_limits`] returns nothing less.
///
/// The author is the matching workspace member, else `importer` with an
/// "Originally by" line. Dates come from Jira. This bypasses the typed-comment
/// length limit and deliberately creates no notifications, mentions, webhook
/// events or audit entries. A comment without a body or an "Originally by" line
/// would be empty and is counted as `empty`, not stored.
///
/// An id that occurs more than once counts once, and restricted wins. A comment
/// restricted in Jira is never stored: it is only counted, and a copy an earlier
/// run made of it (same issue and `external_id`) is deleted so it does not stay
/// readable. Copies whose `external_id` Jira did not return at all are deleted
/// too and counted as `removed`. Rows without an `external_id` are never touched.
pub async fn upsert_comments(
    tx: &mut Transaction<'_, Postgres>,
    issue_id: Uuid,
    importer: Uuid,
    members: &MemberIndex<'_>,
    comments: &[JiraComment],
) -> Result<CommentCounts, AppError> {
    let comments = distinct_comments(comments);
    let mut counts = CommentCounts::default();
    let restricted_ids: Vec<&str> = comments
        .iter()
        .filter(|comment| comment.restricted)
        .map(|comment| comment.id.as_str())
        .collect();
    if !restricted_ids.is_empty() {
        sqlx::query("DELETE FROM comments WHERE issue_id = $1 AND external_id = ANY($2)")
            .bind(issue_id)
            .bind(&restricted_ids)
            .execute(&mut **tx)
            .await?;
    }
    counts.restricted = restricted_ids.len();
    // Comments Jira returns without any content: an earlier copy of one would
    // keep its old text, so it goes (counted as `empty`, not as `removed`).
    let mut empty_ids: Vec<&str> = Vec::new();
    for comment in comments.iter().filter(|comment| !comment.restricted) {
        let matched = comment
            .author
            .as_ref()
            .and_then(|person| members.resolve(person).user_id);
        let mut body = String::new();
        if matched.is_none() {
            let name = comment
                .author
                .as_ref()
                .map(|person| person.display_name.trim())
                .filter(|name| !name.is_empty())
                .unwrap_or(UNKNOWN_AUTHOR);
            body.push_str(&originally_line("Originally by", name));
        }
        if let Some(html) = comment.body_html.as_deref() {
            body.push_str(html);
        }
        if body.is_empty() {
            counts.empty += 1;
            empty_ids.push(comment.id.as_str());
            continue;
        }
        let inserted: bool = sqlx::query_scalar(
            r#"
            INSERT INTO comments (issue_id, author_id, body, created_at, updated_at, external_id)
            VALUES ($1, $2, $3, $4, $5, $6)
            ON CONFLICT (issue_id, external_id) WHERE external_id IS NOT NULL
            DO UPDATE SET body = EXCLUDED.body,
                          author_id = EXCLUDED.author_id,
                          updated_at = EXCLUDED.updated_at
            RETURNING (xmax = 0)
            "#,
        )
        .bind(issue_id)
        .bind(matched.unwrap_or(importer))
        .bind(&body)
        .bind(comment.created)
        .bind(comment.updated)
        .bind(&comment.id)
        .fetch_one(&mut **tx)
        .await?;
        if inserted {
            counts.imported += 1;
        } else {
            counts.updated += 1;
        }
    }
    if !empty_ids.is_empty() {
        sqlx::query("DELETE FROM comments WHERE issue_id = $1 AND external_id = ANY($2)")
            .bind(issue_id)
            .bind(&empty_ids)
            .execute(&mut **tx)
            .await?;
    }
    let returned: Vec<&str> = comments.iter().map(|comment| comment.id.as_str()).collect();
    let removed = sqlx::query(
        "DELETE FROM comments
         WHERE issue_id = $1 AND external_id IS NOT NULL AND NOT (external_id = ANY($2))",
    )
    .bind(issue_id)
    .bind(&returned)
    .execute(&mut **tx)
    .await?;
    counts.removed = usize::try_from(removed.rows_affected()).unwrap_or(usize::MAX);
    let description: Option<String> =
        sqlx::query_scalar("SELECT description FROM issues WHERE id = $1")
            .bind(issue_id)
            .fetch_optional(&mut **tx)
            .await?
            .flatten();
    let names = file_names(tx, &comments, description.as_deref(), issue_id).await?;
    counts.restricted_files = names.only_restricted;
    counts.restricted_files_also_public = names.also_public;
    counts.restricted_unnamed = names.unnamed;
    counts.public_files = names.public;
    Ok(counts)
}

/// What `upsert_comments` would say about files for a whole thread, without writing a comment,
/// deleting one or counting anything: the names that restricted comments embed and the names used
/// publicly. For a thread that is read again only because a file of its issue failed: its
/// comments were written by an earlier pass and may have working links to files since.
/// Only the file fields of the counts are filled.
pub async fn thread_file_facts(
    tx: &mut Transaction<'_, Postgres>,
    issue_id: Uuid,
    comments: &[JiraComment],
) -> Result<CommentCounts, AppError> {
    let comments = distinct_comments(comments);
    let description: Option<String> =
        sqlx::query_scalar("SELECT description FROM issues WHERE id = $1")
            .bind(issue_id)
            .fetch_optional(&mut **tx)
            .await?
            .flatten();
    let names = file_names(tx, &comments, description.as_deref(), issue_id).await?;
    Ok(CommentCounts {
        restricted_files: names.only_restricted,
        restricted_files_also_public: names.also_public,
        restricted_unnamed: names.unnamed,
        public_files: names.public,
        ..CommentCounts::default()
    })
}

/// Withdraws what a whole thread shows to be restricted, for a reading whose comments are not
/// written: the copies of its restricted comments are deleted, and the counts are filled as
/// `thread_file_facts` fills them, with the number of restricted comments. Nothing else is
/// touched: no comment is written, and one that Jira no longer returns stays, because an account
/// that does not see it proves nothing about it.
pub(crate) async fn withdraw_restricted_comments(
    tx: &mut Transaction<'_, Postgres>,
    issue_id: Uuid,
    comments: &[JiraComment],
) -> Result<CommentCounts, AppError> {
    let restricted: Vec<String> = distinct_comments(comments)
        .into_iter()
        .filter(|comment| comment.restricted)
        .map(|comment| comment.id)
        .collect();
    sqlx::query("DELETE FROM comments WHERE issue_id = $1 AND external_id = ANY($2)")
        .bind(issue_id)
        .bind(&restricted)
        .execute(&mut **tx)
        .await?;
    let mut counts = thread_file_facts(tx, issue_id, comments).await?;
    counts.restricted = restricted.len();
    Ok(counts)
}

/// Fetches every comment of an issue, oldest first, or fails: a thread is never
/// returned in part.
///
/// A page whose body is over `limits.page_bytes` is asked for again from the
/// same `startAt` with half the page size (down to 1), and the smaller size is
/// kept. Every page must bring a new id while more are expected, so a server
/// that repeats itself fails instead of looping. With a reported total the read
/// ends when that many distinct ids arrived; without one, on an empty page.
pub(crate) async fn fetch_comments_with_limits(
    client: &reqwest::Client,
    base: &str,
    auth: &JiraAuth<'_>,
    issue_key: &str,
    limits: &ReadLimits,
) -> Result<Vec<JiraComment>, JiraFetchError> {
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
    let mut comments: Vec<JiraComment> = Vec::new();
    let mut index: HashMap<String, usize> = HashMap::new();
    let mut text_bytes = 0usize;
    let mut start_at = 0usize;
    let mut page_size = limits.page_size.max(1);
    let mut highest_total: Option<usize> = None;
    let mut got_first_page = false;
    let mut waited_secs = 0u64;
    loop {
        let url = format!(
            "{base}/rest/api/3/issue/{issue_key}/comment?startAt={start_at}&maxResults={page_size}&orderBy=created"
        );
        let mut waits_here = 0u32;
        let response = loop {
            let mut request = jira_get(client, &url, auth);
            if let Some(limit) = limits.request_timeout {
                // From sending the request to the last byte of its answer: a page that stops
                // coming ends the read instead of holding it.
                request = request.timeout(limit);
            }
            let response = request.send().await.map_err(transport_error)?;
            if response.status() != reqwest::StatusCode::TOO_MANY_REQUESTS {
                break response;
            }
            let retry_after_secs = retry_after(&response);
            // A page after the first is worth waiting for, a little: everything
            // read so far would be thrown away otherwise, and a rerun starts at
            // the first page again. The first page, and anything longer than
            // the limits below, goes to the client as before.
            let seconds = retry_after_secs.unwrap_or(limits.default_wait_secs);
            if !got_first_page
                || seconds > limits.max_wait_secs
                || waits_here >= limits.max_waits
                || waited_secs + seconds > limits.total_wait_secs
            {
                return Err(JiraFetchError::RateLimited { retry_after_secs });
            }
            limits
                .wait
                .wait(std::time::Duration::from_secs(seconds))
                .await;
            waits_here += 1;
            waited_secs += seconds;
        };
        let status = response.status();
        if !status.is_success() {
            return Err(status_error(
                status,
                "The account may not be allowed to see this issue's comments.",
                "Jira could not find this issue.",
            ));
        }
        let Some(bytes) = read_capped(response, limits.page_bytes).await? else {
            if page_size > 1 {
                page_size = (page_size / 2).max(1);
                continue;
            }
            return Err(JiraFetchError::CommentTooLarge);
        };
        let page: Value = serde_json::from_slice(&bytes).map_err(|_| {
            JiraFetchError::Http(status.as_u16(), "invalid comment response".into())
        })?;
        drop(bytes);
        let items = page
            .get("comments")
            .and_then(Value::as_array)
            .ok_or_else(|| {
                JiraFetchError::Http(status.as_u16(), "comment list is missing".into())
            })?;
        got_first_page = true;
        // A total that is there must be a number. The highest one seen is what the
        // read has to reach: a later page cannot lower it or take it away.
        let total = match page.get("total") {
            None | Some(Value::Null) => None,
            Some(value) => Some(
                value
                    .as_u64()
                    .map(|t| usize::try_from(t).unwrap_or(usize::MAX))
                    .ok_or_else(|| {
                        JiraFetchError::Http(status.as_u16(), "invalid comment response".into())
                    })?,
            ),
        };
        highest_total = highest_total.max(total);
        if total.is_some_and(|total| total > limits.max_comments) {
            return Err(JiraFetchError::TooManyComments(limits.max_comments));
        }
        let before = comments.len();
        for item in items {
            let comment = parse_comment(item)?;
            match index.get(&comment.id) {
                Some(&at) => {
                    // The same id again: a restriction wins (see `merge_duplicate`).
                    text_bytes -= retained_bytes(&comments[at]);
                    merge_duplicate(&mut comments[at], &comment);
                    text_bytes += retained_bytes(&comments[at]);
                }
                None => {
                    text_bytes += retained_bytes(&comment);
                    index.insert(comment.id.clone(), comments.len());
                    comments.push(comment);
                }
            }
            if comments.len() > limits.max_comments {
                return Err(JiraFetchError::TooManyComments(limits.max_comments));
            }
            if text_bytes > limits.text_bytes {
                return Err(JiraFetchError::TextTooLarge);
            }
        }
        start_at += items.len();
        let brought_new = comments.len() > before;
        let complete = highest_total.is_some_and(|total| comments.len() >= total);
        if complete {
            return Ok(comments);
        }
        if items.is_empty() {
            // With no total ever reported an empty page is all there is to go by.
            return if highest_total.is_none() {
                Ok(comments)
            } else {
                Err(JiraFetchError::Incomplete)
            };
        }
        if !brought_new {
            return Err(JiraFetchError::Incomplete);
        }
    }
}

/// The error for a status that is not a success. Jira's response text is never
/// read or passed on; the hint is ours.
pub(crate) fn status_error(
    status: reqwest::StatusCode,
    forbidden_hint: &str,
    not_found_hint: &str,
) -> JiraFetchError {
    let hint = match status.as_u16() {
        401 => "Check the email and API token.",
        403 => forbidden_hint,
        404 => not_found_hint,
        _ => "",
    };
    JiraFetchError::Http(status.as_u16(), hint.to_string())
}

/// Passes a successful response on. 429 becomes `RateLimited` with its
/// `Retry-After`, every other status an error that keeps the status code.
pub(crate) fn check_status(
    response: reqwest::Response,
    forbidden_hint: &str,
    not_found_hint: &str,
) -> Result<reqwest::Response, JiraFetchError> {
    let status = response.status();
    if status == reqwest::StatusCode::TOO_MANY_REQUESTS {
        return Err(JiraFetchError::RateLimited {
            retry_after_secs: retry_after(&response),
        });
    }
    if !status.is_success() {
        return Err(status_error(status, forbidden_hint, not_found_hint));
    }
    Ok(response)
}

pub(crate) fn transport_error(err: reqwest::Error) -> JiraFetchError {
    if err.is_timeout() {
        JiraFetchError::Timeout
    } else {
        JiraFetchError::Network(err.to_string())
    }
}

pub(crate) fn retry_after(response: &reqwest::Response) -> Option<u64> {
    response
        .headers()
        .get(reqwest::header::RETRY_AFTER)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.trim().parse::<u64>().ok())
}

/// Reads a response body up to `cap` bytes, also without a `Content-Length`.
/// `None` when it is larger; the rest is not read.
pub(crate) async fn read_capped(
    mut response: reqwest::Response,
    cap: usize,
) -> Result<Option<Vec<u8>>, JiraFetchError> {
    if response
        .content_length()
        .is_some_and(|length| length > cap as u64)
    {
        return Ok(None);
    }
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(transport_error)? {
        if body.len() + chunk.len() > cap {
            return Ok(None);
        }
        body.extend_from_slice(&chunk);
    }
    Ok(Some(body))
}

/// A comment only some people may read: it has a `visibility` (an empty object
/// counts), or Jira Service Management marks it `jsdPublic: false`, an internal note.
pub(crate) fn comment_is_restricted(item: &Value) -> bool {
    item.get("visibility").is_some_and(|v| !v.is_null())
        || item.get("jsdPublic").and_then(Value::as_bool) == Some(false)
}

pub(crate) fn parse_comment(item: &Value) -> Result<JiraComment, JiraFetchError> {
    let invalid = |what: &str| JiraFetchError::Http(200, format!("invalid comment: {what}"));
    let id = item
        .get("id")
        .and_then(Value::as_str)
        .filter(|id| !id.is_empty())
        .ok_or_else(|| invalid("missing id"))?
        .to_string();
    let created = item
        .get("created")
        .and_then(Value::as_str)
        .and_then(parse_jira_timestamp)
        .ok_or_else(|| invalid("unreadable created timestamp"))?;
    let updated = item
        .get("updated")
        .and_then(Value::as_str)
        .and_then(parse_jira_timestamp)
        .unwrap_or(created);
    let restricted = comment_is_restricted(item);
    Ok(JiraComment {
        id,
        // Neither the text nor the author of a restricted comment is kept.
        author: if restricted {
            None
        } else {
            item.get("author").and_then(jira_person)
        },
        // A restricted comment's text is never converted or kept.
        body_html: if restricted {
            None
        } else {
            item.get("body").and_then(jira_adf::adf_to_html)
        },
        created,
        updated,
        restricted,
        media: item
            .get("body")
            .map(jira_adf::media_names)
            .unwrap_or_default(),
        media_unnamed: item.get("body").is_some_and(jira_adf::has_unnamed_file),
    })
}

/// Jira writes offsets without a colon (`+0000`), which RFC 3339 rejects.
fn parse_jira_timestamp(raw: &str) -> Option<DateTime<Utc>> {
    DateTime::parse_from_str(raw, "%Y-%m-%dT%H:%M:%S%.f%z")
        .or_else(|_| DateTime::parse_from_rfc3339(raw))
        .ok()
        .map(|t| t.with_timezone(&Utc))
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{
        extract::{Path, Query},
        http::{header::RETRY_AFTER, HeaderMap, HeaderValue, StatusCode},
        response::IntoResponse,
        routing::get,
        Json, Router,
    };
    use serde_json::json;
    use std::collections::HashMap;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;

    async fn serve(app: Router) -> (String, tokio::task::JoinHandle<()>) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        (base, server)
    }

    fn comment(id: usize) -> Value {
        json!({
            "id": id.to_string(),
            "author": {"accountId": "acc-1", "displayName": "Jane Doe"},
            "body": {"type": "doc", "version": 1, "content": [
                {"type": "paragraph", "content": [{"type": "text", "text": format!("Comment {id}")}]}
            ]},
            "created": "2024-03-05T10:15:30.123+0000",
            "updated": "2024-03-06T11:16:31.456+0100"
        })
    }

    const AUTH: JiraAuth = JiraAuth {
        email: None,
        token: "fixture",
    };

    async fn fetch_comments(
        client: &reqwest::Client,
        base: &str,
        auth: &JiraAuth<'_>,
        key: &str,
    ) -> Result<Vec<JiraComment>, JiraFetchError> {
        fetch_comments_with_limits(client, base, auth, key, &ReadLimits::default()).await
    }

    fn limit(max_comments: usize) -> ReadLimits {
        ReadLimits {
            max_comments,
            ..ReadLimits::default()
        }
    }

    #[tokio::test]
    async fn fetch_comments_pages_through_all_comments() {
        async fn page(
            Path(key): Path<String>,
            Query(params): Query<HashMap<String, String>>,
        ) -> Json<Value> {
            assert_eq!(key, "KEY-1");
            assert_eq!(params["maxResults"], "100");
            assert_eq!(params["orderBy"], "created");
            let start = params["startAt"].parse::<usize>().unwrap();
            let end = (start + 100).min(205);
            Json(json!({
                "startAt": start,
                "maxResults": 100,
                "total": 205,
                "comments": (start..end).map(comment).collect::<Vec<_>>()
            }))
        }
        let app = Router::new().route("/rest/api/3/issue/{key}/comment", get(page));
        let (base, server) = serve(app).await;
        let comments = fetch_comments(&reqwest::Client::new(), &base, &AUTH, "KEY-1")
            .await
            .unwrap();
        server.abort();
        assert_eq!(comments.len(), 205);
        assert_eq!(comments[0].id, "0");
        assert_eq!(comments[100].id, "100");
        assert_eq!(comments[204].id, "204");
        assert_eq!(comments[0].author.as_ref().unwrap().account_id, "acc-1");
    }

    #[tokio::test]
    async fn fetch_comments_converts_adf_and_flags_restricted_comments() {
        async fn page() -> Json<Value> {
            let mut restricted = comment(1);
            restricted["visibility"] = json!({"type": "role", "value": "Developers"});
            let mut anonymous = comment(2);
            anonymous["author"] = Value::Null;
            let mut empty_object = comment(3);
            empty_object["visibility"] = json!({});
            let mut null_visibility = comment(4);
            null_visibility["visibility"] = Value::Null;
            Json(json!({
                "startAt": 0, "maxResults": 100, "total": 4,
                "comments": [restricted, anonymous, empty_object, null_visibility]
            }))
        }
        let app = Router::new().route("/rest/api/3/issue/{key}/comment", get(page));
        let (base, server) = serve(app).await;
        let comments = fetch_comments(&reqwest::Client::new(), &base, &AUTH, "KEY-1")
            .await
            .unwrap();
        server.abort();
        assert_eq!(comments.len(), 4);
        // The text of a restricted comment is never converted or kept.
        assert_eq!(comments[0].body_html, None);
        assert_eq!(comments[1].body_html.as_deref(), Some("<p>Comment 2</p>"));
        // Any visibility object restricts the comment, usable value or not.
        let restricted: Vec<bool> = comments.iter().map(|c| c.restricted).collect();
        assert_eq!(restricted, [true, false, true, false]);
        assert!(comments[1].author.is_none());
        assert_eq!(
            comments[0].created,
            "2024-03-05T10:15:30.123Z".parse::<DateTime<Utc>>().unwrap()
        );
        assert_eq!(
            comments[0].updated,
            "2024-03-06T10:16:31.456Z".parse::<DateTime<Utc>>().unwrap()
        );
    }

    #[tokio::test]
    async fn fetch_comments_maps_429_to_rate_limited() {
        async fn limited() -> impl IntoResponse {
            let mut headers = HeaderMap::new();
            headers.insert(RETRY_AFTER, HeaderValue::from_static("7"));
            (StatusCode::TOO_MANY_REQUESTS, headers)
        }
        async fn limited_without_header() -> StatusCode {
            StatusCode::TOO_MANY_REQUESTS
        }
        let app = Router::new()
            .route("/rest/api/3/issue/{key}/comment", get(limited))
            .route(
                "/other/rest/api/3/issue/{key}/comment",
                get(limited_without_header),
            );
        let (base, server) = serve(app).await;
        let client = reqwest::Client::new();
        let err = fetch_comments(&client, &base, &AUTH, "KEY-1")
            .await
            .unwrap_err();
        assert!(matches!(
            err,
            JiraFetchError::RateLimited {
                retry_after_secs: Some(7)
            }
        ));
        let err = fetch_comments(&client, &format!("{base}/other"), &AUTH, "KEY-1")
            .await
            .unwrap_err();
        server.abort();
        assert!(matches!(
            err,
            JiraFetchError::RateLimited {
                retry_after_secs: None
            }
        ));
    }

    #[tokio::test]
    async fn fetch_comments_reports_http_errors_without_the_response_body() {
        const SENTINEL: &str = "SENTINEL-raw-jira-text";
        async fn failing(Path(key): Path<String>) -> (StatusCode, String) {
            let status = match key.as_str() {
                "KEY-401" => StatusCode::UNAUTHORIZED,
                "KEY-403" => StatusCode::FORBIDDEN,
                "KEY-404" => StatusCode::NOT_FOUND,
                _ => StatusCode::INTERNAL_SERVER_ERROR,
            };
            (status, format!("{{\"errorMessage\": \"{SENTINEL}\"}}"))
        }
        let app = Router::new().route("/rest/api/3/issue/{key}/comment", get(failing));
        let (base, server) = serve(app).await;
        let client = reqwest::Client::new();
        for (key, status, hint) in [
            ("KEY-401", 401, Some("API token")),
            ("KEY-403", 403, Some("not be allowed")),
            ("KEY-404", 404, Some("not find")),
            ("KEY-500", 500, None),
        ] {
            let err = fetch_comments(&client, &base, &AUTH, key)
                .await
                .unwrap_err();
            let AppError::BadRequest(message) = AppError::from(err) else {
                panic!("expected a bad request");
            };
            assert!(!message.contains(SENTINEL), "{message}");
            assert!(message.contains(&format!("HTTP {status}")), "{message}");
            if let Some(hint) = hint {
                assert!(message.contains(hint), "{message}");
            }
        }
        server.abort();
    }

    #[tokio::test]
    async fn fetch_comments_reports_network_errors() {
        let err = fetch_comments(
            &reqwest::Client::new(),
            "http://127.0.0.1:1",
            &AUTH,
            "KEY-1",
        )
        .await
        .unwrap_err();
        assert!(matches!(err, JiraFetchError::Network(_)));
    }

    #[tokio::test]
    async fn fetch_comments_maps_a_timeout_to_a_clear_message() {
        async fn slow() -> Json<Value> {
            tokio::time::sleep(std::time::Duration::from_millis(1500)).await;
            Json(json!({"total": 0, "comments": []}))
        }
        let app = Router::new().route("/rest/api/3/issue/{key}/comment", get(slow));
        let (base, server) = serve(app).await;
        let client = reqwest::Client::builder()
            .timeout(std::time::Duration::from_millis(100))
            .build()
            .unwrap();
        let err = fetch_comments(&client, &base, &AUTH, "KEY-1")
            .await
            .unwrap_err();
        server.abort();
        assert!(matches!(err, JiraFetchError::Timeout));
        let AppError::BadRequest(message) = AppError::from(err) else {
            panic!("expected a bad request");
        };
        assert_eq!(message, "Jira did not respond in time. Try again later.");
    }

    #[tokio::test]
    async fn fetch_comments_stops_above_the_limit_using_the_reported_total() {
        let requests = Arc::new(AtomicUsize::new(0));
        let counter = requests.clone();
        let app = Router::new().route(
            "/rest/api/3/issue/{key}/comment",
            get(move || {
                let counter = counter.clone();
                async move {
                    counter.fetch_add(1, Ordering::SeqCst);
                    Json(json!({"total": 5000, "comments": (0..100).map(comment).collect::<Vec<_>>()}))
                }
            }),
        );
        let (base, server) = serve(app).await;
        let err =
            fetch_comments_with_limits(&reqwest::Client::new(), &base, &AUTH, "KEY-1", &limit(250))
                .await
                .unwrap_err();
        server.abort();
        assert!(matches!(err, JiraFetchError::TooManyComments(250)));
        assert_eq!(requests.load(Ordering::SeqCst), 1);
        let AppError::BadRequest(message) = AppError::from(err) else {
            panic!("expected a bad request");
        };
        assert!(message.contains("more than 250 comments"), "{message}");
    }

    #[tokio::test]
    async fn fetch_comments_stops_above_the_limit_without_a_total() {
        let app = Router::new().route(
            "/rest/api/3/issue/{key}/comment",
            get(|Query(params): Query<HashMap<String, String>>| async move {
                let start = params["startAt"].parse::<usize>().unwrap();
                Json(json!({"comments": (start..start + 100).map(comment).collect::<Vec<_>>()}))
            }),
        );
        let (base, server) = serve(app).await;
        let err =
            fetch_comments_with_limits(&reqwest::Client::new(), &base, &AUTH, "KEY-1", &limit(250))
                .await
                .unwrap_err();
        server.abort();
        assert!(matches!(err, JiraFetchError::TooManyComments(250)));
    }

    #[tokio::test]
    async fn fetch_comments_accepts_exactly_the_limit() {
        let app = Router::new().route(
            "/rest/api/3/issue/{key}/comment",
            get(|Query(params): Query<HashMap<String, String>>| async move {
                let start = params["startAt"].parse::<usize>().unwrap();
                let end = (start + 100).min(200);
                Json(json!({"total": 200, "comments": (start..end).map(comment).collect::<Vec<_>>()}))
            }),
        );
        let (base, server) = serve(app).await;
        let comments =
            fetch_comments_with_limits(&reqwest::Client::new(), &base, &AUTH, "KEY-1", &limit(200))
                .await
                .unwrap();
        assert_eq!(comments.len(), 200);
        let err =
            fetch_comments_with_limits(&reqwest::Client::new(), &base, &AUTH, "KEY-1", &limit(199))
                .await
                .unwrap_err();
        server.abort();
        assert!(matches!(err, JiraFetchError::TooManyComments(199)));
    }

    #[tokio::test]
    async fn fetch_comments_marks_service_desk_internal_comments_restricted() {
        let mut internal = comment(1);
        internal["jsdPublic"] = json!(false);
        let mut public = comment(2);
        public["jsdPublic"] = json!(true);
        let app = Router::new().route(
            "/rest/api/3/issue/{key}/comment",
            get(move || {
                let page = json!({"total": 2, "comments": [internal.clone(), public.clone()]});
                async move { Json(page) }
            }),
        );
        let (base, server) = serve(app).await;
        let comments = fetch_comments(&reqwest::Client::new(), &base, &AUTH, "KEY-1")
            .await
            .unwrap();
        server.abort();
        assert!(comments[0].restricted);
        assert_eq!(comments[0].body_html, None);
        assert!(!comments[1].restricted);
        assert!(comments[1].body_html.is_some());
    }

    #[tokio::test]
    async fn fetch_comments_halves_an_oversized_page_and_keeps_the_smaller_size() {
        let asked = Arc::new(std::sync::Mutex::new(Vec::new()));
        let log = asked.clone();
        let app = Router::new().route(
            "/rest/api/3/issue/{key}/comment",
            get(move |Query(params): Query<HashMap<String, String>>| {
                let log = log.clone();
                async move {
                    let start = params["startAt"].parse::<usize>().unwrap();
                    let size = params["maxResults"].parse::<usize>().unwrap();
                    log.lock().unwrap().push((start, size));
                    let end = (start + size).min(10);
                    Json(json!({"total": 10, "comments": (start..end).map(|n| {
                        let mut c = comment(n);
                        c["body"] = json!({"type": "doc", "version": 1, "content": [
                            {"type": "paragraph", "content": [{"type": "text", "text": "y".repeat(1000)}]}
                        ]});
                        c
                    }).collect::<Vec<_>>()}))
                }
            }),
        );
        let (base, server) = serve(app).await;
        let limits = ReadLimits {
            page_size: 8,
            page_bytes: 3_000,
            ..ReadLimits::default()
        };
        let comments =
            fetch_comments_with_limits(&reqwest::Client::new(), &base, &AUTH, "KEY-1", &limits)
                .await
                .unwrap();
        server.abort();
        let ids: Vec<&str> = comments.iter().map(|c| c.id.as_str()).collect();
        assert_eq!(ids, ["0", "1", "2", "3", "4", "5", "6", "7", "8", "9"]);
        // 8 and 4 comments are over 3,000 bytes; 2 fit and stay the size.
        assert_eq!(
            *asked.lock().unwrap(),
            [(0, 8), (0, 4), (0, 2), (2, 2), (4, 2), (6, 2), (8, 2)]
        );
    }

    #[tokio::test]
    async fn fetch_comments_caps_a_chunked_page_without_content_length() {
        use axum::body::Body;
        let app = Router::new().route(
            "/rest/api/3/issue/{key}/comment",
            get(|| async {
                // No Content-Length: a stream of chunks that never ends within the cap.
                let chunks = futures_util::stream::iter((0..64).map(|_| {
                    Ok::<_, std::convert::Infallible>(axum::body::Bytes::from(vec![b' '; 1024]))
                }));
                axum::response::Response::new(Body::from_stream(chunks))
            }),
        );
        let (base, server) = serve(app).await;
        let limits = ReadLimits {
            page_size: 4,
            page_bytes: 10 * 1024,
            ..ReadLimits::default()
        };
        let err =
            fetch_comments_with_limits(&reqwest::Client::new(), &base, &AUTH, "KEY-1", &limits)
                .await
                .unwrap_err();
        server.abort();
        // Halved to 1, then the single comment is still over the cap.
        assert!(matches!(err, JiraFetchError::CommentTooLarge), "{err:?}");
        let AppError::BadRequest(message) = AppError::from(err) else {
            panic!("expected a bad request");
        };
        assert!(
            message.contains("none of its comments were copied"),
            "{message}"
        );
    }

    #[tokio::test]
    async fn fetch_comments_fails_when_a_page_brings_no_new_id() {
        let app = Router::new().route(
            "/rest/api/3/issue/{key}/comment",
            get(|| async {
                Json(json!({"total": 200, "comments": (0..100).map(comment).collect::<Vec<_>>()}))
            }),
        );
        let (base, server) = serve(app).await;
        let err = fetch_comments(&reqwest::Client::new(), &base, &AUTH, "KEY-1")
            .await
            .unwrap_err();
        server.abort();
        assert!(matches!(err, JiraFetchError::Incomplete), "{err:?}");
    }

    #[tokio::test]
    async fn fetch_comments_keeps_the_restriction_of_a_repeated_id() {
        let app = Router::new().route(
            "/rest/api/3/issue/{key}/comment",
            get(|| async {
                let mut restricted = comment(1);
                restricted["visibility"] = json!({"type": "role", "value": "Developers"});
                Json(json!({"total": 2, "comments": [comment(1), restricted, comment(2)]}))
            }),
        );
        let (base, server) = serve(app).await;
        let comments = fetch_comments(&reqwest::Client::new(), &base, &AUTH, "KEY-1")
            .await
            .unwrap();
        server.abort();
        assert_eq!(comments.len(), 2);
        assert!(comments[0].restricted);
        assert_eq!(comments[0].body_html, None);
    }

    /// One scripted answer of a fake comment endpoint.
    enum Answer {
        Page(Value),
        Limited(Option<u64>),
        /// A page that comes after this many milliseconds.
        Slow(Value, u64),
        /// A request that is never answered.
        Never,
    }

    /// Serves the answers in order (the last one repeats) and logs `(startAt, maxResults)`.
    async fn scripted(
        answers: Vec<Answer>,
    ) -> (
        String,
        Arc<std::sync::Mutex<Vec<(usize, usize)>>>,
        tokio::task::JoinHandle<()>,
    ) {
        let asked = Arc::new(std::sync::Mutex::new(Vec::new()));
        let log = asked.clone();
        let hits = Arc::new(AtomicUsize::new(0));
        let answers = Arc::new(answers);
        let app = Router::new().route(
            "/rest/api/3/issue/{key}/comment",
            get(move |Query(params): Query<HashMap<String, String>>| {
                let (log, hits, answers) = (log.clone(), hits.clone(), answers.clone());
                async move {
                    log.lock().unwrap().push((
                        params["startAt"].parse().unwrap(),
                        params["maxResults"].parse().unwrap(),
                    ));
                    let hit = hits.fetch_add(1, Ordering::SeqCst).min(answers.len() - 1);
                    match &answers[hit] {
                        Answer::Page(page) => Json(page.clone()).into_response(),
                        Answer::Limited(Some(seconds)) => (
                            StatusCode::TOO_MANY_REQUESTS,
                            [(RETRY_AFTER, seconds.to_string())],
                        )
                            .into_response(),
                        Answer::Limited(None) => StatusCode::TOO_MANY_REQUESTS.into_response(),
                        Answer::Slow(page, millis) => {
                            tokio::time::sleep(std::time::Duration::from_millis(*millis)).await;
                            Json(page.clone()).into_response()
                        }
                        Answer::Never => std::future::pending().await,
                    }
                }
            }),
        );
        let (base, server) = serve(app).await;
        (base, asked, server)
    }

    fn page(total: Option<Value>, ids: std::ops::Range<usize>) -> Answer {
        let mut page = json!({"comments": ids.map(comment).collect::<Vec<_>>()});
        if let Some(total) = total {
            page["total"] = total;
        }
        Answer::Page(page)
    }

    async fn read(
        answers: Vec<Answer>,
        limits: &ReadLimits,
    ) -> Result<Vec<String>, JiraFetchError> {
        let (base, _, server) = scripted(answers).await;
        let result =
            fetch_comments_with_limits(&reqwest::Client::new(), &base, &AUTH, "KEY-1", limits)
                .await
                .map(|comments| comments.into_iter().map(|c| c.id).collect());
        server.abort();
        result
    }

    #[tokio::test]
    async fn a_read_ends_complete_only_when_the_distinct_ids_reach_the_highest_total_seen() {
        let limits = ReadLimits {
            page_size: 2,
            ..ReadLimits::default()
        };
        let total = |n: u64| Some(json!(n));
        // The first page says 3, a later empty page without a total says nothing: not complete.
        let err = read(vec![page(total(3), 0..2), page(None, 0..0)], &limits)
            .await
            .unwrap_err();
        assert!(matches!(err, JiraFetchError::Incomplete), "{err:?}");
        // A later page with a lower total does not lower the requirement.
        let err = read(vec![page(total(3), 0..2), page(total(2), 0..0)], &limits)
            .await
            .unwrap_err();
        assert!(matches!(err, JiraFetchError::Incomplete), "{err:?}");
        let err = read(vec![page(total(3), 0..2), page(total(2), 0..2)], &limits)
            .await
            .unwrap_err();
        assert!(matches!(err, JiraFetchError::Incomplete), "{err:?}");
        // A page without a total that makes progress goes on, and the end needs the count.
        let err = read(
            vec![page(total(4), 0..2), page(None, 2..3), page(None, 0..0)],
            &limits,
        )
        .await
        .unwrap_err();
        assert!(matches!(err, JiraFetchError::Incomplete), "{err:?}");
        let ids = read(vec![page(total(3), 0..2), page(None, 2..3)], &limits)
            .await
            .unwrap();
        assert_eq!(ids, ["0", "1", "2"]);
        // More ids than the total is fine: a comment was added while reading.
        let ids = read(vec![page(total(2), 0..3)], &limits).await.unwrap();
        assert_eq!(ids, ["0", "1", "2"]);
        // Without any total, an empty page ends the read.
        let ids = read(vec![page(None, 0..2), page(None, 0..0)], &limits)
            .await
            .unwrap();
        assert_eq!(ids, ["0", "1"]);
    }

    #[tokio::test]
    async fn a_total_that_is_not_a_number_is_an_invalid_answer() {
        for bad in [json!("3"), json!(true), json!([3]), json!(-1), json!(1.5)] {
            let err = read(vec![page(Some(bad.clone()), 0..2)], &ReadLimits::default())
                .await
                .unwrap_err();
            assert!(
                matches!(&err, JiraFetchError::Http(200, message) if message == "invalid comment response"),
                "{bad}: {err:?}"
            );
        }
    }

    fn recording(
        limits: ReadLimits,
    ) -> (ReadLimits, Arc<std::sync::Mutex<Vec<std::time::Duration>>>) {
        let waits = Arc::new(std::sync::Mutex::new(Vec::new()));
        let log = waits.clone();
        let wait = Waiter::new(move |duration| {
            log.lock().unwrap().push(duration);
            async {}
        });
        (ReadLimits { wait, ..limits }, waits)
    }

    fn one_per_page() -> ReadLimits {
        ReadLimits {
            page_size: 1,
            ..ReadLimits::default()
        }
    }

    fn secs(waits: &Arc<std::sync::Mutex<Vec<std::time::Duration>>>) -> Vec<u64> {
        waits.lock().unwrap().iter().map(|d| d.as_secs()).collect()
    }

    #[tokio::test]
    async fn a_rate_limited_later_page_is_asked_for_again_after_the_wait() {
        let (limits, waits) = recording(one_per_page());
        let (base, asked, server) = scripted(vec![
            page(Some(json!(3)), 0..1),
            page(Some(json!(3)), 1..2),
            Answer::Limited(Some(3)),
            page(Some(json!(3)), 2..3),
        ])
        .await;
        let comments =
            fetch_comments_with_limits(&reqwest::Client::new(), &base, &AUTH, "KEY-1", &limits)
                .await
                .unwrap();
        server.abort();
        assert_eq!(comments.len(), 3);
        // The third page is asked for twice, from the same offset and with the same size.
        assert_eq!(*asked.lock().unwrap(), [(0, 1), (1, 1), (2, 1), (2, 1)]);
        assert_eq!(secs(&waits), [3]);
    }

    #[tokio::test]
    async fn a_missing_retry_after_waits_two_seconds() {
        let (limits, waits) = recording(one_per_page());
        let answers = vec![
            page(Some(json!(2)), 0..1),
            Answer::Limited(None),
            page(Some(json!(2)), 1..2),
        ];
        assert_eq!(read(answers, &limits).await.unwrap().len(), 2);
        assert_eq!(secs(&waits), [2]);
    }

    #[tokio::test]
    async fn the_first_page_and_long_waits_go_to_the_client_as_a_429() {
        let (limits, waits) = recording(one_per_page());
        let err = read(vec![Answer::Limited(Some(1))], &limits)
            .await
            .unwrap_err();
        assert!(
            matches!(
                err,
                JiraFetchError::RateLimited {
                    retry_after_secs: Some(1)
                }
            ),
            "{err:?}"
        );
        let err = read(
            vec![page(Some(json!(2)), 0..1), Answer::Limited(Some(11))],
            &limits,
        )
        .await
        .unwrap_err();
        assert!(
            matches!(
                err,
                JiraFetchError::RateLimited {
                    retry_after_secs: Some(11)
                }
            ),
            "{err:?}"
        );
        assert!(secs(&waits).is_empty());
    }

    #[tokio::test]
    async fn waits_are_limited_to_three_per_request_and_twenty_seconds_in_all() {
        // Three waits are allowed for one request; the fourth limit goes to the client.
        let (limits, waits) = recording(one_per_page());
        let answers = vec![page(Some(json!(2)), 0..1), Answer::Limited(Some(5))];
        let err = read(answers, &limits).await.unwrap_err();
        assert!(
            matches!(
                err,
                JiraFetchError::RateLimited {
                    retry_after_secs: Some(5)
                }
            ),
            "{err:?}"
        );
        assert_eq!(secs(&waits), [5, 5, 5]);
        // Ten seconds each: the third would bring the total to thirty.
        let (limits, waits) = recording(one_per_page());
        let answers = vec![page(Some(json!(2)), 0..1), Answer::Limited(Some(10))];
        let err = read(answers, &limits).await.unwrap_err();
        assert!(
            matches!(
                err,
                JiraFetchError::RateLimited {
                    retry_after_secs: Some(10)
                }
            ),
            "{err:?}"
        );
        assert_eq!(secs(&waits), [10, 10]);
    }

    #[test]
    fn a_read_has_no_limit_per_request_unless_it_is_given_one() {
        assert_eq!(ReadLimits::default().request_timeout, None);
    }

    #[tokio::test]
    async fn a_request_that_is_never_answered_ends_the_read_as_a_timeout() {
        let limits = ReadLimits {
            page_size: 1,
            request_timeout: Some(std::time::Duration::from_millis(150)),
            ..ReadLimits::default()
        };
        let ended = tokio::time::timeout(
            std::time::Duration::from_secs(10),
            read(vec![page(Some(json!(3)), 0..1), Answer::Never], &limits),
        )
        .await
        .expect("the read must end by itself");
        assert!(matches!(ended, Err(JiraFetchError::Timeout)), "{ended:?}");
    }

    #[tokio::test]
    async fn the_limit_is_for_each_request_and_not_for_the_whole_read() {
        // Three pages of 120 ms each take longer than the limit of 200 ms together.
        let limits = ReadLimits {
            page_size: 1,
            request_timeout: Some(std::time::Duration::from_millis(200)),
            ..ReadLimits::default()
        };
        let slow = |range| match page(Some(json!(3)), range) {
            Answer::Page(page) => Answer::Slow(page, 120),
            _ => unreachable!(),
        };
        let ids = read(vec![slow(0..1), slow(1..2), slow(2..3)], &limits)
            .await
            .unwrap();
        assert_eq!(ids.len(), 3);
    }

    #[test]
    fn the_default_patience_with_rate_limits_is_the_one_the_endpoint_always_had() {
        let limits = ReadLimits::default();
        assert_eq!(limits.default_wait_secs, 2);
        assert_eq!(limits.max_wait_secs, 10);
        assert_eq!(limits.max_waits, 3);
        assert_eq!(limits.total_wait_secs, 20);
    }

    #[tokio::test]
    async fn a_read_with_more_patience_waits_for_longer_limits_and_more_seconds() {
        let patient = ReadLimits {
            page_size: 1,
            default_wait_secs: 7,
            max_wait_secs: 60,
            max_waits: 3,
            total_wait_secs: 300,
            ..ReadLimits::default()
        };
        // A wait of 45 s is over the default maximum of 10 s and fine here.
        let (limits, waits) = recording(patient.clone());
        let answers = vec![
            page(Some(json!(2)), 0..1),
            Answer::Limited(Some(45)),
            page(Some(json!(2)), 1..2),
        ];
        assert_eq!(read(answers, &limits).await.unwrap().len(), 2);
        assert_eq!(secs(&waits), [45]);
        // Without a `Retry-After` the configured default is used.
        let (limits, waits) = recording(patient.clone());
        let answers = vec![
            page(Some(json!(2)), 0..1),
            Answer::Limited(None),
            page(Some(json!(2)), 1..2),
        ];
        assert_eq!(read(answers, &limits).await.unwrap().len(), 2);
        assert_eq!(secs(&waits), [7]);
        // The total is the configured one: three waits of 60 s for one page, then two more
        // for the next, and the sixth would bring the read over 300 s.
        let (limits, waits) = recording(patient.clone());
        let answers = vec![
            page(Some(json!(4)), 0..1),
            Answer::Limited(Some(60)),
            Answer::Limited(Some(60)),
            Answer::Limited(Some(60)),
            page(Some(json!(4)), 1..2),
            Answer::Limited(Some(60)),
            Answer::Limited(Some(60)),
            Answer::Limited(Some(60)),
            page(Some(json!(4)), 2..3),
        ];
        let err = read(answers, &limits).await.unwrap_err();
        assert!(
            matches!(
                err,
                JiraFetchError::RateLimited {
                    retry_after_secs: Some(60)
                }
            ),
            "{err:?}"
        );
        assert_eq!(secs(&waits), [60, 60, 60, 60, 60]);
        // A wait over the maximum goes to the caller, whatever the total allows.
        let (limits, waits) = recording(patient);
        let err = read(
            vec![page(Some(json!(2)), 0..1), Answer::Limited(Some(61))],
            &limits,
        )
        .await
        .unwrap_err();
        assert!(
            matches!(
                err,
                JiraFetchError::RateLimited {
                    retry_after_secs: Some(61)
                }
            ),
            "{err:?}"
        );
        assert!(secs(&waits).is_empty());
    }

    #[tokio::test]
    async fn the_budget_is_per_request_for_the_count_and_per_read_for_the_seconds() {
        // Two pages each need two waits of 4 s (three allowed per request); 16 s in all.
        let (limits, waits) = recording(one_per_page());
        let answers = vec![
            page(Some(json!(3)), 0..1),
            Answer::Limited(Some(4)),
            Answer::Limited(Some(4)),
            page(Some(json!(3)), 1..2),
            Answer::Limited(Some(4)),
            Answer::Limited(Some(4)),
            page(Some(json!(3)), 2..3),
        ];
        assert_eq!(read(answers, &limits).await.unwrap().len(), 3);
        assert_eq!(secs(&waits), [4, 4, 4, 4]);
    }

    #[tokio::test]
    async fn retained_metadata_counts_towards_the_text_limit_across_pages() {
        let author = |n: usize| {
            let mut c = comment(n);
            c["body"] = Value::Null;
            c["author"] = json!({
                "accountId": format!("account-{n}"),
                "displayName": "N".repeat(400),
                "emailAddress": format!("{}@example.test", "e".repeat(300)),
            });
            c
        };
        let pages = |ids: std::ops::Range<usize>| {
            Answer::Page(json!({"total": 10, "comments": ids.map(author).collect::<Vec<_>>()}))
        };
        // Each page is small; together the authors are over 3,000 bytes.
        let limits = ReadLimits {
            page_size: 2,
            text_bytes: 3_000,
            ..ReadLimits::default()
        };
        let err = read(
            vec![pages(0..2), pages(2..4), pages(4..6), pages(6..8)],
            &limits,
        )
        .await
        .unwrap_err();
        assert!(matches!(err, JiraFetchError::TextTooLarge), "{err:?}");
        // The same data fits a larger limit.
        let limits = ReadLimits {
            page_size: 2,
            text_bytes: 100_000,
            ..ReadLimits::default()
        };
        let ids = read(vec![pages(0..5), pages(5..10)], &limits)
            .await
            .unwrap();
        assert_eq!(ids.len(), 10);
    }

    #[tokio::test]
    async fn media_names_of_restricted_comments_count_towards_the_text_limit() {
        let restricted = |n: usize| {
            let mut c = comment(n);
            c["visibility"] = json!({"type": "role", "value": "Developers"});
            c["body"] = json!({"type": "doc", "version": 1, "content": [
                {"type": "mediaSingle", "content": [
                    {"type": "media", "attrs": {"type": "file", "id": "m", "alt": format!("{n}-{}", "n".repeat(500))}}
                ]}
            ]});
            c
        };
        let pages = |ids: std::ops::Range<usize>| {
            Answer::Page(json!({"total": 8, "comments": ids.map(restricted).collect::<Vec<_>>()}))
        };
        let limits = ReadLimits {
            page_size: 2,
            text_bytes: 2_500,
            ..ReadLimits::default()
        };
        let err = read(
            vec![pages(0..2), pages(2..4), pages(4..6), pages(6..8)],
            &limits,
        )
        .await
        .unwrap_err();
        assert!(matches!(err, JiraFetchError::TextTooLarge), "{err:?}");
        let limits = ReadLimits {
            text_bytes: 100_000,
            ..limits
        };
        assert_eq!(
            read(vec![pages(0..4), pages(4..8)], &limits)
                .await
                .unwrap()
                .len(),
            8
        );
    }

    #[test]
    fn the_author_of_a_restricted_comment_is_not_kept() {
        let mut restricted = comment(1);
        restricted["visibility"] = json!({"type": "role", "value": "Developers"});
        let parsed = parse_comment(&restricted).unwrap();
        assert!(parsed.restricted && parsed.author.is_none() && parsed.body_html.is_none());
        let public = parse_comment(&comment(2)).unwrap();
        assert!(public.author.is_some());
    }

    #[tokio::test]
    async fn jira_get_uses_basic_auth_with_email_else_bearer() {
        let client = reqwest::Client::new();
        let basic = jira_get(
            &client,
            "https://example.atlassian.net/x",
            &JiraAuth {
                email: Some(" jane@example.test "),
                token: "tok",
            },
        )
        .build()
        .unwrap();
        let value = basic.headers()["authorization"].to_str().unwrap();
        assert!(value.starts_with("Basic "));
        assert_eq!(basic.headers()["accept"], "application/json");
        let bearer = jira_get(
            &client,
            "https://example.atlassian.net/x",
            &JiraAuth {
                email: Some("  "),
                token: "tok",
            },
        )
        .build()
        .unwrap();
        assert_eq!(bearer.headers()["authorization"], "Bearer tok");
    }

    fn issue(key: Option<&str>, source: Option<&str>) -> IssueSource {
        IssueSource {
            external_id: key.map(str::to_string),
            external_source: source.map(str::to_string),
        }
    }

    #[test]
    fn imported_issue_must_match_site_and_key() {
        let base = "https://example.atlassian.net";
        let imported = issue(
            Some("KEY-1"),
            Some("jira:https://example.atlassian.net:10001"),
        );
        assert!(ensure_imported_from(&imported, base, Some("KEY-1")).is_ok());
        assert!(ensure_imported_from(&imported, base, Some(" KEY-1 ")).is_ok());
        // The source check alone is what content copies without a key use.
        assert!(ensure_imported_from(&imported, base, None).is_ok());
        let refused = |issue: &IssueSource, base: &str, key: Option<&str>| {
            matches!(
                ensure_imported_from(issue, base, key),
                Err(AppError::BadRequest(message))
                    if message == "This issue was not imported from that Jira issue"
            )
        };
        assert!(refused(&imported, base, Some("KEY-2")));
        assert!(refused(
            &imported,
            "https://other.atlassian.net",
            Some("KEY-1")
        ));
        assert!(refused(&imported, "https://other.atlassian.net", None));
        assert!(refused(&issue(None, None), base, Some("KEY-1")));
        assert!(refused(&issue(None, None), base, None));
        assert!(refused(&issue(Some("KEY-1"), None), base, Some("KEY-1")));
        assert!(refused(
            &issue(None, imported.external_source.as_deref()),
            base,
            Some("KEY-1")
        ));
    }

    #[test]
    fn imported_issue_source_is_matched_literally() {
        let refused = |source: &str, base: &str| {
            ensure_imported_from(&issue(Some("KEY-1"), Some(source)), base, Some("KEY-1")).is_err()
        };
        // Same host on another port or path is another site.
        assert!(refused(
            "jira:https://example.com:8443:10001",
            "https://example.com"
        ));
        assert!(refused(
            "jira:https://example.com/jira:10001",
            "https://example.com"
        ));
        assert!(refused("jira:https://example.com:", "https://example.com"));
        // Other providers and LIKE wildcards in the base never match.
        assert!(refused(
            "github:https://example.com:10001",
            "https://example.com"
        ));
        assert!(refused("jira:https://example.com:10001", "https://%"));
        assert!(refused(
            "jira:https://example.com:10001",
            "https://_xample.com"
        ));
    }

    #[test]
    fn rate_limited_becomes_429_with_retry_after() {
        use axum::response::IntoResponse;
        let response = AppError::from(JiraFetchError::RateLimited {
            retry_after_secs: Some(9),
        })
        .into_response();
        assert_eq!(response.status(), StatusCode::TOO_MANY_REQUESTS);
        assert_eq!(response.headers()[RETRY_AFTER], "9");
        let response = AppError::from(JiraFetchError::RateLimited {
            retry_after_secs: None,
        })
        .into_response();
        assert_eq!(response.status(), StatusCode::TOO_MANY_REQUESTS);
        assert!(response.headers().get(RETRY_AFTER).is_none());
        assert!(matches!(
            AppError::from(JiraFetchError::Http(500, "x".into())),
            AppError::BadRequest(_)
        ));
        assert!(matches!(
            AppError::from(JiraFetchError::Network("x".into())),
            AppError::BadRequest(_)
        ));
    }
}
