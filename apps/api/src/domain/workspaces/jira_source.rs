//! Reads a Jira project in batches: the project, its issue ids, and the issues
//! by id.
//!
//! Jira Cloud lists ids with `POST /rest/api/3/search/jql` and reads issues with
//! `POST /rest/api/3/issue/bulkfetch`. Server and Data Center use
//! `/rest/api/2/search`: `startAt` for ids, `id in (...)` for issues.
//!
//! Every request has a 25 second limit and every response is read with a 64 MiB
//! limit while it streams. Jira's response text never reaches an error: only its
//! status code, `Retry-After`, and fixed hints of our own.
//!
//! Requests, status errors, the size limit and the test for a restricted comment
//! are the ones `jira_content` gives the comment and attachment readers.

use crate::common::error::AppError;
use crate::domain::workspaces::import_people::{self, SourcePerson};
use crate::domain::workspaces::jira_attachments::{
    self, fetch_attachments_by_id, listed_attachments, SourceAttachment,
};
use crate::domain::workspaces::jira_content::{
    check_status, comment_is_restricted, fetch_comments_with_limits, jira_get, jira_post,
    parse_comment, read_capped, transport_error, JiraAuth, JiraComment, JiraFetchError, ReadLimits,
};
use crate::domain::workspaces::jira_sprints::{self, SyncSprint};
use crate::domain::workspaces::sync::{
    jira_source_id, normalize_priority, normalize_type, SyncIssueItem,
};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::HashSet;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

/// Longest answer Kanbrix reads from Jira.
const MAX_RESPONSE_BYTES: usize = 64 * 1024 * 1024;
/// Time one request may take, from sending it to reading the last byte.
const REQUEST_LIMIT: Duration = Duration::from_secs(25);
/// Most ids Jira Cloud returns in one search page.
const CLOUD_ID_PAGE: u64 = 5_000;
/// Page size asked from Server and Data Center; Jira may give fewer.
const SERVER_ID_PAGE: u64 = 1_000;
/// Most ids one `fetch` call takes.
pub const MAX_FETCH_IDS: usize = 100;
/// Comments Jira embeds in an issue: a list this long may have been cut short.
const EMBEDDED_COMMENT_LIMIT: usize = 20;

/// Which Jira API a site speaks.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum JiraApi {
    /// Jira Cloud, REST API v3.
    Cloud,
    /// Jira Server and Data Center, REST API v2.
    Server,
}

/// How much of an issue `fetch` asks for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Detail {
    /// Without description, priority and labels: for the scan.
    Scan,
    /// Everything that is imported.
    Full,
}

/// What the project lookup learned from Jira.
#[derive(Debug)]
pub struct JiraProject {
    /// 3 for Jira Cloud, 2 for Server and Data Center.
    pub api_version: i16,
    pub source_id: String,
    pub project_id: Option<String>,
    pub project_key: String,
    pub project_name: String,
    /// Not filled by `JiraSource::project`; see `JiraSource::count`.
    pub estimated_total: Option<i32>,
}

type MakeClient = dyn Fn() -> Pin<Box<dyn Future<Output = Result<reqwest::Client, AppError>> + Send>>
    + Send
    + Sync;

/// The client that downloads files. It has the limits of a large download, and it is made when
/// the first file is to be downloaded, once, however many steps and jobs share it: a step that
/// copies no file never resolves the address of Jira for it.
#[derive(Clone)]
pub struct DownloadClient {
    made: Arc<tokio::sync::OnceCell<reqwest::Client>>,
    make: Arc<MakeClient>,
}

impl DownloadClient {
    /// A client that exists already.
    pub fn ready(client: reqwest::Client) -> Self {
        Self::lazy(move || {
            let client = client.clone();
            async move { Ok(client) }
        })
    }

    /// A client that `make` builds when it is first needed.
    pub fn lazy<F, Fut>(make: F) -> Self
    where
        F: Fn() -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<reqwest::Client, AppError>> + Send + 'static,
    {
        Self {
            made: Arc::new(tokio::sync::OnceCell::new()),
            make: Arc::new(move || Box::pin(make())),
        }
    }

    /// The client of the file downloads of an approved site, pinned to a public address as the
    /// request that copies the files of one issue pins it.
    pub fn pinned(url: reqwest::Url) -> Self {
        Self::lazy(move || {
            let url = url.clone();
            async move { crate::domain::workspaces::sync::pinned_jira_download_client(&url).await }
        })
    }

    /// The client, made now if nobody needed it before. A client that could not be made (the
    /// address does not resolve to a public one) is tried again next time.
    pub async fn get(&self) -> Result<reqwest::Client, AppError> {
        self.made.get_or_try_init(|| (self.make)()).await.cloned()
    }
}

/// A client for one Jira site and one login. The token and the email exist only
/// here and in the requests; `Debug` hides both. A background job owns a copy: the login
/// lives in the memory of the task and nowhere else.
#[derive(Clone)]
pub struct JiraSource {
    /// Already pinned to a public address by the caller.
    pub client: reqwest::Client,
    pub base: String,
    pub api: JiraApi,
    pub email: Option<String>,
    pub token: String,
    /// Time limit of each request; 25 seconds unless a test shortens it.
    pub request_limit: Duration,
    /// The client for downloading files. Without one, files are downloaded with `client`.
    pub downloads: Option<DownloadClient>,
}

