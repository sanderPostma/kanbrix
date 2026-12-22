//! Import runs: a large import as saved state in the database, so that it can be
//! done in many short requests and continued after any of them fails.
//!
//! The Jira token and the login email exist only in the request that carries
//! them. Nothing here stores or logs them, and no type that holds the token
//! derives `Debug`. While a run is open, its issues hold a SHA-256 of the run's
//! id and the email of the account that read their comments, so that another
//! account is recognised; it goes when the run ends.

mod comments;
mod files;
pub mod issues;
mod jobs;
mod report;
mod retry;
pub mod scan;
pub mod sprints;
pub mod start;
pub mod store;

use crate::common::auth::AuthenticatedUser;
use crate::common::error::AppError;
use crate::common::outbound::pin_public_destination;
use crate::common::state::AppState;
use crate::domain::workspaces::import_people::{self, MatchKind};
use crate::domain::workspaces::jira_content::{
    require_integration_admin, JiraAuth, JiraFetchError,
};
use crate::domain::workspaces::jira_source::{is_numeric_id, DownloadClient, JiraApi, JiraSource};
use crate::domain::workspaces::sync::{approved_jira_url, jira_base, pinned_jira_client};
use axum::{
    extract::{Path, Query, State},
    http::StatusCode,
    Json,
};
use serde::Deserialize;
use serde_json::{json, Value};
use sqlx::PgPool;
use start::{StartOutcome, StartRequest};
use std::collections::HashMap;
use std::time::Duration;
use store::{ImportRun, NewRun};
use uuid::Uuid;

pub use crate::domain::workspaces::jira_source::JiraProject;
pub use scan::{run_step, StepLimits, StepResult};

/// Jira's answer to the project lookup, as an error that never carries Jira's text.
fn lookup_error(error: JiraFetchError) -> AppError {
    match error {
        JiraFetchError::Http(401 | 403, _) => AppError::SourceCredentials,
        JiraFetchError::Http(404, _) => {
            AppError::BadRequest("Jira project not found, or not visible to this account".into())
        }
        JiraFetchError::Http(408 | 500..=599, _)
        | JiraFetchError::RateLimited { .. }
        | JiraFetchError::Network(_)
        | JiraFetchError::Timeout => AppError::SourceUnavailable,
        JiraFetchError::Http(200..=299, _) => {
            AppError::BadRequest("Invalid Jira project response".into())
        }
        JiraFetchError::Http(code, _) => {
            AppError::BadRequest(format!("Jira rejected the project lookup (HTTP {code})"))
        }
        other => other.into(),
    }
}

/// The project lookup and count against one Jira site: API v3, then v2 when v3
/// does not know the project, as the preview does. A project without a numeric
/// id is refused with 400. A missing estimate never fails the creation of a run.
pub async fn lookup_jira_project(
    client: &reqwest::Client,
    base: &str,
    auth: &JiraAuth<'_>,
    target: &str,
) -> Result<JiraProject, AppError> {
    let source = |api| {
        JiraSource::new(
            client.clone(),
            base,
            api,
            auth.email.map(str::to_string),
            auth.token.to_string(),
        )
    };
    let mut project = source(JiraApi::Cloud)
        .project(target)
        .await
        .map_err(lookup_error)?;
    // A run lists by the project's numeric id: without one it could never list.
    // `JiraSource::project` leaves that to the caller, as the preview has its own
    // fallback.
    let Some(project_id) = project.project_id.clone().filter(|id| is_numeric_id(id)) else {
        return Err(AppError::BadRequest("Invalid Jira project response".into()));
    };
    // The API version that answered decides which count to ask for.
    let counter = source(if project.api_version == 3 {
        JiraApi::Cloud
    } else {
        JiraApi::Server
    });
    project.estimated_total = counter
        .count(&project_id)
        .await
        .ok()
        .map(|count| count.min(i32::MAX as u64) as i32);
    Ok(project)
}

