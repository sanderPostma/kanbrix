use crate::common::auth::{verify_workspace_membership, AuthenticatedUser};
use crate::common::error::AppError;
use crate::common::outbound::pin_public_destination;
use crate::common::state::AppState;
use crate::domain::issues::key_history;
use crate::domain::workspaces::import_numbers::{key_issue_number, IssueNumbers};
use crate::domain::workspaces::import_people::{self, PersonMatch, SourcePerson};
use crate::domain::workspaces::jira_attachments::{self, SourceAttachment};
use crate::domain::workspaces::jira_content::{jira_get, JiraAuth};
use crate::domain::workspaces::jira_sprints::{self, SprintImport, SprintsSkipped, SyncSprint};
use axum::{
    extract::{Path, State},
    http::HeaderMap,
    Json,
};
use chrono::{DateTime, Datelike, NaiveDateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeSet, HashMap, HashSet};
use std::time::Duration;
use uuid::Uuid;

const MAX_SYNC_PAGES: usize = 100;

#[derive(Deserialize)]
pub struct SyncPreviewRequest {
    pub provider: String,
    pub base_url: Option<String>,
    pub email: Option<String>,
    pub token: String,
    pub target: String,
}

#[derive(Serialize, Deserialize, Clone)]
pub struct SyncIssueItem {
    pub external_id: String,
    pub title: String,
    pub description: Option<String>,
    pub issue_type: String,
    pub priority: String,
    pub status: String,
    #[serde(default)]
    pub labels: Vec<String>,
    /// Jira IDs of every sprint the issue was in; `None` when the source says nothing about sprints.
    #[serde(default)]
    pub sprint_ids: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reporter: Option<SourcePerson>,
    /// Three states: field absent = unknown (leave assignees alone), `null` =
    /// unassigned in the source, a person = match it to a member.
    #[serde(
        default,
        deserialize_with = "present_or_null",
        skip_serializing_if = "Option::is_none"
    )]
    pub assignee: Option<Option<SourcePerson>>,
    /// Files attached in the source; only Jira Cloud fills this.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub attachments: Vec<SourceAttachment>,
}

/// Keeps an explicit `null` apart from a missing field: with `default`, a
/// missing field gives `None` and anything present, `null` included, `Some`.
fn present_or_null<'de, D, T>(deserializer: D) -> Result<Option<Option<T>>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Deserialize<'de>,
{
    Option::<T>::deserialize(deserializer).map(Some)
}

#[derive(Serialize)]
pub struct SyncPreviewResponse {
    pub provider: String,
    pub source_id: String,
    pub project_name: String,
    pub project_key: String,
    pub description: Option<String>,
    pub statuses: Vec<String>,
    pub issues: Vec<SyncIssueItem>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub people: Vec<PersonMatch>,
    /// True when Kanbrix can copy issue content (comments) from the source after
    /// the import: only a Jira Cloud preview (REST API v3). Omitted when false.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub content_copy: bool,
    /// `None` when the source has no sprints or Jira would not say which field holds them.
    pub sprints: Option<Vec<SyncSprint>>,
}

/// Largest accepted import request. The client sends every previewed issue, with
/// rich-text descriptions, in one request; axum's 2 MiB default is too small for a
/// few hundred issues.
pub const MAX_IMPORT_BYTES: usize = 32 * 1024 * 1024;

#[derive(Deserialize)]
pub struct SyncImportRequest {
    pub target_project_id: Option<Uuid>,
    pub source_id: Option<String>,
    pub project_name: String,
    pub project_key: String,
    pub description: Option<String>,
    #[serde(default)]
    pub status_map: HashMap<String, String>,
    pub status_mapping: Option<ImportStatusMapping>,
    pub issues: Vec<SyncIssueItem>,
    #[serde(default)]
    pub sprints: Option<Vec<SyncSprint>>,
    /// Keep source issue numbers (Jira `KEY-340` becomes issue 340). When false, issues are
    /// numbered sequentially in import order.
    #[serde(default = "default_true")]
    pub keep_source_ids: bool,
}

fn default_true() -> bool {
    true
}

#[derive(Deserialize)]
pub struct ImportStatusMapping {
    workflow_revision: i64,
    status_ids: HashMap<String, Uuid>,
}

/// A new issue that could not get the number of its source key because it was in use.
#[derive(Serialize)]
pub struct NumberCollision {
    /// Position in the request, counted like `outcomes`.
    pub row: usize,
    pub external_id: String,
    pub issue_id: Uuid,
    pub requested_number: i32,
    pub assigned_number: i32,
}

#[derive(Serialize)]
pub struct SyncImportResponse {
    pub project_id: Uuid,
    pub project_key: String,
    pub imported_count: usize,
    pub updated_count: usize,
    pub outcomes: Vec<serde_json::Value>,
    pub skipped_count: usize,
    pub unknown_source_count: usize,
    pub sprint_count: usize,
    /// Why the sprints were left out; `null` when they were not.
    pub sprints_skipped: Option<SprintsSkipped>,
    /// In import order.
    pub number_collisions: Vec<NumberCollision>,
}

fn normalize_key(raw: &str) -> String {
    let cleaned: String = raw
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .map(|c| c.to_ascii_uppercase())
        .take(10)
        .collect();
    if cleaned.len() >= 2 {
        cleaned
    } else {
        "SYNC".to_string()
    }
}

fn normalize_priority(raw: &str) -> String {
    match raw.trim().to_ascii_lowercase().as_str() {
        "highest" | "critical" | "urgent" | "p0" => "critical".to_string(),
        "high" | "p1" => "high".to_string(),
        "low" | "lowest" | "p3" | "p4" => "low".to_string(),
        _ => "medium".to_string(),
    }
}

fn normalize_type(raw: &str) -> String {
    match raw.trim().to_ascii_lowercase().as_str() {
        "bug" | "defect" | "incident" => "bug".to_string(),
        "story" | "feature" | "enhancement" => "feature".to_string(),
        "epic" => "epic".to_string(),
        _ => "task".to_string(),
    }
}

fn http_client() -> Result<reqwest::Client, AppError> {
    reqwest::Client::builder()
        .timeout(Duration::from_secs(15))
        .user_agent("Kanbrix-Sync/1.0")
        .build()
        .map_err(|_| AppError::Internal("Failed to initialize HTTP client".into()))
}

pub async fn preview(
    user: AuthenticatedUser,
    State(state): State<AppState>,
    Path(ws): Path<Uuid>,
    Json(req): Json<SyncPreviewRequest>,
) -> Result<Json<SyncPreviewResponse>, AppError> {
    let role = verify_workspace_membership(&state.pool, ws, user.id).await?;
    if !role.can_manage_workspace() {
        return Err(AppError::Forbidden("Administrator access required".into()));
    }
    crate::domain::workspaces::configuration::permit(
        &state.pool,
        ws,
        role.to_str(),
        "manage_integrations",
    )
    .await?;

    let token = req.token.trim();
    let target = req.target.trim();
    if token.is_empty() || target.is_empty() {
        return Err(AppError::BadRequest(
            "API token and project/repository target are required".into(),
        ));
    }

    let client = http_client()?;
    let mut result = match req.provider.trim().to_ascii_lowercase().as_str() {
        "jira" => {
            let allowed_origins: Vec<String> = sqlx::query_scalar(
                "SELECT jira_allowed_origins FROM integration_settings WHERE workspace_id = $1",
            )
            .bind(ws)
            .fetch_optional(&state.pool)
            .await?
            .unwrap_or_default();
            preview_jira(
                req.base_url.as_deref(),
                &allowed_origins,
                req.email.as_deref(),
                token,
                target,
            )
            .await?
        }
        "github" => preview_github(&client, token, target).await?,
        "linear" => preview_linear(&client, token, target).await?,
        "forgejo" | "gitea" => preview_forgejo(req.base_url.as_deref(), token, target).await?,
        _ => {
            return Err(AppError::BadRequest(
                "Unsupported sync provider. Use jira, github, linear, forgejo, or gitea.".into(),
            ))
        }
    };

    if result.provider == "jira" && !result.people.is_empty() {
        let members = import_people::workspace_members(&state.pool, ws).await?;
        result.people = result
            .people
            .iter()
            .map(|matched| import_people::resolve(&matched.person, &members))
            .collect();
    }

    Ok(Json(result))
}

async fn preview_jira(
    base_url: Option<&str>,
    allowed_origins: &[String],
    email: Option<&str>,
    token: &str,
    project_key: &str,
) -> Result<SyncPreviewResponse, AppError> {
    let (base, client) = jira_client_for_url(base_url, allowed_origins).await?;
    preview_jira_with_client(&client, &base, email, token, project_key).await
}

pub(super) fn normalize_jira_origin(input: &str) -> Option<String> {
    let url = reqwest::Url::parse(input.trim()).ok()?;
    if url.scheme() != "https"
        || url.host_str().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.path() != "/"
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return None;
    }
    Some(url.origin().ascii_serialization())
}

fn jira_request_origin(input: &str) -> Option<String> {
    let url = reqwest::Url::parse(input.trim()).ok()?;
    if url.scheme() != "https"
        || url.host_str().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return None;
    }
    Some(url.origin().ascii_serialization())
}

/// Checks a Jira base URL and that its origin is approved for the workspace,
/// without any network access.
pub(crate) fn approved_jira_url(
    base_url: Option<&str>,
    allowed_origins: &[String],
) -> Result<reqwest::Url, AppError> {
    let url = base_url
        .map(str::trim)
        .and_then(|value| reqwest::Url::parse(value).ok())
        .filter(|url| url.scheme() == "https" && url.host_str().is_some())
        .filter(|url| {
            url.username().is_empty()
                && url.password().is_none()
                && url.query().is_none()
                && url.fragment().is_none()
        })
        .ok_or_else(|| {
            AppError::BadRequest(
                "Valid HTTPS Jira base URL without credentials, query, or fragment is required"
                    .into(),
            )
        })?;
    let origin = jira_request_origin(url.as_str())
        .ok_or_else(|| AppError::BadRequest("Valid HTTPS Jira origin is required".into()))?;
    if !allowed_origins.iter().any(|approved| approved == &origin) {
        return Err(AppError::Forbidden(
            "Jira destination is not approved for this workspace".into(),
        ));
    }
    Ok(url)
}

/// The base URL as stored in an import's `source_id` and used for requests.
pub(crate) fn jira_base(url: &reqwest::Url) -> String {
    url.as_str().trim_end_matches('/').to_owned()
}

/// Builds the HTTP client for an approved Jira URL, pinned to a public address.
pub(crate) async fn pinned_jira_client(url: &reqwest::Url) -> Result<reqwest::Client, AppError> {
    pin_public_destination(
        url,
        reqwest::Client::builder()
            .timeout(Duration::from_secs(15))
            .user_agent("Kanbrix-Sync/1.0"),
    )
    .await
}

pub(crate) async fn jira_client_for_url(
    base_url: Option<&str>,
    allowed_origins: &[String],
) -> Result<(String, reqwest::Client), AppError> {
    let url = approved_jira_url(base_url, allowed_origins)?;
    let client = pinned_jira_client(&url).await?;
    Ok((jira_base(&url), client))
}

/// Timeouts for downloading attachments, which can be large.
#[derive(Clone, Copy)]
pub(crate) struct DownloadTimeouts {
    pub connect: Duration,
    /// Longest silence between two chunks.
    pub idle: Duration,
    pub total: Duration,
}

impl Default for DownloadTimeouts {
    fn default() -> Self {
        Self {
            connect: Duration::from_secs(10),
            idle: Duration::from_secs(30),
            total: Duration::from_secs(600),
        }
    }
}

pub(crate) fn download_client_builder(timeouts: DownloadTimeouts) -> reqwest::ClientBuilder {
    reqwest::Client::builder()
        .connect_timeout(timeouts.connect)
        .read_timeout(timeouts.idle)
        .timeout(timeouts.total)
        .user_agent("Kanbrix-Sync/1.0")
}

/// Like `pinned_jira_client`, with timeouts that suit large downloads: a short
/// connect and idle limit, and a generous total.
pub(crate) async fn pinned_jira_download_client(
    url: &reqwest::Url,
) -> Result<reqwest::Client, AppError> {
    pin_public_destination(url, download_client_builder(DownloadTimeouts::default())).await
}