impl std::fmt::Debug for JiraSource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("JiraSource")
            .field("base", &self.base)
            .field("api", &self.api)
            .field("email", &self.email.as_ref().map(|_| "<hidden>"))
            .field("token", &"<hidden>")
            .finish_non_exhaustive()
    }
}

/// One page of issue ids.
#[derive(Debug)]
pub struct IdPage {
    pub ids: Vec<String>,
    /// The cursor for the next page; `None` after the last. For Cloud this is
    /// Jira's page token, for Server the next `startAt` as text.
    pub next: Option<String>,
    /// The number of issues, when Jira says (Server only).
    pub total: Option<u64>,
}

/// What `fetch` knows about the comments of an issue.
#[derive(Debug)]
pub enum EmbeddedComments {
    /// Every comment of the issue: fewer than 20 came with it, from the first one,
    /// all different, and Jira's total is exactly their number.
    Complete(Vec<JiraComment>),
    /// The list may be cut short: read the whole thread.
    NeedsFetch,
    /// Not asked for (a scan, or Server).
    NotRequested,
}

#[derive(Debug)]
pub struct FetchedIssue {
    /// Jira's numeric issue id.
    pub source_id: String,
    pub item: SyncIssueItem,
    /// The id of the project the issue is in now; `None` when Jira did not say, or not in a
    /// way that can be used.
    pub project_id: Option<String>,
    pub comments: EmbeddedComments,
    /// Jira sent the issue's list of files (`item.attachments`); without it nothing is known of
    /// the files the issue has.
    pub listed_files: bool,
    /// The authors of the public comments that came with the issue, complete or
    /// not, for the list of people. Restricted comments and internal notes are
    /// left out. Empty when comments were not asked for.
    pub comment_authors: Vec<SourcePerson>,
    /// The sprints the issue names, when the sprint field was asked for and could be read:
    /// `item.sprint_ids` lists their ids, `None` when the field was missing or unreadable.
    pub sprints: Vec<SyncSprint>,
}

#[derive(Debug)]
pub struct FetchedBatch {
    pub issues: Vec<FetchedIssue>,
    /// Ids Jira could not read right now (`issueErrors`): try again later. Ids
    /// that are deleted or not visible are in neither list.
    pub retriable: Vec<String>,
}

/// An issue as read from Jira's JSON, before it is told apart by API.
pub(crate) struct ParsedIssue {
    pub item: SyncIssueItem,
    /// Authors of the embedded comments, in order, repeats included.
    pub comment_authors: Vec<SourcePerson>,
    /// The sprints named in the issue's sprint field, when it was asked for and
    /// could be read. `item.sprint_ids` lists their ids.
    pub sprints: Vec<SyncSprint>,
}

/// Reads an issue's key, fields and the people around it. `None` when the issue
/// has no key. Used by the import preview and by `JiraSource::fetch`, so that
/// both read an issue in the same way. Files are read for Cloud only. The
/// sprints are read from `sprint_field`, the field the preview found; a field
/// that is missing or unreadable says nothing, so the issue keeps its sprint.
pub(crate) fn parse_issue(
    item: &Value,
    api: JiraApi,
    sprint_field: Option<&str>,
) -> Option<ParsedIssue> {
    let key = item
        .get("key")
        .and_then(Value::as_str)
        .filter(|key| !key.is_empty())?
        .to_string();
    let fields = item.get("fields").unwrap_or(&Value::Null);
    let title = fields
        .get("summary")
        .and_then(Value::as_str)
        .unwrap_or("Untitled issue")
        .to_string();
    let description = fields
        .get("description")
        .and_then(super::jira_adf::adf_to_html);
    let status = fields
        .pointer("/status/name")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let priority = normalize_priority(
        fields
            .pointer("/priority/name")
            .and_then(Value::as_str)
            .unwrap_or("medium"),
    );
    let issue_type = normalize_type(
        fields
            .pointer("/issuetype/name")
            .and_then(Value::as_str)
            .unwrap_or("task"),
    );
    let labels = fields
        .get("labels")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default();
    let reporter = fields.get("reporter").and_then(import_people::jira_person);
    // `null` is "unassigned"; a missing field or an unreadable user object stays
    // unknown so an import never clears an assignee on a guess.
    let assignee = match fields.get("assignee") {
        Some(Value::Null) => Some(None),
        Some(value) => import_people::jira_person(value).map(Some),
        None => None,
    };
    let attachments = if api == JiraApi::Cloud {
        jira_attachments::jira_attachments(fields)
    } else {
        Vec::new()
    };
    // Every author, restricted comments included: the import preview lists them all.
    // Runs use `public_comment_authors`.
    let comment_authors = comment_authors_of(fields, false);
    let found = sprint_field
        .and_then(|field| fields.get(field))
        .and_then(jira_sprints::parse_sprints);
    let sprint_ids = found
        .as_ref()
        .map(|found| found.iter().map(|s| s.external_id.clone()).collect());
    Some(ParsedIssue {
        item: SyncIssueItem {
            external_id: key,
            title,
            description,
            issue_type,
            priority,
            status,
            labels,
            reporter,
            assignee,
            attachments,
            sprint_ids,
        },
        comment_authors,
        sprints: found.unwrap_or_default(),
    })
}

