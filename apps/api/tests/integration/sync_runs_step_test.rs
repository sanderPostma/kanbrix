//! Import runs: the step endpoint and the listing of a project.
//!
//! Jira is a loopback mock, never a real site. The route only accepts approved
//! public HTTPS hosts, so tests that need Jira call `run_step` with a client for
//! the mock; the route is tested for what happens before any request leaves.

use super::support::{
    approve_sites, cleanup, fixture, json_request,
    mock_jira::{issue_id, MockJira, EMAIL, TOKEN},
    test_config, test_pool, test_router, Fixture,
};
use axum::{
    http::{HeaderValue, Method, StatusCode},
    response::IntoResponse,
    routing::post,
    Json, Router,
};
use kanbrix_api::common::error::AppError;
use kanbrix_api::common::state::AppState;
use kanbrix_api::domain::workspaces::import_runs::{run_step, StepLimits, StepResult};
use kanbrix_api::domain::workspaces::jira_source::{JiraApi, JiraSource};
use serde_json::{json, Value};
use sqlx::PgPool;
use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::{Duration, Instant};
use uuid::Uuid;

const SEARCH: &str = "POST /rest/api/3/search/jql";

// ---- helpers ---------------------------------------------------------------

pub(super) fn limits() -> StepLimits {
    StepLimits {
        work: Duration::from_secs(20),
        total: Duration::from_secs(50),
        claim: Duration::from_secs(90),
    }
}

pub(super) async fn add_run_with(
    pool: &PgPool,
    ws: Uuid,
    provider: &str,
    status: &str,
    base_url: &str,
    estimated: Option<i32>,
) -> Uuid {
    sqlx::query_scalar(
        "INSERT INTO import_runs (workspace_id, provider, source_id, base_url, api_version,
             source_project_id, source_project_key, source_project_name, status, estimated_total)
         VALUES ($1, $2, 'jira:https://example.atlassian.net:10000', $3,
             3, '10000', 'KEY', 'Example project', $4, $5)
         RETURNING id",
    )
    .bind(ws)
    .bind(provider)
    .bind(base_url)
    .bind(status)
    .bind(estimated)
    .fetch_one(pool)
    .await
    .unwrap()
}

pub(super) async fn add_run(pool: &PgPool, ws: Uuid, status: &str) -> Uuid {
    add_run_with(
        pool,
        ws,
        "jira",
        status,
        "https://example.atlassian.net",
        None,
    )
    .await
}

/// `count` rows as a finished listing leaves them: row `k` is issue `count + 1 - k`.
pub(super) async fn seed_listed(pool: &PgPool, run: Uuid, count: i32) {
    sqlx::query(
        "INSERT INTO import_run_issues (run_id, seq, source_issue_id)
         SELECT $1, g, (100000 + $2 + 1 - g)::text FROM generate_series(1, $2) g",
    )
    .bind(run)
    .bind(count)
    .execute(pool)
    .await
    .unwrap();
}

pub(super) fn state_of(pool: &PgPool) -> AppState {
    AppState::new(pool.clone(), test_config())
}

pub(super) async fn run_status(pool: &PgPool, run: Uuid) -> String {
    sqlx::query_scalar("SELECT status FROM import_runs WHERE id = $1")
        .bind(run)
        .fetch_one(pool)
        .await
        .unwrap()
}

pub(super) async fn cursor_of(pool: &PgPool, run: Uuid) -> Option<String> {
    sqlx::query_scalar("SELECT list_cursor FROM import_runs WHERE id = $1")
        .bind(run)
        .fetch_one(pool)
        .await
        .unwrap()
}

pub(super) async fn count_state(pool: &PgPool, run: Uuid) -> BTreeMap<String, i64> {
    sqlx::query_as::<_, (String, i64)>(
        "SELECT state, count(*) FROM import_run_issues WHERE run_id = $1 GROUP BY state",
    )
    .bind(run)
    .fetch_all(pool)
    .await
    .unwrap()
    .into_iter()
    .collect()
}

