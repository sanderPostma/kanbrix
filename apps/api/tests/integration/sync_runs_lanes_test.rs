//! Import runs: what an attempt is, the batch size, claims and the listing lease.
//!
//! Jira is a loopback mock. Where the order of two lanes matters, the mock holds
//! a request (`MockJira::hold`) instead of the test sleeping.

use super::support::{
    cleanup, fixture, json_request,
    mock_jira::{issue_id, MockJira},
    test_config, test_pool, test_router, Fixture,
};
use super::sync_runs_step_test::{
    add_run, assert_every_issue_has_one_outcome, batch_size, claimed_rows, count_state, cursor_of,
    drive, limits, people_count, people_ids, row_count, run_path, run_status, scanning_run,
    scanning_run_of, scripted, set_batch_size, source_for, state_of,
};
use axum::http::{Method, StatusCode};
use axum::Router;
use kanbrix_api::common::error::AppError;
use kanbrix_api::common::state::AppState;
use kanbrix_api::domain::workspaces::import_runs::store::{claim_rows, Phase};
use kanbrix_api::domain::workspaces::import_runs::{run_step, StepLimits};
use kanbrix_api::domain::workspaces::jira_source::JiraApi;
use serde_json::{json, Value};
use sqlx::{postgres::PgPoolOptions, PgPool};
use std::sync::Arc;
use std::time::{Duration, Instant};
use uuid::Uuid;

// ---- helpers ---------------------------------------------------------------

/// The ids of every bulk fetch, one list per request, in request order.
fn batches(mock: &MockJira) -> Vec<Vec<String>> {
    mock.requests()
        .iter()
        .filter(|seen| seen.route == "POST /rest/api/3/issue/bulkfetch")
        .map(|seen| {
            let body: Value = serde_json::from_str(&seen.body).unwrap();
            body["issueIdsOrKeys"]
                .as_array()
                .unwrap()
                .iter()
                .map(|id| id.as_str().unwrap().to_string())
                .collect()
        })
        .collect()
}

/// How many fetches asked for this issue together with others, and how many alone.
fn reads_of(mock: &MockJira, n: u64) -> (usize, usize) {
    let id = issue_id(n);
    let with_it: Vec<Vec<String>> = batches(mock)
        .into_iter()
        .filter(|batch| batch.contains(&id))
        .collect();
    let alone = with_it.iter().filter(|batch| batch.len() == 1).count();
    (with_it.len() - alone, alone)
}

/// State, attempts, alone and whether a claim is held, of the issue with number `n`.
async fn row_of(pool: &PgPool, run: Uuid, n: u64) -> (String, i16, bool, bool) {
    sqlx::query_as(
        "SELECT state, attempts, alone, claim IS NOT NULL FROM import_run_issues
         WHERE run_id = $1 AND source_issue_id = $2",
    )
    .bind(run)
    .bind(issue_id(n))
    .fetch_one(pool)
    .await
    .unwrap()
}

async fn attempts_in_total(pool: &PgPool, run: Uuid) -> i64 {
    sqlx::query_scalar(
        "SELECT COALESCE(sum(attempts), 0)::bigint FROM import_run_issues WHERE run_id = $1",
    )
    .bind(run)
    .fetch_one(pool)
    .await
    .unwrap()
}

/// Runs steps until the run is `ready`, whatever Jira's trouble does to single steps.
async fn drive_through_trouble(
    state: &kanbrix_api::common::state::AppState,
    run: Uuid,
    source: &kanbrix_api::domain::workspaces::jira_source::JiraSource,
) {
    for _ in 0..200 {
        match run_step(state, run, Uuid::nil(), source, &limits()).await {
            Ok(result) if result.status == "ready" => return,
            Ok(_) | Err(AppError::SourceUnavailable) => {}
            Err(other) => panic!("{other:?}"),
        }
    }
    panic!("the run never became ready");
}

/// A pool whose sessions refuse every plan that can choose the rows of a claim once for the
/// whole statement: hash joins and aggregates, merge joins, sorts and materialized results are
/// off, so a statement of the form `WHERE (..) IN (SELECT .. LIMIT n FOR UPDATE SKIP LOCKED)` is
/// planned as a nested loop that asks the subquery again for every row it looks at.
pub(super) async fn pool_that_repeats_subqueries(connections: u32) -> PgPool {
    let url = std::env::var("DATABASE_URL").expect("DATABASE_URL");
    assert!(url.trim_end_matches('/').ends_with("_test"));
    PgPoolOptions::new()
        .max_connections(connections)
        .after_connect(|connection, _| {
            Box::pin(async move {
                for setting in [
                    "enable_hashjoin",
                    "enable_hashagg",
                    "enable_mergejoin",
                    "enable_material",
                    "enable_sort",
                ] {
                    sqlx::query(sqlx::AssertSqlSafe(format!("SET {setting} = off")))
                        .execute(&mut *connection)
                        .await?;
                }
                Ok(())
            })
        })
        .connect(&url)
        .await
        .unwrap()
}

#[tokio::test]
async fn a_claim_takes_no_more_rows_than_it_asks_for_whatever_plan_the_database_chooses() {
    let pool = pool_that_repeats_subqueries(4).await;
    let fx = fixture(&pool, "Owner").await;
    let run = scanning_run(&pool, fx.workspace_id, 300).await;
    let claimed = claim_rows(
        &pool,
        Phase::SCAN,
        run,
        Uuid::new_v4(),
        7,
        Duration::from_secs(60),
    )
    .await
    .unwrap();
    assert_eq!((claimed.ids.len(), claimed.alone), (7, false));
    assert_eq!(claimed_rows(&pool, run).await, 7);

    // The second kind of claim: when only rows that must be read alone are left, one is taken.
    sqlx::query("UPDATE import_run_issues SET alone = true WHERE run_id = $1 AND claim IS NULL")
        .bind(run)
        .execute(&pool)
        .await
        .unwrap();
    let alone = claim_rows(
        &pool,
        Phase::SCAN,
        run,
        Uuid::new_v4(),
        7,
        Duration::from_secs(60),
    )
    .await
    .unwrap();
    assert_eq!((alone.ids.len(), alone.alone), (1, true));
    assert_eq!(claimed_rows(&pool, run).await, 8);
    cleanup(&pool, &[fx]).await;
}

// ---- attempts: only an issue read alone, and only its own trouble -----------------

#[tokio::test]
async fn the_last_single_issue_survives_credentials_and_rate_limits_without_an_attempt() {
    let pool = test_pool().await;
    let state = state_of(&pool);
    let fx = fixture(&pool, "Owner").await;
    let mock = MockJira::new(10).await;
    for (status, retry_after) in [(401u16, None), (403, None), (429, Some(1))] {
        let run = scanning_run(&pool, fx.workspace_id, 1).await;
        let refusing = source_for(&scripted(status, retry_after).await);
        for _ in 0..5 {
            let outcome = run_step(&state, run, Uuid::nil(), &refusing, &limits()).await;
            if status == 429 {
                let result = outcome.unwrap();
                assert_eq!(result.wait_reason, Some("rate_limited"));
            } else {
                assert!(
                    matches!(outcome, Err(AppError::SourceCredentials)),
                    "{status}: {outcome:?}"
                );
            }
        }
        let (row_state, attempts, _, claimed) = row_of(&pool, run, 1).await;
        assert_eq!(
            (row_state.as_str(), attempts, claimed),
            ("listed", 0, false),
            "{status}"
        );
        // A good token carries on: the issue is scanned, with no attempt on it.
        drive(&state, run, &mock.source(JiraApi::Cloud), "ready").await;
        let (row_state, attempts, alone, claimed) = row_of(&pool, run, 1).await;
        assert_eq!(
            (row_state.as_str(), attempts, alone, claimed),
            ("pending", 0, false, false),
            "{status}"
        );
    }
    cleanup(&pool, &[fx]).await;
}