async fn preview_jira_with_client(
    client: &reqwest::Client,
    base: &str,
    email: Option<&str>,
    token: &str,
    project_key: &str,
) -> Result<SyncPreviewResponse, AppError> {
    let auth = JiraAuth { email, token };

    let mut api_ver = "3";
    let mut proj_resp = jira_get(
        client,
        &format!("{base}/rest/api/3/project/{project_key}"),
        &auth,
    )
    .send()
    .await
    .map_err(|e| AppError::BadRequest(format!("Could not reach Jira: {e}")))?;

    if proj_resp.status() == reqwest::StatusCode::NOT_FOUND {
        api_ver = "2";
        proj_resp = jira_get(
            client,
            &format!("{base}/rest/api/2/project/{project_key}"),
            &auth,
        )
        .send()
        .await
        .map_err(|e| AppError::BadRequest(format!("Could not reach Jira: {e}")))?;
    }

    if !proj_resp.status().is_success() {
        let status = proj_resp.status();
        let body = proj_resp.text().await.unwrap_or_default();
        let detail = serde_json::from_str::<Value>(&body)
            .ok()
            .and_then(|v| {
                v.get("errorMessages")
                    .and_then(Value::as_array)
                    .and_then(|a| a.first())
                    .and_then(Value::as_str)
                    .or_else(|| v.get("message").and_then(Value::as_str))
                    .map(str::to_string)
            })
            .filter(|s| !s.is_empty());
        let hint = if status == reqwest::StatusCode::FORBIDDEN {
            " For Jira Cloud, use your Atlassian email with an unscoped (classic) API token and ensure your account has Browse Projects permission."
        } else {
            ""
        };
        let msg = match detail {
            Some(d) => format!("Jira project lookup failed (HTTP {status}): {d}.{hint}"),
            None => format!("Jira project lookup failed (HTTP {status}).{hint}"),
        };
        return Err(AppError::BadRequest(msg));
    }
    let proj_json: Value = proj_resp
        .json()
        .await
        .map_err(|_| AppError::BadRequest("Invalid Jira project response".into()))?;

    let search_url = if api_ver == "3" {
        format!("{base}/rest/api/3/search/jql")
    } else {
        format!("{base}/rest/api/2/search")
    };
    // Sprints are worth having but not worth failing the import for.
    let fields_url = format!("{base}/rest/api/{api_ver}/field");
    let fields: Option<Value> = match jira_get(client, &fields_url, &auth).send().await {
        Ok(response) if response.status().is_success() => response.json().await.ok(),
        _ => None,
    };
    let sprint_field = fields.as_ref().and_then(jira_sprints::sprint_field_id);
    let mut sprints: Vec<SyncSprint> = Vec::new();
    let mut seen_sprints = HashSet::new();
    let mut requested_fields = String::from(
        "summary,description,issuetype,priority,status,labels,reporter,assignee,comment",
    );
    if let Some(field) = &sprint_field {
        requested_fields.push(',');
        requested_fields.push_str(field);
    }
    // Attachments are copied from Jira Cloud only, so only Cloud is asked for them.
    if api_ver == "3" {
        requested_fields.push_str(",attachment");
    }

    let mut statuses = BTreeSet::new();
    let mut issues = Vec::new();
    let mut people: Vec<SourcePerson> = Vec::new();
    let mut seen_people: HashSet<String> = HashSet::new();
    let mut next_page_token: Option<String> = None;
    let mut start_at: usize = 0;

    let mut seen_tokens = BTreeSet::new();
    loop {
        if issues.len() >= 10_000 {
            return Err(AppError::BadRequest(
                "Jira preview exceeds 10,000 issues".into(),
            ));
        }
        let mut params = vec![
            ("jql", format!("project = \"{project_key}\"")),
            ("maxResults", "100".into()),
            ("fields", requested_fields.clone()),
        ];
        if api_ver == "3" {
            if let Some(ref token) = next_page_token {
                params.push(("nextPageToken", token.clone()));
            }
        } else {
            params.push(("startAt", start_at.to_string()));
        }

        let search_resp = jira_get(client, &search_url, &auth)
            .query(&params)
            .send()
            .await
            .map_err(|e| AppError::BadRequest(format!("Could not query Jira issues: {e}")))?;

        if !search_resp.status().is_success() {
            return Err(AppError::BadRequest(format!(
                "Jira issue search failed (HTTP {})",
                search_resp.status()
            )));
        }
        let search_json: Value = search_resp
            .json()
            .await
            .map_err(|_| AppError::BadRequest("Invalid Jira search response".into()))?;

        let items = search_json
            .get("issues")
            .and_then(Value::as_array)
            .ok_or_else(|| {
                AppError::BadRequest("Jira search response is missing its issues list".into())
            })?;
        let count = items.len();
        if issues.len() + count > 10_000 {
            return Err(AppError::BadRequest(
                "Jira preview exceeds 10,000 issues".into(),
            ));
        }
        for item in items {
            let key = item
                .get("key")
                .and_then(Value::as_str)
                .filter(|key| !key.is_empty())
                .ok_or_else(|| AppError::BadRequest("Jira returned an issue without a key".into()))?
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
            // `null` is "unassigned"; a missing field or an unreadable user
            // object stays unknown so an import never clears an assignee on a guess.
            let assignee = match fields.get("assignee") {
                Some(Value::Null) => Some(None),
                Some(value) => import_people::jira_person(value).map(Some),
                None => None,
            };
            let attachments = if api_ver == "3" {
                jira_attachments::jira_attachments(fields)
            } else {
                Vec::new()
            };
            let comment_authors = fields
                .pointer("/comment/comments")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(|comment| comment.get("author").and_then(import_people::jira_person));
            for person in reporter
                .iter()
                .chain(assignee.iter().flatten())
                .cloned()
                .chain(comment_authors)
            {
                if seen_people.insert(person.account_id.clone()) {
                    people.push(person);
                }
            }
            // A field that is missing or cannot be read says nothing, so the issue keeps its sprint.
            let found = sprint_field
                .as_ref()
                .and_then(|field| fields.get(field))
                .and_then(jira_sprints::parse_sprints);
            let sprint_ids = found
                .as_ref()
                .map(|found| found.iter().map(|s| s.external_id.clone()).collect());
            sprints.extend(
                found
                    .into_iter()
                    .flatten()
                    .filter(|sprint| seen_sprints.insert(sprint.external_id.clone())),
            );
            statuses.insert(status.clone());
            issues.push(SyncIssueItem {
                external_id: key,
                title,
                description,
                issue_type,
                priority,
                status,
                labels,
                reporter,
                assignee,
                sprint_ids,
                attachments,
            });
        }

        if api_ver == "3" {
            next_page_token = search_json
                .get("nextPageToken")
                .and_then(Value::as_str)
                .map(str::to_string);
            if let Some(token) = &next_page_token {
                if !seen_tokens.insert(token.clone()) {
                    return Err(AppError::BadRequest("Jira repeated a page token".into()));
                }
            }
            if next_page_token.is_none() || count == 0 {
                break;
            }
        } else {
            start_at += count;
            let total = search_json.get("total").and_then(Value::as_u64);
            if count == 0 || total.is_some_and(|total| start_at as u64 >= total) {
                break;
            }
        }
    }

    Ok(SyncPreviewResponse {
        provider: "jira".into(),
        source_id: format!(
            "jira:{base}:{}",
            proj_json
                .get("id")
                .and_then(Value::as_str)
                .unwrap_or_else(|| proj_json
                    .get("key")
                    .and_then(Value::as_str)
                    .unwrap_or(project_key))
                .to_ascii_uppercase()
        ),
        project_name: proj_json
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or(project_key)
            .to_string(),
        project_key: normalize_key(
            proj_json
                .get("key")
                .and_then(Value::as_str)
                .unwrap_or(project_key),
        ),
        description: proj_json
            .get("description")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_string),
        statuses: statuses.into_iter().collect(),
        issues,
        // Unmatched here; `preview` resolves them against the workspace members.
        people: people
            .iter()
            .map(|person| import_people::resolve(person, &[]))
            .collect(),
        // Comments are copied through the Cloud (v3) API only.
        content_copy: api_ver == "3",
        sprints: fields.map(|_| sprints),
    })
}

async fn preview_forgejo(
    base_url: Option<&str>,
    token: &str,
    repo: &str,
) -> Result<SyncPreviewResponse, AppError> {
    let raw_base = base_url
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("https://codeberg.org")
        .trim_end_matches('/');
    let parsed = reqwest::Url::parse(raw_base)
        .map_err(|_| AppError::BadRequest("Invalid Forgejo/Gitea instance URL".into()))?;
    if !matches!(parsed.scheme(), "https" | "http") || parsed.host_str().is_none() {
        return Err(AppError::BadRequest(
            "Forgejo/Gitea URL must use http:// or https://".into(),
        ));
    }
    let client = pin_public_destination(
        &parsed,
        reqwest::Client::builder()
            .timeout(Duration::from_secs(20))
            .user_agent("kanbrix-sync/1.0"),
    )
    .await?;

    let (owner, name) = repo
        .split_once('/')
        .map(|(o, n)| (o.trim(), n.trim()))
        .filter(|(o, n)| !o.is_empty() && !n.is_empty())
        .ok_or_else(|| {
            AppError::BadRequest("Forgejo/Gitea target must be in owner/repo format".into())
        })?;

    let api_base = format!("{raw_base}/api/v1");
    let auth_header = format!("token {token}");

    let repo_resp = client
        .get(format!("{api_base}/repos/{owner}/{name}"))
        .header(reqwest::header::AUTHORIZATION, &auth_header)
        .send()
        .await
        .map_err(|e| AppError::BadRequest(format!("Could not reach Forgejo/Gitea: {e}")))?;

    if !repo_resp.status().is_success() {
        return Err(AppError::BadRequest(format!(
            "Forgejo/Gitea repository lookup failed (HTTP {})",
            repo_resp.status()
        )));
    }
    let repo_json: Value = repo_resp
        .json()
        .await
        .map_err(|_| AppError::BadRequest("Invalid Forgejo/Gitea repository response".into()))?;
    let repository_id = repo_json
        .get("id")
        .and_then(Value::as_u64)
        .map(|id| id.to_string())
        .unwrap_or_else(|| format!("{owner}/{name}"));

    let mut statuses = BTreeSet::new();
    let mut issues = Vec::new();
    for page in 1..=MAX_SYNC_PAGES {
        let issues_resp = client
            .get(format!("{api_base}/repos/{owner}/{name}/issues"))
            .query(&[
                ("state", "all".to_string()),
                ("type", "issues".to_string()),
                ("limit", "50".to_string()),
                ("page", page.to_string()),
            ])
            .header(reqwest::header::AUTHORIZATION, &auth_header)
            .send()
            .await
            .map_err(|e| {
                AppError::BadRequest(format!("Could not fetch Forgejo/Gitea issues: {e}"))
            })?;

        if !issues_resp.status().is_success() {
            return Err(AppError::BadRequest(format!(
                "Forgejo/Gitea issues lookup failed (HTTP {})",
                issues_resp.status()
            )));
        }
        let items: Vec<Value> = issues_resp
            .json()
            .await
            .map_err(|_| AppError::BadRequest("Invalid Forgejo/Gitea issues response".into()))?;

        if items.is_empty() {
            break;
        }

        for item in &items {
            if item.get("pull_request").is_some_and(|v| !v.is_null()) {
                continue;
            }
            let num = item.get("number").and_then(Value::as_u64).ok_or_else(|| {
                AppError::BadRequest("Forgejo/Gitea returned an issue without a number".into())
            })?;
            let title = item
                .get("title")
                .and_then(Value::as_str)
                .unwrap_or("Untitled issue")
                .to_string();
            let description = item
                .get("body")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(str::to_string);
            let state = item.get("state").and_then(Value::as_str).unwrap_or("open");
            let labels: Vec<String> = item
                .get("labels")
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter_map(|l| l.get("name").and_then(Value::as_str))
                        .map(str::to_string)
                        .collect()
                })
                .unwrap_or_default();

            let status = if state.eq_ignore_ascii_case("closed") {
                "Done".to_string()
            } else {
                "Todo".to_string()
            };
            let priority = labels
                .iter()
                .find_map(|label| {
                    let lower = label.to_ascii_lowercase();
                    if lower.contains("urgent") || lower.contains("critical") || lower == "p0" {
                        Some("critical".to_string())
                    } else if lower.contains("high") || lower == "p1" {
                        Some("high".to_string())
                    } else if lower.contains("low") || lower == "p3" {
                        Some("low".to_string())
                    } else {
                        None
                    }
                })
                .unwrap_or_else(|| "medium".to_string());
            let issue_type = if labels
                .iter()
                .any(|l| l.to_ascii_lowercase().contains("bug"))
            {
                "bug".to_string()
            } else if labels.iter().any(|l| {
                let lower = l.to_ascii_lowercase();
                lower.contains("feature") || lower.contains("enhancement")
            }) {
                "story".to_string()
            } else {
                "task".to_string()
            };

            statuses.insert(status.clone());
            issues.push(SyncIssueItem {
                external_id: format!("forgejo-{num}"),
                title,
                description,
                issue_type,
                priority,
                status,
                labels,
                reporter: None,
                assignee: None,
                sprint_ids: None,
                attachments: Vec::new(),
            });
        }

        if items.len() < 50 {
            break;
        }
    }

    Ok(SyncPreviewResponse {
        provider: "forgejo".into(),
        source_id: format!("forgejo:{raw_base}:{repository_id}"),
        project_name: repo_json
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or(name)
            .to_string(),
        project_key: normalize_key(name),
        description: repo_json
            .get("description")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_string),
        statuses: statuses.into_iter().collect(),
        issues,
        people: Vec::new(),
        content_copy: false,
        sprints: None,
    })
}

async fn preview_github(
    client: &reqwest::Client,
    token: &str,
    repo: &str,
) -> Result<SyncPreviewResponse, AppError> {
    preview_github_with_client(client, "https://api.github.com", token, repo).await
}

async fn preview_github_with_client(
    client: &reqwest::Client,
    api_base: &str,
    token: &str,
    repo: &str,
) -> Result<SyncPreviewResponse, AppError> {
    let (owner, name) = repo
        .split_once('/')
        .map(|(o, n)| (o.trim(), n.trim()))
        .filter(|(o, n)| !o.is_empty() && !n.is_empty())
        .ok_or_else(|| AppError::BadRequest("GitHub target must be in owner/repo format".into()))?;

    let repo_resp = client
        .get(format!("{api_base}/repos/{owner}/{name}"))
        .bearer_auth(token)
        .send()
        .await
        .map_err(|e| AppError::BadRequest(format!("Could not reach GitHub: {e}")))?;

    if !repo_resp.status().is_success() {
        return Err(AppError::BadRequest(format!(
            "GitHub repository lookup failed (HTTP {})",
            repo_resp.status()
        )));
    }
    let repo_json: Value = repo_resp
        .json()
        .await
        .map_err(|_| AppError::BadRequest("Invalid GitHub repository response".into()))?;
    let repository_id = repo_json
        .get("id")
        .and_then(Value::as_u64)
        .ok_or_else(|| AppError::BadRequest("GitHub repository ID is missing".into()))?;

    let mut statuses = BTreeSet::new();
    let mut issues = Vec::new();
    for page in 1..=MAX_SYNC_PAGES {
        let issues_resp = client
            .get(format!("{api_base}/repositories/{repository_id}/issues"))
            .query(&[
                ("state", "all".to_string()),
                ("per_page", "100".to_string()),
                ("page", page.to_string()),
            ])
            .bearer_auth(token)
            .send()
            .await
            .map_err(|e| AppError::BadRequest(format!("Could not fetch GitHub issues: {e}")))?;

        if !issues_resp.status().is_success() {
            return Err(AppError::BadRequest(format!(
                "GitHub issues lookup failed (HTTP {})",
                issues_resp.status()
            )));
        }
        // Use the header to detect another page and keep the authenticated request on GitHub.
        let has_next = issues_resp
            .headers()
            .get_all(reqwest::header::LINK)
            .iter()
            .any(|value| {
                value.to_str().is_ok_and(|links| {
                    links.split(',').any(|link| {
                        link.split_once('>').is_some_and(|(_, attrs)| {
                            attrs.split(';').any(|attr| attr.trim() == "rel=\"next\"")
                        })
                    })
                })
            });
        let items: Vec<Value> = issues_resp
            .json()
            .await
            .map_err(|_| AppError::BadRequest("Invalid GitHub issues response".into()))?;

        for item in &items {
            if item.get("pull_request").is_some() {
                continue;
            }
            let num = item.get("number").and_then(Value::as_u64).ok_or_else(|| {
                AppError::BadRequest("GitHub returned an issue without a number".into())
            })?;
            let title = item
                .get("title")
                .and_then(Value::as_str)
                .unwrap_or("Untitled issue")
                .to_string();
            let description = item
                .get("body")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(str::to_string);
            let state = item.get("state").and_then(Value::as_str).unwrap_or("open");
            let status = if state == "closed" { "Done" } else { "Todo" }.to_string();
            let labels: Vec<String> = item
                .get("labels")
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter_map(|l| l.get("name").and_then(Value::as_str))
                        .map(str::to_string)
                        .collect()
                })
                .unwrap_or_default();
            let issue_type = if labels.iter().any(|l| l.eq_ignore_ascii_case("bug")) {
                "bug"
            } else if labels.iter().any(|l| l.eq_ignore_ascii_case("enhancement")) {
                "feature"
            } else {
                "task"
            }
            .to_string();
            statuses.insert(status.clone());
            issues.push(SyncIssueItem {
                external_id: format!("#{num}"),
                title,
                description,
                issue_type,
                priority: "medium".into(),
                status,
                labels,
                reporter: None,
                assignee: None,
                sprint_ids: None,
                attachments: Vec::new(),
            });
        }
        if !has_next {
            break;
        }
        if page == MAX_SYNC_PAGES {
            return Err(AppError::BadRequest(
                "GitHub preview exceeds 10,000 issues and pull requests. Import a CSV or JSON export instead.".into(),
            ));
        }
    }

    Ok(SyncPreviewResponse {
        provider: "github".into(),
        source_id: format!("github:{repository_id}"),
        project_name: repo_json
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or(name)
            .to_string(),
        project_key: normalize_key(name),
        description: repo_json
            .get("description")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_string),
        statuses: statuses.into_iter().collect(),
        issues,
        people: Vec::new(),
        content_copy: false,
        sprints: None,
    })
}