/// The authors of the embedded comments, in order, repeats included. With
/// `public_only` the authors of restricted comments and internal notes are
/// skipped; a person who wrote a public comment as well is still listed for it.
/// A comment that comes twice is as restricted as its most restricted copy.
fn comment_authors_of(fields: &Value, public_only: bool) -> Vec<SourcePerson> {
    let comments = || {
        fields
            .pointer("/comment/comments")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
    };
    let comment_id = |comment: &Value| {
        comment
            .get("id")
            .and_then(Value::as_str)
            .map(str::to_string)
    };
    let restricted_ids: HashSet<String> = if public_only {
        comments()
            .filter(|comment| comment_is_restricted(comment))
            .filter_map(comment_id)
            .collect()
    } else {
        HashSet::new()
    };
    comments()
        .filter(|comment| {
            !(public_only
                && (comment_is_restricted(comment)
                    || comment_id(comment).is_some_and(|id| restricted_ids.contains(&id))))
        })
        .filter_map(|comment| comment.get("author").and_then(import_people::jira_person))
        .collect()
}

/// The comments that came with an issue (`fields.comment`). They are complete only when Jira
/// says the list starts at the first comment and how many comments the issue has, and the list
/// holds exactly that many different comments. Anything else may be a part of the thread.
fn embedded_comments(fields: &Value) -> EmbeddedComments {
    let Some(comment) = fields.get("comment").filter(|value| value.is_object()) else {
        return EmbeddedComments::NeedsFetch;
    };
    let Some(list) = comment.get("comments").and_then(Value::as_array) else {
        return EmbeddedComments::NeedsFetch;
    };
    let starts_at_first = comment
        .get("startAt")
        .is_none_or(|start| start.as_u64() == Some(0));
    let total = comment.get("total").and_then(Value::as_u64);
    if list.len() >= EMBEDDED_COMMENT_LIMIT || !starts_at_first || total != Some(list.len() as u64)
    {
        return EmbeddedComments::NeedsFetch;
    }
    // A comment that cannot be read is found again when the thread is read, where
    // it fails that one issue and not the whole batch.
    let Ok(comments) = list
        .iter()
        .map(parse_comment)
        .collect::<Result<Vec<_>, _>>()
    else {
        return EmbeddedComments::NeedsFetch;
    };
    let distinct: HashSet<&str> = comments.iter().map(|comment| comment.id.as_str()).collect();
    if distinct.len() != comments.len() {
        return EmbeddedComments::NeedsFetch;
    }
    EmbeddedComments::Complete(comments)
}

/// Jira ids are digits. Every id is checked before it goes into JQL or a body.
pub(crate) fn is_numeric_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= 19 && id.bytes().all(|b| b.is_ascii_digit())
}

fn refuse(what: &str) -> JiraFetchError {
    JiraFetchError::Http(400, format!("invalid {what}"))
}

fn invalid_response(what: &str) -> JiraFetchError {
    JiraFetchError::Http(200, format!("invalid Jira response: {what}"))
}

fn check_ids(ids: &[String]) -> Result<(), JiraFetchError> {
    if ids.iter().all(|id| is_numeric_id(id)) {
        Ok(())
    } else {
        Err(refuse("issue id"))
    }
}

fn json_string(value: &Value, field: &str) -> Option<String> {
    value.get(field).and_then(Value::as_str).map(str::to_string)
}

impl JiraSource {
    pub fn new(
        client: reqwest::Client,
        base: &str,
        api: JiraApi,
        email: Option<String>,
        token: String,
    ) -> Self {
        Self {
            client,
            base: base.trim_end_matches('/').to_string(),
            api,
            email,
            token,
            request_limit: REQUEST_LIMIT,
            downloads: None,
        }
    }

    /// The client that downloads files: the one given, made once, or else the client of the source.
    pub async fn download_client(&self) -> Result<reqwest::Client, AppError> {
        match &self.downloads {
            Some(downloads) => downloads.get().await,
            None => Ok(self.client.clone()),
        }
    }

    /// Downloads one file with `client` (from `download_client`), as the request that copies the
    /// files of one issue does: no more than `max_bytes`, no redirect.
    pub async fn download(
        &self,
        client: &reqwest::Client,
        id: &str,
        max_bytes: usize,
    ) -> Result<(bytes::Bytes, Option<String>), JiraFetchError> {
        jira_attachments::download_attachment(client, &self.base, &self.auth(), id, max_bytes).await
    }

    /// The same source, with the client that downloads files.
    pub fn with_downloads(mut self, downloads: DownloadClient) -> Self {
        self.downloads = Some(downloads);
        self
    }