#[tokio::test]
async fn a_total_outage_fails_no_issue_and_everything_is_scanned_after_recovery() {
    let pool = test_pool().await;
    let state = state_of(&pool);
    let fx = fixture(&pool, "Owner").await;
    let mock = Arc::new(MockJira::new(12).await);
    mock.set(|s| s.outage = true);
    let run = scanning_run(&pool, fx.workspace_id, 12).await;
    set_batch_size(&pool, run, 1).await;

    let mut lanes = Vec::new();
    for _ in 0..4 {
        let (state, mock) = (state.clone(), mock.clone());
        lanes.push(tokio::spawn(async move {
            let source = mock.source(JiraApi::Cloud);
            for _ in 0..6 {
                // Each step ends after three failures in a row.
                let _ = run_step(&state, run, Uuid::nil(), &source, &limits()).await;
            }
        }));
    }
    for lane in lanes {
        lane.await.unwrap();
    }
    let states = count_state(&pool, run).await;
    assert_eq!(states.get("failed"), None, "{states:?}");
    assert_eq!(states.get("listed"), Some(&12));
    assert_eq!(attempts_in_total(&pool, run).await, 0);
    assert_eq!(claimed_rows(&pool, run).await, 0);

    mock.set(|s| s.outage = false);
    drive(&state, run, &mock.source(JiraApi::Cloud), "ready").await;
    let states = count_state(&pool, run).await;
    assert_eq!(states.get("pending"), Some(&12), "{states:?}");
    assert_eq!(attempts_in_total(&pool, run).await, 0);
    assert_every_issue_has_one_outcome(&pool, run, 12).await;
    cleanup(&pool, &[fx]).await;
}

#[tokio::test]
async fn a_poison_issue_that_answers_500_fails_after_three_reads_alone_and_the_rest_is_scanned() {
    let pool = test_pool().await;
    let state = state_of(&pool);
    let fx = fixture(&pool, "Owner").await;
    let mock = MockJira::new(40).await;
    // The project call works, so Jira is up and the issue is the problem.
    mock.set(|s| s.fail_ids = [30].into_iter().collect());
    let run = scanning_run(&pool, fx.workspace_id, 40).await;
    drive_through_trouble(&state, run, &mock.source(JiraApi::Cloud)).await;

    let (row_state, attempts, alone, claimed) = row_of(&pool, run, 30).await;
    assert_eq!(
        (row_state.as_str(), attempts, alone, claimed),
        ("failed", 3, true, false)
    );
    let states = count_state(&pool, run).await;
    assert_eq!(states.get("pending"), Some(&39), "{states:?}");
    assert_eq!(states.get("failed"), Some(&1));
    // Whatever it cost to find it in a batch, it was charged for three reads alone.
    let (_, alone_reads) = reads_of(&mock, 30);
    assert_eq!(alone_reads, 3);
    assert_eq!(claimed_rows(&pool, run).await, 0);
    assert_every_issue_has_one_outcome(&pool, run, 40).await;
    cleanup(&pool, &[fx]).await;
}

#[tokio::test]
async fn an_issue_reported_only_in_mixed_batches_is_read_alone_and_scanned() {
    let pool = test_pool().await;
    let state = state_of(&pool);
    let fx = fixture(&pool, "Owner").await;
    let mock = MockJira::new(30).await;
    mock.set(|s| s.retriable_in_batches = [9].into_iter().collect());
    let run = scanning_run(&pool, fx.workspace_id, 30).await;
    drive(&state, run, &mock.source(JiraApi::Cloud), "ready").await;

    let (row_state, attempts, alone, _) = row_of(&pool, run, 9).await;
    assert_eq!(
        (row_state.as_str(), attempts, alone),
        ("pending", 0, false),
        "scanned, and a scan clears both"
    );
    assert_eq!(count_state(&pool, run).await.get("pending"), Some(&30));
    // Once in the mixed batch, once alone.
    assert_eq!(reads_of(&mock, 9), (1, 1));
    assert_every_issue_has_one_outcome(&pool, run, 30).await;
    cleanup(&pool, &[fx]).await;
}

#[tokio::test]
async fn a_probe_that_is_refused_or_rate_limited_decides_the_unit_and_charges_nothing() {
    let pool = test_pool().await;
    let state = state_of(&pool);
    let fx = fixture(&pool, "Owner").await;
    let mock = MockJira::new(5).await;
    mock.set(|s| s.fail_ids = [1].into_iter().collect());
    let run = scanning_run(&pool, fx.workspace_id, 1).await;
    let source = mock.source(JiraApi::Cloud);

    // The project call is refused: the credentials are the problem, not the issue.
    mock.set(|s| s.project_status = Some(401));
    let outcome = run_step(&state, run, Uuid::nil(), &source, &limits()).await;
    assert!(
        matches!(outcome, Err(AppError::SourceCredentials)),
        "{outcome:?}"
    );
    assert_eq!(
        row_of(&pool, run, 1).await,
        ("listed".into(), 0, false, false)
    );

    // The project call is rate limited: the step waits, as for any 429.
    mock.set(|s| s.project_status = Some(429));
    let result = run_step(&state, run, Uuid::nil(), &source, &limits())
        .await
        .unwrap();
    assert_eq!(result.wait_reason, Some("rate_limited"));
    assert_eq!(result.wait_seconds, 3);
    assert_eq!(
        row_of(&pool, run, 1).await,
        ("listed".into(), 0, false, false)
    );

    // The project call fails too: Jira is down, nobody is charged.
    mock.set(|s| s.project_status = Some(503));
    let outcome = run_step(&state, run, Uuid::nil(), &source, &limits()).await;
    assert!(
        matches!(outcome, Err(AppError::SourceUnavailable)),
        "{outcome:?}"
    );
    assert_eq!(
        row_of(&pool, run, 1).await,
        ("listed".into(), 0, false, false)
    );
    assert_eq!(batch_size(&pool, run).await, 100);

    // Jira answers the project: now the issue is the problem and is charged.
    mock.set(|s| s.project_status = None);
    let before = mock.route_count("GET /rest/api/3/project/{key}");
    // Only the project call proves Jira works, so each charge counts as a failed
    // unit: the third ends the step.
    let outcome = run_step(&state, run, Uuid::nil(), &source, &limits()).await;
    assert!(
        matches!(outcome, Err(AppError::SourceUnavailable)),
        "{outcome:?}"
    );
    assert_eq!(
        row_of(&pool, run, 1).await,
        ("failed".into(), 3, true, false)
    );
    run_step(&state, run, Uuid::nil(), &source, &limits())
        .await
        .unwrap();
    assert_eq!(
        mock.route_count("GET /rest/api/3/project/{key}") - before,
        3
    );
    assert_eq!(run_status(&pool, run).await, "ready");
    assert_eq!(
        batch_size(&pool, run).await,
        100,
        "a tail of one never shrinks it"
    );
    cleanup(&pool, &[fx]).await;
}

#[tokio::test]
async fn the_step_deadline_passing_during_the_probe_charges_nothing() {
    let pool = test_pool().await;
    let state = state_of(&pool);
    let fx = fixture(&pool, "Owner").await;
    let mock = MockJira::new(5).await;
    mock.set(|s| {
        s.fail_ids = [1].into_iter().collect();
        s.project_delay_ms = 20_000;
    });
    let run = scanning_run(&pool, fx.workspace_id, 1).await;
    let short = StepLimits {
        work: Duration::from_millis(600),
        total: Duration::from_millis(1500),
        claim: Duration::from_secs(60),
        attempt_spacing: Duration::ZERO,
        ..StepLimits::default()
    };
    let started = Instant::now();
    let outcome = run_step(
        &state,
        run,
        Uuid::nil(),
        &mock.source(JiraApi::Cloud),
        &short,
    )
    .await;
    let took = started.elapsed();
    assert!(
        matches!(outcome, Err(AppError::SourceUnavailable)),
        "{outcome:?}"
    );
    assert!(took < Duration::from_millis(2800), "took {took:?}");
    assert_eq!(
        row_of(&pool, run, 1).await,
        ("listed".into(), 0, false, false)
    );
    cleanup(&pool, &[fx]).await;
}