async fn preview_linear(
    client: &reqwest::Client,
    token: &str,
    team_key: &str,
) -> Result<SyncPreviewResponse, AppError> {
    preview_linear_with_client(client, "https://api.linear.app/graphql", token, team_key).await
}

async fn preview_linear_with_client(
    client: &reqwest::Client,
    endpoint: &str,
    token: &str,
    team_key: &str,
) -> Result<SyncPreviewResponse, AppError> {
    let query = r#"
      query($key: String!, $after: String) {
        teams(filter: { key: { eq: $key } }, first: 1) {
          nodes {
            id
            name
            key
            description
            issues(first: 100, after: $after) {
              pageInfo { hasNextPage endCursor }
              nodes {
                identifier
                title
                description
                priorityLabel
                state { name }
                labels { nodes { name } }
              }
            }
          }
        }
      }
    "#;

    let normalized_key = team_key.to_ascii_uppercase();
    let mut statuses = BTreeSet::new();
    let mut issues = Vec::new();
    let mut after = None;
    let mut cursors = BTreeSet::new();
    let mut source_team = None;
    for _ in 0..MAX_SYNC_PAGES {
        let resp = client
            .post(endpoint)
            .header("Authorization", token)
            .json(
                &json!({ "query": query, "variables": { "key": normalized_key, "after": after } }),
            )
            .send()
            .await
            .map_err(|e| AppError::BadRequest(format!("Could not reach Linear: {e}")))?;

        if !resp.status().is_success() {
            return Err(AppError::BadRequest(format!(
                "Linear query failed (HTTP {})",
                resp.status()
            )));
        }
        let body: Value = resp
            .json()
            .await
            .map_err(|_| AppError::BadRequest("Invalid Linear response".into()))?;

        if body
            .get("errors")
            .and_then(Value::as_array)
            .is_some_and(|errors| !errors.is_empty())
        {
            return Err(AppError::BadRequest(
                "Linear reported errors while reading the team or its issues".into(),
            ));
        }
        let team = body
            .pointer("/data/teams/nodes/0")
            .ok_or_else(|| AppError::NotFound(format!("Linear team '{team_key}' not found")))?;

        let team_id = team
            .get("id")
            .and_then(Value::as_str)
            .filter(|id| !id.is_empty())
            .ok_or_else(|| AppError::BadRequest("Linear team ID is missing".into()))?;
        if source_team
            .get_or_insert_with(|| team_id.to_owned())
            .as_str()
            != team_id
        {
            return Err(AppError::BadRequest(
                "Linear team changed during the preview".into(),
            ));
        }
        let items = team
            .pointer("/issues/nodes")
            .and_then(Value::as_array)
            .ok_or_else(|| {
                AppError::BadRequest("Linear response is missing its issues list".into())
            })?;
        for item in items {
            let external_id = item
                .get("identifier")
                .and_then(Value::as_str)
                .filter(|identifier| !identifier.is_empty())
                .ok_or_else(|| {
                    AppError::BadRequest("Linear returned an issue without an identifier".into())
                })?
                .to_string();
            let title = item
                .get("title")
                .and_then(Value::as_str)
                .unwrap_or("Untitled issue")
                .to_string();
            let description = item
                .get("description")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(str::to_string);
            let status = item
                .pointer("/state/name")
                .and_then(Value::as_str)
                .unwrap_or("Todo")
                .to_string();
            let priority = normalize_priority(
                item.get("priorityLabel")
                    .and_then(Value::as_str)
                    .unwrap_or("medium"),
            );
            let labels = item
                .pointer("/labels/nodes")
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter_map(|l| l.get("name").and_then(Value::as_str))
                        .map(str::to_string)
                        .collect()
                })
                .unwrap_or_default();
            statuses.insert(status.clone());
            issues.push(SyncIssueItem {
                external_id,
                title,
                description,
                issue_type: "task".into(),
                priority,
                status,
                labels,
                reporter: None,
                assignee: None,
                sprint_ids: None,
                attachments: Vec::new(),
            });
        }
        let has_next = team
            .pointer("/issues/pageInfo/hasNextPage")
            .and_then(Value::as_bool)
            .ok_or_else(|| {
                AppError::BadRequest("Linear pagination information is missing".into())
            })?;
        if !has_next {
            return Ok(SyncPreviewResponse {
                provider: "linear".into(),
                source_id: format!("linear:{team_id}"),
                project_name: team
                    .get("name")
                    .and_then(Value::as_str)
                    .unwrap_or(team_key)
                    .to_string(),
                project_key: normalize_key(
                    team.get("key").and_then(Value::as_str).unwrap_or(team_key),
                ),
                description: team
                    .get("description")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string),
                statuses: statuses.into_iter().collect(),
                issues,
                people: Vec::new(),
                content_copy: false,
                sprints: None,
            });
        }
        let cursor = team
            .pointer("/issues/pageInfo/endCursor")
            .and_then(Value::as_str)
            .filter(|cursor| !cursor.is_empty())
            .ok_or_else(|| {
                AppError::BadRequest("Linear did not return a cursor for its next page".into())
            })?;
        if !cursors.insert(cursor.to_owned()) {
            return Err(AppError::BadRequest("Linear repeated a page cursor".into()));
        }
        after = Some(cursor.to_owned());
    }

    Err(AppError::BadRequest(
        "Linear preview exceeds 10,000 issues. Import a CSV or JSON export instead.".into(),
    ))
}

pub async fn import_project(
    user: AuthenticatedUser,
    State(state): State<AppState>,
    Path(ws): Path<Uuid>,
    Json(req): Json<SyncImportRequest>,
) -> Result<Json<SyncImportResponse>, AppError> {
    let role = verify_workspace_membership(&state.pool, ws, user.id).await?;
    if !role.can_manage_workspace() {
        return Err(AppError::Forbidden("Administrator access required".into()));
    }
    crate::domain::workspaces::configuration::permit(
        &state.pool,
        ws,
        role.to_str(),
        "manage_integrations",
    )
    .await?;

    let may_manage_sprints = match crate::domain::workspaces::configuration::permit(
        &state.pool,
        ws,
        role.to_str(),
        "manage_sprints",
    )
    .await
    {
        Ok(()) => true,
        Err(AppError::Forbidden(_)) => false,
        Err(error) => return Err(error),
    };

    let project_name = req.project_name.trim();
    if project_name.is_empty() {
        return Err(AppError::BadRequest("Project name is required".into()));
    }
    let source_id = req.source_id.as_deref().map(str::trim);
    if source_id.is_some_and(|id| id.is_empty() || id.len() > 1024 || id.contains('\0')) {
        return Err(AppError::BadRequest("Invalid import source ID".into()));
    }
    jira_sprints::validate(source_id, req.sprints.as_deref().unwrap_or_default())?;
    let project_key = normalize_key(&req.project_key);
    if req.status_mapping.is_some() && req.target_project_id.is_none() {
        return Err(AppError::BadRequest(
            "Create a destination project before mapping its workflow statuses.".into(),
        ));
    }

    // Members are read before the transaction opens so one import never holds
    // two pool connections, and only when an item carries a person.
    let needs_members = req
        .issues
        .iter()
        .any(|item| item.reporter.is_some() || matches!(item.assignee, Some(Some(_))));
    let members = if needs_members {
        import_people::workspace_members(&state.pool, ws).await?
    } else {
        Vec::new()
    };

    let mut tx = state.pool.begin().await.map_err(AppError::DatabaseError)?;

    let (project_id, final_key, issue_counter): (Uuid, String, i32) = if let Some(pid) =
        req.target_project_id
    {
        let (id, key, counter, revision, archived) = sqlx::query_as::<_, (Uuid, String, i32, i64, bool)>(
                "SELECT id, project_key, issue_counter, workflow_revision, archived_at IS NOT NULL FROM projects WHERE id = $1 AND workspace_id = $2 FOR UPDATE",
            )
            .bind(pid)
            .bind(ws)
            .fetch_optional(&mut *tx)
            .await
            .map_err(AppError::DatabaseError)?
            .ok_or_else(|| AppError::NotFound("Target project not found in workspace".into()))?;
        if archived {
            return Err(AppError::NotFound(
                "The destination project was archived.".into(),
            ));
        }
        if let Some(mapping) = &req.status_mapping {
            if mapping.workflow_revision != revision {
                return Err(AppError::Conflict(
                    "The destination workflow changed. Review the status mappings and try again."
                        .into(),
                ));
            }
        }
        (id, key, counter)
    } else {
        let created = sqlx::query_as::<_, (Uuid, String, i32)>(
                "INSERT INTO projects (workspace_id, name, project_key, description) VALUES ($1, $2, $3, $4) RETURNING id, project_key, issue_counter",
            )
            .bind(ws)
            .bind(project_name)
            .bind(&project_key)
            .bind(&req.description)
            .fetch_one(&mut *tx)
            .await
            .map_err(AppError::DatabaseError)?;

        let default_cols = [
            ("Todo", "Todo", 0),
            ("In Progress", "InProgress", 1),
            ("In Review", "InReview", 2),
            ("Done", "Done", 3),
        ];
        for (name, category, pos) in default_cols {
            sqlx::query(
                    "INSERT INTO issue_statuses (project_id, name, category, position) VALUES ($1, $2, $3, $4)",
                )
                .bind(created.0)
                .bind(name)
                .bind(category)
                .bind(pos)
                .execute(&mut *tx)
                .await
                .map_err(AppError::DatabaseError)?;
        }
        crate::domain::projects::boards::insert_default_board(&mut *tx, created.0, user.id).await?;
        created
    };

    let status_rows = sqlx::query_as::<_, (Uuid, String, String)>(
        "SELECT id, name, category FROM issue_statuses WHERE project_id = $1 ORDER BY position ASC",
    )
    .bind(project_id)
    .fetch_all(&mut *tx)
    .await
    .map_err(AppError::DatabaseError)?;

    if let Some(mapping) = &req.status_mapping {
        validate_import_status_mapping(mapping, &req.issues, &status_rows)?;
    }

    let fallback_status_id = status_rows
        .first()
        .map(|r| r.0)
        .ok_or_else(|| AppError::Internal("Project has no workflow statuses".into()))?;

    let resolve_status = |ext_status: &str| -> Uuid {
        let mapped_name = req
            .status_map
            .get(ext_status)
            .map(String::as_str)
            .unwrap_or(ext_status);
        let lower = mapped_name.trim().to_ascii_lowercase();
        if let Some(exact) = status_rows
            .iter()
            .find(|(_, n, _)| n.to_ascii_lowercase() == lower)
        {
            return exact.0;
        }
        let target_cat = if lower.contains("done")
            || lower.contains("closed")
            || lower.contains("resolved")
        {
            "Done"
        } else if lower.contains("review") {
            "InReview"
        } else if lower.contains("progress") || lower.contains("doing") || lower.contains("active")
        {
            "InProgress"
        } else {
            "Todo"
        };
        status_rows
            .iter()
            .find(|(_, _, cat)| cat == target_cat)
            .map(|r| r.0)
            .unwrap_or(fallback_status_id)
    };

    let existing_labels =
        sqlx::query_as::<_, (Uuid, String)>("SELECT id, name FROM labels WHERE workspace_id = $1")
            .bind(ws)
            .fetch_all(&mut *tx)
            .await
            .map_err(AppError::DatabaseError)?;
    let mut label_map: HashMap<String, Uuid> = existing_labels
        .into_iter()
        .map(|(id, name)| (name.to_ascii_lowercase(), id))
        .collect();

    let mut taken_numbers: HashSet<i32> =
        sqlx::query_scalar::<_, i32>("SELECT issue_number FROM issues WHERE project_id = $1")
            .bind(project_id)
            .fetch_all(&mut *tx)
            .await
            .map_err(AppError::DatabaseError)?
            .into_iter()
            .collect();
    // Links and commits may still name the old key of an issue that was moved to another project,
    // so its number is not given out again. Only `moved` rows reserve one: a renumbered key's
    // number is meant for the Jira issue that has it, and an `assigned` row marks a number that
    // was given to an issue. A move into or out of this project waits for the import's lock on
    // it, so the numbers in use and this history do not change between the two reads.
    let old_keys: Vec<String> = sqlx::query_scalar(
        "SELECT old_key FROM issue_key_redirects
         WHERE workspace_id = $1 AND starts_with(old_key, $2) AND reason = 'moved'",
    )
    .bind(ws)
    .bind(format!("{final_key}-"))
    .fetch_all(&mut *tx)
    .await
    .map_err(AppError::DatabaseError)?;
    taken_numbers.extend(
        old_keys
            .iter()
            .filter_map(|key| key_issue_number(&final_key, key)),
    );
    // Sequential numbering continues from the counter, never below a number already in use.
    let mut sequential_counter = taken_numbers.iter().copied().fold(issue_counter, i32::max);
    let mut issue_numbers = req.keep_source_ids.then(|| {
        IssueNumbers::new(
            &final_key,
            taken_numbers,
            issue_counter,
            req.issues.iter().map(|item| item.external_id.as_str()),
        )
    });

    let mut imported_count = 0usize;
    let mut updated_count = 0usize;
    let mut unknown_source_count = 0usize;
    let mut issue_sprints: Vec<(Uuid, &[String])> = Vec::new();
    let mut outcomes = Vec::with_capacity(req.issues.len());
    let mut number_collisions = Vec::new();
    for (idx, item) in req.issues.iter().enumerate() {
        let title = item.title.trim();
        if title.is_empty() {
            outcomes.push(json!({"row":idx+1,"external_id":item.external_id,"result":"skipped","reason":"Empty title"}));
            continue;
        }
        let ext_id = item.external_id.trim();
        let ext_opt = if ext_id.is_empty() {
            None
        } else {
            Some(ext_id)
        };
        let status_id = if let Some(mapping) = &req.status_mapping {
            mapping.status_ids[&item.status]
        } else {
            resolve_status(&item.status)
        };
        let norm_type = normalize_type(&item.issue_type);
        let norm_prio = normalize_priority(&item.priority);

        let existing: Option<(Uuid, bool)> = if let Some(eid) = ext_opt {
            sqlx::query_as(
                "SELECT id, external_source IS NULL
                 FROM issues
                 WHERE project_id = $1 AND external_id = $2
                   AND (COALESCE(external_source, '') = COALESCE($3, '') OR external_source IS NULL)
                 ORDER BY external_source NULLS LAST LIMIT 1",
            )
            .bind(project_id)
            .bind(eid)
            .bind(source_id)
            .fetch_optional(&mut *tx)
            .await
            .map_err(AppError::DatabaseError)?
        } else {
            None
        };
        if source_id.is_some() && existing.is_some_and(|(_, source_unknown)| source_unknown) {
            unknown_source_count += 1;
            outcomes.push(json!({
                "row": idx + 1,
                "external_id": item.external_id,
                "result": "skipped",
                "reason": "An existing issue has this external ID and an unknown source",
            }));
            continue;
        }
        let existing_id = existing.map(|(id, _)| id);

        // People are resolved here, never taken from the client. A reporter
        // that is absent or null leaves the reporter alone; the assignee is
        // only rewritten when the item says something about it (a person, or
        // an explicit null for unassigned).
        let reporter = item
            .reporter
            .as_ref()
            .map(|person| import_people::resolve(person, &members));
        let assignee_known = item.assignee.is_some();
        let assignee = item
            .assignee
            .as_ref()
            .and_then(Option::as_ref)
            .map(|person| import_people::resolve(person, &members));
        let reporter_id = reporter.as_ref().and_then(|m| m.user_id);
        let assignee_id = assignee.as_ref().and_then(|m| m.user_id);
        let description = match reporter
            .as_ref()
            .filter(|m| m.user_id.is_none() && !m.person.display_name.trim().is_empty())
        {
            Some(unmatched) => Some(import_people::with_reporter_note(
                "Originally reported by",
                unmatched.person.display_name.trim(),
                item.description.as_deref(),
            )),
            None => item.description.clone(),
        };

        let issue_id = if let Some(eid) = existing_id {
            updated_count += 1;
            sqlx::query(
                r#"
                UPDATE issues
                SET title = $1, description = $2, type = $3, priority = $4, status_id = $5,
                    reporter_id = CASE WHEN $7 THEN COALESCE($8, $10) ELSE reporter_id END,
                    assignee_id = CASE WHEN $9 THEN $11 ELSE assignee_id END,
                    updated_at = NOW()
                WHERE id = $6
                "#,
            )
            .bind(title)
            .bind(&description)
            .bind(&norm_type)
            .bind(&norm_prio)
            .bind(status_id)
            .bind(eid)
            .bind(item.reporter.is_some())
            .bind(reporter_id)
            .bind(assignee_known)
            .bind(user.id)
            .bind(assignee_id)
            .execute(&mut *tx)
            .await
            .map_err(AppError::DatabaseError)?;
            eid
        } else {
            let (issue_number, taken_number) = match issue_numbers.as_mut() {
                Some(numbers) => {
                    let assigned = numbers.assign(ext_opt);
                    (assigned.number, assigned.taken)
                }
                None => {
                    sequential_counter += 1;
                    (sequential_counter, None)
                }
            };
            let position = ((idx as f64) + 1.0) * 1000.0;
            let id = sqlx::query_scalar::<_, Uuid>(
                r#"
                INSERT INTO issues (project_id, issue_number, title, description, type, priority, status_id, position, reporter_id, external_id, external_source, assignee_id)
                VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12)
                RETURNING id
                "#,
            )
            .bind(project_id)
            .bind(issue_number)
            .bind(title)
            .bind(&description)
            .bind(&norm_type)
            .bind(&norm_prio)
            .bind(status_id)
            .bind(position)
            .bind(reporter_id.unwrap_or(user.id))
            .bind(ext_opt)
            .bind(source_id.filter(|_| ext_opt.is_some()))
            .bind(assignee_id)
            .fetch_one(&mut *tx)
            .await
            .map_err(AppError::DatabaseError)?;
            if let Some(requested_number) = taken_number {
                number_collisions.push(NumberCollision {
                    row: idx + 1,
                    external_id: item.external_id.clone(),
                    issue_id: id,
                    requested_number,
                    assigned_number: issue_number,
                });
            }
            id
        };

        if assignee_known {
            // issue_assignees is the primary source; assignee_id mirrors it.
            sqlx::query("DELETE FROM issue_assignees WHERE issue_id = $1")
                .bind(issue_id)
                .execute(&mut *tx)
                .await
                .map_err(AppError::DatabaseError)?;
            if let Some(assignee) = assignee_id {
                sqlx::query(
                    "INSERT INTO issue_assignees (issue_id, user_id, position) VALUES ($1, $2, 0)",
                )
                .bind(issue_id)
                .bind(assignee)
                .execute(&mut *tx)
                .await
                .map_err(AppError::DatabaseError)?;
            }
        }
        if let Some(sprint_ids) = &item.sprint_ids {
            issue_sprints.push((issue_id, sprint_ids));
        }

        let mut attached_ids = Vec::new();
        for raw_label in &item.labels {
            let trimmed = raw_label.trim();
            if trimmed.is_empty() {
                continue;
            }
            let key = trimmed.to_ascii_lowercase();
            let label_id = if let Some(&id) = label_map.get(&key) {
                id
            } else {
                let id = sqlx::query_scalar::<_, Uuid>(
                    "INSERT INTO labels (workspace_id, name, color) VALUES ($1, $2, '#64748b') RETURNING id",
                )
                .bind(ws)
                .bind(trimmed)
                .fetch_one(&mut *tx)
                .await
                .map_err(AppError::DatabaseError)?;
                label_map.insert(key, id);
                id
            };
            attached_ids.push(label_id);
        }

        if !attached_ids.is_empty() {
            sqlx::query(
                "INSERT INTO issue_labels (issue_id, label_id) SELECT $1, unnest($2::uuid[]) ON CONFLICT DO NOTHING",
            )
            .bind(issue_id)
            .bind(&attached_ids)
            .execute(&mut *tx)
            .await
            .map_err(AppError::DatabaseError)?;
        }

        outcomes.push(
            json!({"row":idx+1,"external_id":item.external_id,"issue_id":issue_id,
            "result":if existing_id.is_some() { "updated" } else { "created" }}),
        );
        imported_count += 1;
    }

    let sprint_import = match (source_id, &req.sprints) {
        (Some(_), Some(sprints)) if !may_manage_sprints => SprintImport {
            imported: 0,
            skipped: (!sprints.is_empty()).then_some(SprintsSkipped::Forbidden),
        },
        (Some(source), Some(sprints)) => {
            jira_sprints::apply(&mut tx, project_id, source, sprints, &issue_sprints).await?
        }
        _ => SprintImport::default(),
    };

    let final_counter = issue_numbers
        .as_ref()
        .map_or(sequential_counter, IssueNumbers::counter);
    sqlx::query("UPDATE projects SET issue_counter = $1 WHERE id = $2")
        .bind(final_counter)
        .bind(project_id)
        .execute(&mut *tx)
        .await
        .map_err(AppError::DatabaseError)?;

    tx.commit().await.map_err(AppError::DatabaseError)?;

    Ok(Json(SyncImportResponse {
        project_id,
        project_key: final_key,
        imported_count,
        updated_count,
        outcomes,
        skipped_count: req.issues.len() - imported_count,
        unknown_source_count,
        sprint_count: sprint_import.imported,
        sprints_skipped: sprint_import.skipped,
        number_collisions,
    }))
}