/// Looks the project up and, only when that works, stores the run.
pub async fn create_jira_run(
    pool: &PgPool,
    ws: Uuid,
    user: Uuid,
    client: &reqwest::Client,
    base: &str,
    auth: &JiraAuth<'_>,
    target: &str,
) -> Result<ImportRun, AppError> {
    let project = lookup_jira_project(client, base, auth, target).await?;
    // The sprint field, as the preview looks for it, with the API that knows the project.
    // Sprints are worth having but not worth failing the run for: when the lookup fails the
    // run goes on without them and says it does not know.
    let sprint_field = JiraSource::new(
        client.clone(),
        base,
        if project.api_version == 3 {
            JiraApi::Cloud
        } else {
            JiraApi::Server
        },
        auth.email.map(str::to_string),
        auth.token.to_string(),
    )
    .sprint_field()
    .await;
    store::insert_run(
        pool,
        ws,
        user,
        &NewRun {
            provider: "jira".into(),
            source_id: project.source_id,
            base_url: base.to_string(),
            api_version: project.api_version,
            source_project_id: project.project_id,
            source_project_key: project.project_key,
            source_project_name: project.project_name,
            estimated_total: project.estimated_total,
            sprint_field_known: sprint_field.is_ok(),
            sprint_field: sprint_field.ok().flatten(),
        },
    )
    .await
}