/// Marks the first `count` rows as scanned, as a lane that read them would.
async fn mark_scanned(pool: &PgPool, run: Uuid, count: i32) {
    sqlx::query(
        "UPDATE import_run_issues SET state = 'pending', external_id = 'KEY-' || seq
         WHERE run_id = $1 AND seq <= $2",
    )
    .bind(run)
    .bind(count)
    .execute(pool)
    .await
    .unwrap();
}

#[tokio::test]
async fn a_broken_issue_read_charges_nothing_when_issues_were_scanned_before() {
    let pool = test_pool().await;
    let state = state_of(&pool);
    let fx = fixture(&pool, "Owner").await;
    let mock = Arc::new(MockJira::new(40).await);
    let run = scanning_run(&pool, fx.workspace_id, 40).await;
    mark_scanned(&pool, run, 5).await;
    set_batch_size(&pool, run, 1).await;
    // The project call works, but no issue can be read: that is not any issue's fault.
    mock.set(|s| s.fetch_outage = true);

    let mut lanes = Vec::new();
    for _ in 0..4 {
        let (state, mock) = (state.clone(), mock.clone());
        lanes.push(tokio::spawn(async move {
            let source = mock.source(JiraApi::Cloud);
            for _ in 0..6 {
                let _ = run_step(&state, run, Uuid::nil(), &source, &limits()).await;
            }
        }));
    }
    for lane in lanes {
        lane.await.unwrap();
    }
    let states = count_state(&pool, run).await;
    assert_eq!(states.get("failed"), None, "{states:?}");
    assert_eq!(attempts_in_total(&pool, run).await, 0);
    assert_eq!(claimed_rows(&pool, run).await, 0);
    // The reference was read each time to find out.
    assert!(mock.route_count("GET /rest/api/3/project/{key}") == 0);

    mock.set(|s| s.fetch_outage = false);
    drive(&state, run, &mock.source(JiraApi::Cloud), "ready").await;
    assert_eq!(count_state(&pool, run).await.get("pending"), Some(&40));
    assert_every_issue_has_one_outcome(&pool, run, 40).await;
    cleanup(&pool, &[fx]).await;
}

#[tokio::test]
async fn an_issue_read_that_is_broken_from_the_start_ends_the_step_after_at_most_three_charges() {
    let pool = test_pool().await;
    let state = state_of(&pool);
    let fx = fixture(&pool, "Owner").await;
    let mock = MockJira::new(20).await;
    mock.set(|s| s.fetch_outage = true);
    let run = scanning_run(&pool, fx.workspace_id, 20).await;
    set_batch_size(&pool, run, 1).await;
    let source = mock.source(JiraApi::Cloud);

    // Nothing was scanned yet, so only the project call can tell: it works, the
    // issue is charged, but the unit counts as a failure and the step gives up.
    let outcome = run_step(&state, run, Uuid::nil(), &source, &limits()).await;
    assert!(
        matches!(outcome, Err(AppError::SourceUnavailable)),
        "{outcome:?}"
    );
    let charged = attempts_in_total(&pool, run).await;
    assert!((1..=3).contains(&charged), "{charged}");
    assert_eq!(count_state(&pool, run).await.get("failed"), None);

    mock.set(|s| s.fetch_outage = false);
    drive(&state, run, &source, "ready").await;
    assert_eq!(count_state(&pool, run).await.get("pending"), Some(&20));
    assert_eq!(attempts_in_total(&pool, run).await, 0);
    cleanup(&pool, &[fx]).await;
}

#[tokio::test]
async fn a_run_whose_only_issue_is_poison_fails_it_after_three_attempts_and_becomes_ready() {
    let pool = test_pool().await;
    let state = state_of(&pool);
    let fx = fixture(&pool, "Owner").await;
    let mock = MockJira::new(5).await;
    mock.set(|s| s.fail_ids = [1].into_iter().collect());
    let run = scanning_run(&pool, fx.workspace_id, 1).await;
    drive_through_trouble(&state, run, &mock.source(JiraApi::Cloud)).await;
    assert_eq!(
        row_of(&pool, run, 1).await,
        ("failed".into(), 3, true, false)
    );
    assert_eq!(run_status(&pool, run).await, "ready");
    assert_every_issue_has_one_outcome(&pool, run, 1).await;
    cleanup(&pool, &[fx]).await;
}

#[tokio::test]
async fn a_reference_that_was_deleted_meanwhile_proves_nothing() {
    let pool = test_pool().await;
    let state = state_of(&pool);
    let fx = fixture(&pool, "Owner").await;
    let mock = MockJira::new(5).await;
    // Row 1 (issue 2) was scanned, then deleted in Jira; row 2 (issue 1) is poison.
    mock.set(|s| {
        s.deleted = [2].into_iter().collect();
        s.fail_ids = [1].into_iter().collect();
    });
    let run = scanning_run(&pool, fx.workspace_id, 2).await;
    mark_scanned(&pool, run, 1).await;
    let outcome = run_step(
        &state,
        run,
        Uuid::nil(),
        &mock.source(JiraApi::Cloud),
        &limits(),
    )
    .await;
    // The reference read succeeded without the reference, so the project call
    // decided; the poison issue is charged but each unit counts as a failure.
    assert!(
        matches!(outcome, Err(AppError::SourceUnavailable)),
        "{outcome:?}"
    );
    assert_eq!(
        row_of(&pool, run, 1).await,
        ("failed".into(), 3, true, false)
    );
    let reference_reads = batches(&mock)
        .iter()
        .filter(|batch| **batch == [issue_id(2)])
        .count();
    assert_eq!(
        reference_reads, 3,
        "one reference read per failed single read"
    );
    cleanup(&pool, &[fx]).await;
}

// ---- alone rows -----------------------------------------------------------------

#[tokio::test]
async fn alone_rows_wait_until_everything_else_is_done_and_are_then_read_one_by_one() {
    let pool = test_pool().await;
    let state = state_of(&pool);
    let fx = fixture(&pool, "Owner").await;
    let mock = MockJira::new(30).await;
    // Rows 8, 14 and 26 (issues 23, 17 and 5) are in issueErrors of mixed batches.
    mock.set(|s| s.retriable_in_batches = [5, 17, 23].into_iter().collect());
    let run = scanning_run(&pool, fx.workspace_id, 30).await;
    set_batch_size(&pool, run, 10).await;
    drive(&state, run, &mock.source(JiraApi::Cloud), "ready").await;

    let all = batches(&mock);
    let first_single = all.iter().position(|batch| batch.len() == 1).unwrap();
    assert!(
        all[first_single..].iter().all(|batch| batch.len() == 1),
        "no mixed batch after the first single read: {all:?}"
    );
    let singles: Vec<&String> = all[first_single..].iter().map(|batch| &batch[0]).collect();
    assert_eq!(
        singles,
        [issue_id(23), issue_id(17), issue_id(5)]
            .iter()
            .collect::<Vec<_>>(),
        "alone rows go in seq order"
    );
    assert_eq!(count_state(&pool, run).await.get("pending"), Some(&30));
    assert_eq!(attempts_in_total(&pool, run).await, 0);
    assert_every_issue_has_one_outcome(&pool, run, 30).await;
    cleanup(&pool, &[fx]).await;
}

#[tokio::test]
async fn several_lanes_with_only_alone_rows_left_each_read_one_issue() {
    let pool = test_pool().await;
    let state = state_of(&pool);
    let fx = fixture(&pool, "Owner").await;
    let mock = Arc::new(MockJira::new(8).await);
    mock.set(|s| s.delay_ms = 20);
    let run = scanning_run(&pool, fx.workspace_id, 8).await;
    sqlx::query("UPDATE import_run_issues SET alone = true WHERE run_id = $1")
        .bind(run)
        .execute(&pool)
        .await
        .unwrap();

    let mut lanes = Vec::new();
    for _ in 0..4 {
        let (state, mock) = (state.clone(), mock.clone());
        lanes.push(tokio::spawn(async move {
            drive(&state, run, &mock.source(JiraApi::Cloud), "ready").await;
        }));
    }
    for lane in lanes {
        lane.await.unwrap();
    }
    let all = batches(&mock);
    assert_eq!(all.len(), 8, "{all:?}");
    assert!(all.iter().all(|batch| batch.len() == 1), "{all:?}");
    let mut ids: Vec<&String> = all.iter().map(|batch| &batch[0]).collect();
    ids.sort();
    ids.dedup();
    assert_eq!(ids.len(), 8, "each issue was read once");
    assert_eq!(count_state(&pool, run).await.get("pending"), Some(&8));
    assert_eq!(claimed_rows(&pool, run).await, 0);
    assert_every_issue_has_one_outcome(&pool, run, 8).await;
    cleanup(&pool, &[fx]).await;
}