fn validate_import_status_mapping(
    mapping: &ImportStatusMapping,
    issues: &[SyncIssueItem],
    statuses: &[(Uuid, String, String)],
) -> Result<(), AppError> {
    let destination_ids: BTreeSet<_> = statuses.iter().map(|entry| entry.0).collect();
    for issue in issues.iter().filter(|issue| !issue.title.trim().is_empty()) {
        let Some(id) = mapping.status_ids.get(&issue.status) else {
            let label = if issue.status.trim().is_empty() {
                "(No Jira status)"
            } else {
                &issue.status
            };
            return Err(AppError::BadRequest(format!(
                "Choose a destination column for {label}."
            )));
        };
        if !destination_ids.contains(id) {
            return Err(AppError::Conflict(
                "A mapped destination column is no longer available. Review the status mappings and try again.".into(),
            ));
        }
    }
    Ok(())
}

pub async fn seed_demo(
    user: AuthenticatedUser,
    State(state): State<AppState>,
    Path(ws): Path<Uuid>,
) -> Result<Json<SyncImportResponse>, AppError> {
    let suffix = &Uuid::new_v4().simple().to_string()[..4].to_uppercase();
    let suffix_lower = suffix.to_ascii_lowercase();
    let project_key = format!("DM{suffix}");

    let demo_issues = vec![
        SyncIssueItem {
            external_id: "DEMO-1".into(),
            title: "Configure tiered in-memory HashMap + Redis cache and DB health checks".into(),
            description: Some("Verify /ready, DB backend, and L1/L2 cache metrics.".into()),
            issue_type: "task".into(),
            priority: "high".into(),
            status: "Done".into(),
            labels: vec!["backend".into(), "devops".into()],
            reporter: None,
            assignee: None,
            sprint_ids: None,
            attachments: Vec::new(),
        },
        SyncIssueItem {
            external_id: "DEMO-2".into(),
            title: "Configure organization workflow templates & RBAC teams".into(),
            description: Some("Create default Kanban, Scrum, and Support Desk templates.".into()),
            issue_type: "feature".into(),
            priority: "medium".into(),
            status: "Done".into(),
            labels: vec!["frontend".into()],
            reporter: None,
            assignee: None,
            sprint_ids: None,
            attachments: Vec::new(),
        },
        SyncIssueItem {
            external_id: "DEMO-3".into(),
            title: "Review sprint burndown and cumulative flow reports".into(),
            description: Some("Check daily snapshot chart and workload balance on the Dashboard.".into()),
            issue_type: "story".into(),
            priority: "medium".into(),
            status: "In Review".into(),
            labels: vec!["frontend".into(), "design".into()],
            reporter: None,
            assignee: None,
            sprint_ids: None,
            attachments: Vec::new(),
        },
        SyncIssueItem {
            external_id: "DEMO-4".into(),
            title: "Add OAuth 2.1 PKCE verifier for MCP and Git Smart HTTP".into(),
            description: Some("Linked to Pull Request #1 (`feature/oauth-pkce` -> `main`). Auto-closes on merge.".into()),
            issue_type: "story".into(),
            priority: "urgent".into(),
            status: "In Review".into(),
            labels: vec!["backend".into(), "security".into()],
            reporter: None,
            assignee: None,
            sprint_ids: None,
            attachments: Vec::new(),
        },
        SyncIssueItem {
            external_id: "DEMO-5".into(),
            title: "Implement webhook retry backoff for external integrations".into(),
            description: Some("Exponential backoff up to 5 delivery attempts with dead-letter visibility.".into()),
            issue_type: "bug".into(),
            priority: "critical".into(),
            status: "In Progress".into(),
            labels: vec!["backend".into()],
            reporter: None,
            assignee: None,
            sprint_ids: None,
            attachments: Vec::new(),
        },
        SyncIssueItem {
            external_id: "DEMO-6".into(),
            title: "Refine Kanban drag-and-drop across React and zero-npm WASM frontends".into(),
            description: Some("Ensure smooth drag-and-drop across React and WASM UIs.".into()),
            issue_type: "bug".into(),
            priority: "high".into(),
            status: "In Progress".into(),
            labels: vec!["frontend".into(), "design".into()],
            reporter: None,
            assignee: None,
            sprint_ids: None,
            attachments: Vec::new(),
        },
        SyncIssueItem {
            external_id: "DEMO-7".into(),
            title: "Configure self-hosted Kanbrix Actions Linux runner".into(),
            description: Some("Verify job polling, log streaming, and AI failure triage on CI runs.".into()),
            issue_type: "task".into(),
            priority: "high".into(),
            status: "Todo".into(),
            labels: vec!["devops".into(), "backend".into()],
            reporter: None,
            assignee: None,
            sprint_ids: None,
            attachments: Vec::new(),
        },
        SyncIssueItem {
            external_id: "DEMO-8".into(),
            title: "Publish OCI container image and npm SDK to built-in registry".into(),
            description: Some("Automate artifact uploads with SHA-256 digests on release tags.".into()),
            issue_type: "task".into(),
            priority: "medium".into(),
            status: "Todo".into(),
            labels: vec!["devops".into()],
            reporter: None,
            assignee: None,
            sprint_ids: None,
            attachments: Vec::new(),
        },
        SyncIssueItem {
            external_id: "DEMO-9".into(),
            title: "Enable ForgeFed ActivityPub federation for public repositories".into(),
            description: Some("Expose WebFinger and ActivityPub actor/outbox endpoints for cross-forge discovery.".into()),
            issue_type: "epic".into(),
            priority: "medium".into(),
            status: "Backlog".into(),
            labels: vec!["backend".into(), "security".into()],
            reporter: None,
            assignee: None,
            sprint_ids: None,
            attachments: Vec::new(),
        },
        SyncIssueItem {
            external_id: "DEMO-10".into(),
            title: "Import existing Jira and Forgejo projects with history".into(),
            description: Some("Test Settings -> Integrations -> Sync & Import with Jira, GitHub, Forgejo, and Linear.".into()),
            issue_type: "task".into(),
            priority: "low".into(),
            status: "Backlog".into(),
            labels: vec!["backend".into(), "frontend".into()],
            reporter: None,
            assignee: None,
            sprint_ids: None,
            attachments: Vec::new(),
        },
    ];

    let imported = import_project(
        user.clone(),
        State(state.clone()),
        Path(ws),
        Json(SyncImportRequest {
            target_project_id: None,
            source_id: None,
            project_name: format!("Sample Forge+ Product ({suffix})"),
            project_key: project_key.clone(),
            description: Some(
                "Full v1.4.0 showcase project seeded with Kanban, Sprints, Docs, Releases, Milestones, SLA, Native Git, Pull Requests, CI Actions, Package Registry, ForgeFed, tiered in-memory/Redis caching, MariaDB bridge notes, and zero-npm WASM UI docs.".into(),
            ),
            status_map: HashMap::new(),
            status_mapping: None,
            issues: demo_issues,
            sprints: None,
            keep_source_ids: true,
        }),
    )
    .await?;

    let project_id = imported.0.project_id;
    let pool = &state.pool;

    let _ = seed_demo_full_showcase(pool, ws, project_id, &project_key, &suffix_lower, &user).await;

    Ok(imported)
}