    fn auth(&self) -> JiraAuth<'_> {
        JiraAuth {
            email: self.email.as_deref(),
            token: &self.token,
        }
    }

    /// Which account this is, for the rows of one run: a SHA-256 over the run's id and the email in
    /// lower case. Two logins of one account give the same value, also with another token, and the
    /// value says nothing outside the run. `None` without an email: a token alone does not say whose
    /// it is.
    pub fn reader(&self, run_id: uuid::Uuid) -> Option<String> {
        let email = self.email.as_deref()?.trim().to_lowercase();
        if email.is_empty() {
            return None;
        }
        let mut hash = Sha256::new();
        hash.update(run_id.as_bytes());
        hash.update(email.as_bytes());
        Some(hex::encode(hash.finalize()))
    }

    /// Sends a request and reads its JSON answer: within the time limit, with
    /// the size limit applied while the body streams.
    async fn call(&self, request: reqwest::RequestBuilder) -> Result<Value, JiraFetchError> {
        match tokio::time::timeout(self.request_limit, self.read(request)).await {
            Ok(result) => result,
            Err(_) => Err(JiraFetchError::Timeout),
        }
    }

    async fn read(&self, request: reqwest::RequestBuilder) -> Result<Value, JiraFetchError> {
        let response = request.send().await.map_err(transport_error)?;
        let response = check_status(
            response,
            "The account may not be allowed to see this.",
            "Jira could not find this.",
        )?;
        let body = read_capped(response, MAX_RESPONSE_BYTES)
            .await?
            .ok_or(JiraFetchError::TooLarge)?;
        serde_json::from_slice(&body).map_err(|_| invalid_response("not JSON"))
    }

    fn url(&self, path: &str) -> String {
        format!("{}{path}", self.base)
    }

    /// Looks the project up: API v3, then v2 when v3 does not know it (and v2
    /// only for a Server source). A failure other than 404 is returned as it is.
    pub async fn project(&self, key: &str) -> Result<JiraProject, JiraFetchError> {
        if key.is_empty() || !key.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
            return Err(refuse("project key"));
        }
        let auth = self.auth();
        let mut api_version = if self.api == JiraApi::Cloud { 3 } else { 2 };
        let mut result = self
            .call(jira_get(
                &self.client,
                &self.url(&format!("/rest/api/{api_version}/project/{key}")),
                &auth,
            ))
            .await;
        if api_version == 3 && matches!(result, Err(JiraFetchError::Http(404, _))) {
            api_version = 2;
            result = self
                .call(jira_get(
                    &self.client,
                    &self.url(&format!("/rest/api/2/project/{key}")),
                    &auth,
                ))
                .await;
        }
        let project = result?;
        let project_id = json_string(&project, "id").filter(|id| !id.is_empty());
        let text = |field: &str| {
            json_string(&project, field)
                .filter(|value| !value.is_empty())
                .unwrap_or_else(|| key.to_string())
        };
        Ok(JiraProject {
            api_version,
            source_id: jira_source_id(&self.base, &project, key),
            project_id,
            project_key: text("key"),
            project_name: text("name"),
            estimated_total: None,
        })
    }

    /// The id of the site's sprint field, found as the import preview finds it. `Ok(None)`:
    /// the site answered and has no such field. An error: the field is not known.
    pub async fn sprint_field(&self) -> Result<Option<String>, JiraFetchError> {
        let auth = self.auth();
        let version = if self.api == JiraApi::Cloud { 3 } else { 2 };
        let fields = self
            .call(jira_get(
                &self.client,
                &self.url(&format!("/rest/api/{version}/field")),
                &auth,
            ))
            .await?;
        Ok(jira_sprints::sprint_field_id(&fields))
    }

    /// The number of issues in a project: Cloud's approximate count, Server's
    /// search total.
    pub async fn count(&self, project_id: &str) -> Result<u64, JiraFetchError> {
        if !is_numeric_id(project_id) {
            return Err(refuse("project id"));
        }
        let auth = self.auth();
        match self.api {
            JiraApi::Cloud => {
                let answer = self
                    .call(
                        jira_post(
                            &self.client,
                            &self.url("/rest/api/3/search/approximate-count"),
                            &auth,
                        )
                        .json(&json!({"jql": format!("project = {project_id}")})),
                    )
                    .await?;
                answer
                    .get("count")
                    .and_then(Value::as_u64)
                    .ok_or_else(|| invalid_response("no count"))
            }
            JiraApi::Server => {
                let answer = self
                    .call(
                        jira_post(&self.client, &self.url("/rest/api/2/search"), &auth).json(
                            &json!({
                                "jql": format!("project = {project_id}"),
                                "startAt": 0,
                                "maxResults": 0,
                                "fields": ["id"],
                            }),
                        ),
                    )
                    .await?;
                answer
                    .get("total")
                    .and_then(Value::as_u64)
                    .ok_or_else(|| invalid_response("no total"))
            }
        }
    }

    /// One page of the project's issue ids, newest key first (`ORDER BY key
    /// DESC`). `cursor` is the `next` of the previous page.
    ///
    /// On Cloud a 400 for a page token that was sent is `ExpiredCursor`: Jira
    /// refuses a token that is invalid or older than 7 days.
    pub async fn list_ids(
        &self,
        project_id: &str,
        cursor: Option<&str>,
    ) -> Result<IdPage, JiraFetchError> {
        if !is_numeric_id(project_id) {
            return Err(refuse("project id"));
        }
        let jql = format!("project = {project_id} ORDER BY key DESC");
        match self.api {
            JiraApi::Cloud => self.list_ids_cloud(&jql, cursor).await,
            JiraApi::Server => self.list_ids_server(&jql, cursor).await,
        }
    }

    async fn list_ids_cloud(
        &self,
        jql: &str,
        cursor: Option<&str>,
    ) -> Result<IdPage, JiraFetchError> {
        let mut body = json!({"jql": jql, "fields": ["id"], "maxResults": CLOUD_ID_PAGE});
        if let Some(token) = cursor {
            body["nextPageToken"] = json!(token);
        }
        let auth = self.auth();
        let answer = self
            .call(jira_post(&self.client, &self.url("/rest/api/3/search/jql"), &auth).json(&body))
            .await
            .map_err(|error| match error {
                JiraFetchError::Http(400, _) if cursor.is_some() => JiraFetchError::ExpiredCursor,
                other => other,
            })?;
        let ids = issue_ids(&answer)?;
        // `isLast: true` is the end, whatever else comes with it.
        let last = answer.get("isLast").and_then(Value::as_bool) == Some(true);
        let next = json_string(&answer, "nextPageToken").filter(|token| !token.is_empty() && !last);
        if next.as_deref() == cursor && next.is_some() {
            return Err(invalid_response("repeated page token"));
        }
        // Otherwise only a missing token is the end: Jira may send a page without
        // issues and still have more.
        Ok(IdPage {
            ids,
            next,
            total: None,
        })
    }

    async fn list_ids_server(
        &self,
        jql: &str,
        cursor: Option<&str>,
    ) -> Result<IdPage, JiraFetchError> {
        let start_at = match cursor {
            None => 0,
            Some(text) if is_numeric_id(text) => {
                text.parse::<u64>().map_err(|_| refuse("cursor"))?
            }
            Some(_) => return Err(refuse("cursor")),
        };
        let auth = self.auth();
        let answer = self
            .call(
                jira_post(&self.client, &self.url("/rest/api/2/search"), &auth).json(&json!({
                    "jql": jql,
                    "startAt": start_at,
                    "maxResults": SERVER_ID_PAGE,
                    "fields": ["id"],
                })),
            )
            .await?;
        let ids = issue_ids(&answer)?;
        let total = answer.get("total").and_then(Value::as_u64);
        // The size Jira really used, which may be below the one asked for.
        let page_size = answer.get("maxResults").and_then(Value::as_u64);
        let next_start = start_at + ids.len() as u64;
        let last = ids.is_empty()
            || match total {
                Some(total) => next_start >= total,
                None => page_size.is_some_and(|size| (ids.len() as u64) < size),
            };
        Ok(IdPage {
            ids,
            next: (!last).then(|| next_start.to_string()),
            total,
        })
    }

    /// Reads up to 100 issues by id. Ids Jira does not return (deleted, or not
    /// visible to this account) are simply absent from the result; ids Jira
    /// could not read right now are in `retriable`.
    ///
    /// `sprint_field` is the id of the site's sprint field, when the caller wants the sprints
    /// of the issues: it is asked for, and each issue carries the sprints it names.
    pub async fn fetch(
        &self,
        ids: &[String],
        detail: Detail,
        sprint_field: Option<&str>,
    ) -> Result<FetchedBatch, JiraFetchError> {
        if ids.len() > MAX_FETCH_IDS {
            return Err(refuse("number of issues"));
        }
        check_ids(ids)?;
        if ids.is_empty() {
            return Ok(FetchedBatch {
                issues: Vec::new(),
                retriable: Vec::new(),
            });
        }
        match self.api {
            JiraApi::Cloud => self.fetch_cloud(ids, detail, sprint_field).await,
            JiraApi::Server => self.fetch_server(ids, detail, sprint_field).await,
        }
    }

    /// Every comment of one issue, by Jira's numeric id (Jira takes the id where it takes the
    /// key), with the reader and the limits of the comments endpoint. A thread is never returned
    /// in part. Cloud only: Server runs have no comments.
    pub async fn comments(
        &self,
        issue_id: &str,
        limits: &ReadLimits,
    ) -> Result<Vec<JiraComment>, JiraFetchError> {
        if !is_numeric_id(issue_id) {
            return Err(refuse("issue id"));
        }
        fetch_comments_with_limits(&self.client, &self.base, &self.auth(), issue_id, limits).await
    }

    /// The files Jira lists on an issue, by Jira's numeric id; `None` when the answer holds no
    /// list. Cloud only, like `comments`.
    pub async fn attachments(
        &self,
        issue_id: &str,
    ) -> Result<Option<Vec<SourceAttachment>>, JiraFetchError> {
        if !is_numeric_id(issue_id) {
            return Err(refuse("issue id"));
        }
        let auth = self.auth();
        let read = fetch_attachments_by_id(&self.client, &self.base, &auth, issue_id);
        match tokio::time::timeout(self.request_limit, read).await {
            Ok(result) => result,
            Err(_) => Err(JiraFetchError::Timeout),
        }
    }

    /// The numeric id of the project the issue is in now, by the issue's numeric id, which stays
    /// the same when the issue moves. `None` when Jira does not say it; a 404 error when the issue
    /// is gone or not visible. Cloud only, like `comments`.
    pub async fn project_of(&self, issue_id: &str) -> Result<Option<String>, JiraFetchError> {
        if !is_numeric_id(issue_id) {
            return Err(refuse("issue id"));
        }
        let auth = self.auth();
        let issue = self
            .call(jira_get(
                &self.client,
                &self.url(&format!("/rest/api/3/issue/{issue_id}?fields=project")),
                &auth,
            ))
            .await?;
        Ok(
            project_id_of(&issue)
                .filter(|_| json_string(&issue, "id").as_deref() == Some(issue_id)),
        )
    }

    async fn fetch_cloud(
        &self,
        ids: &[String],
        detail: Detail,
        sprint_field: Option<&str>,
    ) -> Result<FetchedBatch, JiraFetchError> {
        let mut fields = vec![
            "summary",
            "issuetype",
            "status",
            "reporter",
            "assignee",
            "attachment",
            "comment",
            "project",
        ];
        if detail == Detail::Full {
            fields.extend(["description", "priority", "labels"]);
        }
        fields.extend(sprint_field);
        let auth = self.auth();
        let answer = self
            .call(
                jira_post(
                    &self.client,
                    &self.url("/rest/api/3/issue/bulkfetch"),
                    &auth,
                )
                .json(&json!({"issueIdsOrKeys": ids, "fields": fields})),
            )
            .await?;
        let asked: HashSet<&str> = ids.iter().map(String::as_str).collect();
        // Only what was asked for, once each, as `fetch_server` does.
        let mut got: HashSet<String> = HashSet::new();
        let issues = answer
            .get("issues")
            .and_then(Value::as_array)
            .ok_or_else(|| invalid_response("no issues list"))?
            .iter()
            // An item without an id is let through to fail as invalid.
            .filter(|item| match json_string(item, "id") {
                Some(id) => asked.contains(id.as_str()) && got.insert(id),
                None => true,
            })
            .map(|item| fetched_issue(item, JiraApi::Cloud, detail, sprint_field))
            .collect::<Result<Vec<_>, _>>()?;
        let retriable = answer
            .get("issueErrors")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|error| error.get("id").and_then(Value::as_str))
            .filter(|id| asked.contains(id))
            .map(str::to_string)
            .collect();
        Ok(FetchedBatch { issues, retriable })
    }

    async fn fetch_server(
        &self,
        ids: &[String],
        detail: Detail,
        sprint_field: Option<&str>,
    ) -> Result<FetchedBatch, JiraFetchError> {
        let mut found: Vec<Value> = Vec::new();
        let mut work = vec![ids.to_vec()];
        while let Some(group) = work.pop() {
            match self.server_search(&group, detail, sprint_field).await {
                Ok((issues, page_size)) => {
                    let asked: HashSet<&str> = group.iter().map(String::as_str).collect();
                    let mut got: HashSet<String> = HashSet::new();
                    for issue in issues {
                        let Some(id) = json_string(&issue, "id") else {
                            continue;
                        };
                        if asked.contains(id.as_str()) && got.insert(id) {
                            found.push(issue);
                        }
                    }
                    // Jira answered with a smaller page than asked for: the
                    // ids it left out are asked for again, while that makes progress.
                    if page_size.is_some_and(|size| size < group.len() as u64) && !got.is_empty() {
                        let rest: Vec<String> =
                            group.into_iter().filter(|id| !got.contains(id)).collect();
                        if !rest.is_empty() {
                            work.push(rest);
                        }
                    }
                }
                // One deleted issue fails the whole search: split to find it.
                Err(JiraFetchError::Http(400, _)) if group.len() > 1 => {
                    let (left, right) = group.split_at(group.len() / 2);
                    work.push(right.to_vec());
                    work.push(left.to_vec());
                }
                // A single id that gets 400 is gone only when Jira says so: a
                // search that is refused whatever the id would otherwise skip
                // every issue. Then the whole fetch fails with that 400.
                Err(refused @ JiraFetchError::Http(400, _)) => {
                    match self.server_issue_exists(&group[0]).await {
                        Err(JiraFetchError::Http(404, _)) => {}
                        Ok(()) => return Err(refused),
                        Err(other) => return Err(other),
                    }
                }
                Err(other) => return Err(other),
            }
        }
        let issues = found
            .iter()
            .map(|item| fetched_issue(item, JiraApi::Server, detail, sprint_field))
            .collect::<Result<Vec<_>, _>>()?;
        Ok(FetchedBatch {
            issues,
            retriable: Vec::new(),
        })
    }

    /// `GET /rest/api/2/issue/{id}?fields=id`: `Ok` when the issue is there, a
    /// 404 error when it is gone.
    async fn server_issue_exists(&self, id: &str) -> Result<(), JiraFetchError> {
        let auth = self.auth();
        self.call(jira_get(
            &self.client,
            &self.url(&format!("/rest/api/2/issue/{id}?fields=id")),
            &auth,
        ))
        .await
        .map(|_| ())
    }

    /// One `id in (...)` search: the issues and the page size Jira used.
    async fn server_search(
        &self,
        ids: &[String],
        detail: Detail,
        sprint_field: Option<&str>,
    ) -> Result<(Vec<Value>, Option<u64>), JiraFetchError> {
        // Comments and files are not copied from Server, so they are not asked for.
        let mut fields = vec![
            "summary",
            "issuetype",
            "status",
            "reporter",
            "assignee",
            "project",
        ];
        if detail == Detail::Full {
            fields.extend(["description", "priority", "labels"]);
        }
        fields.extend(sprint_field);
        let auth = self.auth();
        let answer = self
            .call(
                jira_post(&self.client, &self.url("/rest/api/2/search"), &auth).json(&json!({
                    "jql": format!("id in ({})", ids.join(",")),
                    "startAt": 0,
                    "maxResults": ids.len(),
                    "fields": fields,
                })),
            )
            .await?;
        let issues = answer
            .get("issues")
            .and_then(Value::as_array)
            .ok_or_else(|| invalid_response("no issues list"))?
            .clone();
        Ok((issues, answer.get("maxResults").and_then(Value::as_u64)))
    }
}

