//! Import runs: the step endpoint, listing and scanning.
//!
//! Jira is a loopback mock, never a real site. The route only accepts approved
//! public HTTPS hosts, so tests that need Jira call `run_step` with a client for
//! the mock; the route is tested for what happens before any request leaves.

use super::support::{
    approve_sites, cleanup, fixture, json_request,
    mock_jira::{issue_id, MockJira, EMAIL, SPRINT_FIELD, TOKEN},
    test_config, test_pool, test_router, Fixture,
};
use super::sync_runs_start_test::destination;
use axum::{
    body::Bytes,
    http::{HeaderValue, Method, StatusCode},
    response::IntoResponse,
    routing::post,
    Json, Router,
};
use base64::Engine;
use kanbrix_api::common::error::AppError;
use kanbrix_api::common::state::AppState;
use kanbrix_api::domain::workspaces::import_runs::start::{start_run, StartOutcome};
use kanbrix_api::domain::workspaces::import_runs::{run_step, StepLimits, StepResult};
use kanbrix_api::domain::workspaces::jira_source::{JiraApi, JiraSource};
use serde_json::{json, Value};
use sqlx::PgPool;
use std::collections::{BTreeMap, HashSet};
use std::sync::Arc;
use std::time::{Duration, Instant};
use uuid::Uuid;

const NO_LONGER: &str = "No longer in Jira, or not visible to this account";
const SEARCH: &str = "POST /rest/api/3/search/jql";
const BULK: &str = "POST /rest/api/3/issue/bulkfetch";

// ---- helpers ---------------------------------------------------------------