/// A Jira project key as the import accepts it: `[A-Za-z][A-Za-z0-9_]*`.
fn valid_target(target: &str) -> bool {
    let mut chars = target.chars();
    chars
        .next()
        .is_some_and(|first| first.is_ascii_alphabetic())
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// Holds the token, so it has no `Debug`.
#[derive(Deserialize)]
pub struct CreateRunRequest {
    pub provider: String,
    pub base_url: Option<String>,
    pub email: Option<String>,
    pub token: String,
    pub target: String,
}

#[derive(Deserialize)]
pub struct ListQuery {
    pub open: Option<bool>,
}

async fn one(pool: &PgPool, run: &ImportRun) -> Result<Json<Value>, AppError> {
    let mut json = store::run_json(pool, std::slice::from_ref(run)).await?;
    json.pop()
        .map(Json)
        .ok_or_else(|| AppError::Internal("Run JSON missing".into()))
}

pub async fn create(
    user: AuthenticatedUser,
    State(state): State<AppState>,
    Path(ws): Path<Uuid>,
    Json(req): Json<CreateRunRequest>,
) -> Result<(StatusCode, Json<Value>), AppError> {
    require_integration_admin(&state, ws, user.id).await?;
    if !req.provider.trim().eq_ignore_ascii_case("jira") {
        return Err(AppError::BadRequest(
            "Import runs support Jira only. Use provider jira.".into(),
        ));
    }
    let target = req.target.trim();
    if !valid_target(target) {
        return Err(AppError::BadRequest(
            "The project key must start with a letter and contain only letters, digits and underscores"
                .into(),
        ));
    }
    let token = req.token.trim();
    if token.is_empty() {
        return Err(AppError::BadRequest("An API token is required".into()));
    }
    let allowed_origins: Vec<String> = sqlx::query_scalar(
        "SELECT jira_allowed_origins FROM integration_settings WHERE workspace_id = $1",
    )
    .bind(ws)
    .fetch_optional(&state.pool)
    .await?
    .unwrap_or_default();
    // Both checks end before any request leaves the server.
    let url = approved_jira_url(req.base_url.as_deref(), &allowed_origins)?;
    let client = pinned_jira_client(&url).await?;
    let auth = JiraAuth {
        email: req.email.as_deref(),
        token,
    };
    let run = create_jira_run(
        &state.pool,
        ws,
        user.id,
        &client,
        &jira_base(&url),
        &auth,
        target,
    )
    .await?;
    Ok((StatusCode::CREATED, one(&state.pool, &run).await?))
}

pub async fn list(
    user: AuthenticatedUser,
    State(state): State<AppState>,
    Path(ws): Path<Uuid>,
    Query(query): Query<ListQuery>,
) -> Result<Json<Value>, AppError> {
    require_integration_admin(&state, ws, user.id).await?;
    let runs = store::list_runs(&state.pool, ws, query.open.unwrap_or(false)).await?;
    Ok(Json(
        json!({"runs": store::run_json(&state.pool, &runs).await?}),
    ))
}

pub async fn get(
    user: AuthenticatedUser,
    State(state): State<AppState>,
    Path((ws, run_id)): Path<(Uuid, Uuid)>,
) -> Result<Json<Value>, AppError> {
    require_integration_admin(&state, ws, user.id).await?;
    let run = store::load_run(&state.pool, ws, run_id).await?;
    one(&state.pool, &run).await
}

pub async fn cancel(
    user: AuthenticatedUser,
    State(state): State<AppState>,
    Path((ws, run_id)): Path<(Uuid, Uuid)>,
) -> Result<Json<Value>, AppError> {
    require_integration_admin(&state, ws, user.id).await?;
    let run = store::cancel_run(&state.pool, ws, run_id).await?;
    one(&state.pool, &run).await
}

/// The step's request. It holds the token, so it has no `Debug`.
#[derive(Deserialize)]
pub struct StepRequest {
    pub email: Option<String>,
    pub token: String,
}

/// Does the next work of a Jira run. Permission, the run, its provider, the
/// approval of the site and the address check happen on every call; the site
/// is the run's, never the request's, and the login exists only in this request.
/// The time limits of `StepLimits` bound the work of `run_step` only: the checks
/// before it, and the address lookup, are not part of them.
pub async fn step(
    user: AuthenticatedUser,
    State(state): State<AppState>,
    Path((ws, run_id)): Path<(Uuid, Uuid)>,
    Json(req): Json<StepRequest>,
) -> Result<Json<StepResult>, AppError> {
    require_integration_admin(&state, ws, user.id).await?;
    let run = store::load_run(&state.pool, ws, run_id).await?;
    if run.provider != "jira" {
        return Err(AppError::BadRequest(
            "Only Jira runs are worked in steps".into(),
        ));
    }
    let token = req.token.trim();
    if token.is_empty() {
        return Err(AppError::BadRequest("An API token is required".into()));
    }
    let allowed_origins: Vec<String> = sqlx::query_scalar(
        "SELECT jira_allowed_origins FROM integration_settings WHERE workspace_id = $1",
    )
    .bind(ws)
    .fetch_optional(&state.pool)
    .await?
    .unwrap_or_default();
    // Both checks end before any request leaves the server.
    let url = approved_jira_url(run.base_url.as_deref(), &allowed_origins)?;
    // No total timeout on the client: `JiraSource` limits each request itself.
    let client = pin_public_destination(
        &url,
        reqwest::Client::builder()
            .connect_timeout(std::time::Duration::from_secs(10))
            .user_agent("Kanbrix-Sync/1.0"),
    )
    .await?;
    let source = JiraSource::new(
        client,
        &jira_base(&url),
        if run.api_version == Some(2) {
            JiraApi::Server
        } else {
            JiraApi::Cloud
        },
        req.email
            .as_deref()
            .map(str::trim)
            .filter(|email| !email.is_empty())
            .map(str::to_string),
        token.to_string(),
    )
    // The client for the files is made when the first one is downloaded, once for this step.
    .with_downloads(DownloadClient::pinned(url.clone()));
    Ok(Json(
        run_step(&state, run_id, user.id, &source, &StepLimits::default()).await?,
    ))
}

/// How long a start waits for its own planning before it answers "preparing".
const START_WAIT: Duration = Duration::from_secs(20);

/// Plans the numbers and opens the import of a ready Jira run. Safe to repeat: `200` with the
/// Run once the import is open, `202` while the planning goes on.
pub async fn start(
    user: AuthenticatedUser,
    State(state): State<AppState>,
    Path((ws, run_id)): Path<(Uuid, Uuid)>,
    Json(req): Json<StartRequest>,
) -> Result<(StatusCode, Json<Value>), AppError> {
    require_integration_admin(&state, ws, user.id).await?;
    store::load_run(&state.pool, ws, run_id).await?;
    match start::start_run(&state, run_id, user.id, req, START_WAIT).await? {
        StartOutcome::Started(run) => Ok((StatusCode::OK, one(&state.pool, &run).await?)),
        StartOutcome::Preparing => Ok((StatusCode::ACCEPTED, Json(json!({"status": "preparing"})))),
    }
}

#[derive(Deserialize)]
pub struct MappingRequest {
    pub status_ids: HashMap<String, Uuid>,
}

/// Repairs the mapping of an importing run, for example after a column was deleted.
pub async fn change_mapping(
    user: AuthenticatedUser,
    State(state): State<AppState>,
    Path((ws, run_id)): Path<(Uuid, Uuid)>,
    Json(req): Json<MappingRequest>,
) -> Result<Json<Value>, AppError> {
    require_integration_admin(&state, ws, user.id).await?;
    store::load_run(&state.pool, ws, run_id).await?;
    let run = start::change_mapping(&state.pool, ws, run_id, &req.status_ids).await?;
    one(&state.pool, &run).await
}

/// Most people one page of `/people` holds, and its default.
const PEOPLE_MAX_LIMIT: i64 = 1000;
const PEOPLE_DEFAULT_LIMIT: i64 = 200;

#[derive(Deserialize)]
pub struct PeopleQuery {
    pub after: Option<String>,
    pub limit: Option<i64>,
}

/// The run's people that no workspace member matches by email: unmatched, or
/// matched by name only. Paged by `account_id`; the counts cover every page, so
/// every call reads and matches all the people of the run.
pub async fn people(
    user: AuthenticatedUser,
    State(state): State<AppState>,
    Path((ws, run_id)): Path<(Uuid, Uuid)>,
    Query(query): Query<PeopleQuery>,
) -> Result<Json<Value>, AppError> {
    require_integration_admin(&state, ws, user.id).await?;
    store::load_run(&state.pool, ws, run_id).await?;
    let limit = query.limit.unwrap_or(PEOPLE_DEFAULT_LIMIT);
    if !(1..=PEOPLE_MAX_LIMIT).contains(&limit) {
        return Err(AppError::BadRequest(format!(
            "The limit must be from 1 to {PEOPLE_MAX_LIMIT}"
        )));
    }
    let members = import_people::workspace_members(&state.pool, ws).await?;
    let index = import_people::MemberIndex::new(&members);
    let (mut unmatched_count, mut by_name_count) = (0i64, 0i64);
    let mut page: Vec<import_people::PersonMatch> = Vec::new();
    let mut more = false;
    // Ordered by `account_id` bytewise, the order the `after` cursor is compared in.
    for person in store::run_people(&state.pool, run_id).await? {
        let found = index.resolve(&person);
        match found.matched {
            MatchKind::Email => continue,
            MatchKind::Name => by_name_count += 1,
            MatchKind::None => unmatched_count += 1,
        }
        if query
            .after
            .as_deref()
            .is_some_and(|after| person.account_id.as_str() <= after)
        {
            continue;
        }
        if page.len() as i64 == limit {
            more = true;
        } else {
            page.push(found);
        }
    }
    let next = more
        .then(|| page.last().map(|last| last.person.account_id.clone()))
        .flatten();
    Ok(Json(json!({
        "unmatched_count": unmatched_count,
        "by_name_count": by_name_count,
        "people": page,
        "next": next,
    })))
}

#[derive(Deserialize)]
pub struct ReportQuery {
    pub section: Option<String>,
    pub after: Option<String>,
    pub limit: Option<i64>,
}

/// One page of a section of the report of a run, in any status: what became of every listed
/// issue, which did not get the number of its key, and what could not be copied. Rows are listed
/// after the cursor `after`, in an order that does not change while the run goes on; `next` is the
/// cursor of the next page, or `null` after the last.
///
/// The pages of a run that is still working are provisional: a row that is written after the
/// cursor has passed it (an issue that fails later than the page that ends behind it) is not in
/// the pages that were read before. A page that is to be complete is read, or read again, once the
/// run has finished or was cancelled.
pub async fn report(
    user: AuthenticatedUser,
    State(state): State<AppState>,
    Path((ws, run_id)): Path<(Uuid, Uuid)>,
    Query(query): Query<ReportQuery>,
) -> Result<Json<Value>, AppError> {
    require_integration_admin(&state, ws, user.id).await?;
    store::load_run(&state.pool, ws, run_id).await?;
    let section = report::Section::parse(query.section.as_deref())?;
    let limit = query.limit.unwrap_or(report::MAX_LIMIT);
    if !(1..=report::MAX_LIMIT).contains(&limit) {
        return Err(AppError::BadRequest(format!(
            "The limit must be from 1 to {}",
            report::MAX_LIMIT
        )));
    }
    let (rows, next) =
        report::page(&state.pool, run_id, section, query.after.as_deref(), limit).await?;
    Ok(Json(json!({"rows": rows, "next": next})))
}

/// Gives back what failed in a finished run (issues, threads, files, sprints) and moves the run
/// to `scanning` when an issue has to be read again from the start, else to `ready`. The page
/// then starts the run again. 409 unless the run is finished and something failed.
pub async fn retry(
    user: AuthenticatedUser,
    State(state): State<AppState>,
    Path((ws, run_id)): Path<(Uuid, Uuid)>,
) -> Result<Json<Value>, AppError> {
    require_integration_admin(&state, ws, user.id).await?;
    let run = retry::retry_run(&state.pool, ws, run_id).await?;
    one(&state.pool, &run).await
}
