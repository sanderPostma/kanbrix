//! Import runs: long comment threads are read by background jobs.
//!
//! Jira is a loopback mock. Where the order of two things matters, the test holds a request in
//! the mock (`MockJira::hold_uri`) or a lock in the database and waits until PostgreSQL reports
//! the other session as blocked, instead of sleeping. The few waits that are left are polls for a
//! state that a background job reaches by itself, or for a clock to pass a claim time.

use super::support::{
    mock_jira::{
        comment_id, comment_total, issue_id, Held, MockJira, Settings, EMAIL, SPRINT_FIELD, TOKEN,
    },
    wait_until_blocked_by,
};
use super::sync_runs_issues_test::{add_existing, expire_claims, pool_of, Holder, World};
use super::sync_runs_lanes_test::pool_that_repeats_subqueries;
use super::sync_runs_step_test::{claimed_rows, get_run, limits, state_of};
use axum::Router;
use chrono::{DateTime, Utc};
use kanbrix_api::common::error::AppError;
use kanbrix_api::domain::workspaces::import_runs::{run_step, store, StepLimits, StepResult};
use kanbrix_api::domain::workspaces::jira_content::{copy_comments, JiraAuth, ReadLimits, Waiter};
use kanbrix_api::domain::workspaces::jira_source::{JiraApi, JiraSource};
use serde_json::Value;
use sqlx::PgPool;
use std::collections::BTreeSet;
use std::future::Future;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::task::{JoinHandle, JoinSet};
use uuid::Uuid;

const COMMENTS: &str = "GET /rest/api/3/issue/{key}/comment";

const NO_LONGER: &str = "No longer in Jira, or not visible to this account";
const REMOVED: &str = "The issue was removed or archived in Kanbrix after it was imported";
const UNDELIVERED: &str = "Jira could not deliver all comments of this issue";

// ---- helpers ---------------------------------------------------------------

/// Holds the first request for the page of the thread of issue `n` that starts at `start_at`.
fn hold_page(mock: &MockJira, n: u64, start_at: u64) -> Held {
    let marker = format!("/issue/{}/comment?startAt={start_at}&", issue_id(n));
    mock.hold_uri(COMMENTS, move |_, uri| uri.contains(&marker))
}

/// The `startAt` of every request for the thread of issue `n`, in order.
fn thread_requests(mock: &MockJira, n: u64) -> Vec<u64> {
    let marker = format!("/issue/{}/comment", issue_id(n));
    mock.requests()
        .iter()
        .filter(|seen| seen.route == COMMENTS && seen.path.ends_with(&marker))
        .map(|seen| {
            seen.query
                .split('&')
                .find_map(|part| part.strip_prefix("startAt="))
                .and_then(|value| value.parse().ok())
                .unwrap()
        })
        .collect()
}

/// Waits that do not wait, and a log of what was asked for.
fn recorded_waits() -> (Waiter, Arc<Mutex<Vec<Duration>>>) {
    let log = Arc::new(Mutex::new(Vec::new()));
    let seen = log.clone();
    let waiter = Waiter::new(move |duration| {
        seen.lock().unwrap().push(duration);
        async {}
    });
    (waiter, log)
}

/// The usual limits, with waits for Jira that do not sleep.
pub(super) fn quick() -> StepLimits {
    let mut quick = limits();
    quick.thread_read.wait = Waiter::new(|_| async {});
    quick
}

/// No thread is started: the places for jobs are none.
pub(super) fn without_threads() -> StepLimits {
    StepLimits {
        jobs_per_run: 0,
        ..quick()
    }
}

pub(super) fn spawn_step(
    world: &World,
    limits: StepLimits,
) -> JoinHandle<Result<StepResult, AppError>> {
    let (state, source, user, run) = (
        world.state.clone(),
        world.source(),
        world.fx.user_id,
        world.run,
    );
    tokio::spawn(async move { run_step(&state, run, user, &source, &limits).await })
}

pub(super) async fn step_with(world: &World, limits: &StepLimits) -> Result<StepResult, AppError> {
    run_step(
        &world.state,
        world.run,
        world.fx.user_id,
        &world.source(),
        limits,
    )
    .await
}

/// Steps until the issues and the sprints are done and no thread has been touched.
pub(super) async fn after_the_issues(world: &World) {
    let none = without_threads();
    for _ in 0..200 {
        step_with(world, &none).await.unwrap();
        let open: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM import_run_issues WHERE run_id = $1 AND state = 'pending'",
        )
        .bind(world.run)
        .fetch_one(&world.pool)
        .await
        .unwrap();
        let sprints: String =
            sqlx::query_scalar("SELECT sprints_state FROM import_runs WHERE id = $1")
                .bind(world.run)
                .fetch_one(&world.pool)
                .await
                .unwrap();
        if open == 0 && sprints != "pending" {
            return;
        }
    }
    panic!("the issues were never imported");
}