// ---- batch size ---------------------------------------------------------------

#[tokio::test]
async fn reading_an_alone_row_never_changes_the_batch_size_but_a_full_batch_of_one_does() {
    let pool = test_pool().await;
    let state = state_of(&pool);
    let fx = fixture(&pool, "Owner").await;
    let mock = MockJira::new(10).await;

    // The run's own size is 1 and the row is read alone for being alone: no change.
    let run = scanning_run(&pool, fx.workspace_id, 1).await;
    set_batch_size(&pool, run, 1).await;
    sqlx::query("UPDATE import_run_issues SET alone = true WHERE run_id = $1")
        .bind(run)
        .execute(&pool)
        .await
        .unwrap();
    drive(&state, run, &mock.source(JiraApi::Cloud), "ready").await;
    assert_eq!(batch_size(&pool, run).await, 1);

    // The run's own size is 1 and the batch of one is full: the size doubles.
    let run = scanning_run(&pool, fx.workspace_id, 1).await;
    set_batch_size(&pool, run, 1).await;
    drive(&state, run, &mock.source(JiraApi::Cloud), "ready").await;
    assert_eq!(batch_size(&pool, run).await, 2);

    // A tail of one is not a full batch: the size stays.
    let run = scanning_run(&pool, fx.workspace_id, 1).await;
    set_batch_size(&pool, run, 8).await;
    drive(&state, run, &mock.source(JiraApi::Cloud), "ready").await;
    assert_eq!(batch_size(&pool, run).await, 8);
    cleanup(&pool, &[fx]).await;
}

#[tokio::test]
async fn a_tail_of_one_that_fails_alone_does_not_shrink_the_batch_size() {
    let pool = test_pool().await;
    let state = state_of(&pool);
    let fx = fixture(&pool, "Owner").await;
    let mock = MockJira::new(10).await;
    mock.set(|s| s.fail_ids = [1].into_iter().collect());
    let run = scanning_run(&pool, fx.workspace_id, 1).await;
    drive_through_trouble(&state, run, &mock.source(JiraApi::Cloud)).await;
    assert_eq!(
        row_of(&pool, run, 1).await,
        ("failed".into(), 3, true, false)
    );
    assert_eq!(batch_size(&pool, run).await, 100);
    cleanup(&pool, &[fx]).await;
}

#[tokio::test]
async fn a_lane_changes_the_batch_size_only_if_it_still_has_the_value_it_claimed_with() {
    let pool = test_pool().await;
    let state = state_of(&pool);
    let fx = fixture(&pool, "Owner").await;
    let mock = Arc::new(MockJira::new(40).await);
    // The step's work window is over while its first unit waits for the test, so
    // it does one unit and no more.
    let one_unit = StepLimits {
        work: Duration::from_millis(400),
        total: Duration::from_secs(20),
        claim: Duration::from_secs(60),
        attempt_spacing: Duration::ZERO,
        ..StepLimits::default()
    };

    // A full batch succeeds, but another lane changed the size meanwhile: no growth.
    let run = scanning_run(&pool, fx.workspace_id, 40).await;
    set_batch_size(&pool, run, 10).await;
    let held = mock.hold("POST /rest/api/3/issue/bulkfetch");
    let lane = tokio::spawn({
        let (state, mock, one_unit) = (state.clone(), mock.clone(), one_unit.clone());
        async move {
            run_step(
                &state,
                run,
                Uuid::nil(),
                &mock.source(JiraApi::Cloud),
                &one_unit,
            )
            .await
        }
    });
    held.arrived().await;
    set_batch_size(&pool, run, 4).await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    held.release();
    lane.await.unwrap().unwrap();
    assert_eq!(batch_size(&pool, run).await, 4);

    // The batch fails, but the size is not the one the lane claimed with: no shrink.
    let run = scanning_run(&pool, fx.workspace_id, 40).await;
    set_batch_size(&pool, run, 10).await;
    let held = mock.hold("POST /rest/api/3/issue/bulkfetch");
    let lane = tokio::spawn({
        let (state, mock, one_unit) = (state.clone(), mock.clone(), one_unit.clone());
        async move {
            run_step(
                &state,
                run,
                Uuid::nil(),
                &mock.source(JiraApi::Cloud),
                &one_unit,
            )
            .await
        }
    });
    held.arrived().await;
    set_batch_size(&pool, run, 40).await;
    mock.set(|s| s.fail_ids = [40].into_iter().collect());
    tokio::time::sleep(Duration::from_millis(500)).await;
    held.release();
    let _ = lane.await.unwrap();
    mock.set(|s| s.fail_ids.clear());
    assert_eq!(batch_size(&pool, run).await, 40);
    assert_eq!(claimed_rows(&pool, run).await, 0);
    cleanup(&pool, &[fx]).await;
}

#[tokio::test]
async fn scanning_at_batch_size_100_does_not_touch_the_run_row() {
    let pool = test_pool().await;
    let state = state_of(&pool);
    let fx = fixture(&pool, "Owner").await;
    let mock = MockJira::new(301).await;
    let run = scanning_run(&pool, fx.workspace_id, 300).await;
    // Another lane holds one more issue, so the run does not finish and change its row.
    sqlx::query(
        "INSERT INTO import_run_issues (run_id, seq, source_issue_id, claim, claimed_until)
         VALUES ($1, 301, $2, $3, now() + interval '1 hour')",
    )
    .bind(run)
    .bind(issue_id(301))
    .bind(Uuid::new_v4())
    .execute(&pool)
    .await
    .unwrap();
    let version = || async {
        sqlx::query_scalar::<_, String>("SELECT xmin::text FROM import_runs WHERE id = $1")
            .bind(run)
            .fetch_one(&pool)
            .await
            .unwrap()
    };
    let before = version().await;
    let result = run_step(
        &state,
        run,
        Uuid::nil(),
        &mock.source(JiraApi::Cloud),
        &limits(),
    )
    .await
    .unwrap();
    assert_eq!(result.units, 3);
    assert_eq!(result.wait_reason, Some("busy"));
    assert_eq!(count_state(&pool, run).await.get("pending"), Some(&300));
    assert_eq!(version().await, before, "the run row was not rewritten");
    cleanup(&pool, &[fx]).await;
}

// ---- cancel and stale lanes -----------------------------------------------------

async fn cancel(app: &Router, fx: &Fixture, run: Uuid) {
    json_request(
        app,
        &fx.token,
        Method::POST,
        &format!("{}/cancel", run_path(fx, run)),
        json!({}),
        StatusCode::OK,
    )
    .await;
}

/// A step that does one unit and no more: its work window is over while the unit waits.
fn one_unit() -> StepLimits {
    StepLimits {
        work: Duration::from_millis(400),
        total: Duration::from_secs(20),
        claim: Duration::from_secs(60),
        attempt_spacing: Duration::ZERO,
        ..StepLimits::default()
    }
}