/// The `id` of every issue in a search answer.
fn issue_ids(answer: &Value) -> Result<Vec<String>, JiraFetchError> {
    answer
        .get("issues")
        .and_then(Value::as_array)
        .ok_or_else(|| invalid_response("no issues list"))?
        .iter()
        .map(|issue| {
            json_string(issue, "id")
                .filter(|id| is_numeric_id(id))
                .ok_or_else(|| invalid_response("issue without a usable id"))
        })
        .collect()
}

/// The id of the project an issue says it is in. An id that is not a number says nothing.
fn project_id_of(issue: &Value) -> Option<String> {
    issue
        .pointer("/fields/project")
        .and_then(|project| json_string(project, "id"))
        .filter(|id| is_numeric_id(id))
}

fn fetched_issue(
    item: &Value,
    api: JiraApi,
    detail: Detail,
    sprint_field: Option<&str>,
) -> Result<FetchedIssue, JiraFetchError> {
    let source_id = json_string(item, "id")
        .filter(|id| is_numeric_id(id))
        .ok_or_else(|| invalid_response("issue without a usable id"))?;
    let parsed = parse_issue(item, api, sprint_field)
        .ok_or_else(|| invalid_response("issue without a key"))?;
    let comments = match (api, detail) {
        (JiraApi::Cloud, Detail::Full) => {
            embedded_comments(item.get("fields").unwrap_or(&Value::Null))
        }
        _ => EmbeddedComments::NotRequested,
    };
    Ok(FetchedIssue {
        source_id,
        item: parsed.item,
        project_id: project_id_of(item),
        comments,
        listed_files: item.get("fields").and_then(listed_attachments).is_some(),
        // Runs keep people on screen for other admins: only those a reader of
        // the public thread would see.
        comment_authors: comment_authors_of(item.get("fields").unwrap_or(&Value::Null), true),
        sprints: parsed.sprints,
    })
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[tokio::test]
    async fn the_download_client_is_made_when_first_asked_for_and_then_shared() {
        let made = Arc::new(AtomicUsize::new(0));
        let counted = made.clone();
        let downloads = DownloadClient::lazy(move || {
            counted.fetch_add(1, Ordering::SeqCst);
            async { Ok(reqwest::Client::new()) }
        });
        let shared = downloads.clone();
        assert_eq!(
            made.load(Ordering::SeqCst),
            0,
            "nothing is made before it is needed"
        );
        downloads.get().await.unwrap();
        downloads.get().await.unwrap();
        shared.get().await.unwrap();
        assert_eq!(made.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn a_download_client_that_could_not_be_made_is_tried_again_next_time() {
        let tries = Arc::new(AtomicUsize::new(0));
        let counted = tries.clone();
        let downloads = DownloadClient::lazy(move || {
            let attempt = counted.fetch_add(1, Ordering::SeqCst);
            async move {
                if attempt == 0 {
                    Err(AppError::BadRequest("the address did not resolve".into()))
                } else {
                    Ok(reqwest::Client::new())
                }
            }
        });
        assert!(downloads.get().await.is_err());
        assert!(downloads.get().await.is_ok());
        assert_eq!(tries.load(Ordering::SeqCst), 2);
    }

    use super::*;

    fn comment(id: &str, account: &str, extra: Value) -> Value {
        let mut value = json!({
            "id": id,
            "author": {"accountId": account, "displayName": account},
            "created": "2024-03-05T10:00:00.000+0000",
        });
        for (key, field) in extra.as_object().into_iter().flatten() {
            value[key] = field.clone();
        }
        value
    }

    fn issue(comments: Vec<Value>) -> Value {
        json!({"id": "100001", "key": "KEY-1", "fields": {
            "summary": "An issue",
            "comment": {"comments": comments, "total": comments.len()},
        }})
    }

    fn authors(issue: &Value) -> Vec<String> {
        fetched_issue(issue, JiraApi::Cloud, Detail::Scan, None)
            .unwrap()
            .comment_authors
            .into_iter()
            .map(|person| person.account_id)
            .collect()
    }

    #[test]
    fn authors_of_restricted_comments_are_left_out() {
        let item = issue(vec![
            comment("1", "null-visibility", json!({"visibility": null})),
            comment("2", "no-visibility", json!({})),
            comment("3", "empty-visibility", json!({"visibility": {}})),
            comment(
                "4",
                "role-visibility",
                json!({"visibility": {"type": "role", "value": "Member"}}),
            ),
        ]);
        assert_eq!(authors(&item), ["null-visibility", "no-visibility"]);
    }

    #[test]
    fn authors_of_internal_notes_are_left_out() {
        let item = issue(vec![
            comment("1", "missing", json!({})),
            comment("2", "public", json!({"jsdPublic": true})),
            comment("3", "internal", json!({"jsdPublic": false})),
        ]);
        assert_eq!(authors(&item), ["missing", "public"]);
    }

    #[test]
    fn a_person_with_a_restricted_and_a_public_comment_is_kept() {
        let item = issue(vec![
            comment("1", "jane", json!({"visibility": {"type": "role"}})),
            comment("2", "jane", json!({})),
            comment("3", "john", json!({"jsdPublic": false})),
        ]);
        assert_eq!(authors(&item), ["jane"]);
    }

    #[test]
    fn the_preview_parser_still_reports_every_comment_author() {
        let item = issue(vec![
            comment("1", "restricted", json!({"visibility": {"type": "role"}})),
            comment("2", "internal", json!({"jsdPublic": false})),
            comment("3", "public", json!({})),
        ]);
        let parsed = parse_issue(&item, JiraApi::Cloud, None).unwrap();
        let names: Vec<&str> = parsed
            .comment_authors
            .iter()
            .map(|person| person.account_id.as_str())
            .collect();
        assert_eq!(names, ["restricted", "internal", "public"]);
    }

    /// An issue's `fields` with the given embedded comments and the paging fields around them.
    fn embedded(comments: Vec<Value>, total: Option<u64>, start_at: Option<u64>) -> Value {
        let mut list = json!({"comments": comments});
        if let Some(total) = total {
            list["total"] = json!(total);
        }
        if let Some(start_at) = start_at {
            list["startAt"] = json!(start_at);
        }
        json!({"comment": list})
    }

    fn is_complete(fields: &Value) -> bool {
        matches!(embedded_comments(fields), EmbeddedComments::Complete(_))
    }

    #[test]
    fn a_list_is_complete_when_its_ids_are_distinct_and_the_total_confirms_them() {
        let two = || vec![comment("1", "a", json!({})), comment("2", "b", json!({}))];
        assert!(is_complete(&embedded(two(), Some(2), None)));
        assert!(is_complete(&embedded(two(), Some(2), Some(0))));
        assert!(is_complete(&embedded(Vec::new(), Some(0), None)));
    }

    #[test]
    fn a_list_with_the_same_comment_twice_is_not_complete_even_when_the_total_matches() {
        let twice = vec![comment("1", "a", json!({})), comment("1", "a", json!({}))];
        assert!(!is_complete(&embedded(twice, Some(2), None)));
    }

    #[test]
    fn a_list_without_a_total_is_not_complete() {
        let one = vec![comment("1", "a", json!({}))];
        assert!(!is_complete(&embedded(one, None, None)));
        assert!(!is_complete(&embedded(Vec::new(), None, None)));
    }

    #[test]
    fn a_list_that_does_not_start_at_the_first_comment_is_not_complete() {
        let one = || vec![comment("1", "a", json!({}))];
        assert!(!is_complete(&embedded(one(), Some(1), Some(5))));
    }

    #[test]
    fn a_list_whose_total_differs_from_its_length_is_not_complete() {
        let one = || vec![comment("1", "a", json!({}))];
        assert!(!is_complete(&embedded(one(), Some(2), None)));
        assert!(!is_complete(&embedded(one(), Some(0), None)));
    }

    #[test]
    fn the_author_of_a_comment_restricted_in_one_copy_is_left_out() {
        let restricted = || comment("7", "jane", json!({"visibility": {"type": "role"}}));
        let public = || comment("7", "jane", json!({}));
        let other = || comment("8", "john", json!({}));
        assert_eq!(
            authors(&issue(vec![restricted(), public(), other()])),
            ["john"]
        );
        assert_eq!(
            authors(&issue(vec![public(), restricted(), other()])),
            ["john"]
        );
    }

    #[test]
    fn a_project_without_a_usable_id_is_not_reported() {
        let project_id = |project: Value| {
            let mut item = issue(Vec::new());
            item["fields"]["project"] = project;
            fetched_issue(&item, JiraApi::Cloud, Detail::Scan, None)
                .unwrap()
                .project_id
        };
        assert_eq!(project_id(json!({"id": "10000"})), Some("10000".into()));
        for unusable in [
            json!(null),
            json!({}),
            json!({"id": 10000}),
            json!({"id": ""}),
        ] {
            assert_eq!(project_id(unusable.clone()), None, "{unusable}");
        }
        let without =
            fetched_issue(&issue(Vec::new()), JiraApi::Cloud, Detail::Scan, None).unwrap();
        assert_eq!(without.project_id, None);
    }

    #[test]
    fn an_internal_note_in_the_embedded_list_is_a_restricted_comment() {
        let fields = |comments: Vec<Value>| issue(comments)["fields"].clone();
        let EmbeddedComments::Complete(list) = embedded_comments(&fields(vec![
            comment("1", "a", json!({"jsdPublic": true})),
            comment("2", "b", json!({"jsdPublic": false})),
            comment("3", "c", json!({})),
        ])) else {
            panic!("the list is complete");
        };
        let restricted: Vec<(&str, bool)> = list
            .iter()
            .map(|comment| (comment.id.as_str(), comment.restricted))
            .collect();
        assert_eq!(restricted, [("1", false), ("2", true), ("3", false)]);
        assert!(list[1].author.is_none() && list[1].body_html.is_none());
    }

    #[test]
    fn a_reader_is_the_same_for_one_account_in_one_run_and_never_shows_the_email() {
        let source = |email: Option<&str>, token: &str| {
            JiraSource::new(
                reqwest::Client::new(),
                "https://example.atlassian.net",
                JiraApi::Cloud,
                email.map(str::to_string),
                token.to_string(),
            )
        };
        let run = uuid::Uuid::from_u128(1);
        let jane = source(Some("jane@example.test"), "one")
            .reader(run)
            .unwrap();
        assert_eq!(
            source(Some(" Jane@Example.test"), "two").reader(run),
            Some(jane.clone())
        );
        assert_ne!(
            source(Some("john@example.test"), "one").reader(run),
            Some(jane.clone())
        );
        assert_ne!(
            source(Some("jane@example.test"), "one").reader(uuid::Uuid::from_u128(2)),
            Some(jane.clone())
        );
        assert!(jane.len() == 64 && jane.bytes().all(|b| b.is_ascii_hexdigit()));
        for email in [None, Some(" ")] {
            assert_eq!(source(email, "one").reader(run), None);
        }
    }
}