async fn seed_demo_full_showcase(
    pool: &sqlx::PgPool,
    ws: Uuid,
    project_id: Uuid,
    project_key: &str,
    suffix_lower: &str,
    user: &AuthenticatedUser,
) -> Result<(), AppError> {
    use chrono::Duration;
    use sha2::{Digest, Sha256};

    let now = chrono::Utc::now();

    // Load seeded issues ordered by issue_number so we can wire sprints, milestones, releases, PRs, comments, links.
    let issue_ids: Vec<(i32, Uuid)> = sqlx::query_as(
        "SELECT issue_number, id FROM issues WHERE project_id = $1 ORDER BY issue_number ASC",
    )
    .bind(project_id)
    .fetch_all(pool)
    .await
    .unwrap_or_default();

    let issue_by_num = |n: i32| -> Option<Uuid> {
        issue_ids
            .iter()
            .find(|(num, _)| *num == n)
            .map(|(_, id)| *id)
    };

    let default_status_id: Option<Uuid> = sqlx::query_scalar(
        "SELECT id FROM issue_statuses WHERE project_id = $1 ORDER BY position ASC LIMIT 1",
    )
    .bind(project_id)
    .fetch_optional(pool)
    .await
    .ok()
    .flatten();

    // 1. Public Roadmap + Project Theme Color
    let _ = sqlx::query(
        r#"
        UPDATE projects
        SET theme_color = '#2563eb',
            roadmap_enabled = TRUE,
            roadmap_slug = $2,
            roadmap_title = $3,
            roadmap_description = 'Public roadmap showing upcoming releases, milestones, and community-voted features.'
        WHERE id = $1
        "#,
    )
    .bind(project_id)
    .bind(format!("sample-roadmap-{suffix_lower}"))
    .bind(format!("{project_key} Public Roadmap"))
    .execute(pool)
    .await;

    // 2. Sprints (completed, active, planned)
    let sprint_done: Option<Uuid> = sqlx::query_scalar(
        r#"
        INSERT INTO sprints (project_id, name, goal, start_date, end_date, status)
        VALUES ($1, 'Sprint 1 — Core Foundation', 'Ship database health checks and workflow templates', $2, $3, 'completed')
        RETURNING id
        "#,
    )
    .bind(project_id)
    .bind(now - Duration::days(21))
    .bind(now - Duration::days(8))
    .fetch_optional(pool)
    .await
    .ok()
    .flatten();

    let sprint_active: Option<Uuid> = sqlx::query_scalar(
        r#"
        INSERT INTO sprints (project_id, name, goal, start_date, end_date, status)
        VALUES ($1, 'Sprint 2 — Forge+ Launch', 'Deliver OAuth PKCE, native PR reviews, and CI runner integration', $2, $3, 'active')
        RETURNING id
        "#,
    )
    .bind(project_id)
    .bind(now - Duration::days(6))
    .bind(now + Duration::days(8))
    .fetch_optional(pool)
    .await
    .ok()
    .flatten();

    let sprint_planned: Option<Uuid> = sqlx::query_scalar(
        r#"
        INSERT INTO sprints (project_id, name, goal, start_date, end_date, status)
        VALUES ($1, 'Sprint 3 — Federation & Scale', 'Enable ForgeFed federation and multi-forge migrations', $2, $3, 'planned')
        RETURNING id
        "#,
    )
    .bind(project_id)
    .bind(now + Duration::days(9))
    .bind(now + Duration::days(23))
    .fetch_optional(pool)
    .await
    .ok()
    .flatten();

    // 3. Phase 1: Milestones, Releases (+ downloadable binary asset), Components, Intake Form, Org Team
    let milestone_closed: Option<Uuid> = sqlx::query_scalar(
        r#"
        INSERT INTO project_milestones (project_id, title, description, due_date, state, closed_at)
        VALUES ($1, 'M1 — Beta Foundation', 'Initial workspace, auth, and Kanban milestone', $2, 'closed', NOW())
        RETURNING id
        "#,
    )
    .bind(project_id)
    .bind(now - Duration::days(5))
    .fetch_optional(pool)
    .await
    .ok()
    .flatten();

    let milestone_open: Option<Uuid> = sqlx::query_scalar(
        r#"
        INSERT INTO project_milestones (project_id, title, description, due_date, state)
        VALUES ($1, 'M2 — v1.4.0 Platform & Forge+ Release', 'Tiered in-memory/Redis cache, MariaDB bridge, zero-npm WASM UI, Git, Pull Requests, CI Actions, and Package Registry', $2, 'open')
        RETURNING id
        "#,
    )
    .bind(project_id)
    .bind(now + Duration::days(18))
    .fetch_optional(pool)
    .await
    .ok()
    .flatten();

    let release_v1: Option<Uuid> = sqlx::query_scalar(
        r#"
        INSERT INTO project_releases (project_id, name, description, status, start_date, release_date, released_at, created_by)
        VALUES ($1, 'v1.3.0', 'Kanbrix Forge+ release with native Git, Pull Requests, CI Actions, Package Registry, and ForgeFed.', 'released', $2, $3, $3, $4)
        RETURNING id
        "#,
    )
    .bind(project_id)
    .bind(now - Duration::days(21))
    .bind(now - Duration::days(7))
    .bind(user.id)
    .fetch_optional(pool)
    .await
    .ok()
    .flatten();

    let release_v1_1: Option<Uuid> = sqlx::query_scalar(
        r#"
        INSERT INTO project_releases (project_id, name, description, status, start_date, release_date, created_by)
        VALUES ($1, 'v1.4.0', 'Native Rust in-memory + Redis cache, MariaDB compatibility bridge, zero-npm Rust WASM frontend, and Arch/Debian bare-metal guides.', 'unreleased', $2, $3, $4)
        RETURNING id
        "#,
    )
    .bind(project_id)
    .bind(now - Duration::days(6))
    .bind(now + Duration::days(14))
    .bind(user.id)
    .fetch_optional(pool)
    .await
    .ok()
    .flatten();

    if let (Some(rel_id), Ok(store)) = (release_v1, crate::common::storage::from_env()) {
        let asset_bytes =
            format!("Kanbrix Forge+ Sample CLI v1.3.0 ({project_key})\nBuilt for linux/amd64\n")
                .into_bytes();
        let sha = hex::encode(Sha256::digest(&asset_bytes));
        let asset_id = Uuid::new_v4();
        let storage_key = format!("release-assets/{asset_id}");
        if store
            .put(&storage_key, bytes::Bytes::from(asset_bytes.clone()))
            .await
            .is_ok()
        {
            let _ = sqlx::query(
                r#"
                INSERT INTO release_assets (
                    id, release_id, project_id, filename, content_type, size_bytes, sha256, storage_key, uploaded_by
                )
                VALUES ($1, $2, $3, 'kanbrix-cli-v1.3.0-linux-amd64.txt', 'text/plain', $4, $5, $6, $7)
                "#,
            )
            .bind(asset_id)
            .bind(rel_id)
            .bind(project_id)
            .bind(asset_bytes.len() as i64)
            .bind(&sha)
            .bind(&storage_key)
            .bind(user.id)
            .execute(pool)
            .await;
        }
    }

    let comp_backend: Option<Uuid> = sqlx::query_scalar(
        r#"
        INSERT INTO project_components (project_id, name, description, lead_user_id)
        VALUES ($1, 'Backend API', 'Rust/Axum REST, Smart HTTP, and Postgres services', $2)
        ON CONFLICT (project_id, name) DO NOTHING
        RETURNING id
        "#,
    )
    .bind(project_id)
    .bind(user.id)
    .fetch_optional(pool)
    .await
    .ok()
    .flatten();

    let comp_frontend: Option<Uuid> = sqlx::query_scalar(
        r#"
        INSERT INTO project_components (project_id, name, description, lead_user_id)
        VALUES ($1, 'Web Frontend', 'React/Vite Kanban boards, Docs, and Code Browser', $2)
        ON CONFLICT (project_id, name) DO NOTHING
        RETURNING id
        "#,
    )
    .bind(project_id)
    .bind(user.id)
    .fetch_optional(pool)
    .await
    .ok()
    .flatten();

    let _ = sqlx::query(
        r#"
        INSERT INTO project_intake_forms (
            project_id, slug, title, description, default_status_id, default_type, default_priority, is_public, enabled, created_by
        )
        VALUES ($1, $2, 'Bug & Feature Intake Form', 'Submit bug reports or feature requests directly into this sample project.', $3, 'Bug', 'Medium', TRUE, TRUE, $4)
        ON CONFLICT (slug) DO NOTHING
        "#,
    )
    .bind(project_id)
    .bind(format!("sample-intake-{suffix_lower}"))
    .bind(default_status_id)
    .bind(user.id)
    .execute(pool)
    .await;

    let team_id: Option<Uuid> = sqlx::query_scalar(
        r#"
        INSERT INTO workspace_teams (workspace_id, name, slug, description, permission)
        VALUES ($1, 'Core Engineering', 'core-engineering', 'Maintainers with push and release access across core repositories.', 'write')
        ON CONFLICT (workspace_id, slug) DO NOTHING
        RETURNING id
        "#,
    )
    .bind(ws)
    .fetch_optional(pool)
    .await
    .ok()
    .flatten();

    if let Some(tid) = team_id {
        let _ = sqlx::query(
            "INSERT INTO workspace_team_members (team_id, user_id) VALUES ($1, $2) ON CONFLICT DO NOTHING",
        )
        .bind(tid)
        .bind(user.id)
        .execute(pool)
        .await;
    }

    // 4. Enrich seeded issues with assignees, story points, due dates, flags, sprints, milestones, releases, components, links & comments
    type DemoEnrichment<'a> = (
        i32,
        i32,
        i64,
        bool,
        Option<&'a str>,
        Option<Uuid>,
        Option<Uuid>,
        Option<Uuid>,
        Option<Uuid>,
    );
    let issue_enrichments: [DemoEnrichment<'_>; 10] = [
        (
            1,
            3,
            -10,
            false,
            None,
            sprint_done,
            milestone_closed,
            release_v1,
            comp_backend,
        ),
        (
            2,
            5,
            -8,
            false,
            None,
            sprint_done,
            milestone_closed,
            release_v1,
            comp_frontend,
        ),
        (
            3,
            3,
            2,
            false,
            None,
            sprint_active,
            milestone_open,
            release_v1_1,
            comp_frontend,
        ),
        (
            4,
            8,
            0,
            false,
            None,
            sprint_active,
            milestone_open,
            release_v1_1,
            comp_backend,
        ),
        (
            5,
            5,
            -1,
            true,
            Some("Waiting on external webhook sandbox credentials"),
            sprint_active,
            milestone_open,
            release_v1_1,
            comp_backend,
        ),
        (
            6,
            3,
            3,
            false,
            None,
            sprint_active,
            milestone_open,
            release_v1_1,
            comp_frontend,
        ),
        (
            7,
            5,
            5,
            false,
            None,
            sprint_active,
            milestone_open,
            release_v1_1,
            comp_backend,
        ),
        (
            8,
            2,
            7,
            false,
            None,
            sprint_active,
            milestone_open,
            release_v1_1,
            comp_backend,
        ),
        (
            9,
            8,
            14,
            false,
            None,
            sprint_planned,
            milestone_open,
            None,
            comp_backend,
        ),
        (
            10,
            2,
            16,
            false,
            None,
            sprint_planned,
            milestone_open,
            None,
            comp_frontend,
        ),
    ];

    for (num, pts, due_offset_days, flagged, flag_reason, sp, ms, rel, comp) in issue_enrichments {
        if let Some(iid) = issue_by_num(num) {
            let _ = sqlx::query(
                r#"
                UPDATE issues
                SET assignee_id = $2,
                    story_points = $3,
                    due_date = $4,
                    flagged = $5,
                    flag_reason = $6,
                    sprint_id = $7,
                    milestone_id = $8,
                    release_id = $9,
                    component_id = $10
                WHERE id = $1
                "#,
            )
            .bind(iid)
            .bind(if num == 10 { None } else { Some(user.id) })
            .bind(pts)
            .bind(now + Duration::days(due_offset_days))
            .bind(flagged)
            .bind(flag_reason)
            .bind(sp)
            .bind(ms)
            .bind(rel)
            .bind(comp)
            .execute(pool)
            .await;
        }
    }

    if let (Some(i4), Some(i5)) = (issue_by_num(4), issue_by_num(5)) {
        let _ = sqlx::query(
            "INSERT INTO issue_links (source_issue_id, target_issue_id, link_type) VALUES ($1, $2, 'relates_to') ON CONFLICT DO NOTHING",
        )
        .bind(i4)
        .bind(i5)
        .execute(pool)
        .await;

        let _ = sqlx::query(
            "INSERT INTO comments (issue_id, author_id, body) VALUES ($1, $2, $3)",
        )
        .bind(i4)
        .bind(user.id)
        .bind("Opened Pull Request #1 (`feature/oauth-pkce` -> `main`) with S256 PKCE verifier. Ready for final merge!")
        .execute(pool)
        .await;

        let _ = sqlx::query("INSERT INTO comments (issue_id, author_id, body) VALUES ($1, $2, $3)")
            .bind(i5)
            .bind(user.id)
            .bind("Flagged as blocked while waiting on staging webhook replay credentials.")
            .execute(pool)
            .await;
    }

    // 5. Extra Board, Saved Filters & SLA Policies
    let _ = sqlx::query(
        r#"
        INSERT INTO project_boards (project_id, name, description, position, filter_params, is_default, created_by)
        VALUES ($1, 'Bug Triage Board', 'Focused view showing only open bugs and defects', 2000.0, '{"type":"Bug"}'::jsonb, FALSE, $2)
        "#,
    )
    .bind(project_id)
    .bind(user.id)
    .execute(pool)
    .await;

    let _ = sqlx::query(
        r#"
        INSERT INTO project_saved_filters (project_id, user_id, name, query_params)
        VALUES
            ($1, $2, 'High & Urgent', '{"priority":"High"}'::jsonb),
            ($1, $2, 'Flagged Blockers', '{"flagged":"true"}'::jsonb)
        "#,
    )
    .bind(project_id)
    .bind(user.id)
    .execute(pool)
    .await;

    let _ = sqlx::query(
        r#"
        INSERT INTO project_sla_policies (project_id, priority, first_response_minutes, resolution_minutes, enabled)
        VALUES
            ($1, 'Urgent', 60, 240, TRUE),
            ($1, 'High', 240, 1440, TRUE)
        ON CONFLICT (project_id, priority) DO NOTHING
        "#,
    )
    .bind(project_id)
    .execute(pool)
    .await;

    // 6. Rich Project Docs (with GFM table + Mermaid diagram + nested child doc)
    let arch_doc_id: Option<Uuid> = sqlx::query_scalar(
        r#"
        INSERT INTO project_docs (project_id, title, content, position, created_by, updated_by)
        VALUES ($1, 'Architecture Overview', $2, 1000.0, $3, $3)
        RETURNING id
        "#,
    )
    .bind(project_id)
    .bind(format!(
        "# {project_key} Architecture Overview (v1.4.0)\n\nThis sample project demonstrates the complete **Kanbrix v1.4.0 Forge+** platform.\n\n## System Flow\n\n```mermaid\nflowchart LR\n    UI[\"React UI or Zero-npm Rust WASM UI\"] --> API[\"Kanbrix API (Rust / Axum)\"]\n    API --> Cache[\"L1 Rust HashMap + Optional L2 Redis\"]\n    API --> DB[\"PostgreSQL or MariaDB Bridge\"]\n    API --> Git[\"Native Git, PRs & Actions CI\"]\n    Git --> Reg[\"OCI & Package Registry\"]\n```\n\n## Included Capabilities\n\n| Module | What to Explore |\n| --- | --- |\n| **Board & Sprints** | 10 issues across all columns, story points, SLA badges, flagged blocker, Bug Triage board |\n| **Code & PRs** | Bare Git repo with `main` & `feature/oauth-pkce`, PR #1 with inline diff & AI Code Review |\n| **Actions CI** | Workflow runs (success + failure ready for AI triage), runner, and masked secret |\n| **Packages** | OCI manifest (`1.4.0`), npm SDK (`1.4.0`), and downloadable generic CLI artifact |\n| **v1.4.0 Platform** | Native Rust `RwLock<HashMap>` + Redis tiered cache, MariaDB compatibility bridge, zero-npm WASM frontend, and Arch/Debian bare-metal guides |\n"
    ))
    .bind(user.id)
    .fetch_optional(pool)
    .await
    .ok()
    .flatten();

    if let Some(parent_id) = arch_doc_id {
        let _ = sqlx::query(
            r#"
            INSERT INTO project_docs (project_id, parent_id, title, content, position, created_by, updated_by)
            VALUES ($1, $2, 'Forge+ Developer Quickstart', $3, 1000.0, $4, $4)
            "#,
        )
        .bind(project_id)
        .bind(parent_id)
        .bind("## Quickstart\n\n1. Open **Code** in the sidebar to browse files, commits, and Pull Request `#1`.\n2. Click **Review with AI Bot** on PR `#1` or **Explain failure with AI Bot** under **Actions**.\n3. Open **Packages** to inspect OCI, npm, and generic `v1.4.0` registry artifacts.\n4. Visit **Settings -> System** to inspect the active database backend (PostgreSQL or MariaDB bridge) and live L1 in-memory / L2 Redis cache hit rates.\n5. Visit **Members** to see Organization Teams and Enterprise SCIM 2.0 provisioning.\n")
        .bind(user.id)
        .execute(pool)
        .await;
    }

    let _ = sqlx::query(
        r#"
        INSERT INTO project_docs (project_id, title, content, position, created_by, updated_by)
        VALUES ($1, 'Release & Incident Runbook', $2, 2000.0, $3, $3)
        "#,
    )
    .bind(project_id)
    .bind("## Pre-Release Checklist\n\n- [x] Verify PostgreSQL migrations (or MariaDB bridge schema) and `/ready` checks\n- [x] Confirm CI pipeline status checks pass on `main`\n- [x] Inspect `/metrics` for `kanbrix_cache_hits_total` and memory budget\n- [ ] Merge Pull Request `#1` to auto-close linked OAuth issue\n- [ ] Publish `v1.4.0` release notes and SHA-256 binary checksums\n")
    .bind(user.id)
    .execute(pool)
    .await;

    // 7. Phase 2, 3, 4 & 6: Native Bare Git Repo + Branch Protection + PR #1 + Reviews + CI Actions + ForgeFed
    let repo_slug = format!("forge-service-{suffix_lower}");
    let repo_name = format!("Forge Service ({project_key})");
    let repo_id: Option<Uuid> = sqlx::query_scalar(
        r#"
        INSERT INTO repositories (
            workspace_id, project_id, name, slug, description, default_branch, visibility, created_by
        )
        VALUES ($1, $2, $3, $4, 'Sample bare Git repository with branches, tags, PR #1, and CI workflows.', 'main', 'public', $5)
        RETURNING id
        "#,
    )
    .bind(ws)
    .bind(project_id)
    .bind(&repo_name)
    .bind(&repo_slug)
    .bind(user.id)
    .fetch_optional(pool)
    .await
    .ok()
    .flatten();

    if let Some(rid) = repo_id {
        let author_email: String = sqlx::query_scalar("SELECT email FROM users WHERE id = $1")
            .bind(user.id)
            .fetch_optional(pool)
            .await
            .ok()
            .flatten()
            .unwrap_or_else(|| "noreply@kanbrix.local".into());

        let disk_path = crate::domain::git::engine::repo_disk_path(ws, rid);
        let (base_sha, head_sha) = match crate::domain::git::engine::seed_demo_bare_repo(
            &disk_path,
            project_key,
            &repo_name,
            &user.name,
            &author_email,
        )
        .await
        {
            Ok(shas) => shas,
            Err(err) => {
                tracing::warn!(repo_id = %rid, error = ?err, "seed_demo_bare_repo failed");
                (String::new(), String::new())
            }
        };

        let size_bytes = crate::domain::git::engine::compute_dir_size_bytes(disk_path).await;
        let _ = sqlx::query("UPDATE repositories SET size_bytes = $1 WHERE id = $2")
            .bind(size_bytes)
            .bind(rid)
            .execute(pool)
            .await;

        let _ = sqlx::query(
            r#"
            INSERT INTO branch_protection_rules (
                repository_id, branch_pattern, require_pr, required_approvals,
                require_status_checks, block_force_push, block_deletion
            )
            VALUES ($1, 'main', FALSE, 1, FALSE, TRUE, TRUE)
            ON CONFLICT (repository_id, branch_pattern) DO NOTHING
            "#,
        )
        .bind(rid)
        .execute(pool)
        .await;

        // Phase 3: Pull Request #1 with human approval, AI Bot review, inline comment, and auto-close link
        let pr_id: Option<Uuid> = sqlx::query_scalar(
            r#"
            INSERT INTO pull_requests (
                repository_id, number, title, body, state, is_draft,
                source_branch, target_branch, head_sha, base_sha, author_id
            )
            VALUES ($1, 1, 'Add OAuth 2.1 PKCE verifier', $2, 'open', FALSE, 'feature/oauth-pkce', 'main', $3, $4, $5)
            RETURNING id
            "#,
        )
        .bind(rid)
        .bind(format!(
            "Implements S256 PKCE verification helper for OAuth 2.1 and Git Smart HTTP clients.\n\nCloses {project_key}-4"
        ))
        .bind(&head_sha)
        .bind(&base_sha)
        .bind(user.id)
        .fetch_optional(pool)
        .await
        .ok()
        .flatten();

        if let Some(pid) = pr_id {
            if let Some(i4) = issue_by_num(4) {
                let _ = sqlx::query(
                    "INSERT INTO pull_request_issues (pull_request_id, issue_id, auto_close) VALUES ($1, $2, TRUE) ON CONFLICT DO NOTHING",
                )
                .bind(pid)
                .bind(i4)
                .execute(pool)
                .await;
            }
            let _ = sqlx::query(
                r#"
                INSERT INTO pull_request_reviews (pull_request_id, reviewer_id, state, body, commit_sha)
                VALUES ($1, $2, 'approved', 'Clean scaffold — ready to merge once CI checks finish.', $3)
                "#,
            )
            .bind(pid)
            .bind(user.id)
            .bind(&head_sha)
            .execute(pool)
            .await;

            let _ = sqlx::query(
                r#"
                INSERT INTO pull_request_reviews (pull_request_id, reviewer_id, reviewer_label, state, body, commit_sha)
                VALUES ($1, NULL, 'Kanbrix AI Bot', 'commented', $2, $3)
                "#,
            )
            .bind(pid)
            .bind("### Kanbrix AI Code Review\n\nChecked **2** file(s).\n\n**Findings:**\n- **Open TODOs:** `src/pkce.rs` contains a `TODO` for Prometheus metrics — track as a follow-up issue.\n- **Test coverage:** Add a unit test for RFC 7636 S256 vectors before shipping to production.")
            .bind(&head_sha)
            .execute(pool)
            .await;

            let _ = sqlx::query(
                r#"
                INSERT INTO pull_request_line_comments (pull_request_id, path, side, line, body, author_id)
                VALUES ($1, 'src/pkce.rs', 'new', 2, 'Let us wire this Prometheus counter into /metrics in Sprint 3.', $2)
                "#,
            )
            .bind(pid)
            .bind(user.id)
            .execute(pool)
            .await;
        }

        // Phase 4: Self-hosted runner, CI runs (success + failure for AI triage), commit status & secret
        let (_, runner_hash) = crate::common::auth::generate_prefixed_token(
            crate::domain::actions::RUNNER_TOKEN_PREFIX,
            24,
        );
        let runner_id: Option<Uuid> = sqlx::query_scalar(
            r#"
            INSERT INTO ci_runners (workspace_id, name, token_hash, token_prefix, labels, status, last_heartbeat_at, created_by)
            VALUES ($1, $2, $3, 'kbx_run_demo', ARRAY['linux', 'docker']::TEXT[], 'online', NOW(), $4)
            RETURNING id
            "#,
        )
        .bind(ws)
        .bind(format!("linux-docker-runner-{suffix_lower}"))
        .bind(&runner_hash)
        .bind(user.id)
        .fetch_optional(pool)
        .await
        .ok()
        .flatten();

        let run1_id: Option<Uuid> = sqlx::query_scalar(
            r#"
            INSERT INTO ci_workflow_runs (
                repository_id, run_number, workflow_name, workflow_path, event, git_ref,
                commit_sha, status, triggered_by, started_at, completed_at
            )
            VALUES ($1, 1, 'CI Pipeline', '.kanbrix/workflows/ci.yml', 'push', 'main', $2, 'success', $3, $4, NOW())
            RETURNING id
            "#,
        )
        .bind(rid)
        .bind(&base_sha)
        .bind(user.id)
        .bind(now - Duration::minutes(4))
        .fetch_optional(pool)
        .await
        .ok()
        .flatten();

        if let Some(r1) = run1_id {
            let _ = sqlx::query(
                r#"
                INSERT INTO ci_jobs (run_id, name, runner_id, status, logs, exit_code, started_at, completed_at)
                VALUES ($1, 'build-and-test', $2, 'success', $3, 0, $4, NOW())
                "#,
            )
            .bind(r1)
            .bind(runner_id)
            .bind("[kanbrix-runner] Checked out main\n[kanbrix-runner] Running cargo test --locked\ntest health_status ... ok\ntest result: ok. 12 passed; 0 failed; finished in 0.41s\n")
            .bind(now - Duration::minutes(4))
            .execute(pool)
            .await;
        }

        let run2_id: Option<Uuid> = sqlx::query_scalar(
            r#"
            INSERT INTO ci_workflow_runs (
                repository_id, run_number, workflow_name, workflow_path, event, git_ref,
                commit_sha, status, triggered_by, started_at, completed_at
            )
            VALUES ($1, 2, 'Integration & Lint Check', '.kanbrix/workflows/ci.yml', 'pull_request', 'feature/oauth-pkce', $2, 'failure', $3, $4, NOW())
            RETURNING id
            "#,
        )
        .bind(rid)
        .bind(&head_sha)
        .bind(user.id)
        .bind(now - Duration::minutes(1))
        .fetch_optional(pool)
        .await
        .ok()
        .flatten();

        if let Some(r2) = run2_id {
            let _ = sqlx::query(
                r#"
                INSERT INTO ci_jobs (run_id, name, runner_id, status, logs, exit_code, started_at, completed_at)
                VALUES ($1, 'clippy-and-e2e', $2, 'failure', $3, 1, $4, NOW())
                "#,
            )
            .bind(r2)
            .bind(runner_id)
            .bind("[kanbrix-runner] Checked out feature/oauth-pkce\n[kanbrix-runner] Running cargo clippy --locked -- -D warnings\nerror[E0599]: sample integration test connection refused on redis:6379\nProcess exited with code 1\n")
            .bind(now - Duration::minutes(1))
            .execute(pool)
            .await;
        }

        if !head_sha.is_empty() {
            let _ = sqlx::query(
                r#"
                INSERT INTO ci_commit_statuses (repository_id, commit_sha, context, state, description)
                VALUES ($1, $2, 'CI Pipeline', 'success', 'All unit tests passed')
                ON CONFLICT (repository_id, commit_sha, context) DO NOTHING
                "#,
            )
            .bind(rid)
            .bind(&head_sha)
            .execute(pool)
            .await;
        }

        let _ = sqlx::query(
            r#"
            INSERT INTO ci_secrets (repository_id, name, encrypted_value, created_by)
            VALUES ($1, 'REGISTRY_DEPLOY_KEY', 'masked-sample-secret', $2)
            ON CONFLICT (repository_id, name) DO NOTHING
            "#,
        )
        .bind(rid)
        .bind(user.id)
        .execute(pool)
        .await;

        // Phase 6: ForgeFed outbox activity
        let _ = sqlx::query(
            r#"
            INSERT INTO federation_activities (repository_id, direction, activity_type, actor_uri, payload)
            VALUES ($1, 'outbound', 'Create', 'https://kanbrix.local/ap/system', $2)
            "#,
        )
        .bind(rid)
        .bind(json!({
            "type": "Create",
            "summary": format!("Published tag v1.4.0 on {repo_name}"),
            "tag": "v1.4.0"
        }))
        .execute(pool)
        .await;
    }

    // 8. Phase 5: Package & OCI Container Registry samples (stored in Kanbrix storage)
    if let Ok(store) = crate::common::storage::from_env() {
        let sample_packages = [
            (
                "oci",
                format!("forge-service-{suffix_lower}"),
                "1.4.0",
                "manifest.json",
                "application/vnd.oci.image.manifest.v1+json",
                "Sample OCI container image manifest",
                br#"{"schemaVersion":2,"mediaType":"application/vnd.oci.image.manifest.v1+json","layers":[]}"#.to_vec(),
            ),
            (
                "npm",
                format!("forge-sdk-{suffix_lower}"),
                "1.4.0",
                "forge-sdk-1.4.0.tgz",
                "application/gzip",
                "TypeScript client SDK for Kanbrix Forge+",
                b"Kanbrix Forge+ Sample npm SDK v1.4.0\n".to_vec(),
            ),
            (
                "generic",
                format!("forge-cli-{suffix_lower}"),
                "1.4.0",
                "forge-cli-1.4.0.bin",
                "application/octet-stream",
                "Prebuilt Forge+ command-line utility",
                b"Kanbrix Forge+ Sample Generic CLI Package v1.4.0\n".to_vec(),
            ),
        ];

        for (eco, pkg_name, ver, fname, ctype, desc, data) in sample_packages {
            let blob_id = Uuid::new_v4();
            let digest = format!("sha256:{}", hex::encode(Sha256::digest(&data)));
            let size = data.len() as i64;
            let key = format!("registry/{ws}/{eco}/{blob_id}");
            if store.put(&key, bytes::Bytes::from(data)).await.is_ok() {
                if let Ok(Some(pkg_id)) = sqlx::query_scalar::<_, Uuid>(
                    r#"
                    INSERT INTO registry_packages (workspace_id, project_id, ecosystem, name, description)
                    VALUES ($1, $2, $3, $4, $5)
                    ON CONFLICT (workspace_id, ecosystem, name) DO NOTHING
                    RETURNING id
                    "#,
                )
                .bind(ws)
                .bind(project_id)
                .bind(eco)
                .bind(&pkg_name)
                .bind(desc)
                .fetch_optional(pool)
                .await
                {
                    let _ = sqlx::query(
                        r#"
                        INSERT INTO registry_package_versions (
                            id, package_id, version, filename, content_type,
                            digest_sha256, size_bytes, storage_key, uploaded_by
                        )
                        VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9)
                        ON CONFLICT DO NOTHING
                        "#,
                    )
                    .bind(blob_id)
                    .bind(pkg_id)
                    .bind(ver)
                    .bind(fname)
                    .bind(ctype)
                    .bind(&digest)
                    .bind(size)
                    .bind(&key)
                    .bind(user.id)
                    .execute(pool)
                    .await;
                }
            }
        }
    }

    Ok(())
}