#[tokio::test]
async fn cancel_clears_the_open_claims_of_issues_and_files() {
    let pool = test_pool().await;
    let app = test_router(pool.clone());
    let fx = fixture(&pool, "Owner").await;
    let run = scanning_run(&pool, fx.workspace_id, 3).await;
    sqlx::query(
        "UPDATE import_run_issues SET claim = $2, claimed_until = now() + interval '1 hour'
         WHERE run_id = $1 AND seq <= 2",
    )
    .bind(run)
    .bind(Uuid::new_v4())
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO import_run_files (run_id, seq, source_file_id, position, filename, size,
             claim, claimed_until)
         VALUES ($1, 1, 'f1', 1, 'a.png', 1, $2, now() + interval '1 hour')",
    )
    .bind(run)
    .bind(Uuid::new_v4())
    .execute(&pool)
    .await
    .unwrap();
    cancel(&app, &fx, run).await;
    assert_eq!(claimed_rows(&pool, run).await, 0);
    let file_claims: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM import_run_files WHERE run_id = $1 AND claim IS NOT NULL",
    )
    .bind(run)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(file_claims, 0);
    cleanup(&pool, &[fx]).await;
}

#[tokio::test]
async fn a_read_in_flight_when_the_run_is_cancelled_changes_nothing_whatever_it_answers() {
    let pool = test_pool().await;
    let state = state_of(&pool);
    let app = test_router(pool.clone());
    let fx = fixture(&pool, "Owner").await;
    let mock = Arc::new(MockJira::new(10).await);

    // The read fails afterwards and the project call works: that would charge
    // the issue and shrink nothing, but the run is cancelled.
    mock.set(|s| s.fail_ids = [1].into_iter().collect());
    let run = scanning_run(&pool, fx.workspace_id, 1).await;
    set_batch_size(&pool, run, 7).await;
    let held = mock.hold("POST /rest/api/3/issue/bulkfetch");
    let lane = tokio::spawn({
        let (state, mock) = (state.clone(), mock.clone());
        async move {
            run_step(
                &state,
                run,
                Uuid::nil(),
                &mock.source(JiraApi::Cloud),
                &limits(),
            )
            .await
        }
    });
    held.arrived().await;
    assert_eq!(claimed_rows(&pool, run).await, 1, "the claim is committed");
    cancel(&app, &fx, run).await;
    held.release();
    let result = lane.await.unwrap().unwrap();
    assert_eq!(result.status, "cancelled");
    assert_eq!(
        row_of(&pool, run, 1).await,
        ("listed".into(), 0, false, false)
    );
    assert_eq!(batch_size(&pool, run).await, 7);

    // The read succeeds: nothing of it is written, and a full batch grows nothing.
    let run = scanning_run(&pool, fx.workspace_id, 1).await;
    mock.set(|s| s.fail_ids.clear());
    set_batch_size(&pool, run, 1).await;
    let held = mock.hold("POST /rest/api/3/issue/bulkfetch");
    let lane = tokio::spawn({
        let (state, mock) = (state.clone(), mock.clone());
        async move {
            run_step(
                &state,
                run,
                Uuid::nil(),
                &mock.source(JiraApi::Cloud),
                &limits(),
            )
            .await
        }
    });
    held.arrived().await;
    cancel(&app, &fx, run).await;
    held.release();
    let result = lane.await.unwrap().unwrap();
    assert_eq!(result.status, "cancelled");
    assert_eq!(
        row_of(&pool, run, 1).await,
        ("listed".into(), 0, false, false)
    );
    assert_eq!(people_count(&pool, run).await, 0);
    assert_eq!(batch_size(&pool, run).await, 1);
    cleanup(&pool, &[fx]).await;
}

#[tokio::test]
async fn a_claim_after_cancel_returns_nothing_and_a_step_sends_no_request() {
    let pool = test_pool().await;
    let state = state_of(&pool);
    let app = test_router(pool.clone());
    let fx = fixture(&pool, "Owner").await;
    let mock = MockJira::new(10).await;
    let run = scanning_run(&pool, fx.workspace_id, 10).await;
    cancel(&app, &fx, run).await;

    let claimed = claim_rows(
        &pool,
        Phase::SCAN,
        run,
        Uuid::new_v4(),
        100,
        Duration::from_secs(60),
    )
    .await
    .unwrap();
    assert!(claimed.ids.is_empty(), "{claimed:?}");
    assert_eq!(claimed_rows(&pool, run).await, 0);
    let result = run_step(
        &state,
        run,
        Uuid::nil(),
        &mock.source(JiraApi::Cloud),
        &limits(),
    )
    .await
    .unwrap();
    assert_eq!((result.status.as_str(), result.units), ("cancelled", 0));
    assert_eq!(mock.total_requests(), 0);
    cleanup(&pool, &[fx]).await;
}

#[tokio::test]
async fn a_stale_lane_that_returns_late_writes_nothing_when_another_took_one_of_its_rows() {
    let pool = test_pool().await;
    let state = state_of(&pool);
    let fx = fixture(&pool, "Owner").await;
    let mock = Arc::new(MockJira::new(10).await);
    // Rows 1 and 2 are issues 1 and 3: different people.
    let run = scanning_run_of(&pool, fx.workspace_id, &[1, 3]).await;

    // Lane A claims both rows for 200 ms and waits for Jira.
    let short = StepLimits {
        work: Duration::from_millis(400),
        total: Duration::from_secs(20),
        claim: Duration::from_millis(200),
        attempt_spacing: Duration::ZERO,
        ..StepLimits::default()
    };
    let held_a = mock.hold("POST /rest/api/3/issue/bulkfetch");
    let lane_a = tokio::spawn({
        let (state, mock) = (state.clone(), mock.clone());
        async move {
            run_step(
                &state,
                run,
                Uuid::nil(),
                &mock.source(JiraApi::Cloud),
                &short,
            )
            .await
        }
    });
    held_a.arrived().await;
    // The claim has expired (a time, not an order); lane B takes row 1 only.
    tokio::time::sleep(Duration::from_millis(500)).await;
    set_batch_size(&pool, run, 1).await;
    let held_b = mock.hold("POST /rest/api/3/issue/bulkfetch");
    let lane_b = tokio::spawn({
        let (state, mock) = (state.clone(), mock.clone());
        async move {
            run_step(
                &state,
                run,
                Uuid::nil(),
                &mock.source(JiraApi::Cloud),
                &one_unit(),
            )
            .await
        }
    });
    held_b.arrived().await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    held_b.release();
    lane_b.await.unwrap().unwrap();
    let people_of_b = people_ids(&pool, run).await;
    assert!(!people_of_b.is_empty());
    assert_eq!(row_of(&pool, run, 1).await.0, "pending");

    // Lane A returns with both issues. Row 1 is B's now: A writes nothing at
    // all, not row 2 and not the people of either issue.
    held_a.release();
    lane_a.await.unwrap().unwrap();
    assert_eq!(row_of(&pool, run, 3).await.0, "listed");
    assert_eq!(people_ids(&pool, run).await, people_of_b);
    cleanup(&pool, &[fx]).await;
}