pub(super) async fn claimed_rows(pool: &PgPool, run: Uuid) -> i64 {
    sqlx::query_scalar(
        "SELECT count(*) FROM import_run_issues WHERE run_id = $1 AND claim IS NOT NULL",
    )
    .bind(run)
    .fetch_one(pool)
    .await
    .unwrap()
}

pub(super) async fn row_count(pool: &PgPool, run: Uuid) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM import_run_issues WHERE run_id = $1")
        .bind(run)
        .fetch_one(pool)
        .await
        .unwrap()
}

/// Runs steps until the run reaches `until`, never waiting as long as asked.
pub(super) async fn drive(
    state: &AppState,
    run: Uuid,
    source: &JiraSource,
    until: &str,
) -> StepResult {
    let limits = limits();
    for _ in 0..400 {
        let result = run_step(state, run, source, &limits).await.unwrap();
        if result.status == until {
            return result;
        }
        if result.wait_seconds > 0 {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }
    panic!("the run never reached {until}");
}

pub(super) fn runs_path(fx: &Fixture) -> String {
    format!("/api/v1/workspaces/{}/sync/runs", fx.workspace_id)
}

pub(super) fn run_path(fx: &Fixture, run: Uuid) -> String {
    format!("{}/{run}", runs_path(fx))
}

pub(super) async fn get_run(app: &Router, fx: &Fixture, run: Uuid) -> Value {
    json_request(
        app,
        &fx.token,
        Method::GET,
        &run_path(fx, run),
        json!({}),
        StatusCode::OK,
    )
    .await
}

/// A Jira that answers every request the same way.
pub(super) async fn scripted(status: u16, retry_after: Option<u64>) -> String {
    let app = Router::new().fallback(post(move || async move {
        let mut response = (
            StatusCode::from_u16(status).unwrap(),
            Json(json!({"errorMessages": ["LEAK-from-jira"]})),
        )
            .into_response();
        if let Some(seconds) = retry_after {
            response
                .headers_mut()
                .insert("Retry-After", HeaderValue::from(seconds));
        }
        response
    }));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    base
}

pub(super) fn source_for(base: &str) -> JiraSource {
    JiraSource::new(
        reqwest::Client::new(),
        base,
        JiraApi::Cloud,
        Some(EMAIL.to_string()),
        TOKEN.to_string(),
    )
}

#[tokio::test]
async fn seq_follows_listing_order_over_many_pages() {
    let pool = test_pool().await;
    let state = state_of(&pool);
    let fx = fixture(&pool, "Owner").await;
    let mock = MockJira::new(350).await;
    mock.set(|s| s.cloud_page_cap = 100);
    let run = add_run(&pool, fx.workspace_id, "listing").await;
    drive(&state, run, &mock.source(JiraApi::Cloud), "scanning").await;

    let rows: Vec<(i32, String)> = sqlx::query_as(
        "SELECT seq, source_issue_id FROM import_run_issues WHERE run_id = $1 ORDER BY seq",
    )
    .bind(run)
    .fetch_all(&pool)
    .await
    .unwrap();
    assert_eq!(rows.len(), 350);
    for (i, (seq, id)) in rows.iter().enumerate() {
        assert_eq!(*seq, i as i32 + 1, "seq has no gaps");
        assert_eq!(*id, issue_id(350 - i as u64), "seq follows the listing");
    }
    assert_eq!(mock.route_count("POST /rest/api/3/search/jql"), 4);
    assert_eq!(cursor_of(&pool, run).await, None);
    cleanup(&pool, &[fx]).await;
}

#[tokio::test]
async fn empty_project_goes_straight_to_ready() {
    let pool = test_pool().await;
    let state = state_of(&pool);
    let app = test_router(pool.clone());
    let fx = fixture(&pool, "Owner").await;
    let mock = MockJira::new(0).await;
    let run = add_run(&pool, fx.workspace_id, "listing").await;

    let result = run_step(&state, run, &mock.source(JiraApi::Cloud), &limits())
        .await
        .unwrap();
    assert_eq!(result.status, "ready");
    assert_eq!(result.wait_seconds, 0);
    let json = get_run(&app, &fx, run).await;
    assert_eq!(json["status"], "ready");
    assert_eq!(json["total"], 0);
    assert_eq!(json["scanned"], 0);
    assert_eq!(mock.route_count("POST /rest/api/3/issue/bulkfetch"), 0);
    cleanup(&pool, &[fx]).await;
}

// ---- listing ---------------------------------------------------------------

#[tokio::test]
async fn expired_page_token_lists_again() {
    let pool = test_pool().await;
    let state = state_of(&pool);
    let fx = fixture(&pool, "Owner").await;
    let mock = MockJira::new(900).await;
    // An earlier step listed the first 100 issues and saved the page token.
    let run = add_run(&pool, fx.workspace_id, "listing").await;
    sqlx::query(
        "INSERT INTO import_run_issues (run_id, seq, source_issue_id)
         SELECT $1, g, (100000 + 901 - g)::text FROM generate_series(1, 100) g",
    )
    .bind(run)
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query("UPDATE import_runs SET list_cursor = 'tok:100' WHERE id = $1")
        .bind(run)
        .execute(&pool)
        .await
        .unwrap();
    // Jira refuses every page token now; without one it lists everything at once.
    mock.set(|s| s.expire_page_tokens = true);

    drive(&state, run, &mock.source(JiraApi::Cloud), "scanning").await;

    let bodies: Vec<Value> = mock
        .requests()
        .iter()
        .filter(|seen| seen.route == "POST /rest/api/3/search/jql")
        .map(|seen| serde_json::from_str(&seen.body).unwrap())
        .collect();
    assert_eq!(
        bodies[0]["nextPageToken"], "tok:100",
        "the saved token was tried first"
    );
    assert!(
        bodies[1].get("nextPageToken").is_none(),
        "then the listing started again"
    );
    let rows: Vec<(i32, String)> = sqlx::query_as(
        "SELECT seq, source_issue_id FROM import_run_issues WHERE run_id = $1 ORDER BY seq",
    )
    .bind(run)
    .fetch_all(&pool)
    .await
    .unwrap();
    assert_eq!(rows.len(), 900, "known ids were ignored, new ones added");
    for (i, (seq, id)) in rows.iter().enumerate() {
        assert_eq!(*seq, i as i32 + 1);
        assert_eq!(*id, issue_id(900 - i as u64));
    }
    assert_eq!(cursor_of(&pool, run).await, None);
    cleanup(&pool, &[fx]).await;
}

#[tokio::test]
async fn interrupted_listing_continues_without_duplicates() {
    let pool = test_pool().await;
    let state = state_of(&pool);
    let fx = fixture(&pool, "Owner").await;
    let mock = Arc::new(MockJira::new(350).await);
    mock.set(|s| s.cloud_page_cap = 100);
    let run = add_run(&pool, fx.workspace_id, "listing").await;
    let source = Arc::new(mock.source(JiraApi::Cloud));

    // The killed lane keeps its listing lease until it expires: 700 ms here.
    let short = StepLimits {
        claim: Duration::from_millis(700),
        ..limits()
    };
    // The first page goes through; the lane is killed while Jira answers the second.
    let first = mock.hold(SEARCH);
    let step = tokio::spawn({
        let (state, source) = (state.clone(), source.clone());
        async move { run_step(&state, run, &source, &short).await }
    });
    first.arrived().await;
    let second = mock.hold(SEARCH);
    first.release();
    second.arrived().await;
    step.abort();
    let _ = step.await;

    // A page is all or nothing, and the cursor says where the rows end.
    // One statement: a page that the killed lane was still committing must not
    // show in the rows and not in the cursor, or the other way round.
    let (rows, cursor): (i64, Option<String>) = sqlx::query_as(
        "SELECT (SELECT count(*) FROM import_run_issues WHERE run_id = $1), list_cursor
         FROM import_runs WHERE id = $1",
    )
    .bind(run)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!((rows, cursor.as_deref()), (100, Some("tok:100")));
    drive(&state, run, &source, "scanning").await;

    assert_eq!(row_count(&pool, run).await, 350);
    let distinct: i64 = sqlx::query_scalar(
        "SELECT count(DISTINCT source_issue_id) FROM import_run_issues WHERE run_id = $1",
    )
    .bind(run)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(distinct, 350);
    let max_seq: i32 =
        sqlx::query_scalar("SELECT max(seq) FROM import_run_issues WHERE run_id = $1")
            .bind(run)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(max_seq, 350);
    cleanup(&pool, &[fx]).await;
}

#[tokio::test]
async fn a_listing_page_is_discarded_when_another_lane_moved_the_cursor() {
    let pool = test_pool().await;
    let state = state_of(&pool);
    let fx = fixture(&pool, "Owner").await;
    let mock = Arc::new(MockJira::new(350).await);
    mock.set(|s| s.cloud_page_cap = 100);
    let run = add_run(&pool, fx.workspace_id, "listing").await;
    let source = Arc::new(mock.source(JiraApi::Cloud));

    let first = mock.hold(SEARCH);
    let step = tokio::spawn({
        let (state, source) = (state.clone(), source.clone());
        async move { run_step(&state, run, &source, &limits()).await }
    });
    // Another process wrote that page and moved the cursor while Jira was answering.
    first.arrived().await;
    sqlx::query("UPDATE import_runs SET list_cursor = 'tok:100' WHERE id = $1")
        .bind(run)
        .execute(&pool)
        .await
        .unwrap();
    // The lane has dealt with the first page when it asks for the next one, from the new cursor.
    let second = mock.hold(SEARCH);
    first.release();
    second.arrived().await;
    assert_eq!(row_count(&pool, run).await, 0, "the page was not written");
    assert_eq!(cursor_of(&pool, run).await.as_deref(), Some("tok:100"));
    assert!(
        mock.requests()
            .last()
            .is_some_and(|seen| seen.body.contains("tok:100")),
        "the next page is asked for from the cursor of the other lane"
    );
    step.abort();
    let _ = step.await;
    cleanup(&pool, &[fx]).await;
}

#[tokio::test]
async fn cancel_during_a_listing_step_leaves_the_cancelled_run_alone() {
    let pool = test_pool().await;
    let state = state_of(&pool);
    let app = test_router(pool.clone());
    let fx = fixture(&pool, "Owner").await;
    let mock = Arc::new(MockJira::new(100).await);
    let run = add_run(&pool, fx.workspace_id, "listing").await;
    let source = Arc::new(mock.source(JiraApi::Cloud));

    let held = mock.hold(SEARCH);
    let step = tokio::spawn({
        let (state, source) = (state.clone(), source.clone());
        async move { run_step(&state, run, &source, &limits()).await }
    });
    held.arrived().await;
    json_request(
        &app,
        &fx.token,
        Method::POST,
        &format!("{}/cancel", run_path(&fx, run)),
        json!({}),
        StatusCode::OK,
    )
    .await;
    held.release();
    let result = step.await.unwrap().unwrap();

    assert_eq!(result.status, "cancelled");
    assert_eq!(row_count(&pool, run).await, 0);
    assert_eq!(run_status(&pool, run).await, "cancelled");
    cleanup(&pool, &[fx]).await;
}

#[tokio::test]
async fn a_step_in_ready_finished_or_cancelled_does_nothing() {
    let pool = test_pool().await;
    let state = state_of(&pool);
    let fx = fixture(&pool, "Owner").await;
    let mock = MockJira::new(10).await;
    for status in ["ready", "finished", "cancelled"] {
        let run = add_run(&pool, fx.workspace_id, status).await;
        let result = run_step(&state, run, &mock.source(JiraApi::Cloud), &limits())
            .await
            .unwrap();
        assert_eq!(result.status, status);
        assert_eq!(result.units, 0);
        assert_eq!(result.wait_seconds, 0);
        assert_eq!(result.wait_reason, None);
        assert_eq!(result.phase, None);
        assert_eq!(run_status(&pool, run).await, status);
    }
    assert_eq!(mock.total_requests(), 0);
    cleanup(&pool, &[fx]).await;
}

#[tokio::test]
async fn credentials_refused_while_listing_keep_the_run_listing() {
    let pool = test_pool().await;
    let state = state_of(&pool);
    let fx = fixture(&pool, "Owner").await;
    let base = scripted(403, None).await;
    let run = add_run(&pool, fx.workspace_id, "listing").await;
    let error = run_step(&state, run, &source_for(&base), &limits())
        .await
        .unwrap_err();
    assert!(matches!(error, AppError::SourceCredentials), "{error:?}");
    assert_eq!(run_status(&pool, run).await, "listing");
    cleanup(&pool, &[fx]).await;
}

#[tokio::test]
async fn rate_limit_is_returned_as_wait_seconds() {
    let pool = test_pool().await;
    let state = state_of(&pool);
    let fx = fixture(&pool, "Owner").await;

    // Jira names the wait.
    let mock = MockJira::new(100).await;
    mock.set(|s| s.rate_limit_every = Some((1, 7)));
    let run = add_run(&pool, fx.workspace_id, "listing").await;
    let result = run_step(&state, run, &mock.source(JiraApi::Cloud), &limits())
        .await
        .unwrap();
    assert_eq!(result.wait_seconds, 7);
    assert_eq!(result.wait_reason, Some("rate_limited"));
    assert_eq!(result.status, "listing");
    assert_eq!(
        mock.total_requests(),
        1,
        "the step stopped at the first 429"
    );

    // Without a Retry-After the server answers 2 and the client doubles it: the
    // server keeps no count between calls.
    let silent = scripted(429, None).await;
    let result = run_step(&state, run, &source_for(&silent), &limits())
        .await
        .unwrap();
    assert_eq!(result.wait_seconds, 2);
    assert_eq!(result.wait_reason, Some("rate_limited"));
    cleanup(&pool, &[fx]).await;
}

// ---- time ---------------------------------------------------------------------

#[tokio::test]
async fn step_returns_within_its_time_limit_when_jira_hangs() {
    let pool = test_pool().await;
    let state = state_of(&pool);
    let fx = fixture(&pool, "Owner").await;
    let mock = MockJira::new(200).await;
    mock.set(|s| s.delay_ms = 20_000);
    let source = mock.source(JiraApi::Cloud);
    let short = StepLimits {
        work: Duration::from_millis(300),
        total: Duration::from_millis(900),
        claim: Duration::from_secs(60),
    };

    let listing = add_run(&pool, fx.workspace_id, "listing").await;
    let started = Instant::now();
    let error = run_step(&state, listing, &source, &short)
        .await
        .unwrap_err();
    let took = started.elapsed();
    assert!(matches!(error, AppError::SourceUnavailable), "{error:?}");
    assert!(took < Duration::from_millis(2500), "took {took:?}");
    assert_eq!(run_status(&pool, listing).await, "listing");
    cleanup(&pool, &[fx]).await;
}

// ---- the route ------------------------------------------------------------------

fn step_body() -> Value {
    json!({"email": EMAIL, "token": TOKEN})
}

async fn approve(pool: &PgPool, fx: &Fixture, site: &str) {
    approve_sites(pool, fx, &[site]).await;
}

#[tokio::test]
async fn step_route_answers_the_status_when_there_is_nothing_to_do() {
    let pool = test_pool().await;
    let app = test_router(pool.clone());
    let fx = fixture(&pool, "Owner").await;
    // A public address needs no name lookup, and a ready run sends no request.
    let site = "https://8.8.8.8";
    approve(&pool, &fx, site).await;
    for status in ["ready", "finished", "cancelled"] {
        let run = add_run_with(&pool, fx.workspace_id, "jira", status, site, None).await;
        let answer = json_request(
            &app,
            &fx.token,
            Method::POST,
            &format!("{}/step", run_path(&fx, run)),
            step_body(),
            StatusCode::OK,
        )
        .await;
        assert_eq!(
            answer,
            json!({"status": status, "phase": null, "units": 0, "wait_seconds": 0, "wait_reason": null})
        );
    }
    cleanup(&pool, &[fx]).await;
}

#[tokio::test]
async fn step_route_checks_run_provider_and_token() {
    let pool = test_pool().await;
    let app = test_router(pool.clone());
    let fx = fixture(&pool, "Owner").await;
    let other = fixture(&pool, "Owner").await;
    let site = "https://8.8.8.8";
    approve(&pool, &fx, site).await;

    // A run of another workspace is not found.
    let foreign = add_run_with(&pool, other.workspace_id, "jira", "ready", site, None).await;
    json_request(
        &app,
        &fx.token,
        Method::POST,
        &format!("{}/step", run_path(&fx, foreign)),
        step_body(),
        StatusCode::NOT_FOUND,
    )
    .await;
    // An unknown run is the same.
    json_request(
        &app,
        &fx.token,
        Method::POST,
        &format!("{}/step", run_path(&fx, Uuid::new_v4())),
        step_body(),
        StatusCode::NOT_FOUND,
    )
    .await;
    // Only Jira runs have steps.
    let upload = add_run_with(&pool, fx.workspace_id, "file", "uploading", site, None).await;
    json_request(
        &app,
        &fx.token,
        Method::POST,
        &format!("{}/step", run_path(&fx, upload)),
        step_body(),
        StatusCode::BAD_REQUEST,
    )
    .await;
    // A token is required.
    let run = add_run_with(&pool, fx.workspace_id, "jira", "ready", site, None).await;
    json_request(
        &app,
        &fx.token,
        Method::POST,
        &format!("{}/step", run_path(&fx, run)),
        json!({"email": EMAIL, "token": "  "}),
        StatusCode::BAD_REQUEST,
    )
    .await;
    cleanup(&pool, &[fx, other]).await;
}

#[tokio::test]
async fn step_stops_when_the_origin_is_no_longer_approved() {
    let pool = test_pool().await;
    let app = test_router(pool.clone());
    let fx = fixture(&pool, "Owner").await;
    let site = "https://8.8.8.8";
    approve(&pool, &fx, site).await;
    let run = add_run_with(&pool, fx.workspace_id, "jira", "scanning", site, None).await;
    seed_listed(&pool, run, 20).await;
    let path = format!("{}/step", run_path(&fx, run));

    // Approval is read on every call: remove it and the next step is refused
    // before any row is claimed or any request is made.
    sqlx::query(
        "UPDATE integration_settings SET jira_allowed_origins = '{}' WHERE workspace_id = $1",
    )
    .bind(fx.workspace_id)
    .execute(&pool)
    .await
    .unwrap();
    json_request(
        &app,
        &fx.token,
        Method::POST,
        &path,
        step_body(),
        StatusCode::FORBIDDEN,
    )
    .await;
    assert_eq!(claimed_rows(&pool, run).await, 0);
    assert_eq!(run_status(&pool, run).await, "scanning");
    // A request body naming another site does not matter: the site is the run's.
    json_request(
        &app,
        &fx.token,
        Method::POST,
        &path,
        json!({"email": EMAIL, "token": TOKEN, "base_url": "https://other.example.test"}),
        StatusCode::FORBIDDEN,
    )
    .await;
    cleanup(&pool, &[fx]).await;
}

#[tokio::test]
async fn step_repeats_address_pinning_on_every_call() {
    let pool = test_pool().await;
    let app = test_router(pool.clone());
    let fx = fixture(&pool, "Owner").await;
    // Approved, but a loopback address is not a public one.
    let site = "https://127.0.0.1:9";
    approve(&pool, &fx, site).await;
    let run = add_run_with(&pool, fx.workspace_id, "jira", "ready", site, None).await;
    json_request(
        &app,
        &fx.token,
        Method::POST,
        &format!("{}/step", run_path(&fx, run)),
        step_body(),
        StatusCode::FORBIDDEN,
    )
    .await;
    cleanup(&pool, &[fx]).await;
}