/// The date of a webhook payload field, as RFC 3339 or as `2026-12-22 10:00:00 UTC`. A year
/// outside 1 to 9999 is no date.
fn payload_date(value: Option<&Value>) -> Option<DateTime<Utc>> {
    let text = value?.as_str()?;
    DateTime::parse_from_rfc3339(text)
        .map(|date| date.with_timezone(&Utc))
        .or_else(|_| {
            NaiveDateTime::parse_from_str(text, "%Y-%m-%d %H:%M:%S UTC").map(|date| date.and_utc())
        })
        .ok()
        .filter(|date| (1..=9999).contains(&date.year()))
}

fn extract_issue_refs(text: &str) -> Vec<(String, i32)> {
    let mut refs = Vec::new();
    let bytes = text.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i].is_ascii_alphanumeric() {
            let start = i;
            while i < bytes.len() && bytes[i].is_ascii_alphanumeric() {
                i += 1;
            }
            if i < bytes.len() && bytes[i] == b'-' && (2..=10).contains(&(i - start)) {
                let key = &text[start..i];
                if key
                    .chars()
                    .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit())
                    && key.chars().any(|c| c.is_ascii_uppercase())
                {
                    let num_start = i + 1;
                    let mut j = num_start;
                    while j < bytes.len() && bytes[j].is_ascii_digit() {
                        j += 1;
                    }
                    if j > num_start {
                        if let Ok(num) = text[num_start..j].parse::<i32>() {
                            let pair = (key.to_string(), num);
                            if !refs.contains(&pair) {
                                refs.push(pair);
                            }
                        }
                        i = j;
                        continue;
                    }
                }
            }
        } else {
            i += 1;
        }
    }
    refs
}