pub(super) fn limits() -> StepLimits {
    StepLimits {
        work: Duration::from_secs(20),
        total: Duration::from_secs(50),
        claim: Duration::from_secs(90),
        attempt_spacing: Duration::ZERO,
        ..StepLimits::default()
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

pub(super) async fn scanning_run(pool: &PgPool, ws: Uuid, count: i32) -> Uuid {
    let run = add_run(pool, ws, "scanning").await;
    seed_listed(pool, run, count).await;
    run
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

pub(super) async fn batch_size(pool: &PgPool, run: Uuid) -> i16 {
    sqlx::query_scalar("SELECT batch_size FROM import_runs WHERE id = $1")
        .bind(run)
        .fetch_one(pool)
        .await
        .unwrap()
}

pub(super) async fn set_batch_size(pool: &PgPool, run: Uuid, size: i16) {
    sqlx::query("UPDATE import_runs SET batch_size = $2 WHERE id = $1")
        .bind(run)
        .bind(size)
        .execute(pool)
        .await
        .unwrap();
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

/// Lets every claim of the run run out, without waiting for the clock.
pub(super) async fn expire_claims(pool: &PgPool, run: Uuid) {
    sqlx::query(
        "UPDATE import_run_issues SET claimed_until = now() - interval '1 second'
         WHERE run_id = $1 AND claim IS NOT NULL",
    )
    .bind(run)
    .execute(pool)
    .await
    .unwrap();
}

async fn expire_claims_except_seq(pool: &PgPool, run: Uuid, seq: i32) {
    sqlx::query(
        "UPDATE import_run_issues SET claimed_until = now() - interval '1 second'
         WHERE run_id = $1 AND claim IS NOT NULL AND seq <> $2",
    )
    .bind(run)
    .bind(seq)
    .execute(pool)
    .await
    .unwrap();
}

pub(super) async fn row_count(pool: &PgPool, run: Uuid) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM import_run_issues WHERE run_id = $1")
        .bind(run)
        .fetch_one(pool)
        .await
        .unwrap()
}

pub(super) async fn people_count(pool: &PgPool, run: Uuid) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM import_run_people WHERE run_id = $1")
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
    // The scan never writes as anybody.
    drive_as(state, run, Uuid::nil(), source, until).await
}

/// Like `drive`, for a caller that imports for the run when the user who started it is gone.
pub(super) async fn drive_as(
    state: &AppState,
    run: Uuid,
    caller: Uuid,
    source: &JiraSource,
    until: &str,
) -> StepResult {
    let limits = limits();
    for _ in 0..400 {
        let result = run_step(state, run, caller, source, &limits).await.unwrap();
        if result.status == until {
            return result;
        }
        if result.wait_seconds > 0 {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }
    panic!("the run never reached {until}");
}

/// Nothing is dropped silently: at `ready` every listed issue has exactly one
/// outcome (`pending`, or `skipped` or `failed` with a reason), the outcomes add
/// up to the number of ids that were listed, and no claim is left.
pub(super) async fn assert_every_issue_has_one_outcome(pool: &PgPool, run: Uuid, listed: i64) {
    let rows: Vec<(String, Option<String>, bool)> = sqlx::query_as(
        "SELECT state, reason, claim IS NOT NULL FROM import_run_issues WHERE run_id = $1",
    )
    .bind(run)
    .fetch_all(pool)
    .await
    .unwrap();
    assert_eq!(rows.len() as i64, listed, "one row per listed id");
    let (mut pending, mut skipped, mut failed) = (0i64, 0i64, 0i64);
    for (state, reason, claimed) in &rows {
        assert!(!claimed, "no claim is left");
        match state.as_str() {
            "pending" => pending += 1,
            "skipped" => {
                skipped += 1;
                assert!(
                    reason.as_deref().is_some_and(|text| !text.is_empty()),
                    "skipped: {reason:?}"
                );
            }
            "failed" => {
                failed += 1;
                assert!(
                    reason.as_deref().is_some_and(|text| !text.is_empty()),
                    "failed: {reason:?}"
                );
            }
            other => panic!("an issue is still {other} at ready"),
        }
    }
    assert_eq!(pending + skipped + failed, listed);
}

/// Every id that bulk fetches asked for, in request order.
pub(super) fn fetched_ids(mock: &MockJira) -> Vec<String> {
    mock.requests()
        .iter()
        .filter(|seen| seen.route == "POST /rest/api/3/issue/bulkfetch")
        .flat_map(|seen| {
            let body: Value = serde_json::from_str(&seen.body).unwrap();
            body["issueIdsOrKeys"]
                .as_array()
                .unwrap()
                .iter()
                .map(|id| id.as_str().unwrap().to_string())
                .collect::<Vec<_>>()
        })
        .collect()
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

pub(super) fn other_login(mock: &MockJira) -> JiraSource {
    JiraSource::new(
        reqwest::Client::new(),
        mock.base(),
        JiraApi::Cloud,
        Some(EMAIL.to_string()),
        "new-token-456".to_string(),
    )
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

// ---- scanning: what the run learns -----------------------------------------

#[tokio::test]
async fn scan_collects_total_statuses_people_attachments_and_sample() {
    let pool = test_pool().await;
    let state = state_of(&pool);
    let app = test_router(pool.clone());
    let fx = fixture(&pool, "Owner").await;
    let mock = MockJira::new(250).await;
    let run = add_run_with(
        &pool,
        fx.workspace_id,
        "jira",
        "listing",
        "https://example.atlassian.net",
        Some(260),
    )
    .await;

    let first = get_run(&app, &fx, run).await;
    assert_eq!(first["total"], 260);
    assert_eq!(first["total_is_estimate"], true);

    drive(&state, run, &mock.source(JiraApi::Cloud), "ready").await;

    let json = get_run(&app, &fx, run).await;
    assert_eq!(json["status"], "ready");
    assert_eq!(json["total"], 250);
    assert_eq!(json["total_is_estimate"], false);
    assert_eq!(json["scanned"], 250);
    assert_eq!(json["issues"]["pending"], 250);
    assert_eq!(json["unknown_source_count"], 0);

    // Statuses cycle with n % 3 in the mock.
    let mut expected_statuses = BTreeMap::new();
    let (mut files, mut bytes) = (0i64, 0i64);
    for n in 1..=250u64 {
        *expected_statuses
            .entry(["To Do", "In Progress", "Done"][(n % 3) as usize])
            .or_insert(0i64) += 1;
        let ids: Vec<u64> = match n % 6 {
            0 => vec![n * 100 + 1, n * 100 + 2],
            1 => vec![n * 100 + 1],
            _ => vec![],
        };
        for id in ids {
            files += 1;
            bytes += (id % 50 + 1) as i64;
        }
    }
    let statuses: BTreeMap<String, i64> = json["statuses"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| {
            (
                s["name"].as_str().unwrap().to_string(),
                s["count"].as_i64().unwrap(),
            )
        })
        .collect();
    let expected: BTreeMap<String, i64> = expected_statuses
        .into_iter()
        .map(|(name, n)| (name.to_string(), n))
        .collect();
    assert_eq!(statuses, expected);
    assert_eq!(json["attachments"]["count"], files);
    assert_eq!(json["attachments"]["bytes"], bytes);

    // Listing is newest first, so the sample starts at the highest number.
    let sample = json["sample"].as_array().unwrap();
    assert_eq!(sample.len(), 10);
    for (i, row) in sample.iter().enumerate() {
        let n = 250 - i as u64;
        assert_eq!(row["external_id"], format!("KEY-{n}"));
        assert_eq!(row["title"], format!("Issue {n}"));
        assert_eq!(
            row["issue_type"],
            ["task", "bug", "feature"][(n % 3) as usize]
        );
        assert_eq!(
            row["status"],
            ["To Do", "In Progress", "Done"][(n % 3) as usize]
        );
    }

    // Reporters, assignees and comment authors: acc-0 to acc-4, none is a member.
    assert_eq!(people_count(&pool, run).await, 5);
    let people = json_request(
        &app,
        &fx.token,
        Method::GET,
        &format!("{}/people", run_path(&fx, run)),
        json!({}),
        StatusCode::OK,
    )
    .await;
    assert_eq!(people["unmatched_count"], 5);
    assert_eq!(people["by_name_count"], 0);
    assert_eq!(people["next"], Value::Null);
    let rows = people["people"].as_array().unwrap();
    let ids: Vec<&str> = rows
        .iter()
        .map(|p| p["account_id"].as_str().unwrap())
        .collect();
    assert_eq!(ids, ["acc-0", "acc-1", "acc-2", "acc-3", "acc-4"]);
    assert_eq!(rows[0]["display_name"], "Jane Doe");
    assert_eq!(rows[0]["email"], "user0@example.test");
    assert_eq!(rows[1]["email"], Value::Null);
    assert_eq!(rows[0]["matched"], "none");

    // Each issue was asked for once, and the listing was read once.
    let fetched = fetched_ids(&mock);
    assert_eq!(fetched.len(), 250);
    assert_eq!(fetched.iter().collect::<HashSet<_>>().len(), 250);
    assert_eq!(mock.route_count("POST /rest/api/3/search/jql"), 1);
    cleanup(&pool, &[fx]).await;
}

#[tokio::test]
async fn seq_follows_listing_order_over_many_pages() {
    let pool = test_pool().await;
    let state = state_of(&pool);
    let fx = fixture(&pool, "Owner").await;
    let mock = MockJira::new(350).await;
    mock.set(|s| s.cloud_page_cap = 100);
    let run = add_run(&pool, fx.workspace_id, "listing").await;
    drive(&state, run, &mock.source(JiraApi::Cloud), "ready").await;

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

    let result = run_step(
        &state,
        run,
        Uuid::nil(),
        &mock.source(JiraApi::Cloud),
        &limits(),
    )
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

#[tokio::test]
async fn deleted_issues_are_skipped_and_the_rest_wait_for_the_import() {
    let pool = test_pool().await;
    let state = state_of(&pool);
    let fx = fixture(&pool, "Owner").await;
    let mock = MockJira::new(120).await;
    mock.set(|s| s.deleted = [5, 17, 118].into_iter().collect());
    let run = add_run(&pool, fx.workspace_id, "listing").await;
    drive(&state, run, &mock.source(JiraApi::Cloud), "ready").await;

    let skipped: Vec<(String, Option<String>, i16)> = sqlx::query_as(
        "SELECT source_issue_id, reason, attempts FROM import_run_issues
         WHERE run_id = $1 AND state = 'skipped' ORDER BY seq",
    )
    .bind(run)
    .fetch_all(&pool)
    .await
    .unwrap();
    let ids: Vec<&str> = skipped.iter().map(|row| row.0.as_str()).collect();
    assert_eq!(ids, ["100118", "100017", "100005"]);
    assert!(skipped
        .iter()
        .all(|row| row.1.as_deref() == Some(NO_LONGER) && row.2 == 0));
    let states = count_state(&pool, run).await;
    assert_eq!(states.get("pending"), Some(&117));
    assert_eq!(states.get("skipped"), Some(&3));
    assert_eq!(claimed_rows(&pool, run).await, 0);
    assert_every_issue_has_one_outcome(&pool, run, 120).await;
    cleanup(&pool, &[fx]).await;
}

/// A scanning run whose listing holds exactly these issue numbers.
pub(super) async fn scanning_run_of(pool: &PgPool, ws: Uuid, numbers: &[u64]) -> Uuid {
    let run = add_run(pool, ws, "scanning").await;
    for (seq, n) in numbers.iter().enumerate() {
        sqlx::query(
            "INSERT INTO import_run_issues (run_id, seq, source_issue_id) VALUES ($1, $2, $3)",
        )
        .bind(run)
        .bind(seq as i32 + 1)
        .bind(issue_id(*n))
        .execute(pool)
        .await
        .unwrap();
    }
    run
}

pub(super) async fn people_ids(pool: &PgPool, run: Uuid) -> Vec<String> {
    sqlx::query_scalar(
        r#"SELECT account_id FROM import_run_people WHERE run_id = $1 ORDER BY account_id"#,
    )
    .bind(run)
    .fetch_all(pool)
    .await
    .unwrap()
}

#[tokio::test]
async fn a_person_who_only_wrote_a_restricted_comment_or_an_internal_note_is_not_listed() {
    let pool = test_pool().await;
    let state = state_of(&pool);
    let app = test_router(pool.clone());
    let fx = fixture(&pool, "Owner").await;
    let mock = MockJira::new(100).await;
    mock.set(|s| {
        s.internal_notes.insert((7, 2));
    });
    // Issue 13: reporter acc-3, assignee acc-4; comments by acc-4, acc-0 (restricted)
    // and acc-1. Issue 7: reporter acc-2, assignee acc-3; comments by acc-3 and
    // acc-4 (an internal note).
    let run = scanning_run_of(&pool, fx.workspace_id, &[13, 7]).await;
    drive(&state, run, &mock.source(JiraApi::Cloud), "ready").await;
    assert_eq!(
        people_ids(&pool, run).await,
        ["acc-1", "acc-2", "acc-3", "acc-4"],
        "acc-0 only wrote a restricted comment"
    );

    // The same for a person only an internal note names.
    mock.set(|s| {
        s.internal_notes.insert((13, 3));
    });
    let run = scanning_run_of(&pool, fx.workspace_id, &[13]).await;
    drive(&state, run, &mock.source(JiraApi::Cloud), "ready").await;
    assert_eq!(people_ids(&pool, run).await, ["acc-3", "acc-4"]);

    let page = json_request(
        &app,
        &fx.token,
        Method::GET,
        &format!("{}/people", run_path(&fx, run)),
        json!({}),
        StatusCode::OK,
    )
    .await;
    let listed: Vec<&str> = page["people"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p["account_id"].as_str().unwrap())
        .collect();
    assert!(
        !listed.contains(&"acc-0") && !listed.contains(&"acc-1"),
        "{listed:?}"
    );
    cleanup(&pool, &[fx]).await;
}

#[tokio::test]
async fn an_issue_moved_to_another_project_is_skipped_and_leaves_no_trace() {
    let pool = test_pool().await;
    let state = state_of(&pool);
    let fx = fixture(&pool, "Owner").await;
    let mock = MockJira::new(100).await;
    // Issue 5: reporter acc-0, assignee acc-1, no comments. Issue 6, which moves
    // after it was listed: reporter acc-1, assignee acc-2, a comment by acc-2.
    mock.set(|s| {
        s.moved.insert(6);
    });
    let run = scanning_run_of(&pool, fx.workspace_id, &[6, 5]).await;
    drive(&state, run, &mock.source(JiraApi::Cloud), "ready").await;

    type Row = (
        String,
        String,
        Option<String>,
        Option<String>,
        Option<String>,
    );
    let rows: Vec<Row> = sqlx::query_as(
        "SELECT source_issue_id, state, reason, external_id, title
             FROM import_run_issues WHERE run_id = $1 ORDER BY seq",
    )
    .bind(run)
    .fetch_all(&pool)
    .await
    .unwrap();
    assert_eq!(
        rows,
        [
            (
                issue_id(6),
                "skipped".to_string(),
                Some("Moved in Jira".to_string()),
                None,
                None
            ),
            (
                issue_id(5),
                "pending".to_string(),
                None,
                Some("KEY-5".to_string()),
                Some("Issue 5".to_string())
            ),
        ]
    );
    assert_eq!(people_ids(&pool, run).await, ["acc-0", "acc-1"]);
    assert_every_issue_has_one_outcome(&pool, run, 2).await;
    cleanup(&pool, &[fx]).await;
}

const NO_PROJECT: &str = "Jira did not say which project this issue belongs to";

/// Both issues are skipped for the same reason, and nothing of them is kept.
async fn assert_unplaced_and_forgotten(pool: &PgPool, run: Uuid) {
    type Row = (
        String,
        String,
        Option<String>,
        Option<String>,
        Option<String>,
    );
    let rows: Vec<Row> = sqlx::query_as(
        "SELECT source_issue_id, state, reason, external_id, title
         FROM import_run_issues WHERE run_id = $1 ORDER BY seq",
    )
    .bind(run)
    .fetch_all(pool)
    .await
    .unwrap();
    let skipped = |n: u64| {
        (
            issue_id(n),
            "skipped".to_string(),
            Some(NO_PROJECT.to_string()),
            None,
            None,
        )
    };
    assert_eq!(rows, [skipped(6), skipped(5)]);
    assert_eq!(people_count(pool, run).await, 0);
    assert_every_issue_has_one_outcome(pool, run, 2).await;
}

#[tokio::test]
async fn an_issue_without_a_project_is_skipped_with_its_own_reason_and_leaves_no_trace() {
    let pool = test_pool().await;
    let state = state_of(&pool);
    let fx = fixture(&pool, "Owner").await;
    let mock = MockJira::new(100).await;
    mock.set(|s| s.omit_project = true);
    let run = scanning_run_of(&pool, fx.workspace_id, &[6, 5]).await;
    drive(&state, run, &mock.source(JiraApi::Cloud), "ready").await;
    assert_unplaced_and_forgotten(&pool, run).await;
    cleanup(&pool, &[fx]).await;
}

#[tokio::test]
async fn an_issue_that_moved_and_has_no_project_either_leaves_no_trace() {
    let pool = test_pool().await;
    let state = state_of(&pool);
    let fx = fixture(&pool, "Owner").await;
    let mock = MockJira::new(100).await;
    // Issue 6 is OTHER-6 now, and Jira does not say where the issues are.
    mock.set(|s| {
        s.moved.insert(6);
        s.omit_project = true;
    });
    let run = scanning_run_of(&pool, fx.workspace_id, &[6, 5]).await;
    drive(&state, run, &mock.source(JiraApi::Cloud), "ready").await;
    assert_unplaced_and_forgotten(&pool, run).await;
    let keys: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM import_run_issues WHERE run_id = $1 AND external_id LIKE 'OTHER%'",
    )
    .bind(run)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(keys, 0);
    cleanup(&pool, &[fx]).await;
}

#[tokio::test]
async fn a_retriable_issue_fails_after_three_attempts_and_others_go_on() {
    let pool = test_pool().await;
    let state = state_of(&pool);
    let fx = fixture(&pool, "Owner").await;
    let mock = MockJira::new(30).await;
    mock.set(|s| s.retriable = [9].into_iter().collect());
    let run = scanning_run(&pool, fx.workspace_id, 30).await;
    drive(&state, run, &mock.source(JiraApi::Cloud), "ready").await;

    let (state_name, attempts, reason): (String, i16, Option<String>) = sqlx::query_as(
        "SELECT state, attempts, reason FROM import_run_issues
         WHERE run_id = $1 AND source_issue_id = $2",
    )
    .bind(run)
    .bind(issue_id(9))
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(state_name, "failed");
    assert_eq!(attempts, 3);
    let reason = reason.unwrap();
    assert!(!reason.is_empty() && !reason.contains("LEAK"), "{reason}");
    let states = count_state(&pool, run).await;
    assert_eq!(states.get("pending"), Some(&29));
    assert_eq!(states.get("failed"), Some(&1));
    // Once in the mixed batch (no attempt: it only marks the issue to be read
    // alone), then three times alone. The others were asked for once.
    let fetched = fetched_ids(&mock);
    assert_eq!(fetched.iter().filter(|id| **id == issue_id(9)).count(), 4);
    assert_eq!(fetched.len(), 29 + 4);
    assert_every_issue_has_one_outcome(&pool, run, 30).await;
    cleanup(&pool, &[fx]).await;
}

#[tokio::test]
async fn a_later_sighting_with_an_email_wins_over_one_without() {
    let pool = test_pool().await;
    let state = state_of(&pool);
    let fx = fixture(&pool, "Owner").await;
    // Issue 101 shows acc-x without an email and acc-y with one; issue 102 the
    // other way round. They are read one after the other (batch size 1).
    let issue = |id: &str, reporter: Value, assignee: Value| {
        json!({"id": id, "key": format!("KEY-{}", &id[1..]), "fields": {
            "summary": "A", "issuetype": {"name": "Task"}, "status": {"name": "To Do"},
            "project": {"id": "10000"}, "reporter": reporter, "assignee": assignee, "attachment": [],
            "comment": {"comments": [], "total": 0}}})
    };
    let x_plain = json!({"accountId": "acc-x", "displayName": "Xavier"});
    let x_mail =
        json!({"accountId": "acc-x", "displayName": "Xavier", "emailAddress": "x@people.test"});
    let y_plain = json!({"accountId": "acc-y", "displayName": "Yolanda"});
    let y_mail =
        json!({"accountId": "acc-y", "displayName": "Yolanda", "emailAddress": "y@people.test"});
    let first = issue("101", x_plain, y_mail);
    let second = issue("102", x_mail, y_plain);
    let app = Router::new().fallback(post(move |body: Bytes| {
        let (first, second) = (first.clone(), second.clone());
        async move {
            let body: Value = serde_json::from_slice(&body).unwrap();
            if let Some(ids) = body["issueIdsOrKeys"].as_array() {
                let issues: Vec<Value> = ids
                    .iter()
                    .map(|id| {
                        if id == "101" {
                            first.clone()
                        } else {
                            second.clone()
                        }
                    })
                    .collect();
                Json(json!({"issues": issues, "issueErrors": []}))
            } else {
                Json(json!({"issues": [{"id": "101"}, {"id": "102"}]}))
            }
        }
    }));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

    let run = add_run(&pool, fx.workspace_id, "listing").await;
    set_batch_size(&pool, run, 1).await;
    drive(&state, run, &source_for(&base), "ready").await;

    let people: Vec<(String, String, Option<String>)> = sqlx::query_as(
        "SELECT account_id, display_name, email FROM import_run_people
         WHERE run_id = $1 ORDER BY account_id",
    )
    .bind(run)
    .fetch_all(&pool)
    .await
    .unwrap();
    assert_eq!(
        people,
        [
            (
                "acc-x".into(),
                "Xavier".into(),
                Some("x@people.test".into())
            ),
            (
                "acc-y".into(),
                "Yolanda".into(),
                Some("y@people.test".into())
            ),
        ]
    );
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

    drive(&state, run, &mock.source(JiraApi::Cloud), "ready").await;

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
        async move { run_step(&state, run, Uuid::nil(), &source, &short).await }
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
    drive(&state, run, &source, "ready").await;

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

// ---- scanning: claims, lanes, interruptions ---------------------------------

#[tokio::test]
async fn interrupted_scan_continues_once_the_claim_expires() {
    let pool = test_pool().await;
    let state = state_of(&pool);
    let fx = fixture(&pool, "Owner").await;
    let mock = Arc::new(MockJira::new(100).await);
    let run = scanning_run(&pool, fx.workspace_id, 100).await;
    let source = Arc::new(mock.source(JiraApi::Cloud));

    // Killed while Jira is working: the claim was committed before the call.
    let held = mock.hold(BULK);
    let step = tokio::spawn({
        let (state, source) = (state.clone(), source.clone());
        async move { run_step(&state, run, Uuid::nil(), &source, &limits()).await }
    });
    held.arrived().await;
    step.abort();
    let _ = step.await;
    assert_eq!(claimed_rows(&pool, run).await, 100);
    let states = count_state(&pool, run).await;
    assert_eq!(states.get("listed"), Some(&100), "nothing was written");

    // Everything is held by that claim: this lane is told to come back.
    let busy = run_step(&state, run, Uuid::nil(), &source, &limits())
        .await
        .unwrap();
    assert_eq!(busy.units, 0);
    assert_eq!(busy.wait_reason, Some("busy"));
    assert!(busy.wait_seconds >= 1 && busy.wait_seconds <= 5, "{busy:?}");
    assert_eq!(busy.status, "scanning");

    // When the claim has expired, the work is done once.
    expire_claims(&pool, run).await;
    let done = run_step(&state, run, Uuid::nil(), &source, &limits())
        .await
        .unwrap();
    assert_eq!(done.status, "ready");
    let states = count_state(&pool, run).await;
    assert_eq!(states.get("pending"), Some(&100));
    assert_eq!(claimed_rows(&pool, run).await, 0);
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
        async move { run_step(&state, run, Uuid::nil(), &source, &limits()).await }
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
async fn a_lane_whose_claim_was_taken_over_does_not_overwrite_the_new_holder() {
    let pool = test_pool().await;
    let state = state_of(&pool);
    let fx = fixture(&pool, "Owner").await;
    let mock = Arc::new(MockJira::new(11).await);
    // The 11th row is held by a lane that is still at work, so the run stays
    // `scanning` and only the claims decide what lane A may write.
    let run = scanning_run(&pool, fx.workspace_id, 11).await;
    sqlx::query(
        "UPDATE import_run_issues SET claim = uuid_generate_v4(), claimed_until = now() + interval '1 hour'
         WHERE run_id = $1 AND seq = 11",
    )
    .bind(run)
    .execute(&pool)
    .await
    .unwrap();
    let source = Arc::new(mock.source(JiraApi::Cloud));

    // Lane A claims the first ten rows and waits for Jira.
    let held_a = mock.hold(BULK);
    let lane_a = tokio::spawn({
        let (state, source) = (state.clone(), source.clone());
        async move { run_step(&state, run, Uuid::nil(), &source, &limits()).await }
    });
    held_a.arrived().await;
    assert_eq!(claimed_rows(&pool, run).await, 11);
    expire_claims_except_seq(&pool, run, 11).await;

    // Lane B takes the expired rows, reads and saves them.
    let lane_b = run_step(&state, run, Uuid::nil(), &source, &limits())
        .await
        .unwrap();
    assert_eq!((lane_b.units, lane_b.status.as_str()), (1, "scanning"));
    let people = people_count(&pool, run).await;
    assert_eq!(people, 5);

    // Jira answers A as if every issue were gone.
    mock.set(|s| s.deleted = (1..=11).collect());
    held_a.release();
    let lane_a = lane_a.await.unwrap().unwrap();

    assert_eq!(lane_a.units, 0, "lane A saved nothing");
    let states = count_state(&pool, run).await;
    assert_eq!(states.get("pending"), Some(&10), "{states:?}");
    assert_eq!(states.get("listed"), Some(&1), "{states:?}");
    assert_eq!(states.len(), 2, "no row was skipped: {states:?}");
    assert_eq!(people_count(&pool, run).await, people);
    assert_eq!(claimed_rows(&pool, run).await, 1, "only the other lane's");
    cleanup(&pool, &[fx]).await;
}

#[tokio::test]
async fn four_parallel_lanes_scan_each_issue_exactly_once() {
    let pool = test_pool().await;
    let state = state_of(&pool);
    let fx = fixture(&pool, "Owner").await;
    let mock = Arc::new(MockJira::new(1000).await);
    mock.set(|s| {
        s.cloud_page_cap = 400;
        s.delay_ms = 15;
    });
    let run = add_run(&pool, fx.workspace_id, "listing").await;
    set_batch_size(&pool, run, 10).await;

    let mut lanes = Vec::new();
    for _ in 0..4 {
        let (state, mock) = (state.clone(), mock.clone());
        lanes.push(tokio::spawn(async move {
            let source = mock.source(JiraApi::Cloud);
            let limits = limits();
            let mut units = 0;
            loop {
                let result = run_step(&state, run, Uuid::nil(), &source, &limits)
                    .await
                    .unwrap();
                units += result.units;
                if result.status == "ready" {
                    return units;
                }
                if result.wait_seconds > 0 {
                    tokio::time::sleep(Duration::from_millis(20)).await;
                }
            }
        }));
    }
    let mut total_units = 0;
    for lane in lanes {
        total_units += lane.await.unwrap();
    }

    let fetched = fetched_ids(&mock);
    assert_eq!(
        fetched.len(),
        1000,
        "every issue was fetched, and only once"
    );
    assert_eq!(fetched.iter().collect::<HashSet<_>>().len(), 1000);
    let states = count_state(&pool, run).await;
    assert_eq!(states.get("pending"), Some(&1000));
    assert_eq!(row_count(&pool, run).await, 1000);
    assert_eq!(claimed_rows(&pool, run).await, 0);
    assert_eq!(people_count(&pool, run).await, 5);
    assert_eq!(run_status(&pool, run).await, "ready");
    // The listing (three pages) was read once, not once per lane.
    assert_eq!(mock.route_count("POST /rest/api/3/search/jql"), 3);
    assert!(total_units >= 3 + 10, "units: {total_units}");
    assert_every_issue_has_one_outcome(&pool, run, 1000).await;
    cleanup(&pool, &[fx]).await;
}

#[tokio::test]
async fn cancel_during_a_scan_step_leaves_the_cancelled_run_alone() {
    let pool = test_pool().await;
    let state = state_of(&pool);
    let app = test_router(pool.clone());
    let fx = fixture(&pool, "Owner").await;
    let mock = Arc::new(MockJira::new(100).await);
    let run = scanning_run(&pool, fx.workspace_id, 100).await;
    let source = Arc::new(mock.source(JiraApi::Cloud));

    let held = mock.hold(BULK);
    let step = tokio::spawn({
        let (state, source) = (state.clone(), source.clone());
        async move { run_step(&state, run, Uuid::nil(), &source, &limits()).await }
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
    assert_eq!(run_status(&pool, run).await, "cancelled");
    let states = count_state(&pool, run).await;
    assert_eq!(
        states.get("listed"),
        Some(&100),
        "the step wrote nothing: {states:?}"
    );
    assert_eq!(people_count(&pool, run).await, 0, "no people after cancel");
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
        async move { run_step(&state, run, Uuid::nil(), &source, &limits()).await }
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
        let result = run_step(
            &state,
            run,
            Uuid::nil(),
            &mock.source(JiraApi::Cloud),
            &limits(),
        )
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

// ---- Jira trouble -----------------------------------------------------------

#[tokio::test]
async fn new_token_continues_the_run() {
    let pool = test_pool().await;
    let state = state_of(&pool);
    let fx = fixture(&pool, "Owner").await;
    let mock = MockJira::new(300).await;
    // Listing is request 1, two batches follow, then Jira refuses the token.
    mock.set(|s| s.unauthorized_after = Some(3));
    let run = add_run(&pool, fx.workspace_id, "listing").await;
    let old = mock.source(JiraApi::Cloud);

    let error = run_step(&state, run, Uuid::nil(), &old, &limits())
        .await
        .unwrap_err();
    assert!(matches!(error, AppError::SourceCredentials), "{error:?}");
    assert_eq!(
        run_status(&pool, run).await,
        "scanning",
        "the run keeps its state"
    );
    let states = count_state(&pool, run).await;
    assert_eq!(states.get("pending"), Some(&200), "{states:?}");
    assert_eq!(states.get("listed"), Some(&100));
    assert_eq!(
        claimed_rows(&pool, run).await,
        0,
        "the claim was released at once"
    );
    assert_eq!(people_count(&pool, run).await, 5);

    // A new token carries on from the saved rows.
    mock.set(|s| s.unauthorized_after = None);
    let new = other_login(&mock);
    let result = run_step(&state, run, Uuid::nil(), &new, &limits())
        .await
        .unwrap();
    assert_eq!(result.status, "ready");
    let requests = mock.requests();
    let last = requests.last().unwrap();
    let expected = format!(
        "Basic {}",
        base64::engine::general_purpose::STANDARD.encode(format!("{EMAIL}:new-token-456"))
    );
    assert_eq!(last.authorization.as_deref(), Some(expected.as_str()));
    assert_ne!(requests[0].authorization, last.authorization);

    // No issue was scanned twice, and the listing was not read again.
    // Only the batch Jira refused was asked for twice.
    let fetched = fetched_ids(&mock);
    assert_eq!(
        fetched.len(),
        400,
        "300 issues plus the refused batch of 100"
    );
    assert_eq!(fetched.iter().collect::<HashSet<_>>().len(), 300);
    let repeated = fetched
        .iter()
        .filter(|id| fetched.iter().filter(|other| other == id).count() == 2)
        .count();
    assert_eq!(repeated, 200, "100 ids, each seen twice");
    assert_eq!(mock.route_count("POST /rest/api/3/search/jql"), 1);
    assert_eq!(count_state(&pool, run).await.get("pending"), Some(&300));
    cleanup(&pool, &[fx]).await;
}

#[tokio::test]
async fn credentials_refused_while_listing_keep_the_run_listing() {
    let pool = test_pool().await;
    let state = state_of(&pool);
    let fx = fixture(&pool, "Owner").await;
    let base = scripted(403, None).await;
    let run = add_run(&pool, fx.workspace_id, "listing").await;
    let error = run_step(&state, run, Uuid::nil(), &source_for(&base), &limits())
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

    // Jira names the wait: while listing and while scanning.
    let mock = MockJira::new(100).await;
    mock.set(|s| s.rate_limit_every = Some((1, 7)));
    let listing = add_run(&pool, fx.workspace_id, "listing").await;
    let result = run_step(
        &state,
        listing,
        Uuid::nil(),
        &mock.source(JiraApi::Cloud),
        &limits(),
    )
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

    let scanning = scanning_run(&pool, fx.workspace_id, 100).await;
    let result = run_step(
        &state,
        scanning,
        Uuid::nil(),
        &mock.source(JiraApi::Cloud),
        &limits(),
    )
    .await
    .unwrap();
    assert_eq!(result.wait_seconds, 7);
    assert_eq!(result.wait_reason, Some("rate_limited"));
    assert_eq!(result.units, 0);
    assert_eq!(
        claimed_rows(&pool, scanning).await,
        0,
        "the claim was released"
    );
    assert_eq!(
        batch_size(&pool, scanning).await,
        100,
        "a 429 does not shrink batches"
    );

    // Without a Retry-After the server answers 2 and the client doubles it: the
    // server keeps no count between calls.
    let silent = scripted(429, None).await;
    let result = run_step(
        &state,
        scanning,
        Uuid::nil(),
        &source_for(&silent),
        &limits(),
    )
    .await
    .unwrap();
    assert_eq!(result.wait_seconds, 2);
    assert_eq!(result.wait_reason, Some("rate_limited"));
    cleanup(&pool, &[fx]).await;
}

#[tokio::test]
async fn batch_size_halves_on_failure_and_recovers() {
    let pool = test_pool().await;
    let state = state_of(&pool);
    let fx = fixture(&pool, "Owner").await;
    let mock = MockJira::new(400).await;
    // Issue 399 is row 2: every batch that holds it is answered with 503.
    mock.set(|s| s.fail_ids = [399].into_iter().collect());
    let run = scanning_run(&pool, fx.workspace_id, 400).await;
    let source = mock.source(JiraApi::Cloud);

    let error = run_step(&state, run, Uuid::nil(), &source, &limits())
        .await
        .unwrap_err();
    assert!(matches!(error, AppError::SourceUnavailable), "{error:?}");
    // Three failures in a row end the step: 100, 50 and 25 each failed.
    assert_eq!(batch_size(&pool, run).await, 12);
    assert_eq!(
        claimed_rows(&pool, run).await,
        0,
        "handled errors release the claim"
    );
    let attempts: i64 = sqlx::query_scalar(
        "SELECT COALESCE(sum(attempts), 0) FROM import_run_issues WHERE run_id = $1",
    )
    .bind(run)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(attempts, 0, "no issue was alone yet");
    assert_eq!(count_state(&pool, run).await.get("listed"), Some(&400));

    // Jira recovers: every success doubles the size, up to 100.
    mock.set(|s| s.fail_ids.clear());
    drive(&state, run, &source, "ready").await;
    assert_eq!(batch_size(&pool, run).await, 100);
    assert_eq!(count_state(&pool, run).await.get("pending"), Some(&400));
    cleanup(&pool, &[fx]).await;
}

#[tokio::test]
async fn an_issue_that_fails_alone_three_times_is_marked_failed() {
    let pool = test_pool().await;
    let state = state_of(&pool);
    let fx = fixture(&pool, "Owner").await;
    let mock = MockJira::new(40).await;
    mock.set(|s| s.fail_ids = [30].into_iter().collect());
    let run = scanning_run(&pool, fx.workspace_id, 40).await;
    let source = mock.source(JiraApi::Cloud);

    let limits = limits();
    for _ in 0..100 {
        match run_step(&state, run, Uuid::nil(), &source, &limits).await {
            Ok(result) if result.status == "ready" => break,
            Ok(_) | Err(AppError::SourceUnavailable) => {}
            Err(other) => panic!("{other:?}"),
        }
    }
    assert_eq!(run_status(&pool, run).await, "ready");
    let (state_name, attempts, reason): (String, i16, Option<String>) = sqlx::query_as(
        "SELECT state, attempts, reason FROM import_run_issues
         WHERE run_id = $1 AND source_issue_id = $2",
    )
    .bind(run)
    .bind(issue_id(30))
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(state_name, "failed");
    assert_eq!(attempts, 3);
    assert!(!reason.unwrap().contains("LEAK"));
    let states = count_state(&pool, run).await;
    assert_eq!(states.get("pending"), Some(&39));
    assert_eq!(states.get("failed"), Some(&1));
    assert_every_issue_has_one_outcome(&pool, run, 40).await;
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
        attempt_spacing: Duration::ZERO,
        ..StepLimits::default()
    };

    // Listing hangs.
    let listing = add_run(&pool, fx.workspace_id, "listing").await;
    let started = Instant::now();
    let error = run_step(&state, listing, Uuid::nil(), &source, &short)
        .await
        .unwrap_err();
    let took = started.elapsed();
    assert!(matches!(error, AppError::SourceUnavailable), "{error:?}");
    assert!(took < Duration::from_millis(2500), "took {took:?}");
    assert_eq!(run_status(&pool, listing).await, "listing");

    // Scanning hangs: the claim is released and the batch gets smaller.
    let scanning = scanning_run(&pool, fx.workspace_id, 200).await;
    let started = Instant::now();
    let error = run_step(&state, scanning, Uuid::nil(), &source, &short)
        .await
        .unwrap_err();
    let took = started.elapsed();
    assert!(matches!(error, AppError::SourceUnavailable), "{error:?}");
    assert!(took < Duration::from_millis(2500), "took {took:?}");
    assert_eq!(claimed_rows(&pool, scanning).await, 0);
    assert!(batch_size(&pool, scanning).await < 100);
    assert_eq!(count_state(&pool, scanning).await.get("listed"), Some(&200));
    cleanup(&pool, &[fx]).await;
}

#[tokio::test]
async fn no_unit_starts_after_the_work_limit() {
    let pool = test_pool().await;
    let state = state_of(&pool);
    let fx = fixture(&pool, "Owner").await;
    let mock = MockJira::new(1000).await;
    mock.set(|s| s.delay_ms = 120);
    let run = scanning_run(&pool, fx.workspace_id, 1000).await;
    set_batch_size(&pool, run, 5).await;
    let short = StepLimits {
        work: Duration::from_millis(400),
        total: Duration::from_secs(10),
        claim: Duration::from_secs(60),
        attempt_spacing: Duration::ZERO,
        ..StepLimits::default()
    };

    let started = Instant::now();
    let result = run_step(
        &state,
        run,
        Uuid::nil(),
        &mock.source(JiraApi::Cloud),
        &short,
    )
    .await
    .unwrap();
    let took = started.elapsed();
    assert!(took >= Duration::from_millis(400), "took {took:?}");
    assert!(took < Duration::from_millis(1200), "took {took:?}");
    assert!((2..=6).contains(&result.units), "units {}", result.units);
    assert_eq!(result.status, "scanning");
    assert_eq!(result.phase, Some("scanning"));
    assert_eq!(result.wait_seconds, 0);
    assert_eq!(
        mock.route_count("POST /rest/api/3/issue/bulkfetch") as u32,
        result.units
    );
    cleanup(&pool, &[fx]).await;
}

// ---- secrets ------------------------------------------------------------------

#[tokio::test]
async fn no_table_contains_the_token() {
    let pool = test_pool().await;
    let state = state_of(&pool);
    let fx = fixture(&pool, "Owner").await;
    let mock = MockJira::new(150).await;
    mock.set(|s| {
        s.retriable = [7].into_iter().collect();
        s.deleted = [8].into_iter().collect();
    });
    let run = add_run(&pool, fx.workspace_id, "listing").await;
    let source = mock.source(JiraApi::Cloud);
    // Include a run that failed with the credentials refused on the way.
    mock.set(|s| s.unauthorized_after = Some(2));
    assert!(run_step(&state, run, Uuid::nil(), &source, &limits())
        .await
        .is_err());
    mock.set(|s| s.unauthorized_after = None);
    drive(&state, run, &source, "ready").await;

    let basic = base64::engine::general_purpose::STANDARD.encode(format!("{EMAIL}:{TOKEN}"));
    let columns: Vec<(String, String)> = sqlx::query_as(
        "SELECT table_name::text, column_name::text FROM information_schema.columns
         WHERE table_schema = current_schema()
           AND table_name IN ('import_runs', 'import_run_issues', 'import_run_files',
                              'import_run_people')
           AND data_type IN ('text', 'character varying', 'json', 'jsonb', 'ARRAY')",
    )
    .fetch_all(&pool)
    .await
    .unwrap();
    assert!(
        columns.len() >= 15,
        "found only {} text columns",
        columns.len()
    );
    for (table, column) in &columns {
        let key = if table == "import_runs" {
            "id"
        } else {
            "run_id"
        };
        for needle in [TOKEN, EMAIL, basic.as_str(), "new-token"] {
            let sql = format!(
                "SELECT count(*) FROM {table} WHERE {key} = $1 AND {column}::text ILIKE '%' || $2 || '%'"
            );
            let hits: i64 = sqlx::query_scalar(sqlx::AssertSqlSafe(sql))
                .bind(run)
                .bind(needle)
                .fetch_one(&pool)
                .await
                .unwrap();
            assert_eq!(hits, 0, "{table}.{column} holds {needle}");
        }
    }
    // The run did work, so the search above looked at real data.
    assert!(row_count(&pool, run).await > 0 && people_count(&pool, run).await > 0);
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

    // A run of another workspace is not found, for the step and for the people.
    let foreign = add_run_with(&pool, other.workspace_id, "jira", "ready", site, None).await;
    for (method, path, body) in [
        (
            Method::POST,
            format!("{}/step", run_path(&fx, foreign)),
            step_body(),
        ),
        (
            Method::GET,
            format!("{}/people", run_path(&fx, foreign)),
            json!({}),
        ),
    ] {
        json_request(&app, &fx.token, method, &path, body, StatusCode::NOT_FOUND).await;
    }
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

// ---- people --------------------------------------------------------------------

#[tokio::test]
async fn people_lists_unmatched_and_by_name_in_pages() {
    let pool = test_pool().await;
    let app = test_router(pool.clone());
    let fx = fixture(&pool, "Owner").await;
    let member_email: String = sqlx::query_scalar("SELECT email FROM users WHERE id = $1")
        .bind(fx.user_id)
        .fetch_one(&pool)
        .await
        .unwrap();
    let run = add_run(&pool, fx.workspace_id, "ready").await;
    // b: matched by email, so not listed. c: the name of the only member, no
    // email: matched by name. The rest are unmatched; a1 has a wrong email.
    let people: [(&str, &str, Option<&str>); 6] = [
        (
            "a1",
            "Endpoint Test User",
            Some("not-the-member@example.test"),
        ),
        ("b", "Anyone", Some(member_email.as_str())),
        ("c", "Endpoint Test User", None),
        ("d", "Dee", None),
        ("e", "Eve", Some("eve@example.test")),
        ("f", "", None),
    ];
    for (id, name, email) in people {
        sqlx::query(
            "INSERT INTO import_run_people (run_id, account_id, display_name, email)
             VALUES ($1, $2, $3, $4)",
        )
        .bind(run)
        .bind(id)
        .bind(name)
        .bind(email)
        .execute(&pool)
        .await
        .unwrap();
    }
    let path = format!("{}/people", run_path(&fx, run));
    let get = |query: String| {
        let (app, token, path) = (app.clone(), fx.token.clone(), path.clone());
        async move {
            json_request(
                &app,
                &token,
                Method::GET,
                &format!("{path}{query}"),
                json!({}),
                StatusCode::OK,
            )
            .await
        }
    };

    let page = get("?limit=2".into()).await;
    assert_eq!(page["unmatched_count"], 4, "a1, d, e and f");
    assert_eq!(page["by_name_count"], 1, "c");
    let ids = |page: &Value| -> Vec<String> {
        page["people"]
            .as_array()
            .unwrap()
            .iter()
            .map(|p| p["account_id"].as_str().unwrap().to_string())
            .collect()
    };
    assert_eq!(ids(&page), ["a1", "c"]);
    assert_eq!(page["next"], "c");
    assert_eq!(page["people"][1]["matched"], "name");
    assert_eq!(page["people"][1]["user_id"], json!(fx.user_id));
    assert_eq!(page["people"][1]["member_name"], "Endpoint Test User");
    assert_eq!(page["people"][0]["matched"], "none");
    assert_eq!(page["people"][0]["user_id"], Value::Null);

    let page = get("?limit=2&after=c".into()).await;
    assert_eq!(ids(&page), ["d", "e"]);
    assert_eq!(page["next"], "e");
    let page = get("?limit=2&after=e".into()).await;
    assert_eq!(ids(&page), ["f"]);
    assert_eq!(page["next"], Value::Null);
    // The counts do not depend on the page.
    assert_eq!(page["unmatched_count"], 4);
    assert_eq!(page["by_name_count"], 1);

    // The default limit is 200; the limit must be 1 to 1000.
    assert_eq!(ids(&get(String::new()).await).len(), 5);
    for limit in ["0", "1001", "-1"] {
        json_request(
            &app,
            &fx.token,
            Method::GET,
            &format!("{path}?limit={limit}"),
            json!({}),
            StatusCode::BAD_REQUEST,
        )
        .await;
    }
    assert_eq!(ids(&get("?limit=1000".into()).await).len(), 5);
    cleanup(&pool, &[fx]).await;
}

// ---- a Server run ------------------------------------------------------------------

#[tokio::test]
async fn a_server_run_is_listed_and_scanned_from_start_to_finish() {
    let pool = test_pool().await;
    let state = state_of(&pool);
    let fx = fixture(&pool, "Owner").await;
    // Server answers 1,000 ids a page and has no bulk fetch: the scan goes by search.
    let mock = MockJira::new(2500).await;
    mock.set(|s| {
        s.cloud = false;
        s.deleted = [7].into_iter().collect();
    });
    let run = add_run(&pool, fx.workspace_id, "listing").await;
    let source = mock.source(JiraApi::Server);

    let result = drive(&state, run, &source, "ready").await;
    assert_eq!(result.status, "ready");
    let states = count_state(&pool, run).await;
    assert_eq!(states.get("pending"), Some(&2499), "{states:?}");
    assert_eq!(states.get("skipped"), Some(&1));
    assert_eq!(people_count(&pool, run).await, 5);
    assert_every_issue_has_one_outcome(&pool, run, 2500).await;
    // Only the Server API was used.
    assert!(
        mock.routes()
            .iter()
            .all(|route| !route.contains("/rest/api/3/")),
        "{:?}",
        mock.routes()
    );
    let first: String = sqlx::query_scalar(
        "SELECT external_id FROM import_run_issues WHERE run_id = $1 AND seq = 1",
    )
    .bind(run)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(first, "KEY-2500");
    cleanup(&pool, &[fx]).await;
}

// ---- the whole size --------------------------------------------------------------

// The mock, the four lanes and the database client need more than one thread, as in the server.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn list_scan_and_plan_80000_issues() {
    let pool = test_pool().await;
    let state = state_of(&pool);
    let app = test_router(pool.clone());
    let fx = fixture(&pool, "Owner").await;
    let mock = Arc::new(MockJira::new(80_000).await);
    // 300 sprints with 100 issues each, in the three states; every seventh issue is in none.
    mock.set(|s| s.sprint_field = Some(SPRINT_FIELD.into()));
    let run = add_run(&pool, fx.workspace_id, "listing").await;
    sqlx::query(
        "UPDATE import_runs SET sprint_field = $2, sprint_field_known = true WHERE id = $1",
    )
    .bind(run)
    .bind(SPRINT_FIELD)
    .execute(&pool)
    .await
    .unwrap();

    let started = Instant::now();
    let mut lanes = Vec::new();
    for _ in 0..4 {
        let (state, mock) = (state.clone(), mock.clone());
        lanes.push(tokio::spawn(async move {
            let source = mock.source(JiraApi::Cloud);
            let limits = limits();
            loop {
                let result = run_step(&state, run, Uuid::nil(), &source, &limits)
                    .await
                    .unwrap();
                if result.status == "ready" {
                    return;
                }
                if result.wait_seconds > 0 {
                    tokio::time::sleep(Duration::from_millis(50)).await;
                }
            }
        }));
    }
    for lane in lanes {
        lane.await.unwrap();
    }
    let took = started.elapsed();
    eprintln!("list_scan_and_plan_80000_issues, list and scan: {took:?}");

    let json = get_run(&app, &fx, run).await;
    assert_eq!(json["status"], "ready");
    assert_eq!(json["total"], 80_000);
    assert_eq!(json["scanned"], 80_000);
    assert_eq!(json["issues"]["pending"], 80_000);
    let fetched = fetched_ids(&mock);
    assert_eq!(fetched.len(), 80_000);
    assert_eq!(fetched.iter().collect::<HashSet<_>>().len(), 80_000);
    assert_eq!(mock.route_count("POST /rest/api/3/search/jql"), 16);
    assert_eq!(people_count(&pool, run).await, 5);
    assert_eq!(
        json["sprints"],
        json!({"known": true, "active": 100, "planned": 100, "completed": 100, "unknown_issues": 0, "empty_issues": 11_428, "state": "none", "reason": null, "imported": 0})
    );
    let (sprints, with_ids, without): (i64, i64, i64) = sqlx::query_as(
        "SELECT (SELECT count(*) FROM import_run_sprints WHERE run_id = $1),
                count(*) FILTER (WHERE cardinality(sprint_ids) = 1),
                count(*) FILTER (WHERE cardinality(sprint_ids) = 0)
         FROM import_run_issues WHERE run_id = $1",
    )
    .bind(run)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!((sprints, with_ids, without), (300, 80_000 - 11_428, 11_428));
    // The id of a row is its place in the listing.
    let first: String = sqlx::query_scalar(
        "SELECT external_id FROM import_run_issues WHERE run_id = $1 AND seq = 1",
    )
    .bind(run)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(first, "KEY-80000");
    assert_every_issue_has_one_outcome(&pool, run, 80_000).await;

    // The plan over all 80,000 rows: every issue keeps the number of its key (the listing runs
    // from KEY-80000 down), and nothing moves in an empty project.
    let dest = destination(&pool, &fx).await;
    let planning = Instant::now();
    let StartOutcome::Started(opened) = start_run(
        &state,
        run,
        fx.user_id,
        dest.request(),
        Duration::from_secs(120),
    )
    .await
    .unwrap() else {
        panic!("the start was still preparing after two minutes");
    };
    eprintln!(
        "list_scan_and_plan_80000_issues, plan: {:?}",
        planning.elapsed()
    );
    assert_eq!(opened.status, "importing");
    let (wrong, numbered): (i64, i64) = sqlx::query_as(
        "SELECT count(*) FILTER (WHERE planned_number IS DISTINCT FROM 80001 - seq),
                count(planned_number) - count(requested_number)
         FROM import_run_issues WHERE run_id = $1",
    )
    .bind(run)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!((wrong, numbered), (0, 80_000));
    let counter: i32 = sqlx::query_scalar("SELECT issue_counter FROM projects WHERE id = $1")
        .bind(dest.id)
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(counter, 80_000);
    let json = get_run(&app, &fx, run).await;
    assert_eq!(json["status"], "importing");
    assert_eq!(json["issues"]["pending"], 80_000);
    assert_eq!(json["number_collision_count"], 0);
    cleanup(&pool, &[fx]).await;
}
