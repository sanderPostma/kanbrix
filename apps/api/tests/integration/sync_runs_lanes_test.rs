//! Import runs: the listing lease.
//!
//! Jira is a loopback mock. Where the order of two lanes matters, the mock holds
//! a request (`MockJira::hold`) instead of the test sleeping.

use super::support::{cleanup, fixture, mock_jira::MockJira, test_pool};
use super::sync_runs_step_test::{
    add_run, count_state, cursor_of, drive, limits, row_count, state_of,
};
use kanbrix_api::common::error::AppError;
use kanbrix_api::domain::workspaces::import_runs::{run_step, StepLimits};
use kanbrix_api::domain::workspaces::jira_source::JiraApi;
use sqlx::PgPool;
use std::sync::Arc;
use std::time::Duration;
use uuid::Uuid;

/// A step that does one unit and no more: its work window is over while the unit waits.
fn one_unit() -> StepLimits {
    StepLimits {
        work: Duration::from_millis(400),
        total: Duration::from_secs(20),
        claim: Duration::from_secs(60),
    }
}

// ---- the listing lease ----------------------------------------------------------

const SEARCH: &str = "POST /rest/api/3/search/jql";

/// Whether the run's listing lease is held.
async fn leased(pool: &PgPool, run: Uuid) -> bool {
    sqlx::query_scalar("SELECT list_claim IS NOT NULL FROM import_runs WHERE id = $1")
        .bind(run)
        .fetch_one(pool)
        .await
        .unwrap()
}

#[tokio::test]
async fn two_instances_list_at_once_and_each_page_is_requested_once() {
    // Two pools, as two server processes would have: only the database is shared.
    let (pool_a, pool_b) = (test_pool().await, test_pool().await);
    let (state_a, state_b) = (state_of(&pool_a), state_of(&pool_b));
    let fx = fixture(&pool_a, "Owner").await;
    let mock = Arc::new(MockJira::new(350).await);
    mock.set(|s| {
        s.cloud_page_cap = 100;
        s.delay_ms = 30;
    });
    let run = add_run(&pool_a, fx.workspace_id, "listing").await;

    let mut instances = Vec::new();
    for state in [state_a, state_b] {
        let mock = mock.clone();
        instances.push(tokio::spawn(async move {
            drive(&state, run, &mock.source(JiraApi::Cloud), "scanning").await;
        }));
    }
    for instance in instances {
        instance.await.unwrap();
    }
    assert_eq!(mock.route_count(SEARCH), 4, "350 ids in pages of 100");
    assert_eq!(row_count(&pool_a, run).await, 350);
    assert_eq!(count_state(&pool_a, run).await.get("listed"), Some(&350));
    assert!(!leased(&pool_a, run).await);
    cleanup(&pool_a, &[fx]).await;
}

#[tokio::test]
async fn a_lane_whose_lease_expired_cannot_write_its_page() {
    let pool = test_pool().await;
    let state = state_of(&pool);
    let fx = fixture(&pool, "Owner").await;
    let mock = Arc::new(MockJira::new(250).await);
    mock.set(|s| s.cloud_page_cap = 100);
    let run = add_run(&pool, fx.workspace_id, "listing").await;
    let short = StepLimits {
        work: Duration::from_millis(400),
        total: Duration::from_secs(20),
        claim: Duration::from_millis(200),
    };

    let held = mock.hold(SEARCH);
    let lane = tokio::spawn({
        let (state, mock) = (state.clone(), mock.clone());
        async move { run_step(&state, run, &mock.source(JiraApi::Cloud), &short).await }
    });
    held.arrived().await;
    // The lease runs out while Jira is slow (a time, not an order of requests).
    tokio::time::sleep(Duration::from_millis(500)).await;
    held.release();
    let result = lane.await.unwrap().unwrap();
    assert_eq!(result.units, 0, "the page was not written");
    assert_eq!(row_count(&pool, run).await, 0);
    assert_eq!(cursor_of(&pool, run).await, None);
    assert!(
        !leased(&pool, run).await,
        "and the lease is not left behind"
    );

    // The page is simply read again.
    drive(&state, run, &mock.source(JiraApi::Cloud), "scanning").await;
    assert_eq!(row_count(&pool, run).await, 250);
    assert_eq!(mock.route_count(SEARCH), 1 + 3);
    cleanup(&pool, &[fx]).await;
}