#[derive(Serialize, Deserialize, sqlx::FromRow)]
pub struct GitSettings {
    opened: Option<Uuid>,
    merged: Option<Uuid>,
}

pub async fn git_settings(
    user: AuthenticatedUser,
    State(state): State<AppState>,
    Path((ws, project)): Path<(Uuid, Uuid)>,
) -> Result<Json<GitSettings>, AppError> {
    verify_workspace_membership(&state.pool, ws, user.id).await?;
    let settings = sqlx::query_as("SELECT git_opened_status AS opened, git_merged_status AS merged FROM projects WHERE id=$1 AND workspace_id=$2")
        .bind(project).bind(ws).fetch_optional(&state.pool).await?
        .ok_or_else(|| AppError::NotFound("Project".into()))?;
    Ok(Json(settings))
}

pub async fn save_git_settings(
    user: AuthenticatedUser,
    State(state): State<AppState>,
    Path((ws, project)): Path<(Uuid, Uuid)>,
    Json(settings): Json<GitSettings>,
) -> Result<Json<GitSettings>, AppError> {
    if !verify_workspace_membership(&state.pool, ws, user.id)
        .await?
        .can_manage_workspace()
    {
        return Err(AppError::Forbidden("Administrator access required".into()));
    }
    let updated = sqlx::query("UPDATE projects SET git_opened_status=$3, git_merged_status=$4 WHERE id=$1 AND workspace_id=$2 AND ($3::uuid IS NULL OR EXISTS(SELECT 1 FROM issue_statuses WHERE project_id=$1 AND id=$3)) AND ($4::uuid IS NULL OR EXISTS(SELECT 1 FROM issue_statuses WHERE project_id=$1 AND id=$4))")
        .bind(project).bind(ws).bind(settings.opened).bind(settings.merged).execute(&state.pool).await?;
    if updated.rows_affected() == 0 {
        return Err(AppError::BadRequest(
            "Choose a status from the selected project".into(),
        ));
    }
    Ok(Json(settings))
}

pub async fn git_webhook(
    State(state): State<AppState>,
    Path(ws): Path<Uuid>,
    headers: HeaderMap,
    Json(payload): Json<Value>,
) -> Result<Json<Value>, AppError> {
    let raw = headers
        .get("authorization")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .ok_or_else(|| AppError::Unauthorized("Integration token required".into()))?;

    let valid: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM integration_settings WHERE workspace_id=$1 AND token_hash=$2)",
    )
    .bind(ws)
    .bind(crate::common::auth::hash_token(raw))
    .fetch_one(&state.pool)
    .await
    .map_err(AppError::DatabaseError)?;

    if !valid {
        return Err(AppError::Unauthorized("Invalid integration token".into()));
    }

    let pr_title = payload
        .pointer("/pull_request/title")
        .or_else(|| payload.pointer("/object_attributes/title"))
        .or_else(|| payload.get("title"))
        .and_then(Value::as_str)
        .unwrap_or("");
    let pr_url = payload
        .pointer("/pull_request/html_url")
        .or_else(|| payload.pointer("/object_attributes/url"))
        .or_else(|| payload.get("url"))
        .and_then(Value::as_str)
        .unwrap_or("");
    let merged = payload
        .pointer("/pull_request/merged")
        .or_else(|| payload.get("merged"))
        .and_then(Value::as_bool)
        .unwrap_or(false)
        || payload
            .pointer("/object_attributes/state")
            .or_else(|| payload.get("state"))
            .and_then(Value::as_str)
            .is_some_and(|s| s.eq_ignore_ascii_case("merged"));
    let action = payload
        .get("action")
        .or_else(|| payload.pointer("/object_attributes/action"))
        .or_else(|| payload.get("state"))
        .and_then(Value::as_str)
        .unwrap_or(if merged { "merged" } else { "updated" });

    let pr_created_at = payload_date(
        payload
            .pointer("/pull_request/created_at")
            .or_else(|| payload.pointer("/object_attributes/created_at"))
            .or_else(|| payload.get("created_at")),
    );
    let mut texts = vec![(pr_title, pr_created_at)];
    if let Some(commits) = payload.get("commits").and_then(Value::as_array) {
        for c in commits {
            if let Some(msg) = c.get("message").and_then(Value::as_str) {
                texts.push((msg, payload_date(c.get("timestamp"))));
            }
        }
    }

    // Each key once, with the latest date it is mentioned with: it is trusted if any
    // mention is, and no date sorts before every date.
    let mut refs: Vec<(String, i32, Option<DateTime<Utc>>)> = Vec::new();
    for (text, written_at) in texts {
        for (key, number) in extract_issue_refs(text) {
            match refs.iter_mut().find(|r| r.0 == key && r.1 == number) {
                Some((_, _, latest)) => *latest = (*latest).max(written_at),
                None => refs.push((key, number, written_at)),
            }
        }
    }
    let mut linked = Vec::new();
    let mut ambiguous = Vec::new();

    let mut tx = state.pool.begin().await?;
    for (proj_key, issue_num, written_at) in refs {
        let found = sqlx::query_as::<_, (Uuid, Uuid, Uuid)>(
            r#"
            SELECT i.id, i.project_id, i.reporter_id
            FROM issues i
            JOIN projects p ON p.id = i.project_id
            WHERE p.workspace_id = $1 AND p.project_key = $2 AND i.issue_number = $3
            "#,
        )
        .bind(ws)
        .bind(&proj_key)
        .bind(issue_num)
        .fetch_optional(&mut *tx)
        .await
        .map_err(AppError::DatabaseError)?;

        let Some((issue_id, project_id, reporter_id)) = found else {
            continue;
        };
        let key = format!("{proj_key}-{issue_num}");
        if !key_history::is_trusted(&mut tx, ws, &key, issue_id, written_at).await? {
            ambiguous.push(key);
            continue;
        }

        let comment_body = if pr_url.is_empty() {
            format!("Git activity ({action}): {pr_title}")
        } else {
            format!("Git PR ({action}): [{pr_title}]({pr_url})")
        };

        sqlx::query("INSERT INTO comments (issue_id, author_id, body) VALUES ($1, $2, $3)")
            .bind(issue_id)
            .bind(reporter_id)
            .bind(comment_body)
            .execute(&mut *tx)
            .await
            .map_err(AppError::DatabaseError)?;

        let target_cat = if merged {
            Some("Done")
        } else if matches!(action, "opened" | "open") {
            Some("InReview")
        } else {
            None
        };
        if let Some(cat) = target_cat {
            if let Some(status_id) = sqlx::query_scalar::<_, Option<Uuid>>(
                "SELECT COALESCE(CASE WHEN $2 = 'Done' THEN git_merged_status ELSE git_opened_status END, (SELECT id FROM issue_statuses WHERE project_id=$1 AND category=$2 ORDER BY position LIMIT 1)) FROM projects WHERE id=$1",
            )
            .bind(project_id)
            .bind(cat)
            .fetch_one(&mut *tx)
            .await
            .map_err(AppError::DatabaseError)?
            {
                sqlx::query("UPDATE issues SET status_id = $1, updated_at = NOW() WHERE id = $2")
                    .bind(status_id)
                    .bind(issue_id)
                    .execute(&mut *tx)
                    .await
                    .map_err(AppError::DatabaseError)?;
            }
        }

        linked.push(key);
    }

    tx.commit().await?;
    Ok(Json(
        json!({ "linked_issues": linked, "ambiguous_issues": ambiguous }),
    ))
}

#[cfg(test)]
mod sync_tests {
    use super::*;
    use axum::{
        extract::Query,
        http::{header::LINK, HeaderMap, HeaderValue},
        routing::{get, post},
        Router,
    };

    #[tokio::test]
    async fn github_preview_follows_link_headers_past_pull_request_pages() {
        async fn issues(Query(params): Query<HashMap<String, String>>) -> (HeaderMap, Json<Value>) {
            let page = params["page"].parse::<usize>().unwrap();
            let mut headers = HeaderMap::new();
            let item = if page < 6 {
                headers.insert(
                    LINK,
                    HeaderValue::from_str(&format!(
                        "<https://api.github.com/repositories/42/issues?page={}>; rel=\"next\"",
                        page + 1
                    ))
                    .unwrap(),
                );
                json!({"number": page, "title": "Pull request", "pull_request": {}})
            } else {
                json!({"number": 67, "title": "An issue", "state": "open"})
            };
            (headers, Json(json!([item])))
        }

        let app = Router::new()
            .route(
                "/repos/example/review",
                get(|| async { Json(json!({"id": 42, "name": "Review"})) }),
            )
            .route("/repositories/42/issues", get(issues));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let result =
            preview_github_with_client(&reqwest::Client::new(), &base, "fixture", "example/review")
                .await
                .unwrap();
        server.abort();
        assert_eq!(result.source_id, "github:42");
        assert_eq!(result.issues.len(), 1);
        assert_eq!(result.issues[0].external_id, "#67");
    }

    #[tokio::test]
    async fn linear_preview_reads_each_page_using_the_end_cursor() {
        async fn issues(Json(request): Json<Value>) -> Json<Value> {
            let (identifier, has_next_page, end_cursor) = match &request["variables"]["after"] {
                Value::Null => ("ENG-1", true, Some("page-2")),
                Value::String(cursor) if cursor == "page-2" => ("ENG-2", false, None),
                cursor => panic!("unexpected cursor: {cursor}"),
            };
            Json(json!({"data": {"teams": {"nodes": [{
                "id": "test-team", "key": "ENG", "name": "Engineering",
                "issues": {
                    "pageInfo": {"hasNextPage": has_next_page, "endCursor": end_cursor},
                    "nodes": [{"identifier": identifier, "title": "An issue"}],
                },
            }]}}}))
        }

        let app = Router::new().route("/graphql", post(issues));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = format!("http://{}/graphql", listener.local_addr().unwrap());
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let result =
            preview_linear_with_client(&reqwest::Client::new(), &endpoint, "fixture", "ENG")
                .await
                .unwrap();
        server.abort();
        assert_eq!(result.source_id, "linear:test-team");
        assert_eq!(result.issues.len(), 2);
        assert_eq!(result.issues[0].external_id, "ENG-1");
        assert_eq!(result.issues[1].external_id, "ENG-2");
    }

    #[test]
    fn strict_status_mapping_requires_an_explicit_column_in_the_destination() {
        let destination = Uuid::new_v4();
        let columns = [(destination, "Todo".into(), "Todo".into())];
        let issues = [SyncIssueItem {
            external_id: "ENG-1".into(),
            title: "Issue".into(),
            description: None,
            issue_type: "task".into(),
            priority: "medium".into(),
            status: "Todo".into(),
            labels: vec![],
            reporter: None,
            assignee: None,
            sprint_ids: None,
            attachments: Vec::new(),
        }];
        let mut mapping = ImportStatusMapping {
            workflow_revision: 0,
            status_ids: HashMap::new(),
        };
        assert!(matches!(
            validate_import_status_mapping(&mapping, &issues, &columns),
            Err(AppError::BadRequest(_))
        ));
        mapping.status_ids.insert("Todo".into(), Uuid::new_v4());
        assert!(matches!(
            validate_import_status_mapping(&mapping, &issues, &columns),
            Err(AppError::Conflict(_))
        ));
        mapping.status_ids.insert("Todo".into(), destination);
        assert!(validate_import_status_mapping(&mapping, &issues, &columns).is_ok());
    }

    #[test]
    fn blocks_private_and_reserved_ip_ranges() {
        for ip in [
            "0.1.2.3",
            "10.1.2.3",
            "100.64.0.1",
            "127.0.0.1",
            "169.254.1.1",
            "172.16.0.1",
            "192.168.1.1",
            "192.0.2.1",
            "198.18.0.1",
            "203.0.113.1",
            "224.0.0.1",
            "::1",
            "fc00::1",
            "fe80::1",
            "2001:db8::1",
            "3fff::1",
            "3fff:0fff:ffff:ffff:ffff:ffff:ffff:ffff",
        ] {
            assert!(
                !crate::common::outbound::is_public_destination(ip.parse().unwrap()),
                "{ip} must be blocked"
            );
        }
        for ip in ["8.8.8.8", "1.1.1.1", "2606:4700:4700::1111"] {
            assert!(
                crate::common::outbound::is_public_destination(ip.parse().unwrap()),
                "{ip} should be allowed"
            );
        }
    }

    #[tokio::test]
    async fn rejects_private_jira_hosts_and_url_credentials() {
        assert!(jira_client_for_url(
            Some("http://127.0.0.1:8080"),
            &["https://127.0.0.1:8080".into()]
        )
        .await
        .is_err());
        assert!(jira_client_for_url(
            Some("https://user:pass@127.0.0.1"),
            &["https://127.0.0.1".into()]
        )
        .await
        .is_err());
        assert!(jira_client_for_url(
            Some("https://example.invalid"),
            &["https://127.0.0.1".into()]
        )
        .await
        .is_err());
    }

    #[test]
    fn approved_jira_url_checks_the_url_and_origin_without_network_access() {
        let approved = ["https://jira.example.test".to_string()];
        let url = approved_jira_url(Some(" https://JIRA.example.test/ "), &approved).unwrap();
        assert_eq!(jira_base(&url), "https://jira.example.test");
        let url = approved_jira_url(Some("https://jira.example.test/jira/"), &approved).unwrap();
        assert_eq!(jira_base(&url), "https://jira.example.test/jira");
        assert!(matches!(
            approved_jira_url(Some("https://other.example.test"), &approved),
            Err(AppError::Forbidden(_))
        ));
        for bad in [
            None,
            Some("http://jira.example.test"),
            Some("https://user:pass@jira.example.test"),
            Some("https://jira.example.test/?q=1"),
            Some("not a url"),
        ] {
            assert!(matches!(
                approved_jira_url(bad, &approved),
                Err(AppError::BadRequest(_))
            ));
        }
    }

    #[tokio::test]
    async fn blocks_private_jira_destinations_even_when_allowlisted() {
        let result = jira_client_for_url(
            Some("https://127.0.0.1:8443/jira"),
            &["https://127.0.0.1:8443".into()],
        )
        .await;
        assert!(matches!(result, Err(AppError::Forbidden(_))));
    }

    #[test]
    fn request_origin_must_match_exact_approved_https_origin() {
        let approved = normalize_jira_origin("https://jira.local:443/").unwrap();
        assert_eq!(approved, "https://jira.local");
        assert_eq!(
            jira_request_origin("https://JIRA.local/rest/api"),
            Some(approved)
        );
        assert_ne!(
            jira_request_origin("https://jira.local.evil/rest/api"),
            Some("https://jira.local".into())
        );
        assert!(normalize_jira_origin("http://jira.local").is_none());
        assert!(normalize_jira_origin("https://jira.local/context").is_none());
    }