#[tokio::test]
async fn cancel_between_the_fetch_and_the_write_discards_the_write() {
    let pool = test_pool().await;
    let state = state_of(&pool);
    let fx = fixture(&pool, "Owner").await;
    let mock = Arc::new(MockJira::new(10).await);
    let run = scanning_run(&pool, fx.workspace_id, 5).await;
    let held = mock.hold("POST /rest/api/3/issue/bulkfetch");
    let lane = tokio::spawn({
        let (state, mock) = (state.clone(), mock.clone());
        async move {
            run_step(
                &state,
                run,
                Uuid::nil(),
                &mock.source(JiraApi::Cloud),
                &limits(),
            )
            .await
        }
    });
    held.arrived().await;
    // The run is locked by what will be the cancel; Jira answers; the lane's
    // write waits for the lock.
    let mut cancel_tx = pool.begin().await.unwrap();
    sqlx::query("SELECT 1 FROM import_runs WHERE id = $1 FOR UPDATE")
        .bind(run)
        .execute(&mut *cancel_tx)
        .await
        .unwrap();
    held.release();
    let mut waiting = false;
    for _ in 0..100 {
        let blocked: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM pg_stat_activity
             WHERE datname = current_database() AND wait_event_type = 'Lock'
               AND query LIKE '%FROM import_runs WHERE id = $1 FOR SHARE%'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        if blocked > 0 {
            waiting = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(waiting, "the lane never reached its write");
    sqlx::query(
        "UPDATE import_run_issues SET claim = NULL, claimed_until = NULL WHERE run_id = $1",
    )
    .bind(run)
    .execute(&mut *cancel_tx)
    .await
    .unwrap();
    sqlx::query("UPDATE import_runs SET status = 'cancelled', finished_at = now() WHERE id = $1")
        .bind(run)
        .execute(&mut *cancel_tx)
        .await
        .unwrap();
    cancel_tx.commit().await.unwrap();

    let result = lane.await.unwrap().unwrap();
    assert_eq!(result.status, "cancelled");
    assert_eq!(count_state(&pool, run).await.get("listed"), Some(&5));
    assert_eq!(people_count(&pool, run).await, 0);
    assert_eq!(claimed_rows(&pool, run).await, 0);
    cleanup(&pool, &[fx]).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn lanes_sharing_people_and_a_cancel_never_deadlock() {
    let pool = test_pool().await;
    let state = state_of(&pool);
    let app = test_router(pool.clone());
    let fx = fixture(&pool, "Owner").await;
    let mock = Arc::new(MockJira::new(6000).await);
    mock.set(|s| s.delay_ms = 2);
    let run = scanning_run(&pool, fx.workspace_id, 6000).await;
    set_batch_size(&pool, run, 4).await;

    let mut lanes = Vec::new();
    for _ in 0..6 {
        let (state, mock) = (state.clone(), mock.clone());
        lanes.push(tokio::spawn(async move {
            let source = mock.source(JiraApi::Cloud);
            loop {
                // Every lane writes the same five people: one error would be a deadlock.
                let result = run_step(&state, run, Uuid::nil(), &source, &limits())
                    .await
                    .unwrap_or_else(|error| panic!("{error:?}"));
                if result.status != "scanning" {
                    return result.status;
                }
            }
        }));
    }
    while mock.route_count("POST /rest/api/3/issue/bulkfetch") < 12 {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    cancel(&app, &fx, run).await;
    for lane in lanes {
        assert_eq!(lane.await.unwrap(), "cancelled");
    }
    assert_eq!(claimed_rows(&pool, run).await, 0);
    assert_eq!(
        people_count(&pool, run).await,
        0,
        "cancel deleted the people last"
    );
    assert_eq!(run_status(&pool, run).await, "cancelled");
    cleanup(&pool, &[fx]).await;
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
            drive(&state, run, &mock.source(JiraApi::Cloud), "ready").await;
        }));
    }
    for instance in instances {
        instance.await.unwrap();
    }
    assert_eq!(mock.route_count(SEARCH), 4, "350 ids in pages of 100");
    assert_eq!(row_count(&pool_a, run).await, 350);
    assert_eq!(count_state(&pool_a, run).await.get("pending"), Some(&350));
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
        attempt_spacing: Duration::ZERO,
        ..StepLimits::default()
    };

    let held = mock.hold(SEARCH);
    let lane = tokio::spawn({
        let (state, mock) = (state.clone(), mock.clone());
        async move {
            run_step(
                &state,
                run,
                Uuid::nil(),
                &mock.source(JiraApi::Cloud),
                &short,
            )
            .await
        }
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
    drive(&state, run, &mock.source(JiraApi::Cloud), "ready").await;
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
        attempt_spacing: Duration::ZERO,
        ..StepLimits::default()
    };

    // Lane A reads the page at 'tok:100' and its lease runs out.
    let held_a = mock.hold(SEARCH);
    let lane_a = tokio::spawn({
        let (state, mock) = (state.clone(), mock.clone());
        async move {
            run_step(
                &state,
                run,
                Uuid::nil(),
                &mock.source(JiraApi::Cloud),
                &short,
            )
            .await
        }
    });
    held_a.arrived().await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    // Lane B takes the lease and reads the same page.
    let held_b = mock.hold(SEARCH);
    let lane_b = tokio::spawn({
        let (state, mock) = (state.clone(), mock.clone());
        async move {
            run_step(
                &state,
                run,
                Uuid::nil(),
                &mock.source(JiraApi::Cloud),
                &one_unit(),
            )
            .await
        }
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
        attempt_spacing: Duration::ZERO,
        ..StepLimits::default()
    };

    let held = mock.hold(SEARCH);
    let lane = tokio::spawn({
        let (state, mock) = (state.clone(), mock.clone());
        async move {
            run_step(
                &state,
                run,
                Uuid::nil(),
                &mock.source(JiraApi::Cloud),
                &short,
            )
            .await
        }
    });
    held.arrived().await;
    lane.abort();
    let _ = lane.await;

    // A lane without the lease is told to come back, and sends no request.
    let waiting = run_step(
        &state,
        run,
        Uuid::nil(),
        &mock.source(JiraApi::Cloud),
        &limits(),
    )
    .await
    .unwrap();
    assert_eq!((waiting.units, waiting.wait_reason), (0, Some("busy")));
    assert_eq!(mock.route_count(SEARCH), 1);

    tokio::time::sleep(Duration::from_millis(700)).await;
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
    let outcome = run_step(&state, run, Uuid::nil(), &source, &limits()).await;
    assert!(
        matches!(outcome, Err(AppError::SourceUnavailable)),
        "{outcome:?}"
    );
    assert!(!leased(&pool, run).await, "failed");
    mock.set(|s| {
        s.outage = false;
        s.unauthorized_after = Some(0);
    });
    let outcome = run_step(&state, run, Uuid::nil(), &source, &limits()).await;
    assert!(
        matches!(outcome, Err(AppError::SourceCredentials)),
        "{outcome:?}"
    );
    assert!(!leased(&pool, run).await, "credentials");
    mock.set(|s| {
        s.unauthorized_after = None;
        s.rate_limit_every = Some((1, 5));
    });
    let result = run_step(&state, run, Uuid::nil(), &source, &limits())
        .await
        .unwrap();
    assert_eq!(result.wait_reason, Some("rate_limited"));
    assert!(!leased(&pool, run).await, "rate limited");
    // A step that does one page leaves no lease either (Jira is slow enough
    // for its work window to be over after one unit); the next lane lists at once.
    mock.set(|s| {
        s.rate_limit_every = None;
        s.delay_ms = 700;
    });
    run_step(&state, run, Uuid::nil(), &source, &one_unit())
        .await
        .unwrap();
    assert_eq!(row_count(&pool, run).await, 100);
    assert!(!leased(&pool, run).await, "saved");
    // A refused page token is cleared, and the lease goes with it.
    mock.set(|s| s.expire_page_tokens = true);
    run_step(&state, run, Uuid::nil(), &source, &one_unit())
        .await
        .unwrap();
    assert_eq!(cursor_of(&pool, run).await, None);
    assert!(!leased(&pool, run).await, "expired token");
    cleanup(&pool, &[fx]).await;
}

// ---- time ---------------------------------------------------------------------

#[tokio::test]
async fn the_last_batch_that_ends_after_the_work_limit_makes_the_run_ready() {
    let pool = test_pool().await;
    let state = state_of(&pool);
    let fx = fixture(&pool, "Owner").await;
    let mock = MockJira::new(10).await;
    mock.set(|s| s.delay_ms = 600);
    let run = scanning_run(&pool, fx.workspace_id, 10).await;
    // Jira takes longer than the work window: the one batch is the last unit.
    let result = run_step(
        &state,
        run,
        Uuid::nil(),
        &mock.source(JiraApi::Cloud),
        &one_unit(),
    )
    .await
    .unwrap();
    assert_eq!(result.units, 1);
    assert_eq!(result.status, "ready");
    assert_eq!(run_status(&pool, run).await, "ready");
    cleanup(&pool, &[fx]).await;
}

#[tokio::test]
async fn rows_without_a_source_id_do_not_keep_a_run_scanning() {
    let pool = test_pool().await;
    let state = state_of(&pool);
    let fx = fixture(&pool, "Owner").await;
    let mock = MockJira::new(10).await;
    let run = scanning_run(&pool, fx.workspace_id, 3).await;
    // A listed row that cannot be claimed: nothing in Jira to read.
    sqlx::query("INSERT INTO import_run_issues (run_id, seq) VALUES ($1, 4)")
        .bind(run)
        .execute(&pool)
        .await
        .unwrap();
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
    assert_eq!(count_state(&pool, run).await.get("pending"), Some(&3));
    cleanup(&pool, &[fx]).await;
}

/// A pool with one connection, and a step that is short of time.
async fn starved_state() -> (PgPool, AppState) {
    let url = std::env::var("DATABASE_URL").unwrap();
    let pool = PgPoolOptions::new()
        .max_connections(1)
        .acquire_timeout(Duration::from_secs(4))
        .connect(&url)
        .await
        .unwrap();
    let state = AppState::new(pool.clone(), test_config());
    (pool, state)
}

fn short_total() -> StepLimits {
    StepLimits {
        work: Duration::from_millis(100),
        total: Duration::from_millis(1500),
        claim: Duration::from_secs(60),
        attempt_spacing: Duration::ZERO,
        ..StepLimits::default()
    }
}

#[tokio::test]
async fn the_first_read_of_the_run_obeys_the_steps_total_deadline() {
    let pool = test_pool().await;
    let (starved, state) = starved_state().await;
    let fx = fixture(&pool, "Owner").await;
    let mock = MockJira::new(10).await;
    let run = scanning_run(&pool, fx.workspace_id, 10).await;

    // The only connection is busy for longer than the step may last.
    let busy = starved.acquire().await.unwrap();
    let started = Instant::now();
    let outcome = run_step(
        &state,
        run,
        Uuid::nil(),
        &mock.source(JiraApi::Cloud),
        &short_total(),
    )
    .await;
    let took = started.elapsed();
    assert!(outcome.is_err(), "{outcome:?}");
    assert!(took < Duration::from_millis(2500), "took {took:?}");
    drop(busy);
    assert_eq!(mock.total_requests(), 0);
    cleanup(&pool, &[fx]).await;
}

#[tokio::test]
async fn the_last_read_of_the_run_obeys_the_steps_total_deadline() {
    let pool = test_pool().await;
    let (starved, state) = starved_state().await;
    let fx = fixture(&pool, "Owner").await;
    let mock = Arc::new(MockJira::new(10).await);
    let run = scanning_run(&pool, fx.workspace_id, 10).await;
    set_batch_size(&pool, run, 5).await;
    let limits = StepLimits {
        work: Duration::from_secs(1),
        total: Duration::from_millis(1500),
        claim: Duration::from_secs(60),
        attempt_spacing: Duration::ZERO,
        ..StepLimits::default()
    };

    let (first, second) = (
        mock.hold("POST /rest/api/3/issue/bulkfetch"),
        mock.hold("POST /rest/api/3/issue/bulkfetch"),
    );
    let started = Instant::now();
    let lane = tokio::spawn({
        let mock = mock.clone();
        async move {
            run_step(
                &state,
                run,
                Uuid::nil(),
                &mock.source(JiraApi::Cloud),
                &limits,
            )
            .await
        }
    });
    first.arrived().await;
    first.release();
    // The second unit is in flight: the first one made the step a success.
    second.arrived().await;
    // Jira answers, but the connection is taken: the write cannot happen, the
    // unit is cut off at the deadline, and so is the read of the final status.
    let busy = starved.acquire().await.unwrap();
    second.release();
    let outcome = lane.await.unwrap();
    let took = started.elapsed();
    let result = outcome.unwrap();
    assert_eq!(result.units, 1);
    assert!(took < Duration::from_millis(2500), "took {took:?}");
    drop(busy);
    cleanup(&pool, &[fx]).await;
}

// ---- an issue read that cannot be told from an outage ---------------------------------

/// The limits of a real step: an issue is charged once a minute when only the project call
/// proves that Jira is up.
fn spaced() -> StepLimits {
    StepLimits {
        attempt_spacing: Duration::from_secs(60),
        ..limits()
    }
}

async fn attempted_at_is_set(pool: &PgPool, run: Uuid, n: u64) -> bool {
    sqlx::query_scalar(
        "SELECT attempted_at IS NOT NULL FROM import_run_issues
         WHERE run_id = $1 AND source_issue_id = $2",
    )
    .bind(run)
    .bind(issue_id(n))
    .fetch_one(pool)
    .await
    .unwrap()
}

/// A run of one issue that is listed in the first step. Reading the issue always fails, while
/// the project call works. Many quick steps follow: each one that scans answers unavailable,
/// the issue is charged once and fails nowhere, and after recovery it is scanned.
async fn only_issue_with_failing_reads(api: JiraApi) {
    let pool = test_pool().await;
    let state = state_of(&pool);
    let fx = fixture(&pool, "Owner").await;
    let mock = MockJira::new(1).await;
    match api {
        JiraApi::Cloud => mock.set(|s| s.fetch_outage = true),
        JiraApi::Server => mock.set(|s| {
            s.cloud = false;
            s.id_search_400 = true;
        }),
    }
    let run = add_run(&pool, fx.workspace_id, "listing").await;
    let source = mock.source(api);

    for step in 1..=8 {
        let outcome = run_step(&state, run, Uuid::nil(), &source, &spaced()).await;
        assert!(
            matches!(outcome, Err(AppError::SourceUnavailable)),
            "step {step}: {outcome:?}"
        );
    }
    assert_eq!(
        row_of(&pool, run, 1).await,
        ("listed".into(), 1, true, false),
        "only the first read was charged"
    );
    assert!(attempted_at_is_set(&pool, run, 1).await);
    assert_eq!(count_state(&pool, run).await.get("failed"), None);
    assert_eq!(run_status(&pool, run).await, "scanning");

    mock.set(|s| {
        s.fetch_outage = false;
        s.id_search_400 = false;
    });
    drive(&state, run, &source, "ready").await;
    assert_eq!(
        row_of(&pool, run, 1).await,
        ("pending".into(), 0, false, false)
    );
    assert!(!attempted_at_is_set(&pool, run, 1).await);
    assert_every_issue_has_one_outcome(&pool, run, 1).await;
    cleanup(&pool, &[fx]).await;
}

#[tokio::test]
async fn a_bulk_fetch_that_always_fails_does_not_use_up_the_only_issue_in_quick_steps() {
    only_issue_with_failing_reads(JiraApi::Cloud).await;
}

#[tokio::test]
async fn a_server_search_that_answers_400_does_not_use_up_the_only_issue_in_quick_steps() {
    only_issue_with_failing_reads(JiraApi::Server).await;
}

#[tokio::test]
async fn the_issue_is_charged_again_when_the_spacing_has_passed_and_then_fails_with_its_reason() {
    let pool = test_pool().await;
    let state = state_of(&pool);
    let fx = fixture(&pool, "Owner").await;
    let mock = MockJira::new(1).await;
    mock.set(|s| s.fetch_outage = true);
    let run = scanning_run(&pool, fx.workspace_id, 1).await;
    let source = mock.source(JiraApi::Cloud);

    for charged in 1..=2 {
        sqlx::query(
            "UPDATE import_run_issues SET attempted_at = now() - interval '2 minutes'
             WHERE run_id = $1",
        )
        .bind(run)
        .execute(&pool)
        .await
        .unwrap();
        let outcome = run_step(&state, run, Uuid::nil(), &source, &spaced()).await;
        assert!(
            matches!(outcome, Err(AppError::SourceUnavailable)),
            "{outcome:?}"
        );
        assert_eq!(attempts_in_total(&pool, run).await, charged);
    }
    sqlx::query(
        "UPDATE import_run_issues SET attempted_at = now() - interval '2 minutes'
         WHERE run_id = $1",
    )
    .bind(run)
    .execute(&pool)
    .await
    .unwrap();
    let result = run_step(&state, run, Uuid::nil(), &source, &spaced())
        .await
        .unwrap();
    assert_eq!(result.status, "ready");
    let (row_state, attempts, reason): (String, i16, Option<String>) =
        sqlx::query_as("SELECT state, attempts, reason FROM import_run_issues WHERE run_id = $1")
            .bind(run)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!((row_state.as_str(), attempts), ("failed", 3));
    assert!(reason.is_some_and(|text| !text.is_empty() && !text.contains("LEAK")));
    assert_every_issue_has_one_outcome(&pool, run, 1).await;
    cleanup(&pool, &[fx]).await;
}

#[tokio::test]
async fn a_read_that_fails_after_the_run_was_cancelled_or_taken_over_sends_no_more_requests() {
    let pool = test_pool().await;
    let state = state_of(&pool);
    let app = test_router(pool.clone());
    let fx = fixture(&pool, "Owner").await;
    for (with_reference, cancelled) in [(false, true), (true, true), (false, false), (true, false)]
    {
        let mock = Arc::new(MockJira::new(10).await);
        mock.set(|s| s.fail_ids = [1].into_iter().collect());
        // Row 2 is issue 1, which fails; row 1 (issue 2) is the scanned reference, if any.
        let run = scanning_run(&pool, fx.workspace_id, 2).await;
        if with_reference {
            mark_scanned(&pool, run, 1).await;
        } else {
            sqlx::query("DELETE FROM import_run_issues WHERE run_id = $1 AND seq = 1")
                .bind(run)
                .execute(&pool)
                .await
                .unwrap();
        }
        let held = mock.hold("POST /rest/api/3/issue/bulkfetch");
        let lane = tokio::spawn({
            let (state, mock) = (state.clone(), mock.clone());
            async move {
                run_step(
                    &state,
                    run,
                    Uuid::nil(),
                    &mock.source(JiraApi::Cloud),
                    &limits(),
                )
                .await
            }
        });
        held.arrived().await;
        if cancelled {
            cancel(&app, &fx, run).await;
        } else {
            sqlx::query(
                "UPDATE import_run_issues SET claim = $2 WHERE run_id = $1 AND claim IS NOT NULL",
            )
            .bind(run)
            .bind(Uuid::new_v4())
            .execute(&pool)
            .await
            .unwrap();
        }
        let before = mock.total_requests();
        held.release();
        let _ = lane.await.unwrap();
        assert_eq!(
            mock.total_requests(),
            before,
            "reference {with_reference}, cancelled {cancelled}: {:?}",
            mock.routes()
        );
        assert_eq!(attempts_in_total(&pool, run).await, 0);
    }
    cleanup(&pool, &[fx]).await;
}

#[tokio::test]
async fn a_refused_login_that_arrives_after_a_cancel_ends_the_step_with_the_status_of_the_run() {
    let pool = test_pool().await;
    let state = state_of(&pool);
    let app = test_router(pool.clone());
    let fx = fixture(&pool, "Owner").await;
    // What is held when the run is cancelled: the read of the batch itself, or the read of the
    // issue that the probe after a failed read uses as its reference.
    for probe in [false, true] {
        let mock = Arc::new(MockJira::new(10).await);
        mock.set(|s| s.fail_ids = [1].into_iter().collect());
        let run = scanning_run(&pool, fx.workspace_id, 2).await;
        mark_scanned(&pool, run, 1).await;
        set_batch_size(&pool, run, 1).await;
        let reference = issue_id(2);
        let held = if probe {
            // The read of issue 1 fails; the probe reads issue 2, which is held.
            mock.hold_when("POST /rest/api/3/issue/bulkfetch", move |body| {
                body.contains(&reference)
            })
        } else {
            mock.hold("POST /rest/api/3/issue/bulkfetch")
        };
        let lane = tokio::spawn({
            let (state, mock) = (state.clone(), mock.clone());
            async move {
                run_step(
                    &state,
                    run,
                    Uuid::nil(),
                    &mock.source(JiraApi::Cloud),
                    &limits(),
                )
                .await
            }
        });
        held.arrived().await;
        cancel(&app, &fx, run).await;
        // The login is refused from now on: the answer of the held request.
        mock.set(|s| s.unauthorized_after = Some(0));
        held.release();
        let result = lane.await.unwrap();
        assert!(
            matches!(&result, Ok(done) if done.status == "cancelled"),
            "probe {probe}: {result:?}"
        );
        assert_eq!(attempts_in_total(&pool, run).await, 0);
    }
    cleanup(&pool, &[fx]).await;
}

// ---- a reference that cannot be read itself ---------------------------------------------------

#[tokio::test]
async fn a_reference_that_cannot_be_read_does_not_keep_another_broken_issue_open() {
    let pool = test_pool().await;
    let state = state_of(&pool);
    let fx = fixture(&pool, "Owner").await;
    // The run is at its beginning: nearly all of it still waits for the scan.
    let mock = MockJira::new(400).await;
    // Issues 400 and 399 were scanned; since then 400 cannot be read any more, and neither can 398,
    // which is the next one.
    mock.set(|s| s.fail_ids = [398, 400].into_iter().collect());
    let run = scanning_run(&pool, fx.workspace_id, 400).await;
    mark_scanned(&pool, run, 2).await;
    set_batch_size(&pool, run, 1).await;
    let source = mock.source(JiraApi::Cloud);
    // Every other probe or so reads issue 399, so a few steps are enough for the first charge.
    for _ in 0..20 {
        let _ = run_step(&state, run, Uuid::nil(), &source, &limits()).await;
        if attempts_in_total(&pool, run).await > 0 {
            break;
        }
    }
    assert_ne!(count_state(&pool, run).await.get("listed"), Some(&398));
    for _ in 0..100 {
        match run_step(&state, run, Uuid::nil(), &source, &limits()).await {
            Ok(result) if result.status == "ready" => break,
            Ok(_) | Err(AppError::SourceUnavailable) => {}
            Err(other) => panic!("{other:?}"),
        }
    }
    assert_eq!(
        row_of(&pool, run, 398).await,
        ("failed".into(), 3, true, false),
        "issue 399 shows that Jira works, whatever issue 400 does"
    );
    assert_eq!(run_status(&pool, run).await, "ready");
    cleanup(&pool, &[fx]).await;
}

#[tokio::test]
async fn a_person_whose_account_id_is_too_long_fails_only_the_issue_that_names_it() {
    let pool = test_pool().await;
    let state = state_of(&pool);
    let fx = fixture(&pool, "Owner").await;
    let mock = MockJira::new(4).await;
    // Text that does not compress: the database cannot put 4,000 bytes of it in an index.
    let mut seed = 7u64;
    let long: String = std::iter::repeat_with(|| {
        seed = seed
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        char::from(b'!' + (seed >> 33) as u8 % 94)
    })
    .take(4160)
    .collect();
    let fits = "a".repeat(255);
    mock.set(|s| {
        s.reporters.insert(1, "b".repeat(256));
        s.reporters.insert(2, long.clone());
        s.reporters.insert(3, fits.clone());
    });
    let run = scanning_run(&pool, fx.workspace_id, 4).await;
    drive(&state, run, &mock.source(JiraApi::Cloud), "ready").await;
    let rows: Vec<(String, String, Option<String>)> = sqlx::query_as(
        "SELECT source_issue_id, state, reason FROM import_run_issues
         WHERE run_id = $1 ORDER BY source_issue_id",
    )
    .bind(run)
    .fetch_all(&pool)
    .await
    .unwrap();
    let reason = "Jira gave a person of this issue an account id that is too long for Kanbrix";
    assert_eq!(
        rows,
        [
            (issue_id(1), "failed".into(), Some(reason.into())),
            (issue_id(2), "failed".into(), Some(reason.into())),
            (issue_id(3), "pending".into(), None),
            (issue_id(4), "pending".into(), None),
        ]
    );
    let people = people_ids(&pool, run).await;
    assert!(people.contains(&fits), "{people:?}");
    assert!(people.iter().all(|id| id.len() <= 255), "{people:?}");
    assert_eq!(claimed_rows(&pool, run).await, 0);
    cleanup(&pool, &[fx]).await;
}