#[tokio::test]
async fn a_lane_refused_with_400_cannot_clear_the_cursor_of_the_lane_that_holds_the_lease() {
    let pool = test_pool().await;
    let state = state_of(&pool);
    let fx = fixture(&pool, "Owner").await;
    let mock = Arc::new(MockJira::new(350).await);
    mock.set(|s| s.cloud_page_cap = 100);
    let run = add_run(&pool, fx.workspace_id, "listing").await;
    sqlx::query("UPDATE import_runs SET list_cursor = 'tok:100' WHERE id = $1")
        .bind(run)
        .execute(&pool)
        .await
        .unwrap();
    let short = StepLimits {
        work: Duration::from_millis(400),
        total: Duration::from_secs(20),
        claim: Duration::from_millis(200),
    };

    // Lane A reads the page at 'tok:100' and its lease runs out.
    let held_a = mock.hold(SEARCH);
    let lane_a = tokio::spawn({
        let (state, mock) = (state.clone(), mock.clone());
        async move { run_step(&state, run, &mock.source(JiraApi::Cloud), &short).await }
    });
    held_a.arrived().await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    // Lane B takes the lease and reads the same page.
    let held_b = mock.hold(SEARCH);
    let lane_b = tokio::spawn({
        let (state, mock) = (state.clone(), mock.clone());
        async move { run_step(&state, run, &mock.source(JiraApi::Cloud), &one_unit()).await }
    });
    held_b.arrived().await;

    // Jira refuses A's token only: A would clear the cursor, which B is reading.
    mock.set(|s| s.expire_page_tokens = true);
    held_a.release();
    lane_a.await.unwrap().unwrap();
    assert_eq!(
        cursor_of(&pool, run).await.as_deref(),
        Some("tok:100"),
        "A did not clear B's cursor"
    );
    assert!(leased(&pool, run).await, "and did not release B's lease");

    mock.set(|s| s.expire_page_tokens = false);
    held_b.release();
    lane_b.await.unwrap().unwrap();
    assert!(
        row_count(&pool, run).await >= 100,
        "B wrote the page it read"
    );
    cleanup(&pool, &[fx]).await;
}

#[tokio::test]
async fn a_crashed_listing_lane_costs_at_most_the_expiry_and_the_others_are_told_to_wait() {
    let pool = test_pool().await;
    let state = state_of(&pool);
    let fx = fixture(&pool, "Owner").await;
    let mock = Arc::new(MockJira::new(50).await);
    let run = add_run(&pool, fx.workspace_id, "listing").await;
    let short = StepLimits {
        work: Duration::from_secs(20),
        total: Duration::from_secs(50),
        claim: Duration::from_millis(600),
    };

    let held = mock.hold(SEARCH);
    let lane = tokio::spawn({
        let (state, mock) = (state.clone(), mock.clone());
        async move { run_step(&state, run, &mock.source(JiraApi::Cloud), &short).await }
    });
    held.arrived().await;
    lane.abort();
    let _ = lane.await;

    // A lane without the lease is told to come back, and sends no request.
    let waiting = run_step(&state, run, &mock.source(JiraApi::Cloud), &limits())
        .await
        .unwrap();
    assert_eq!((waiting.units, waiting.wait_reason), (0, Some("busy")));
    assert_eq!(mock.route_count(SEARCH), 1);

    tokio::time::sleep(Duration::from_millis(700)).await;
    let result = run_step(&state, run, &mock.source(JiraApi::Cloud), &limits())
        .await
        .unwrap();
    assert_eq!(result.status, "scanning");
    assert_eq!(row_count(&pool, run).await, 50);
    cleanup(&pool, &[fx]).await;
}

#[tokio::test]
async fn the_lease_is_released_on_every_handled_outcome() {
    let pool = test_pool().await;
    let state = state_of(&pool);
    let fx = fixture(&pool, "Owner").await;
    let mock = MockJira::new(250).await;
    mock.set(|s| s.cloud_page_cap = 100);
    let source = mock.source(JiraApi::Cloud);
    let run = add_run(&pool, fx.workspace_id, "listing").await;
    mock.set(|s| s.outage = true);
    let outcome = run_step(&state, run, &source, &limits()).await;
    assert!(
        matches!(outcome, Err(AppError::SourceUnavailable)),
        "{outcome:?}"
    );
    assert!(!leased(&pool, run).await, "failed");
    mock.set(|s| {
        s.outage = false;
        s.unauthorized_after = Some(0);
    });
    let outcome = run_step(&state, run, &source, &limits()).await;
    assert!(
        matches!(outcome, Err(AppError::SourceCredentials)),
        "{outcome:?}"
    );
    assert!(!leased(&pool, run).await, "credentials");
    mock.set(|s| {
        s.unauthorized_after = None;
        s.rate_limit_every = Some((1, 5));
    });
    let result = run_step(&state, run, &source, &limits()).await.unwrap();
    assert_eq!(result.wait_reason, Some("rate_limited"));
    assert!(!leased(&pool, run).await, "rate limited");
    // A step that does one page leaves no lease either (Jira is slow enough
    // for its work window to be over after one unit); the next lane lists at once.
    mock.set(|s| {
        s.rate_limit_every = None;
        s.delay_ms = 700;
    });
    run_step(&state, run, &source, &one_unit()).await.unwrap();
    assert_eq!(row_count(&pool, run).await, 100);
    assert!(!leased(&pool, run).await, "saved");
    // A refused page token is cleared, and the lease goes with it.
    mock.set(|s| s.expire_page_tokens = true);
    run_step(&state, run, &source, &one_unit()).await.unwrap();
    assert_eq!(cursor_of(&pool, run).await, None);
    assert!(!leased(&pool, run).await, "expired token");
    cleanup(&pool, &[fx]).await;
}