/// Steps with these limits until one has nothing left to do, whatever it answers.
pub(super) async fn settle_with(world: &World, limits: &StepLimits) -> StepResult {
    for _ in 0..400 {
        match step_with(world, limits).await {
            Ok(result) if result.units == 0 && result.wait_seconds == 0 => return result,
            Ok(result) if result.wait_seconds > 0 => {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            Ok(_) => {}
            Err(AppError::SourceUnavailable) => {}
            Err(other) => panic!("{other:?}"),
        }
    }
    panic!("the run never settled");
}

/// Polls until the condition holds (a background job gets there by itself, so there is no event
/// to wait for). Fails after two minutes.
pub(super) async fn poll<F, Fut>(what: &str, mut condition: F)
where
    F: FnMut() -> Fut,
    Fut: Future<Output = bool>,
{
    for _ in 0..12000 {
        if condition().await {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("{what} never happened");
}

#[derive(Debug)]
struct ThreadRow {
    state: String,
    error: Option<String>,
    attempts: i16,
    claimed: bool,
    restricted: i32,
    issue_state: String,
    issue_id: Option<Uuid>,
}

async fn thread(world: &World, n: u64) -> ThreadRow {
    let (state, error, attempts, claim, restricted, issue_state, issue_id): (
        String,
        Option<String>,
        i16,
        Option<Uuid>,
        i32,
        String,
        Option<Uuid>,
    ) = sqlx::query_as(
        "SELECT comments_state, comments_error, attempts, claim, restricted_comments, state,
                issue_id
         FROM import_run_issues WHERE run_id = $1 AND source_issue_id = $2",
    )
    .bind(world.run)
    .bind(issue_id(n))
    .fetch_one(&world.pool)
    .await
    .unwrap();
    ThreadRow {
        state,
        error,
        attempts,
        claimed: claim.is_some(),
        restricted,
        issue_state,
        issue_id,
    }
}

/// The Jira ids of the comments stored on the issue that row `n` became.
async fn stored(world: &World, n: u64) -> BTreeSet<String> {
    let issue = thread(world, n).await.issue_id.expect("the issue exists");
    stored_on(&world.pool, issue).await
}

async fn stored_on(pool: &PgPool, issue: Uuid) -> BTreeSet<String> {
    sqlx::query_scalar(
        "SELECT external_id FROM comments WHERE issue_id = $1 AND external_id IS NOT NULL",
    )
    .bind(issue)
    .fetch_all(pool)
    .await
    .unwrap()
    .into_iter()
    .collect()
}

async fn add_comment(pool: &PgPool, issue: Uuid, author: Uuid, external_id: &str, body: &str) {
    sqlx::query(
        "INSERT INTO comments (issue_id, author_id, body, external_id, created_at)
         VALUES ($1, $2, $3, $4, '2020-01-01T00:00:00Z')",
    )
    .bind(issue)
    .bind(author)
    .bind(body)
    .bind(external_id)
    .execute(pool)
    .await
    .unwrap();
}

fn threads_of(totals: &[(u64, u64)]) -> impl FnOnce(&MockJira) + '_ {
    move |mock| {
        mock.set(|s| {
            for (n, total) in totals {
                s.comment_totals.insert(*n, *total);
            }
        })
    }
}

pub(super) async fn run_json(world: &World) -> Value {
    let app: Router = super::support::test_router(world.pool.clone());
    get_run(&app, &world.fx, world.run).await
}

// ---- reading whole threads -------------------------------------------------------------------

#[tokio::test]
async fn threads_of_20_or_more_are_read_in_full() {
    let world = World::started(25, false).await;
    let result = world.settle().await;
    assert_eq!(result.status, "finished");
    let rows = world.rows().await;
    for n in [20u64, 21] {
        assert_eq!(rows[&n].comments_state, "done", "issue {n}");
        assert_eq!(stored(&world, n).await.len() as u64, comment_total(n));
        // One page each, asked for by Jira's numeric id.
        assert_eq!(thread_requests(&world.mock, n), [0]);
    }
    // The other threads came with their issues: no request.
    assert_eq!(world.mock.route_count(COMMENTS), 2);
    assert!(rows.values().all(|row| row.comments_state != "pending"));
    world.finish().await;
}

#[tokio::test]
async fn a_slow_thread_finishes_after_the_step_returns() {
    let world = World::started(21, false).await;
    // The thread of issue 21 is the first one: its first page is held.
    let held = hold_page(&world.mock, 21, 0);
    let short = StepLimits {
        total: Duration::from_secs(3),
        ..quick()
    };
    let result = step_with(&world, &short).await.unwrap();
    // The step waited until its own deadline and answered busy, while the job goes on.
    assert_eq!(result.wait_reason, Some("busy"));
    assert_eq!(result.wait_seconds, 1, "a short wait");
    assert_eq!(result.status, "importing");
    let row = thread(&world, 21).await;
    assert_eq!(row.state, "pending");
    assert!(row.claimed, "the job holds its row");
    assert!(stored(&world, 21).await.is_empty());

    held.release();
    // The next step finds it done (and every step may answer busy until then).
    let mut last = None;
    for _ in 0..400 {
        let result = world.step().await.unwrap();
        if result.status == "finished" {
            last = Some(result);
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(last.is_some(), "the run never finished");
    assert_eq!(thread(&world, 21).await.state, "done");
    assert_eq!(thread(&world, 20).await.state, "done");
    assert_eq!(stored(&world, 21).await.len(), 21);
    assert_eq!(
        thread_requests(&world.mock, 21),
        [0],
        "the thread was read once, by the job the first step started"
    );
    world.finish().await;
}

#[tokio::test]
async fn a_run_finishes_when_the_last_job_ends_after_its_step_returned() {
    let world = World::started(21, false).await;
    // Both threads are held, so the step that starts them gives up on the first.
    let (first, second) = (hold_page(&world.mock, 21, 0), hold_page(&world.mock, 20, 0));
    let short = StepLimits {
        total: Duration::from_secs(3),
        ..quick()
    };
    let result = step_with(&world, &short).await.unwrap();
    assert_eq!(result.wait_reason, Some("busy"));
    // Another lane starts the second job; its step gives up as well.
    let again = step_with(&world, &short).await.unwrap();
    assert_eq!(again.wait_reason, Some("busy"));
    assert_eq!(claimed_rows(&world.pool, world.run).await, 2);
    first.release();
    second.release();
    // No step is asked for again: the jobs settle the threads and close the run.
    poll("the run to finish", || async {
        world.run_status().await == "finished"
    })
    .await;
    assert_eq!(thread(&world, 21).await.state, "done");
    assert_eq!(thread(&world, 20).await.state, "done");
    assert_eq!(claimed_rows(&world.pool, world.run).await, 0);
    world.finish().await;
}

#[tokio::test]
async fn restricted_comment_in_a_long_thread_is_removed() {
    // Issue 26 has 120 comments; the even ones are restricted in Jira.
    let world = World::ready_with(30, threads_of(&[(26, 120)])).await;
    let existing = world.existing(26, Some("KEY-26"), "Backlog").await;
    let user = world.fx.user_id;
    // An earlier copy: a comment that is restricted now, one that was edited since, and one that
    // Jira no longer has.
    add_comment(
        &world.pool,
        existing,
        user,
        &comment_id(26, 2),
        "old public text",
    )
    .await;
    add_comment(&world.pool, existing, user, &comment_id(26, 3), "old text").await;
    add_comment(&world.pool, existing, user, "gone-from-jira", "gone").await;
    world.start(false).await;
    // The thread of issue 26 comes first. What the files phase needs from its comments is kept
    // while the run is open: the page of the next thread is held to look at it.
    let held = hold_page(&world.mock, 21, 0);
    let lane = spawn_step(&world, quick());
    held.arrived().await;
    let files: Option<Value> = sqlx::query_scalar(
        "SELECT comment_files FROM import_run_issues WHERE run_id = $1 AND source_issue_id = $2",
    )
    .bind(world.run)
    .bind(issue_id(26))
    .fetch_one(&world.pool)
    .await
    .unwrap();
    assert!(files.is_some());
    held.release();
    lane.await.unwrap().unwrap();
    world.settle().await;

    let row = thread(&world, 26).await;
    assert_eq!(row.state, "done");
    assert_eq!(row.issue_state, "updated");
    assert_eq!(row.restricted, 60);
    let ids = stored_on(&world.pool, existing).await;
    assert_eq!(ids.len(), 60, "the odd comments");
    assert!(
        !ids.contains(&comment_id(26, 2)),
        "the restricted copy is gone"
    );
    assert!(!ids.contains("gone-from-jira"));
    let edited: String =
        sqlx::query_scalar("SELECT body FROM comments WHERE issue_id = $1 AND external_id = $2")
            .bind(existing)
            .bind(comment_id(26, 3))
            .fetch_one(&world.pool)
            .await
            .unwrap();
    assert!(edited.contains("Comment 3 of KEY-26"), "{edited}");
    world.finish().await;
}

#[tokio::test]
async fn a_thread_over_the_cap_is_reported() {
    let world = World::ready_with(30, threads_of(&[(22, 120)])).await;
    world.start(false).await;
    let mut capped = quick();
    capped.thread_read.max_comments = 50;
    let result = settle_with(&world, &capped).await;
    assert_eq!(
        result.status, "finished",
        "a failed thread does not keep the run open"
    );
    let row = thread(&world, 22).await;
    assert_eq!(row.state, "failed");
    let error = row.error.unwrap();
    assert!(error.contains("more than 50 comments"), "{error}");
    assert!(
        error.contains("none of its comments were copied"),
        "{error}"
    );
    assert_eq!(row.attempts, 0, "nothing is charged");
    assert_eq!(row.issue_state, "created", "the issue is as it was");
    assert!(stored(&world, 22).await.is_empty());
    assert_eq!(thread_requests(&world.mock, 22), [0], "not asked again");
    let json = run_json(&world).await;
    assert_eq!(json["comments"]["failed_issues"], 1);
    assert_eq!(json["comments"]["pending_issues"], 0);
    world.finish().await;
}

#[tokio::test]
async fn too_much_text_or_a_comment_too_large_fails_the_thread_at_once() {
    for (what, expected) in [
        ("text", "more text than Kanbrix copies"),
        ("page", "larger than Kanbrix reads in one response"),
    ] {
        let world = World::ready_with(30, threads_of(&[(22, 120)])).await;
        world.start(false).await;
        // Old copies of the thread are there, and stay.
        after_the_issues(&world).await;
        let issue = thread(&world, 22).await.issue_id.unwrap();
        add_comment(
            &world.pool,
            issue,
            world.fx.user_id,
            &comment_id(22, 1),
            "earlier copy",
        )
        .await;
        let mut small = quick();
        match what {
            "text" => small.thread_read.text_bytes = 2000,
            _ => small.thread_read.page_bytes = 300,
        }
        settle_with(&world, &small).await;
        let row = thread(&world, 22).await;
        assert_eq!(row.state, "failed", "{what}");
        let error = row.error.unwrap();
        assert!(error.contains(expected), "{what}: {error}");
        assert_eq!(row.attempts, 0, "{what}");
        assert_eq!(
            stored_on(&world.pool, issue).await,
            BTreeSet::from([comment_id(22, 1)]),
            "{what}: the earlier copy is as it was"
        );
        assert_eq!(world.run_status().await, "finished");
        world.finish().await;
    }
}

#[tokio::test]
async fn every_comment_of_a_thread_is_stored_or_counted_as_restricted() {
    // Threads of 19 (that came with the issue), 20, 100, 101 and 1,000 comments, and one with
    // restricted comments.
    let totals = [(3, 19), (4, 20), (5, 100), (6, 101), (7, 1000), (26, 101)];
    let world = World::ready_with(30, threads_of(&totals)).await;
    world.start(false).await;
    let result = world.settle().await;
    assert_eq!(result.status, "finished");
    for (n, total) in totals {
        let row = thread(&world, n).await;
        assert_eq!(row.state, "done", "issue {n}");
        let kept = stored(&world, n).await.len() as u64;
        let restricted = row.restricted as u64;
        // Nothing in the mock is empty, so imported + updated + restricted + empty is this.
        assert_eq!(kept + restricted, total, "issue {n}");
        if n == 26 {
            assert_eq!(restricted, 50);
        } else {
            assert_eq!(restricted, 0, "issue {n}");
        }
    }
    // 1,000 comments are ten pages, each asked for once and in order.
    assert_eq!(
        thread_requests(&world.mock, 7),
        (0..10).map(|page| page * 100).collect::<Vec<u64>>()
    );
    world.finish().await;
}

#[tokio::test]
async fn a_thread_gives_the_result_of_copy_comments_first_copy_and_recopy() {
    let totals = [(26, 120), (27, 105)];
    let source = "jira:http://mock.example.test:10000";

    // The run.
    let run_world = World::ready_with(30, threads_of(&totals)).await;
    let existing = run_world.existing(26, Some("KEY-26"), "Backlog").await;
    seed_old_copies(&run_world.pool, existing, run_world.fx.user_id).await;
    run_world.start(false).await;
    run_world.settle().await;
    let from_run = (
        comment_table(&run_world.pool, existing, run_world.fx.user_id).await,
        comment_table(
            &run_world.pool,
            thread(&run_world, 27).await.issue_id.unwrap(),
            run_world.fx.user_id,
        )
        .await,
    );

    // The same threads through the endpoint that copies one issue.
    let single = World::bare(30, threads_of(&totals)).await;
    let old = add_existing(
        &single.pool,
        &single.fx,
        single.dest.id,
        26,
        Some("KEY-26"),
        Some(source),
        "Backlog",
    )
    .await;
    let fresh = add_existing(
        &single.pool,
        &single.fx,
        single.dest.id,
        27,
        Some("KEY-27"),
        Some(source),
        "Backlog",
    )
    .await;
    seed_old_copies(&single.pool, old, single.fx.user_id).await;
    for (issue, key) in [(old, "KEY-26"), (fresh, "KEY-27")] {
        copy_comments(
            &single.pool,
            single.fx.workspace_id,
            single.fx.user_id,
            issue,
            key,
            &reqwest::Client::new(),
            single.mock.base(),
            &JiraAuth {
                email: Some(EMAIL),
                token: TOKEN,
            },
            &ReadLimits::default(),
        )
        .await
        .unwrap();
    }
    let from_single = (
        comment_table(&single.pool, old, single.fx.user_id).await,
        comment_table(&single.pool, fresh, single.fx.user_id).await,
    );
    assert_eq!(from_run.0.len(), 60, "the odd comments of the first thread");
    assert_eq!(
        from_run.1.len(),
        105,
        "no comment of the second is restricted"
    );
    assert_eq!(from_run, from_single);
    run_world.finish().await;
    single.finish().await;
}

/// Copies of an earlier import: one that was edited, one that is restricted now, one that Jira
/// no longer has.
async fn seed_old_copies(pool: &PgPool, issue: Uuid, user: Uuid) {
    add_comment(pool, issue, user, &comment_id(26, 1), "old text of one").await;
    add_comment(pool, issue, user, &comment_id(26, 2), "was public before").await;
    add_comment(pool, issue, user, "deleted-in-jira", "gone").await;
}

type CommentTable = Vec<(String, String, DateTime<Utc>, DateTime<Utc>, bool)>;

async fn comment_table(pool: &PgPool, issue: Uuid, importer: Uuid) -> CommentTable {
    sqlx::query_as(
        "SELECT external_id, body, created_at, updated_at, author_id = $2
         FROM comments WHERE issue_id = $1 AND external_id IS NOT NULL ORDER BY external_id",
    )
    .bind(issue)
    .bind(importer)
    .fetch_all(pool)
    .await
    .unwrap()
}

#[tokio::test]
async fn a_thread_whose_embedded_write_failed_is_read_again() {
    // The second comment of issue 3 holds a character that no text column stores, so the thread
    // that came with the issue is not written and stays pending.
    let world = World::ready_with(8, |mock| {
        mock.set(|s| {
            s.comment_texts.insert((3, 2), "bad\u{0}text".into());
        })
    })
    .await;
    world.start(false).await;
    let held = hold_page(&world.mock, 3, 0);
    let lane = spawn_step(&world, quick());
    held.arrived().await;
    let row = thread(&world, 3).await;
    assert_eq!(row.state, "pending");
    assert!(stored(&world, 3).await.is_empty());
    // Jira's text is fixed before the thread is read.
    world.mock.set(|s| {
        s.comment_texts.remove(&(3, 2));
    });
    held.release();
    lane.await.unwrap().unwrap();
    world.settle().await;
    let row = thread(&world, 3).await;
    assert_eq!(row.state, "done");
    assert_eq!(stored(&world, 3).await.len(), 3);
    assert_eq!(thread_requests(&world.mock, 3), [0]);
    world.finish().await;
}

#[tokio::test]
async fn the_threads_wait_for_the_sprints() {
    let world = World::ready_with(21, |mock| {
        mock.set(|s| s.sprint_field = Some(SPRINT_FIELD.to_string()))
    })
    .await;
    world.start(false).await;
    let state: String = sqlx::query_scalar("SELECT sprints_state FROM import_runs WHERE id = $1")
        .bind(world.run)
        .fetch_one(&world.pool)
        .await
        .unwrap();
    assert_eq!(state, "pending", "there are sprints to do");
    let held = world.mock.hold(COMMENTS);
    let lane = spawn_step(&world, quick());
    held.arrived().await;
    let state: String = sqlx::query_scalar("SELECT sprints_state FROM import_runs WHERE id = $1")
        .bind(world.run)
        .fetch_one(&world.pool)
        .await
        .unwrap();
    assert_ne!(
        state, "pending",
        "the first thread is read after the sprints"
    );
    held.release();
    lane.await.unwrap().unwrap();
    assert_eq!(world.settle().await.status, "finished");
    world.finish().await;
}

// ---- jobs: claims, renewal, crashes, cancel --------------------------------------------------

#[tokio::test]
async fn claim_renewal_keeps_a_slow_job_alive_past_the_claim_time() {
    // Only issue 21 has a thread to read.
    let world = World::ready_with(21, threads_of(&[(20, 3)])).await;
    world.start(false).await;
    let slow = StepLimits {
        claim: Duration::from_millis(600),
        job_renewal: Duration::from_millis(100),
        ..quick()
    };
    let held = hold_page(&world.mock, 21, 0);
    let lane = spawn_step(&world, slow.clone());
    held.arrived().await;
    let seen: DateTime<Utc> = claimed_until(&world, 21).await;
    // Wait until the claim, as it was a moment ago, has run out in the database's own clock.
    poll("the claim time to pass", || async {
        let passed: bool = sqlx::query_scalar("SELECT now() > $1")
            .bind(seen)
            .fetch_one(&world.pool)
            .await
            .unwrap();
        passed
    })
    .await;
    let (live, renewed): (bool, bool) =
        sqlx::query_as("SELECT claimed_until > now(), claimed_until > $2 FROM import_run_issues WHERE run_id = $1 AND source_issue_id = $3")
            .bind(world.run)
            .bind(seen)
            .bind(issue_id(21))
            .fetch_one(&world.pool)
            .await
            .unwrap();
    assert!(live && renewed, "the job renewed its claim");
    // Another lane finds nothing to take.
    let other = step_with(&world, &slow).await.unwrap();
    assert_eq!((other.units, other.wait_reason), (0, Some("busy")));
    assert_eq!(thread_requests(&world.mock, 21), [0], "read once");
    held.release();
    lane.await.unwrap().unwrap();
    world.settle().await;
    assert_eq!(thread(&world, 21).await.state, "done");
    assert_eq!(thread_requests(&world.mock, 21), [0]);
    world.finish().await;
}

async fn claimed_until(world: &World, n: u64) -> DateTime<Utc> {
    sqlx::query_scalar(
        "SELECT claimed_until FROM import_run_issues WHERE run_id = $1 AND source_issue_id = $2",
    )
    .bind(world.run)
    .bind(issue_id(n))
    .fetch_one(&world.pool)
    .await
    .unwrap()
}

/// Gives the row of issue `n` to somebody else, for a while.
async fn take_over(world: &World, n: u64) -> Uuid {
    sqlx::query_scalar(
        "UPDATE import_run_issues SET claim = gen_random_uuid(),
                                      claimed_until = now() + interval '1 hour'
         WHERE run_id = $1 AND source_issue_id = $2 RETURNING claim",
    )
    .bind(world.run)
    .bind(issue_id(n))
    .fetch_one(&world.pool)
    .await
    .unwrap()
}

#[tokio::test]
async fn a_job_that_lost_its_claim_writes_nothing() {
    // The write itself checks the claim: renewal is far away.
    let world = World::started(21, false).await;
    let held = hold_page(&world.mock, 21, 0);
    let lane = spawn_step(&world, quick());
    held.arrived().await;
    let other = take_over(&world, 21).await;
    held.release();
    let result = lane.await.unwrap().unwrap();
    assert_eq!(result.status, "importing");
    let row = thread(&world, 21).await;
    assert_eq!(row.state, "pending");
    assert!(stored(&world, 21).await.is_empty(), "nothing was written");
    let still: Uuid = sqlx::query_scalar(
        "SELECT claim FROM import_run_issues WHERE run_id = $1 AND source_issue_id = $2",
    )
    .bind(world.run)
    .bind(issue_id(21))
    .fetch_one(&world.pool)
    .await
    .unwrap();
    assert_eq!(still, other, "the new holder was not disturbed");
    assert_eq!(row.attempts, 0);
    world.finish().await;
}

#[tokio::test]
async fn a_thread_is_not_written_when_the_run_is_no_longer_importing() {
    // The claim is intact, so only the status of the run can stop the write.
    let world = World::started(21, false).await;
    let held = hold_page(&world.mock, 21, 0);
    let lane = spawn_step(&world, quick());
    held.arrived().await;
    sqlx::query("UPDATE import_runs SET status = 'cancelled' WHERE id = $1")
        .bind(world.run)
        .execute(&world.pool)
        .await
        .unwrap();
    held.release();
    lane.await.unwrap().unwrap();
    let row = thread(&world, 21).await;
    assert_eq!(row.state, "pending");
    assert!(row.claimed, "the claim was never touched");
    assert!(stored(&world, 21).await.is_empty());
    world.finish().await;
}

#[tokio::test]
async fn a_job_notices_within_one_renewal_that_its_claim_is_gone() {
    let world = World::started(21, false).await;
    let quickly = StepLimits {
        job_renewal: Duration::from_millis(50),
        ..quick()
    };
    let held = hold_page(&world.mock, 21, 0);
    let lane = spawn_step(&world, quickly);
    held.arrived().await;
    take_over(&world, 21).await;
    // The page is never released: the job stops by itself, and the step goes on without it.
    let result = tokio::time::timeout(Duration::from_secs(20), lane)
        .await
        .expect("the job did not stop")
        .unwrap()
        .unwrap();
    assert_eq!(result.status, "importing");
    assert!(stored(&world, 21).await.is_empty());
    held.release();
    world.finish().await;
}

#[tokio::test]
async fn cancel_while_a_page_is_held_stops_the_job_and_writes_nothing() {
    for renewal in [Duration::from_millis(50), Duration::from_secs(20)] {
        let world = World::started(21, false).await;
        let held = hold_page(&world.mock, 21, 0);
        let lane = spawn_step(
            &world,
            StepLimits {
                job_renewal: renewal,
                ..quick()
            },
        );
        held.arrived().await;
        store::cancel_run(&world.pool, world.fx.workspace_id, world.run)
            .await
            .unwrap();
        if renewal < Duration::from_secs(1) {
            // The job notices at its next renewal, with the page still held.
            let result = tokio::time::timeout(Duration::from_secs(20), lane)
                .await
                .expect("the job did not stop")
                .unwrap()
                .unwrap();
            assert_eq!(result.status, "cancelled");
            held.release();
        } else {
            // No renewal comes: the write itself finds the run cancelled.
            held.release();
            let result = lane.await.unwrap().unwrap();
            assert_eq!(result.status, "cancelled");
        }
        assert_eq!(world.run_status().await, "cancelled");
        let row = thread(&world, 21).await;
        assert_eq!(row.state, "pending", "{renewal:?}");
        assert!(!row.claimed);
        assert!(stored(&world, 21).await.is_empty(), "{renewal:?}");
        assert_eq!(claimed_rows(&world.pool, world.run).await, 0);
        world.finish().await;
    }
}

#[tokio::test]
async fn at_most_four_jobs_run_with_eight_lanes() {
    let totals: Vec<(u64, u64)> = (1..=8).map(|n| (n, 25)).collect();
    let world = World::ready_with(12, threads_of(&totals)).await;
    world.start(false).await;
    after_the_issues(&world).await;
    let pending: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM import_run_issues WHERE run_id = $1 AND comments_state = 'pending'",
    )
    .bind(world.run)
    .fetch_one(&world.pool)
    .await
    .unwrap();
    assert_eq!(pending, 8);

    let holds: Vec<Held> = (0..8).map(|_| world.mock.hold(COMMENTS)).collect();
    let mut lanes: JoinSet<Result<StepResult, AppError>> = JoinSet::new();
    for _ in 0..8 {
        let (state, source, user, run) = (
            world.state.clone(),
            world.source(),
            world.fx.user_id,
            world.run,
        );
        let limits = quick();
        lanes.spawn(async move { run_step(&state, run, user, &source, &limits).await });
    }
    // Four lanes find the places taken and answer busy at once.
    for _ in 0..4 {
        let result = tokio::time::timeout(Duration::from_secs(20), lanes.join_next())
            .await
            .expect("fewer than four lanes were told to wait")
            .unwrap()
            .unwrap()
            .unwrap();
        assert_eq!((result.units, result.wait_reason), (0, Some("busy")));
    }
    for hold in &holds[..4] {
        hold.arrived().await;
    }
    assert!(holds[4..].iter().all(|hold| !hold.has_arrived()));
    assert_eq!(claimed_rows(&world.pool, world.run).await, 4);
    for hold in &holds {
        hold.release();
    }
    while let Some(result) = lanes.join_next().await {
        result.unwrap().unwrap();
    }
    assert_eq!(world.settle().await.status, "finished");
    for n in 1..=8 {
        assert_eq!(thread(&world, n).await.state, "done", "issue {n}");
        assert_eq!(
            thread_requests(&world.mock, n),
            [0],
            "issue {n} was read once"
        );
    }
    world.finish().await;
}

#[tokio::test]
async fn the_claim_of_a_thread_takes_one_row_whatever_plan_the_database_chooses() {
    let totals: Vec<(u64, u64)> = (1..=20).map(|n| (n, 25)).collect();
    let mut world = World::ready_with(30, threads_of(&totals)).await;
    world.start(false).await;
    // From here on every session refuses the plans that choose the row once.
    world.pool = pool_that_repeats_subqueries(8).await;
    world.state = state_of(&world.pool);
    after_the_issues(&world).await;
    let pending: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM import_run_issues WHERE run_id = $1 AND comments_state = 'pending'",
    )
    .bind(world.run)
    .fetch_one(&world.pool)
    .await
    .unwrap();
    assert!(pending >= 20, "{pending} threads are open");

    let held = world.mock.hold(COMMENTS);
    let one_job = StepLimits {
        jobs_per_run: 1,
        ..quick()
    };
    let step = spawn_step(&world, one_job);
    held.arrived().await;
    assert_eq!(claimed_rows(&world.pool, world.run).await, 1);
    held.release();
    step.await.unwrap().unwrap();
    world.finish().await;
}

#[tokio::test]
async fn a_crashed_job_is_picked_up_after_the_claim_ran_out() {
    let world = World::started(21, false).await;
    let held = hold_page(&world.mock, 21, 0);
    // A server of its own, in its own runtime, that is dropped while the page is held.
    let (crash, crashed) = std::sync::mpsc::channel::<()>();
    let (base, run, user) = (world.mock.base().to_string(), world.run, world.fx.user_id);
    let server = std::thread::spawn(move || {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap();
        let pool = runtime.block_on(pool_of(4));
        let state = state_of(&pool);
        let source = JiraSource::new(
            reqwest::Client::new(),
            &base,
            JiraApi::Cloud,
            Some(EMAIL.to_string()),
            TOKEN.to_string(),
        );
        runtime.spawn(async move {
            let _ = run_step(&state, run, user, &source, &quick()).await;
        });
        crashed.recv().unwrap();
        // Everything that runs in it stops where it is, whatever it is waiting for.
        runtime.shutdown_background();
    });
    held.arrived().await;
    assert!(thread(&world, 21).await.claimed);
    crash.send(()).unwrap();
    tokio::task::spawn_blocking(move || server.join().unwrap())
        .await
        .unwrap();
    held.release();

    // The claim is still there: nobody reads the thread yet.
    let busy = step_with(&world, &quick()).await.unwrap();
    assert_eq!(busy.wait_reason, Some("busy"));
    assert!(stored(&world, 21).await.is_empty());
    // Once it has run out another step takes the row.
    expire_claims(&world.pool, world.run).await;
    let result = world.settle().await;
    assert_eq!(result.status, "finished");
    assert_eq!(thread(&world, 21).await.state, "done");
    assert_eq!(stored(&world, 21).await.len(), 21);
    assert_eq!(
        thread(&world, 21).await.attempts,
        0,
        "a crash charges nobody"
    );
    world.finish().await;
}

// ---- Jira's limits and refusals ---------------------------------------------------------------

#[tokio::test]
async fn a_rate_limit_inside_a_thread_continues_where_it_was() {
    let world = World::ready_with(30, threads_of(&[(22, 250)])).await;
    world.start(false).await;
    // The second page is refused once, with a wait of 45 seconds: longer than a lane would
    // wait for, but a thread is worth it.
    world.mock.set(|s| {
        s.comment_page_faults.insert((22, 100), (429, Some(45)));
    });
    let (waiter, waits) = recorded_waits();
    let mut patient = limits();
    patient.thread_read.wait = waiter;
    assert_eq!(patient.thread_read.max_wait_secs, 60);
    assert_eq!(patient.thread_read.total_wait_secs, 300);
    let result = settle_with(&world, &patient).await;
    assert_eq!(result.status, "finished");
    assert_eq!(*waits.lock().unwrap(), [Duration::from_secs(45)]);
    assert_eq!(
        thread_requests(&world.mock, 22),
        [0, 100, 100, 200],
        "the page is asked for again, the thread is not started over"
    );
    assert_eq!(thread(&world, 22).await.state, "done");
    assert_eq!(stored(&world, 22).await.len(), 250);
    world.finish().await;
}

#[tokio::test]
async fn a_rate_limit_beyond_the_patience_gives_the_row_back_and_charges_nobody() {
    // A wait of 100 seconds is over the longest wait; a wait of 3 is over a total of 2.
    for (what, retry_after, total_wait) in [
        ("one wait too long", 100u64, 300u64),
        ("too many seconds", 3, 2),
    ] {
        let world = World::ready_with(30, threads_of(&[(22, 250)])).await;
        world.start(false).await;
        world.mock.set(|s| {
            s.comment_page_faults
                .insert((22, 100), (429, Some(retry_after)));
        });
        let (waiter, waits) = recorded_waits();
        let mut limited = limits();
        limited.thread_read.wait = waiter;
        limited.thread_read.total_wait_secs = total_wait;
        let result = step_with(&world, &limited).await.unwrap();
        assert_eq!(result.wait_reason, Some("rate_limited"), "{what}");
        assert_eq!(u64::from(result.wait_seconds), retry_after, "{what}");
        assert!(waits.lock().unwrap().is_empty(), "{what}: nobody waited");
        let row = thread(&world, 22).await;
        assert_eq!(row.state, "pending", "{what}");
        assert_eq!(row.attempts, 0, "{what}: nothing is charged");
        assert!(!row.claimed, "{what}: the claim is given back");
        assert!(
            stored(&world, 22).await.is_empty(),
            "{what}: nothing of the thread changed"
        );
        // The fault is used up: the next step reads the thread whole.
        let done = settle_with(&world, &quick()).await;
        assert_eq!(done.status, "finished", "{what}");
        assert_eq!(stored(&world, 22).await.len(), 250);
        world.finish().await;
    }
}

#[tokio::test]
async fn a_login_refused_in_the_middle_charges_nobody_and_changes_nothing() {
    for status in [401u16, 403] {
        let world = World::ready_with(30, threads_of(&[(22, 250)])).await;
        world.start(false).await;
        world.mock.set(|s| {
            s.comment_page_faults.insert((22, 200), (status, None));
        });
        let refused = step_with(&world, &quick()).await;
        assert!(
            matches!(refused, Err(AppError::SourceCredentials)),
            "{status}: {refused:?}"
        );
        let row = thread(&world, 22).await;
        assert_eq!(row.state, "pending", "{status}");
        assert_eq!(row.attempts, 0);
        assert!(!row.claimed);
        assert!(stored(&world, 22).await.is_empty());
        assert_eq!(world.run_status().await, "importing");
        // A new login continues the run.
        let result = settle_with(&world, &quick()).await;
        assert_eq!(result.status, "finished", "{status}");
        assert_eq!(stored(&world, 22).await.len(), 250);
        world.finish().await;
    }
}

#[tokio::test]
async fn a_thread_gone_from_jira_fails_and_keeps_its_old_copies() {
    let world = World::ready_with(30, threads_of(&[(26, 120)])).await;
    let existing = world.existing(26, Some("KEY-26"), "Backlog").await;
    add_comment(
        &world.pool,
        existing,
        world.fx.user_id,
        &comment_id(26, 3),
        "old text",
    )
    .await;
    world.start(false).await;
    let held = hold_page(&world.mock, 26, 0);
    let lane = spawn_step(&world, quick());
    held.arrived().await;
    // Deleted in Jira after the issue was imported.
    world.mock.set(|s| {
        s.deleted.insert(26);
    });
    held.release();
    lane.await.unwrap().unwrap();
    let row = thread(&world, 26).await;
    assert_eq!(row.state, "failed");
    assert_eq!(row.error.as_deref(), Some(NO_LONGER));
    assert_eq!(row.attempts, 0);
    assert_eq!(row.issue_state, "updated", "the issue itself is as it was");
    assert_eq!(
        stored_on(&world.pool, existing).await,
        BTreeSet::from([comment_id(26, 3)])
    );
    world.finish().await;
}

#[tokio::test]
async fn an_issue_removed_or_archived_in_kanbrix_fails_its_thread() {
    let world = World::started(21, false).await;
    after_the_issues(&world).await;
    let (removed, archived) = (
        thread(&world, 21).await.issue_id.unwrap(),
        thread(&world, 20).await.issue_id.unwrap(),
    );
    sqlx::query("DELETE FROM issues WHERE id = $1")
        .bind(removed)
        .execute(&world.pool)
        .await
        .unwrap();
    sqlx::query("UPDATE issues SET archived_at = now() WHERE id = $1")
        .bind(archived)
        .execute(&world.pool)
        .await
        .unwrap();
    let result = world.settle().await;
    assert_eq!(result.status, "finished");
    for n in [21, 20] {
        let row = thread(&world, n).await;
        assert_eq!(row.state, "failed", "issue {n}");
        assert_eq!(row.error.as_deref(), Some(REMOVED), "issue {n}");
        assert_eq!(row.attempts, 0);
        assert!(!row.claimed);
    }
    assert!(stored_on(&world.pool, archived).await.is_empty());
    world.finish().await;
}

#[tokio::test]
async fn an_archived_destination_ends_the_step_with_a_conflict_and_fails_no_thread() {
    let world = World::started(21, false).await;
    after_the_issues(&world).await;
    sqlx::query("UPDATE projects SET archived_at = now() WHERE id = $1")
        .bind(world.dest.id)
        .execute(&world.pool)
        .await
        .unwrap();
    let refused = step_with(&world, &quick()).await;
    assert!(
        matches!(
            refused,
            Err(AppError::CodedConflict("IMPORT_PROJECT_ARCHIVED", _))
        ),
        "{refused:?}"
    );
    for n in [20, 21] {
        let row = thread(&world, n).await;
        assert_eq!(
            (row.state.as_str(), row.attempts, row.claimed),
            ("pending", 0, false)
        );
    }
    sqlx::query("UPDATE projects SET archived_at = NULL WHERE id = $1")
        .bind(world.dest.id)
        .execute(&world.pool)
        .await
        .unwrap();
    assert_eq!(world.settle().await.status, "finished");
    assert_eq!(thread(&world, 21).await.state, "done");
    world.finish().await;
}

#[tokio::test]
async fn jira_trouble_is_charged_to_a_thread_read_alone_and_the_third_attempt_fails_it() {
    let world = World::ready_with(30, threads_of(&[(26, 120)])).await;
    let existing = world.existing(26, Some("KEY-26"), "Backlog").await;
    add_comment(
        &world.pool,
        existing,
        world.fx.user_id,
        &comment_id(26, 3),
        "old text",
    )
    .await;
    world.start(false).await;
    // Reading issues works, the comment list of this one does not.
    world.mock.set(|s| {
        s.comment_failures.insert(26);
    });
    let result = settle_with(&world, &quick()).await;
    assert_eq!(
        result.status, "finished",
        "a failed thread does not keep the run open"
    );
    let row = thread(&world, 26).await;
    assert_eq!(row.state, "failed");
    assert_eq!(row.error.as_deref(), Some(UNDELIVERED));
    assert_eq!(row.attempts, 3);
    assert!(!row.claimed);
    assert_eq!(row.issue_state, "updated");
    assert_eq!(
        stored_on(&world.pool, existing).await,
        BTreeSet::from([comment_id(26, 3)]),
        "nothing of the thread changed"
    );
    assert_eq!(thread_requests(&world.mock, 26), [0, 0, 0]);
    // Nothing of Jira's text is kept.
    assert!(!row.error.unwrap().contains("LEAK"));
    world.finish().await;
}

#[tokio::test]
async fn a_page_that_never_answers_ends_as_a_timeout_of_the_read_and_not_of_the_job() {
    let world = World::ready_with(30, threads_of(&[(26, 120)])).await;
    world.start(false).await;
    after_the_issues(&world).await;
    // The first page of the thread is asked for three times, and no answer ever comes.
    let held: Vec<Held> = (0..3).map(|_| hold_page(&world.mock, 26, 0)).collect();
    let mut limits = quick();
    limits.thread_read.request_timeout = Some(Duration::from_millis(300));
    assert_eq!(limits.job_total, Duration::from_secs(600));
    let started = std::time::Instant::now();
    let result = settle_with(&world, &limits).await;
    assert!(
        started.elapsed() < Duration::from_secs(30),
        "the job ended by itself, long before its own limit of ten minutes"
    );
    assert_eq!(result.status, "finished");
    let row = thread(&world, 26).await;
    assert_eq!(
        (row.state.as_str(), row.attempts, row.claimed),
        ("failed", 3, false)
    );
    assert_eq!(row.error.as_deref(), Some(UNDELIVERED));
    assert_eq!(thread_requests(&world.mock, 26), [0, 0, 0]);
    held.iter().for_each(Held::release);
    world.finish().await;
}

#[tokio::test]
async fn a_thread_that_fails_while_jira_is_down_charges_nobody() {
    let world = World::ready_with(30, threads_of(&[(26, 120)])).await;
    world.start(false).await;
    after_the_issues(&world).await;
    // Everything fails: the probe fails as well, so the thread is not to blame.
    world.mock.set(|s| s.outage = true);
    let failed = step_with(&world, &quick()).await;
    assert!(
        matches!(failed, Err(AppError::SourceUnavailable)),
        "{failed:?}"
    );
    let row = thread(&world, 26).await;
    assert_eq!(
        (row.state.as_str(), row.attempts, row.claimed),
        ("pending", 0, false)
    );
    world.mock.set(|s| s.outage = false);
    assert_eq!(world.settle().await.status, "finished");
    assert_eq!(thread(&world, 26).await.state, "done");
    world.finish().await;
}

#[tokio::test]
async fn when_only_the_project_call_proves_that_jira_is_up_an_attempt_is_charged_once_in_a_while() {
    // One issue and nothing else to read as a reference: only the project call is a probe.
    let world = World::ready_with(1, threads_of(&[(1, 25)])).await;
    world.start(false).await;
    after_the_issues(&world).await;
    world.mock.set(|s| {
        s.comment_failures.insert(1);
    });
    let spaced = StepLimits {
        attempt_spacing: Duration::from_secs(60),
        ..quick()
    };
    // The thread was charged and now rests; nothing else is left, so the step says to come back.
    let rested = step_with(&world, &spaced).await.unwrap();
    assert_eq!(rested.wait_reason, Some("busy"), "{rested:?}");
    let row = thread(&world, 1).await;
    assert_eq!(row.state, "pending");
    assert_eq!(row.attempts, 1, "once in 60 seconds, not once per try");
    assert!(!row.claimed);
    world.finish().await;
}

#[tokio::test]
async fn a_thread_that_cannot_be_read_is_charged_once_in_a_while_though_the_probe_reads_an_issue() {
    // The issues can be read: that says nothing of the endpoint of the comments.
    let world = World::ready_with(30, threads_of(&[(22, 250)])).await;
    world.start(false).await;
    after_the_issues(&world).await;
    world.mock.set(|s| {
        s.comment_failures.insert(22);
    });
    let spaced = StepLimits {
        attempt_spacing: Duration::from_secs(60),
        ..quick()
    };
    for _ in 0..4 {
        let _ = step_with(&world, &spaced).await;
    }
    let row = thread(&world, 22).await;
    assert_eq!(
        (row.state.as_str(), row.attempts, row.claimed),
        ("pending", 1, false),
        "once in 60 seconds, not once per try"
    );
    world.finish().await;
}

// ---- a thread that Jira cannot deliver rests, the others go on --------------------------------------

fn real_spacing() -> StepLimits {
    StepLimits {
        attempt_spacing: Duration::from_secs(60),
        ..quick()
    }
}

async fn let_the_threads_rest_end(world: &World) {
    sqlx::query(
        "UPDATE import_run_issues SET attempted_at = now() - interval '61 seconds'
         WHERE run_id = $1 AND attempted_at IS NOT NULL",
    )
    .bind(world.run)
    .execute(&world.pool)
    .await
    .unwrap();
}

/// Threads are read in the order of the run, newest first: 26, 22, 21, 20.
async fn threads_with_a_bad_one_at_the_head(bad: &[u64]) -> World {
    let world = World::ready_with(30, threads_of(&[(26, 25), (22, 25)])).await;
    world.start(false).await;
    after_the_issues(&world).await;
    world.mock.set(|s| {
        for n in bad {
            s.comment_failures.insert(*n);
        }
    });
    world
}

#[tokio::test]
async fn a_thread_that_fails_rests_for_the_spacing_while_the_others_are_read_and_then_fails_with_its_reason(
) {
    let world = threads_with_a_bad_one_at_the_head(&[26]).await;
    let spaced = real_spacing();
    for _ in 0..6 {
        let result = step_with(&world, &spaced).await;
        assert!(result.is_ok(), "no step ends with an error: {result:?}");
        if thread(&world, 20).await.state == "done" {
            break;
        }
    }
    for n in [22, 21, 20] {
        assert_eq!(thread(&world, n).await.state, "done", "thread {n}");
    }
    let bad = thread(&world, 26).await;
    assert_eq!(
        (bad.state.as_str(), bad.attempts, bad.claimed),
        ("pending", 1, false)
    );
    // Only the thread that rests is left: busy, and nothing is asked of Jira.
    let asked = world.mock.total_requests();
    let result = step_with(&world, &spaced).await.unwrap();
    assert_eq!(
        (result.wait_reason, result.units),
        (Some("busy"), 0),
        "{result:?}"
    );
    assert_eq!(world.mock.total_requests(), asked);
    for attempts in [2, 3] {
        let_the_threads_rest_end(&world).await;
        let result = step_with(&world, &spaced).await;
        assert!(result.is_ok(), "{result:?}");
        assert_eq!(thread(&world, 26).await.attempts, attempts);
    }
    let bad = thread(&world, 26).await;
    assert_eq!(bad.state, "failed");
    assert!(bad
        .error
        .is_some_and(|text| text.contains("could not deliver")));
    assert_eq!(world.settle().await.status, "finished");
    world.finish().await;
}

#[tokio::test]
async fn when_jira_cannot_deliver_any_thread_three_failures_end_the_step_and_no_thread_is_charged_twice(
) {
    let world = threads_with_a_bad_one_at_the_head(&[26, 22, 21, 20]).await;
    let result = step_with(&world, &real_spacing()).await;
    assert!(
        matches!(result, Err(AppError::SourceUnavailable)),
        "an outage of the endpoint ends the step: {result:?}"
    );
    let mut charged = Vec::new();
    for n in [26, 22, 21, 20] {
        charged.push(thread(&world, n).await.attempts);
    }
    assert_eq!(charged, [1, 1, 1, 0]);
    world.finish().await;
}

// ---- the database ----------------------------------------------------------------------------

#[tokio::test]
async fn a_deadlock_while_a_thread_is_written_charges_nobody_and_the_next_try_writes_it() {
    let world = World::started(21, false).await;
    after_the_issues(&world).await;
    let issue = thread(&world, 21).await.issue_id.unwrap();
    // A second session holds the issue and then wants the row of the thread: a cycle.
    let mut other = world.pool.begin().await.unwrap();
    let pid: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
        .fetch_one(&mut *other)
        .await
        .unwrap();
    sqlx::query("SELECT id FROM issues WHERE id = $1 FOR UPDATE")
        .bind(issue)
        .fetch_one(&mut *other)
        .await
        .unwrap();
    let lane = spawn_step(&world, quick());
    // The job has read the thread, locked its row, and waits for the issue.
    wait_until_blocked_by(&world.pool, pid, 1).await;
    let wants = sqlx::query(
        "SELECT seq FROM import_run_issues WHERE run_id = $1 AND source_issue_id = $2 FOR UPDATE",
    )
    .bind(world.run)
    .bind(issue_id(21))
    .fetch_one(&mut *other);
    tokio::time::timeout(Duration::from_secs(20), wants)
        .await
        .expect("the deadlock was never resolved")
        .expect("the write must be the one that is aborted");
    other.rollback().await.unwrap();
    lane.await.unwrap().unwrap();
    world.settle().await;
    let row = thread(&world, 21).await;
    assert_eq!(row.state, "done");
    assert_eq!(row.attempts, 0, "a deadlock is not the thread's fault");
    assert_eq!(stored(&world, 21).await.len(), 21);
    assert_eq!(world.run_status().await, "finished");
    world.finish().await;
}

#[tokio::test]
async fn the_write_of_a_thread_queues_with_the_single_endpoint_for_the_same_issue() {
    let world = World::started(21, false).await;
    after_the_issues(&world).await;
    let issue = thread(&world, 21).await.issue_id.unwrap();
    let mut holder = Holder::new(&world.pool).await;
    sqlx::query("SELECT id FROM issues WHERE id = $1 FOR NO KEY UPDATE")
        .bind(issue)
        .fetch_one(&mut *holder.tx)
        .await
        .unwrap();
    let lane = spawn_step(&world, quick());
    wait_until_blocked_by(&world.pool, holder.pid, 1).await;
    let copy = tokio::spawn({
        let (pool, ws, user, base) = (
            world.pool.clone(),
            world.fx.workspace_id,
            world.fx.user_id,
            world.mock.base().to_string(),
        );
        async move {
            copy_comments(
                &pool,
                ws,
                user,
                issue,
                "KEY-21",
                &reqwest::Client::new(),
                &base,
                &JiraAuth {
                    email: Some(EMAIL),
                    token: TOKEN,
                },
                &ReadLimits::default(),
            )
            .await
        }
    });
    wait_until_blocked_by(&world.pool, holder.pid, 2).await;
    holder.release().await;
    copy.await.unwrap().unwrap();
    lane.await.unwrap().unwrap();
    world.settle().await;
    assert_eq!(thread(&world, 21).await.state, "done");
    assert_eq!(stored(&world, 21).await.len(), 21, "no copy twice");
    world.finish().await;
}

#[tokio::test]
async fn a_thread_the_database_refuses_fails_at_once_without_database_text() {
    let world = World::started(21, false).await;
    after_the_issues(&world).await;
    // Nobody started the run any more, and the user who asks for the step is not a user: the
    // comments cannot be given an author.
    sqlx::query("UPDATE import_runs SET started_by = NULL WHERE id = $1")
        .bind(world.run)
        .execute(&world.pool)
        .await
        .unwrap();
    let stranger = Uuid::new_v4();
    for _ in 0..4 {
        let result = run_step(&world.state, world.run, stranger, &world.source(), &quick())
            .await
            .unwrap();
        if result.units == 0 && result.wait_seconds == 0 {
            break;
        }
    }
    for n in [20, 21] {
        let row = thread(&world, n).await;
        assert_eq!(row.state, "failed", "issue {n}");
        let error = row.error.unwrap();
        assert!(error.contains("cannot store"), "{error}");
        assert!(
            !error.contains("violates")
                && !error.contains("foreign key")
                && !error.contains("author"),
            "no database text: {error}"
        );
        assert_eq!(row.attempts, 0);
        assert!(stored(&world, n).await.is_empty());
        assert_eq!(row.issue_state, "created");
    }
    assert_eq!(world.run_status().await, "finished");
    world.finish().await;
}

#[tokio::test]
async fn an_unexpected_database_error_is_counted_and_fails_the_thread_on_the_third_attempt() {
    // A comment id so long that no index can hold it.
    let long = incompressible(24_000);
    let world = World::ready_with(21, |mock| {
        mock.set(move |s| {
            s.comment_ids.insert((21, 3), long);
        })
    })
    .await;
    world.start(false).await;
    let result = settle_with(&world, &quick()).await;
    assert_eq!(result.status, "finished");
    let row = thread(&world, 21).await;
    assert_eq!(row.state, "failed");
    assert_eq!(row.attempts, 3);
    assert!(!row.claimed);
    let error = row.error.unwrap();
    assert!(error.contains("three times"), "{error}");
    assert!(
        !error.contains("index row") && !error.contains("btree"),
        "{error}"
    );
    assert!(stored(&world, 21).await.is_empty(), "whole or not at all");
    assert_eq!(
        thread_requests(&world.mock, 21),
        [0, 0, 0],
        "read again each time"
    );
    assert_eq!(row.issue_state, "created");
    world.finish().await;
}

/// Text that a text column cannot squeeze into an index entry.
fn incompressible(len: usize) -> String {
    use base64::Engine;
    let mut x: u64 = 0x9E37_79B9_7F4A_7C15;
    let bytes: Vec<u8> = (0..len * 3 / 4)
        .map(|_| {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            (x >> 24) as u8
        })
        .collect();
    base64::engine::general_purpose::STANDARD.encode(bytes)
}

// ---- the run's numbers ------------------------------------------------------------------------

#[tokio::test]
async fn the_run_counts_open_restricted_and_failed_threads_while_and_after_they_are_read() {
    // Issue 26: 40 comments, 20 of them restricted. Issue 22: Jira cannot list its comments.
    let world = World::ready_with(30, threads_of(&[(26, 40), (22, 40)])).await;
    world.start(false).await;
    world.mock.set(|s| {
        s.comment_failures.insert(22);
    });
    // Threads are taken in the order of the run (newest first): 26, 22, 21, 20. The page of the
    // third is held.
    let held = hold_page(&world.mock, 21, 0);
    let lane = spawn_step(&world, quick());
    held.arrived().await;
    let during = run_json(&world).await;
    assert_eq!(during["comments"]["pending_issues"], 2, "21 and 20");
    assert_eq!(
        during["comments"]["restricted"], 21,
        "20 of 26 and one of 13"
    );
    assert_eq!(during["comments"]["failed_issues"], 1);
    assert_eq!(during["status"], "importing");
    held.release();
    lane.await.unwrap().unwrap();
    world.settle().await;
    let after = run_json(&world).await;
    assert_eq!(after["comments"]["pending_issues"], 0);
    // Issue 26 has 20 restricted comments; so has issue 13 (its second comment) from the start.
    assert_eq!(after["comments"]["restricted"], 21);
    assert_eq!(after["comments"]["failed_issues"], 1);
    assert_eq!(after["status"], "finished");
    assert_eq!(after["issues"]["created"], 30);
    world.finish().await;
}

#[tokio::test]
async fn no_table_contains_the_token_or_the_login_email_while_a_job_runs_or_after() {
    let _storage = super::support::ScratchStorage::new().await;
    let world = World::started(30, true).await;
    let held = world.mock.hold(COMMENTS);
    let lane = spawn_step(&world, quick());
    held.arrived().await;
    // A job holds the login in its memory and nowhere else.
    assert_no_login_in_any_table(&world.pool).await;
    held.release();
    lane.await.unwrap().unwrap();
    world.settle().await;
    assert!(world
        .rows()
        .await
        .values()
        .all(|row| row.comments_state == "done"));
    assert_no_login_in_any_table(&world.pool).await;
    world.finish().await;
}

pub(super) async fn assert_no_login_in_any_table(pool: &PgPool) {
    use base64::Engine;
    let basic = base64::engine::general_purpose::STANDARD.encode(format!("{EMAIL}:{TOKEN}"));
    let tables: Vec<String> = sqlx::query_scalar(
        "SELECT table_name::text FROM information_schema.tables
         WHERE table_schema = current_schema() AND table_type = 'BASE TABLE'",
    )
    .fetch_all(pool)
    .await
    .unwrap();
    assert!(tables.len() > 20);
    for table in &tables {
        for needle in [TOKEN, EMAIL, basic.as_str()] {
            let sql =
                format!("SELECT count(*) FROM \"{table}\" t WHERE t::text ILIKE '%' || $1 || '%'");
            let hits: i64 = sqlx::query_scalar(sqlx::AssertSqlSafe(sql))
                .bind(needle)
                .fetch_one(pool)
                .await
                .unwrap();
            assert_eq!(hits, 0, "{table} holds {needle}");
        }
    }
}

// ---- a job that panics ------------------------------------------------------------------------

/// A source whose first failed read ends its job with a panic: the time for the probe, twice this
/// limit, does not fit a duration. Everything before that works.
pub(super) fn source_that_panics_after_a_failed_read(world: &World) -> JiraSource {
    let mut source = world.source();
    source.request_limit = Duration::MAX;
    source
}

#[tokio::test]
async fn a_thread_job_that_panics_when_no_step_waits_is_charged_and_the_third_time_ends_the_run() {
    let world = World::started(21, false).await;
    world.mock.set(|s| {
        s.comment_totals.insert(20, 1);
    });
    after_the_issues(&world).await;
    world.mock.set(|s| {
        s.comment_failures.insert(21);
    });
    let source = source_that_panics_after_a_failed_read(&world);
    let short = StepLimits {
        total: Duration::from_secs(2),
        ..quick()
    };
    for attempt in 1..=3 {
        let held = hold_page(&world.mock, 21, 0);
        let result = run_step(&world.state, world.run, world.fx.user_id, &source, &short)
            .await
            .unwrap();
        assert_eq!(result.wait_reason, Some("busy"), "no step waits any more");
        held.release();
        poll("the job to be settled", || async {
            !thread(&world, 21).await.claimed
        })
        .await;
        let row = thread(&world, 21).await;
        assert_eq!(row.attempts, attempt, "charged");
    }
    let row = thread(&world, 21).await;
    assert_eq!(row.state, "failed");
    poll("the run to finish", || async {
        world.run_status().await == "finished"
    })
    .await;
    world.finish().await;
}

#[tokio::test]
async fn a_step_that_waits_for_a_thread_job_that_panics_fails_and_charges_it_with_the_spacing() {
    let world = World::started(21, false).await;
    after_the_issues(&world).await;
    world.mock.set(|s| {
        s.comment_failures.extend([20, 21]);
    });
    let source = source_that_panics_after_a_failed_read(&world);
    let spaced = StepLimits {
        attempt_spacing: Duration::from_secs(600),
        ..quick()
    };
    let result = run_step(&world.state, world.run, world.fx.user_id, &source, &spaced).await;
    // Both threads rest after their first attempt.
    assert!(
        result.as_ref().is_ok_and(|r| r.wait_reason == Some("busy")),
        "{result:?}"
    );
    for n in [20, 21] {
        let row = thread(&world, n).await;
        assert_eq!((row.state.as_str(), row.attempts), ("pending", 1), "{n}");
        assert!(!row.claimed, "{n}");
    }
    world.finish().await;
}

// ---- an issue that moves in Jira before its thread is read ------------------------------------

/// Issue 26 has a thread of 25 comments that is read on its own, and Kanbrix holds a copy of a
/// comment that Jira no longer has. While the thread is read, `change` happens in Jira. The row of
/// the thread afterwards, and the comments of the issue in Kanbrix.
async fn a_thread_during_which(change: fn(&mut Settings)) -> (ThreadRow, Vec<String>) {
    let world = World::ready_with(30, threads_of(&[(26, 25), (20, 1), (21, 1)])).await;
    let existing = world.existing(26, Some("KEY-26"), "Backlog").await;
    let user = world.fx.user_id;
    add_comment(
        &world.pool,
        existing,
        user,
        "gone-from-jira",
        "earlier copy",
    )
    .await;
    world.start(false).await;
    after_the_issues(&world).await;
    let held = hold_page(&world.mock, 26, 0);
    let step = spawn_step(&world, quick());
    held.arrived().await;
    world.mock.set(change);
    held.release();
    let _ = step.await.unwrap();
    let row = thread(&world, 26).await;
    let bodies: Vec<String> =
        sqlx::query_scalar("SELECT body FROM comments WHERE issue_id = $1 ORDER BY body")
            .bind(existing)
            .fetch_all(&world.pool)
            .await
            .unwrap();
    world.finish().await;
    (row, bodies)
}

#[tokio::test]
async fn a_thread_of_an_issue_that_is_no_longer_in_the_project_is_not_written() {
    let moved: fn(&mut Settings) = |s| {
        s.moved.insert(26);
    };
    let untold: fn(&mut Settings) = |s| s.omit_project = true;
    for (change, reason) in [
        (moved, "The issue is in another Jira project now"),
        (
            untold,
            "Jira did not say which project this issue belongs to",
        ),
    ] {
        let (row, bodies) = a_thread_during_which(change).await;
        assert_eq!(row.state, "failed", "{reason}");
        assert_eq!(row.error.as_deref(), Some(reason));
        assert_eq!(bodies, ["earlier copy"], "nothing is written or deleted");
    }
}

#[tokio::test]
async fn a_thread_is_not_written_when_jira_cannot_say_where_the_issue_is() {
    let (row, bodies) = a_thread_during_which(|s| s.issue_outage = true).await;
    assert_eq!(row.state, "failed", "like a thread that cannot be read");
    assert_eq!(row.attempts, 3);
    assert_eq!(
        row.error.as_deref(),
        Some("Jira could not deliver all comments of this issue")
    );
    assert_eq!(bodies, ["earlier copy"]);
}