    #[tokio::test]
    async fn jira_client_does_not_follow_redirects() {
        use axum::{http::StatusCode, routing::get};
        use std::net::SocketAddr;

        let redirected = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let flag = redirected.clone();
        let app = Router::new()
            .route(
                "/start",
                get(|| async { (StatusCode::FOUND, [("location", "/target")]) }),
            )
            .route(
                "/target",
                get(move || {
                    let flag = flag.clone();
                    async move {
                        flag.store(true, std::sync::atomic::Ordering::SeqCst);
                        StatusCode::OK
                    }
                }),
            );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address: SocketAddr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let client = crate::common::outbound::build_pinned_client(
            "jira-test.invalid",
            address,
            reqwest::Client::builder(),
        )
        .unwrap();
        let response = client
            .get(format!("http://jira-test.invalid:{}/start", address.port()))
            .bearer_auth("fixture-secret")
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::FOUND);
        assert!(!redirected.load(std::sync::atomic::Ordering::SeqCst));
        server.abort();
    }

    #[tokio::test]
    async fn cloud_preview_reads_six_pages_and_preserves_description_text() {
        async fn page(Query(params): Query<HashMap<String, String>>) -> Json<Value> {
            let page = params
                .get("nextPageToken")
                .map(|v| v.parse::<usize>().unwrap())
                .unwrap_or(0);
            let issues: Vec<_> = (1..=100).map(|index| json!({
                "key": format!("SRC-{}", page * 100 + index),
                "fields": {"summary": "Pilot ticket", "description": {
                    "type":"doc","content":[{"type":"paragraph","content":[{"type":"text","text":"Details"}]}]
                }}
            })).collect();
            Json(
                json!({"issues":issues, "nextPageToken":(page < 5).then(|| (page + 1).to_string())}),
            )
        }

        let app = Router::new()
            .route(
                "/rest/api/3/project/SRC",
                get(|| async { Json(json!({"name":"Pilot", "key":"SRC"})) }),
            )
            .route("/rest/api/3/search/jql", get(page));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let result =
            preview_jira_with_client(&reqwest::Client::new(), &base, None, "fixture", "SRC")
                .await
                .unwrap();
        server.abort();
        assert_eq!(result.issues.len(), 600);
        assert_eq!(result.issues[599].external_id, "SRC-600");
        assert_eq!(
            result.issues[599].description.as_deref(),
            Some("<p>Details</p>")
        );
    }

    async fn serve_jira(app: Router) -> (String, tokio::task::JoinHandle<()>) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        (base, server)
    }

    #[tokio::test]
    async fn cloud_preview_can_copy_content_and_says_so() {
        let app = Router::new()
            .route(
                "/rest/api/3/project/SRC",
                get(|| async { Json(json!({"name":"Pilot", "key":"SRC"})) }),
            )
            .route(
                "/rest/api/3/search/jql",
                get(|| async { Json(json!({"issues": [{"key": "SRC-1", "fields": {}}]})) }),
            );
        let (base, server) = serve_jira(app).await;
        let result =
            preview_jira_with_client(&reqwest::Client::new(), &base, None, "fixture", "SRC")
                .await
                .unwrap();
        server.abort();
        assert!(result.content_copy);
        assert_eq!(serde_json::to_value(&result).unwrap()["content_copy"], true);
    }

    #[tokio::test]
    async fn server_preview_cannot_copy_content_and_omits_the_flag() {
        let app = Router::new()
            .route(
                "/rest/api/2/project/SRC",
                get(|| async { Json(json!({"name":"Pilot", "key":"SRC"})) }),
            )
            .route(
                "/rest/api/2/search",
                get(|| async {
                    Json(json!({"total": 1, "issues": [{"key": "SRC-1", "fields": {}}]}))
                }),
            );
        let (base, server) = serve_jira(app).await;
        let result =
            preview_jira_with_client(&reqwest::Client::new(), &base, None, "fixture", "SRC")
                .await
                .unwrap();
        server.abort();
        assert_eq!(result.issues.len(), 1);
        assert!(!result.content_copy);
        assert!(serde_json::to_value(&result)
            .unwrap()
            .get("content_copy")
            .is_none());
    }

    #[tokio::test]
    async fn preview_distinguishes_unassigned_from_missing_assignee() {
        async fn page() -> Json<Value> {
            Json(json!({"issues": [
                {"key": "SRC-1", "fields": {
                    "summary": "Unassigned",
                    "assignee": null
                }},
                {"key": "SRC-2", "fields": {"summary": "No assignee field"}},
                {"key": "SRC-3", "fields": {
                    "summary": "Assigned",
                    "assignee": {"accountId": "acc-assignee", "displayName": "John Roe"}
                }}
            ]}))
        }

        let app = Router::new()
            .route(
                "/rest/api/3/project/SRC",
                get(|| async { Json(json!({"name":"Pilot", "key":"SRC"})) }),
            )
            .route("/rest/api/3/search/jql", get(page));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let result =
            preview_jira_with_client(&reqwest::Client::new(), &base, None, "fixture", "SRC")
                .await
                .unwrap();
        server.abort();

        let items: Vec<Value> = result
            .issues
            .iter()
            .map(|issue| serde_json::to_value(issue).unwrap())
            .collect();
        assert_eq!(items[0].get("assignee"), Some(&Value::Null));
        assert!(items[1].get("assignee").is_none());
        assert_eq!(items[2]["assignee"]["account_id"], "acc-assignee");
    }

    #[test]
    fn issue_item_keeps_unassigned_and_missing_assignee_apart() {
        let base = json!({
            "external_id": "SRC-1", "title": "T", "status": "Todo",
            "issue_type": "task", "priority": "medium",
        });
        let with = |extra: Value| {
            let mut item = base.clone();
            item.as_object_mut()
                .unwrap()
                .extend(extra.as_object().unwrap().clone());
            let parsed: SyncIssueItem = serde_json::from_value(item).unwrap();
            serde_json::to_value(parsed).unwrap()
        };
        assert!(with(json!({})).get("assignee").is_none());
        assert_eq!(
            with(json!({"assignee": null})).get("assignee"),
            Some(&Value::Null)
        );
        let person = json!({"account_id": "a", "display_name": "John Roe"});
        assert_eq!(
            with(json!({"assignee": person}))["assignee"]["account_id"],
            "a"
        );
    }

    #[tokio::test]
    async fn preview_lists_attachments() {
        async fn page() -> Json<Value> {
            Json(json!({"issues": [
                {"key": "SRC-1", "fields": {"summary": "First", "attachment": [
                    {"id": "10001", "filename": "shot.png", "size": 12345, "mimeType": "image/png",
                     "content": "https://example.atlassian.net/rest/api/3/attachment/content/10001"},
                    {"id": "10002", "filename": "notes.txt", "size": 7},
                    {"filename": "no-id.png", "size": 1}
                ]}},
                {"key": "SRC-2", "fields": {"summary": "Second"}}
            ]}))
        }

        let app = Router::new()
            .route(
                "/rest/api/3/project/SRC",
                get(|| async { Json(json!({"name":"Pilot", "key":"SRC"})) }),
            )
            .route("/rest/api/3/search/jql", get(page));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let result =
            preview_jira_with_client(&reqwest::Client::new(), &base, None, "fixture", "SRC")
                .await
                .unwrap();
        server.abort();

        let attachments = &result.issues[0].attachments;
        // An entry without an id is counted and listed under a generated id, so
        // the page can report it.
        assert_eq!(attachments.len(), 3);
        assert_eq!(attachments[0].id, "10001");
        assert_eq!(attachments[0].filename, "shot.png");
        assert_eq!(attachments[0].size, 12345);
        assert_eq!(attachments[0].mime_type.as_deref(), Some("image/png"));
        assert_eq!(attachments[1].id, "10002");
        assert_eq!(attachments[1].mime_type, None);
        assert_eq!(attachments[2].id, "missing:2");
        assert_eq!(attachments[2].filename, "no-id.png");
        assert!(result.issues[1].attachments.is_empty());
        let json = serde_json::to_value(&result.issues[1]).unwrap();
        assert!(json.get("attachments").is_none());
    }

    /// Serves one issue that has an attachment and records the `fields` the
    /// preview asked for. `api` is the path version (`3` or `2`).
    async fn preview_with_an_attachment(api: &str) -> (SyncPreviewResponse, String) {
        use axum::extract::Query;
        use std::sync::{Arc, Mutex};
        let asked: Arc<Mutex<String>> = Arc::default();
        let record = asked.clone();
        let search = move |Query(query): Query<HashMap<String, String>>| {
            let record = record.clone();
            async move {
                *record.lock().unwrap() = query.get("fields").cloned().unwrap_or_default();
                Json(json!({"total": 1, "issues": [{"key": "SRC-1", "fields": {
                    "attachment": [{"id": "10001", "filename": "shot.png", "size": 5}]
                }}]}))
            }
        };
        let (project, search_path) = if api == "3" {
            ("/rest/api/3/project/SRC", "/rest/api/3/search/jql")
        } else {
            ("/rest/api/2/project/SRC", "/rest/api/2/search")
        };
        let app = Router::new()
            .route(
                project,
                get(|| async { Json(json!({"name":"Pilot", "key":"SRC"})) }),
            )
            .route(search_path, get(search));
        let (base, server) = serve_jira(app).await;
        let result =
            preview_jira_with_client(&reqwest::Client::new(), &base, None, "fixture", "SRC")
                .await
                .unwrap();
        server.abort();
        let fields = asked.lock().unwrap().clone();
        (result, fields)
    }

    #[tokio::test]
    async fn cloud_preview_requests_and_lists_attachments() {
        let (result, fields) = preview_with_an_attachment("3").await;
        assert!(fields.split(',').any(|field| field == "attachment"));
        assert_eq!(result.issues[0].attachments.len(), 1);
    }

    #[tokio::test]
    async fn server_preview_neither_requests_nor_lists_attachments() {
        let (result, fields) = preview_with_an_attachment("2").await;
        assert!(!fields.split(',').any(|field| field == "attachment"));
        assert!(!result.content_copy);
        assert!(result.issues[0].attachments.is_empty());
    }

    #[tokio::test]
    async fn preview_collects_reporters_assignees_and_comment_authors() {
        async fn page() -> Json<Value> {
            let reporter = json!({
                "accountId": "acc-reporter",
                "displayName": "Jane Doe",
                "emailAddress": "jane@example.test"
            });
            let assignee = json!({"accountId": "acc-assignee", "displayName": "John Roe"});
            let commenter = json!({"accountId": "acc-commenter", "displayName": "Alex Poe"});
            Json(json!({"issues": [
                {"key": "SRC-1", "fields": {
                    "summary": "First",
                    "reporter": reporter,
                    "assignee": assignee,
                    "comment": {"comments": [{"author": commenter}]}
                }},
                {"key": "SRC-2", "fields": {
                    "summary": "Second",
                    "reporter": reporter,
                    "assignee": null,
                    "comment": {"comments": [{"author": reporter}, {"author": commenter}]}
                }}
            ]}))
        }

        let app = Router::new()
            .route(
                "/rest/api/3/project/SRC",
                get(|| async { Json(json!({"name":"Pilot", "key":"SRC"})) }),
            )
            .route("/rest/api/3/search/jql", get(page));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let result =
            preview_jira_with_client(&reqwest::Client::new(), &base, None, "fixture", "SRC")
                .await
                .unwrap();
        server.abort();

        let reporter = result.issues[0].reporter.as_ref().unwrap();
        assert_eq!(reporter.account_id, "acc-reporter");
        assert_eq!(reporter.email.as_deref(), Some("jane@example.test"));
        let assignee = result.issues[0]
            .assignee
            .as_ref()
            .unwrap()
            .as_ref()
            .unwrap();
        assert_eq!(assignee.account_id, "acc-assignee");
        assert_eq!(assignee.email, None);
        assert_eq!(result.issues[1].assignee, Some(None));
        assert_eq!(result.people.len(), 3);
        let ids: Vec<_> = result
            .people
            .iter()
            .map(|p| p.person.account_id.as_str())
            .collect();
        assert_eq!(ids, ["acc-reporter", "acc-assignee", "acc-commenter"]);
    }

    async fn preview_with_fields(fields: Option<Value>) -> SyncPreviewResponse {
        async fn issues(Query(params): Query<HashMap<String, String>>) -> Json<Value> {
            let sprint = json!({"id": 12, "name": "Sprint 12", "state": "active"});
            let older = json!({"id": 11, "name": "Sprint 11", "state": "closed"});
            let mut issues = json!([
                {"key": "SRC-1", "fields": {"summary": "Twice", "customfield_10104": [older, sprint]}},
                {"key": "SRC-2", "fields": {"summary": "Once", "customfield_10104": [sprint]}},
                {"key": "SRC-3", "fields": {"summary": "Never", "customfield_10104": null}},
                {"key": "SRC-4", "fields": {"summary": "Left out"}},
                {"key": "SRC-5", "fields": {"summary": "Unreadable", "customfield_10104": ["?"]}},
            ]);
            // Jira only returns the fields it was asked for.
            if !params["fields"]
                .split(',')
                .any(|f| f == "customfield_10104")
            {
                for issue in issues.as_array_mut().unwrap() {
                    let fields = issue["fields"].as_object_mut().unwrap();
                    fields.remove("customfield_10104");
                }
            }
            Json(json!({ "issues": issues }))
        }
        let mut app = Router::new()
            .route(
                "/rest/api/3/project/SRC",
                get(|| async { Json(json!({"name":"Pilot", "key":"SRC"})) }),
            )
            .route("/rest/api/3/search/jql", get(issues));
        if let Some(fields) = fields {
            app = app.route("/rest/api/3/field", get(|| async move { Json(fields) }));
        }
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let result =
            preview_jira_with_client(&reqwest::Client::new(), &base, None, "fixture", "SRC")
                .await
                .unwrap();
        server.abort();
        result
    }

    fn sprint_ids(preview: &SyncPreviewResponse) -> Vec<Option<Vec<&str>>> {
        preview
            .issues
            .iter()
            .map(|item| {
                let ids = item.sprint_ids.as_ref()?;
                Some(ids.iter().map(String::as_str).collect())
            })
            .collect()
    }

    #[tokio::test]
    async fn jira_preview_lists_each_sprint_once_and_links_the_issues_to_it() {
        let preview = preview_with_fields(Some(json!([
            {"id": "customfield_10104", "schema": {"custom": "com.pyxis.greenhopper.jira:gh-sprint"}}
        ])))
        .await;
        let names: Vec<&str> = preview
            .sprints
            .as_ref()
            .unwrap()
            .iter()
            .map(|sprint| sprint.name.as_str())
            .collect();
        assert_eq!(names, ["Sprint 11", "Sprint 12"]);
        assert_eq!(
            sprint_ids(&preview),
            [
                Some(vec!["11", "12"]),
                Some(vec!["12"]),
                Some(vec![]),
                None,
                None
            ]
        );
    }

    #[tokio::test]
    async fn jira_preview_tells_a_site_without_sprints_from_one_that_hides_them() {
        let without = preview_with_fields(Some(json!([{"id": "summary"}]))).await;
        assert_eq!(without.sprints, Some(vec![]));
        assert_eq!(sprint_ids(&without), [None, None, None, None, None]);

        let hidden = preview_with_fields(None).await;
        assert_eq!(hidden.sprints, None);
        assert_eq!(hidden.issues.len(), 5);
    }
}
