//! Import runs: the import of issues with their comments.
//!
//! Jira is a loopback mock. Where the order of two transactions or two lanes matters, the test
//! holds a request in the mock (`MockJira::hold_when`) or a lock in the database and waits until
//! PostgreSQL reports the other session as blocked, instead of sleeping.

use super::support::{
    cleanup, fixture, json_request,
    mock_jira::{comment_total, issue_id, LabelRule, MockJira, EMAIL, TOKEN},
    test_router, wait_until_blocked_by, Fixture, ScratchStorage,
};
use super::sync_runs_start_test::{destination, Dest};
use super::sync_runs_step_test::{
    claimed_rows, count_state, drive, get_run, limits, other_login, run_path, state_of,
};
use axum::{http::Method, http::StatusCode, Router};
use chrono::{DateTime, Utc};
use kanbrix_api::common::error::AppError;
use kanbrix_api::common::state::AppState;
use kanbrix_api::domain::workspaces::import_runs::start::{start_run, StartOutcome};
use kanbrix_api::domain::workspaces::import_runs::{
    create_jira_run, run_step, store, StepLimits, StepResult,
};
use kanbrix_api::domain::workspaces::jira_content::{copy_comments, JiraAuth, ReadLimits};
use kanbrix_api::domain::workspaces::jira_source::{JiraApi, JiraSource};
use kanbrix_api::domain::workspaces::sync::preview_jira_with_client;
use serde_json::{json, Value};
use sqlx::{postgres::PgPoolOptions, PgPool};
use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::sync::{
    atomic::{AtomicUsize, Ordering},
    Arc,
};
use std::time::{Duration, Instant};
use uuid::Uuid;

pub(super) const BULK: &str = "POST /rest/api/3/issue/bulkfetch";
pub(super) const WAIT: Duration = Duration::from_secs(30);

const NO_LONGER: &str = "No longer in Jira, or not visible to this account";
const MOVED: &str = "Moved in Jira";
const PROJECT_UNKNOWN: &str = "Jira did not say which project this issue belongs to";
const REMOVED: &str =
    "The issue this row updates was removed after the import started. Retry plans it again.";
const LABEL_TOO_LONG: &str = "A label of this issue is longer than 64 characters";
const TRANSITION: &str =
    "The workflow of the destination does not allow moving this issue to the mapped column";

// ---- helpers ---------------------------------------------------------------

/// More connections than the other tests use: four lanes, a held lock and the polling of the
/// test itself must not starve each other.
pub(super) async fn pool_of(connections: u32) -> PgPool {
    let url = std::env::var("DATABASE_URL").expect("DATABASE_URL");
    assert!(url.trim_end_matches('/').ends_with("_test"));
    PgPoolOptions::new()
        .max_connections(connections)
        .connect(&url)
        .await
        .unwrap()
}

/// A workspace with a destination project and a run that was read from the mock and is ready.
pub(super) struct World {
    pub(super) pool: PgPool,
    pub(super) state: AppState,
    pub(super) fx: Fixture,
    pub(super) mock: MockJira,
    pub(super) dest: Dest,
    pub(super) api: JiraApi,
    pub(super) run: Uuid,
}

impl World {
    pub(super) async fn ready(count: u64) -> World {
        World::ready_with(count, |_| {}).await
    }

    /// `setup` changes the mock before the run reads it.
    pub(super) async fn ready_with(count: u64, setup: impl FnOnce(&MockJira)) -> World {
        let mut world = World::bare(count, setup).await;
        world.read(JiraApi::Cloud).await;
        world
    }

    /// A workspace, a destination and a mock, and no run yet.
    pub(super) async fn bare(count: u64, setup: impl FnOnce(&MockJira)) -> World {
        let pool = pool_of(12).await;
        let state = state_of(&pool);
        let fx = fixture(&pool, "Owner").await;
        let dest = destination(&pool, &fx).await;
        let mock = MockJira::new(count).await;
        setup(&mock);
        World {
            pool,
            state,
            fx,
            mock,
            dest,
            api: JiraApi::Cloud,
            run: Uuid::nil(),
        }
    }

    /// Creates the run the way the route does and reads the project until the run is ready.
    pub(super) async fn read(&mut self, api: JiraApi) {
        self.api = api;
        self.run = create_jira_run(
            &self.pool,
            self.fx.workspace_id,
            self.fx.user_id,
            &reqwest::Client::new(),
            self.mock.base(),
            &JiraAuth {
                email: Some(EMAIL),
                token: TOKEN,
            },
            "KEY",
        )
        .await
        .unwrap()
        .id;
        drive(&self.state, self.run, &self.source(), "ready").await;
    }

    /// Starts the import; files are only recorded when `attachments`.
    pub(super) async fn start(&self, attachments: bool) {
        let mut request = self.dest.request();
        request.import_attachments = attachments;
        match start_run(&self.state, self.run, self.fx.user_id, request, WAIT)
            .await
            .unwrap()
        {
            StartOutcome::Started(_) => {}
            StartOutcome::Preparing => panic!("the start was still preparing"),
        }
    }

    pub(super) async fn started(count: u64, attachments: bool) -> World {
        let world = World::ready(count).await;
        world.start(attachments).await;
        world
    }

    pub(super) fn source(&self) -> JiraSource {
        self.mock.source(self.api)
    }

    pub(super) async fn step(&self) -> Result<StepResult, AppError> {
        run_step(
            &self.state,
            self.run,
            self.fx.user_id,
            &self.source(),
            &limits(),
        )
        .await
    }

    /// Steps until one has nothing left to do.
    pub(super) async fn settle(&self) -> StepResult {
        let source = self.source();
        for _ in 0..4000 {
            let result = run_step(&self.state, self.run, self.fx.user_id, &source, &limits())
                .await
                .unwrap();
            if result.units == 0 && result.wait_seconds == 0 {
                return result;
            }
            if result.wait_seconds > 0 {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        }
        panic!("the run never settled");
    }

    pub(super) async fn states(&self) -> BTreeMap<String, i64> {
        count_state(&self.pool, self.run).await
    }

    pub(super) async fn run_status(&self) -> String {
        sqlx::query_scalar("SELECT status FROM import_runs WHERE id = $1")
            .bind(self.run)
            .fetch_one(&self.pool)
            .await
            .unwrap()
    }

    pub(super) async fn column(&self, name: &str) -> Uuid {
        column_of(&self.pool, self.dest.id, name).await
    }

    pub(super) async fn set_batch_size(&self, size: i16) {
        sqlx::query("UPDATE import_runs SET batch_size = $2 WHERE id = $1")
            .bind(self.run)
            .bind(size)
            .execute(&self.pool)
            .await
            .unwrap();
    }

    pub(super) async fn batch_size(&self) -> i16 {
        sqlx::query_scalar("SELECT batch_size FROM import_runs WHERE id = $1")
            .bind(self.run)
            .fetch_one(&self.pool)
            .await
            .unwrap()
    }

    /// The rows of the run, by issue number: state, reason and the issue they became.
    pub(super) async fn rows(&self) -> BTreeMap<u64, Row> {
        rows_of(&self.pool, self.run).await
    }

    pub(super) async fn issue_count(&self) -> i64 {
        sqlx::query_scalar(
            "SELECT count(*) FROM issues WHERE project_id = $1 AND external_id IS NOT NULL",
        )
        .bind(self.dest.id)
        .fetch_one(&self.pool)
        .await
        .unwrap()
    }

    pub(super) async fn attempts(&self) -> i64 {
        sqlx::query_scalar(
            "SELECT COALESCE(sum(attempts), 0)::bigint FROM import_run_issues WHERE run_id = $1",
        )
        .bind(self.run)
        .fetch_one(&self.pool)
        .await
        .unwrap()
    }

    pub(super) async fn counter(&self) -> i32 {
        sqlx::query_scalar("SELECT issue_counter FROM projects WHERE id = $1")
            .bind(self.dest.id)
            .fetch_one(&self.pool)
            .await
            .unwrap()
    }

    pub(super) async fn source_id(&self) -> String {
        sqlx::query_scalar("SELECT source_id FROM import_runs WHERE id = $1")
            .bind(self.run)
            .fetch_one(&self.pool)
            .await
            .unwrap()
    }

    /// An issue that is already in the destination, as one of an earlier import of this run's
    /// project (`key` and the run's source), or a plain one.
    pub(super) async fn existing(&self, number: i32, key: Option<&str>, column: &str) -> Uuid {
        let source = self.source_id().await;
        add_existing(
            &self.pool,
            &self.fx,
            self.dest.id,
            number,
            key,
            key.map(|_| source.as_str()),
            column,
        )
        .await
    }

    pub(super) async fn finish(self) {
        cleanup(&self.pool, &[self.fx]).await;
    }
}

pub(super) async fn column_of(pool: &PgPool, project: Uuid, name: &str) -> Uuid {
    sqlx::query_scalar("SELECT id FROM issue_statuses WHERE project_id = $1 AND name = $2")
        .bind(project)
        .bind(name)
        .fetch_one(pool)
        .await
        .unwrap()
}

pub(super) async fn add_existing(
    pool: &PgPool,
    fx: &Fixture,
    project: Uuid,
    number: i32,
    key: Option<&str>,
    source: Option<&str>,
    column: &str,
) -> Uuid {
    let status = column_of(pool, project, column).await;
    let id = sqlx::query_scalar(
        "INSERT INTO issues (project_id, issue_number, title, status_id, reporter_id,
                             external_id, external_source)
         VALUES ($1, $2, $3, $4, $5, $6, $7) RETURNING id",
    )
    .bind(project)
    .bind(number)
    .bind(format!("Existing {number}"))
    .bind(status)
    .bind(fx.user_id)
    .bind(key)
    .bind(source)
    .fetch_one(pool)
    .await
    .unwrap();
    sqlx::query("UPDATE projects SET issue_counter = GREATEST(issue_counter, $2) WHERE id = $1")
        .bind(project)
        .bind(number)
        .execute(pool)
        .await
        .unwrap();
    id
}

/// What a row of the run says about an issue.
#[derive(Debug, Clone, PartialEq)]
pub(super) struct Row {
    pub(super) state: String,
    pub(super) reason: Option<String>,
    pub(super) issue_id: Option<Uuid>,
    pub(super) unknown_source: bool,
    pub(super) comments_state: String,
    pub(super) restricted: i32,
    pub(super) comment_files: Option<Value>,
}

async fn rows_of(pool: &PgPool, run: Uuid) -> BTreeMap<u64, Row> {
    sqlx::query_as::<
        _,
        (
            String,
            String,
            Option<String>,
            Option<Uuid>,
            bool,
            String,
            i32,
            Option<Value>,
        ),
    >(
        "SELECT source_issue_id, state, reason, issue_id, unknown_source, comments_state,
                restricted_comments, comment_files
         FROM import_run_issues WHERE run_id = $1",
    )
    .bind(run)
    .fetch_all(pool)
    .await
    .unwrap()
    .into_iter()
    .map(
        |(source, state, reason, issue_id, unknown_source, comments_state, restricted, files)| {
            (
                source.parse::<u64>().unwrap() - 100_000,
                Row {
                    state,
                    reason,
                    issue_id,
                    unknown_source,
                    comments_state,
                    restricted,
                    comment_files: files,
                },
            )
        },
    )
    .collect()
}

/// An issue of the destination as far as an import decides it.
#[derive(Debug, PartialEq)]
struct IssueRow {
    key: Option<String>,
    title: String,
    description: Option<String>,
    kind: String,
    priority: String,
    column: String,
    position: f64,
    number: i32,
    by_importer: bool,
    assigned: bool,
    labels: Vec<String>,
}

async fn issue_rows(pool: &PgPool, project: Uuid, importer: Uuid) -> Vec<IssueRow> {
    sqlx::query_as::<
        _,
        (
            Option<String>,
            String,
            Option<String>,
            String,
            String,
            String,
            f64,
            i32,
            bool,
            bool,
            Vec<String>,
        ),
    >(
        "SELECT i.external_id, i.title, i.description, i.type, i.priority, s.name, i.position,
                i.issue_number, i.reporter_id = $2,
                EXISTS (SELECT 1 FROM issue_assignees a WHERE a.issue_id = i.id),
                COALESCE((SELECT array_agg(l.name ORDER BY l.name) FROM issue_labels il
                          JOIN labels l ON l.id = il.label_id WHERE il.issue_id = i.id), '{}')
         FROM issues i JOIN issue_statuses s ON s.id = i.status_id
         WHERE i.project_id = $1 ORDER BY i.issue_number",
    )
    .bind(project)
    .bind(importer)
    .fetch_all(pool)
    .await
    .unwrap()
    .into_iter()
    .map(
        |(
            key,
            title,
            description,
            kind,
            priority,
            column,
            position,
            number,
            by_importer,
            assigned,
            labels,
        )| {
            IssueRow {
                key,
                title,
                description,
                kind,
                priority,
                column,
                position,
                number,
                by_importer,
                assigned,
                labels,
            }
        },
    )
    .collect()
}

#[derive(Debug, PartialEq)]
struct CommentRow {
    issue_key: Option<String>,
    id: String,
    body: String,
    created: DateTime<Utc>,
    updated: DateTime<Utc>,
    by_importer: bool,
}

/// The imported comments (those with a Jira id) of the issues with these keys.
async fn comment_rows(
    pool: &PgPool,
    project: Uuid,
    importer: Uuid,
    keys: &BTreeSet<String>,
) -> Vec<CommentRow> {
    let keys: Vec<&str> = keys.iter().map(String::as_str).collect();
    sqlx::query_as::<
        _,
        (
            Option<String>,
            String,
            String,
            DateTime<Utc>,
            DateTime<Utc>,
            bool,
        ),
    >(
        "SELECT i.external_id, c.external_id, c.body, c.created_at, c.updated_at,
                c.author_id = $2
         FROM comments c JOIN issues i ON i.id = c.issue_id
         WHERE i.project_id = $1 AND c.external_id IS NOT NULL AND i.external_id = ANY($3)
         ORDER BY i.issue_number, c.external_id",
    )
    .bind(project)
    .bind(importer)
    .bind(&keys)
    .fetch_all(pool)
    .await
    .unwrap()
    .into_iter()
    .map(
        |(issue_key, id, body, created, updated, by_importer)| CommentRow {
            issue_key,
            id,
            body,
            created,
            updated,
            by_importer,
        },
    )
    .collect()
}

async fn comment_ids(pool: &PgPool, issue: Uuid) -> BTreeSet<String> {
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

/// The ids of the issues the bulk fetches of the import asked for (the ones that also ask for
/// descriptions), in request order.
fn full_fetches(mock: &MockJira) -> Vec<String> {
    mock.requests()
        .iter()
        .filter(|seen| seen.route == BULK && seen.body.contains("description"))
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

/// Holds the next bulk fetch that asks for descriptions, which only the import does.
fn hold_full_fetch(mock: &MockJira) -> super::support::mock_jira::Held {
    mock.hold_when(BULK, |body| body.contains("description"))
}

/// Holds only the `nth` (from 1) bulk fetch that asks for descriptions.
fn hold_nth_full_fetch(mock: &MockJira, nth: usize) -> super::support::mock_jira::Held {
    let seen = AtomicUsize::new(0);
    mock.hold_when(BULK, move |body| {
        body.contains("description") && seen.fetch_add(1, Ordering::SeqCst) + 1 == nth
    })
}

/// A transaction that holds a lock until it is dropped or released.
pub(super) struct Holder {
    pub(super) tx: sqlx::Transaction<'static, sqlx::Postgres>,
    pub(super) pid: i32,
}

impl Holder {
    pub(super) async fn new(pool: &PgPool) -> Holder {
        let mut tx = pool.begin().await.unwrap();
        let pid = sqlx::query_scalar("SELECT pg_backend_pid()")
            .fetch_one(&mut *tx)
            .await
            .unwrap();
        Holder { tx, pid }
    }

    pub(super) async fn project(pool: &PgPool, project: Uuid) -> Holder {
        let mut holder = Holder::new(pool).await;
        sqlx::query("SELECT id FROM projects WHERE id = $1 FOR UPDATE")
            .bind(project)
            .fetch_one(&mut *holder.tx)
            .await
            .unwrap();
        holder
    }

    /// Holds the run as `cancel` does while it works: a lane that wants to write waits for it.
    pub(super) async fn run(pool: &PgPool, run: Uuid) -> Holder {
        let mut holder = Holder::new(pool).await;
        sqlx::query("SELECT id FROM import_runs WHERE id = $1 FOR UPDATE")
            .bind(run)
            .fetch_one(&mut *holder.tx)
            .await
            .unwrap();
        holder
    }

    pub(super) async fn release(self) {
        self.tx.rollback().await.unwrap();
    }
}

/// Waits until `waiters` sessions are blocked by `holder_pid`, and fails when `answered` ends
/// first: a call that must wait for the transaction that is under way did not wait.
pub(super) async fn blocked_while_pending<T>(
    pool: &PgPool,
    holder_pid: i32,
    waiters: i64,
    answered: &tokio::task::JoinHandle<T>,
    what: &str,
) {
    for _ in 0..6000 {
        if answered.is_finished() {
            panic!("{what}");
        }
        let blocked: i64 = sqlx::query_scalar(
            "WITH RECURSIVE chain(pid) AS (
                 SELECT pid FROM pg_stat_activity WHERE $1 = ANY(pg_blocking_pids(pid))
                 UNION
                 SELECT a.pid FROM pg_stat_activity a JOIN chain c ON c.pid = ANY(pg_blocking_pids(a.pid))
             )
             SELECT count(*) FROM chain",
        )
        .bind(holder_pid)
        .fetch_one(pool)
        .await
        .unwrap();
        if blocked >= waiters {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("{waiters} sessions never became blocked by backend {holder_pid}");
}

pub(super) fn cancel_in_background(world: &World) -> tokio::task::JoinHandle<Result<(), AppError>> {
    let (pool, ws, run) = (world.pool.clone(), world.fx.workspace_id, world.run);
    tokio::spawn(async move { store::cancel_run(&pool, ws, run).await.map(|_| ()) })
}

/// Makes the claims of a lane that was stopped run out, without waiting for the clock.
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

/// Holds the first request of a thread job and starts a step. When `arrived` returns, the issues
/// are in, the sprints are done and a job waits for Jira, so the run is open. `release` lets
/// the job go on and waits for the step.
pub(super) struct ThreadHeld {
    held: super::support::mock_jira::Held,
    lane: tokio::task::JoinHandle<Result<StepResult, AppError>>,
}

impl ThreadHeld {
    pub(super) async fn start(world: &World) -> ThreadHeld {
        let held = world.mock.hold("GET /rest/api/3/issue/{key}/comment");
        let lane = tokio::spawn({
            let (state, source, user, run) = (
                world.state.clone(),
                world.source(),
                world.fx.user_id,
                world.run,
            );
            async move { run_step(&state, run, user, &source, &limits()).await }
        });
        held.arrived().await;
        ThreadHeld { held, lane }
    }

    pub(super) async fn release(self) -> StepResult {
        self.held.release();
        self.lane.await.unwrap().unwrap()
    }
}

pub(super) fn app_of(world: &World) -> Router {
    test_router(world.pool.clone())
}

// ---- the happy path ---------------------------------------------------------

#[tokio::test]
async fn a_run_imports_every_issue_with_its_comments_and_finishes() {
    // 18 issues: none has 19 or more comments, so every thread is complete.
    let world = World::started(18, false).await;
    // Issue 13 has 3 comments; the second one is restricted.
    let result = world.settle().await;
    assert_eq!(result.status, "finished");
    assert_eq!(world.run_status().await, "finished");

    let rows = world.rows().await;
    assert_eq!(rows.len(), 18);
    for (n, row) in &rows {
        assert_eq!(row.state, "created", "issue {n}: {row:?}");
        assert_eq!(row.comments_state, "done", "issue {n}");
        assert!(row.issue_id.is_some() && row.reason.is_none());
        assert!(!row.unknown_source);
    }
    // Numbers are Jira's, positions follow the order of the listing (newest first), the
    // statuses follow the mapping, and the reporter is the user who started the run.
    let issues = issue_rows(&world.pool, world.dest.id, world.fx.user_id).await;
    assert_eq!(issues.len(), 18);
    for issue in &issues {
        let n = issue.number as u64;
        assert_eq!(issue.key.as_deref(), Some(format!("KEY-{n}").as_str()));
        assert_eq!(issue.title, format!("Issue {n}"));
        assert_eq!(issue.position, (18 + 1 - n) as f64 * 1000.0);
        let status = ["To Do", "In Progress", "Done"][(n % 3) as usize];
        let column = [
            ("To Do", "Backlog"),
            ("In Progress", "Doing"),
            ("Done", "Done"),
        ]
        .iter()
        .find(|(jira, _)| *jira == status)
        .unwrap()
        .1;
        assert_eq!(issue.column, column);
        assert!(issue.by_importer, "the persons of the mock are no members");
        assert_eq!(issue.labels.is_empty(), !n.is_multiple_of(5));
        assert!(issue
            .description
            .as_deref()
            .unwrap()
            .contains(&format!("Description of KEY-{n}")));
        assert!(!issue.assigned, "nobody of the mock is a member");
    }
    assert_eq!(world.counter().await, 18);

    // Issue 13: comments 1 and 3 are stored, the restricted second one only counted.
    let issue = rows[&13].issue_id.unwrap();
    assert_eq!(rows[&13].restricted, 1);
    assert_eq!(
        comment_ids(&world.pool, issue).await,
        ["130001".to_string(), "130003".to_string()]
            .into_iter()
            .collect()
    );
    // Every complete thread adds up: stored + restricted + empty is Jira's total.
    for (n, row) in &rows {
        let stored: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM comments WHERE issue_id = $1 AND external_id IS NOT NULL",
        )
        .bind(row.issue_id.unwrap())
        .fetch_one(&world.pool)
        .await
        .unwrap();
        assert_eq!(
            stored + i64::from(row.restricted),
            comment_total(*n) as i64,
            "issue {n}"
        );
    }
    // Finished: the people go, and so does what is kept about restricted files.
    assert_eq!(
        super::sync_runs_step_test::people_count(&world.pool, world.run).await,
        0
    );
    assert!(rows.values().all(|row| row.comment_files.is_none()));
    let finished: Option<DateTime<Utc>> =
        sqlx::query_scalar("SELECT finished_at FROM import_runs WHERE id = $1")
            .bind(world.run)
            .fetch_one(&world.pool)
            .await
            .unwrap();
    assert!(finished.is_some());
    // A finished run does nothing more.
    let again = world.step().await.unwrap();
    assert_eq!((again.status.as_str(), again.units), ("finished", 0));
    world.finish().await;
}

#[tokio::test]
async fn a_run_with_nothing_to_import_finishes_on_its_first_step() {
    // An empty project goes straight to ready, and a start with no rows finishes the run: no
    // step is needed for that, and the next one only says so.
    let world = World::started(0, true).await;
    assert_eq!(world.run_status().await, "finished");
    let result = world.step().await.unwrap();
    assert_eq!(result.status, "finished");
    assert_eq!(result.units, 0);
    world.finish().await;

    // Every issue was skipped by the scan: also nothing to import.
    let world = World::ready_with(6, |mock| {
        mock.set(|s| s.deleted = (1..=6).collect());
    })
    .await;
    assert_eq!(world.states().await.get("skipped"), Some(&6));
    world.start(true).await;
    assert_eq!(world.run_status().await, "finished");
    assert_eq!(world.step().await.unwrap().status, "finished");
    world.finish().await;
}

#[tokio::test]
async fn a_run_whose_lane_stopped_at_the_end_finishes_on_the_next_step() {
    let world = World::started(5, false).await;
    assert_eq!(world.settle().await.status, "finished");
    // The last unit wrote everything and the lane died before it could finish the run.
    sqlx::query("UPDATE import_runs SET status = 'importing', finished_at = NULL WHERE id = $1")
        .bind(world.run)
        .execute(&world.pool)
        .await
        .unwrap();
    let result = world.step().await.unwrap();
    assert_eq!(result.status, "finished");
    assert_eq!(result.units, 0);
    world.finish().await;
}

#[tokio::test]
async fn open_threads_files_or_sprints_keep_the_run_importing_and_the_step_answers_without_units() {
    // Issue 20 has 20 comments, so its thread is read by a job once the issues are in. While
    // the job waits for Jira, the run stays open and another step has nothing to start.
    let world = World::started(21, false).await;
    let held = ThreadHeld::start(&world).await;
    assert_eq!(world.run_status().await, "importing");
    let rows = world.rows().await;
    assert_eq!(rows[&20].comments_state, "pending");
    assert_eq!(rows[&21].comments_state, "pending");
    assert_eq!(rows[&19].comments_state, "done");
    assert_eq!(world.states().await.get("created"), Some(&21));
    // Another step reads the second thread and then finds the first one taken.
    let other = world.step().await.unwrap();
    assert_eq!(
        (other.status.as_str(), other.units, other.wait_reason),
        ("importing", 1, Some("busy"))
    );
    let again = world.step().await.unwrap();
    assert_eq!(
        (again.status.as_str(), again.units, again.wait_reason),
        ("importing", 0, Some("busy"))
    );
    // The files that restricted comments embed stay until the run ends: only issues whose
    // thread was read have them, the others say that it was not read yet.
    assert!(rows[&19].comment_files.is_some());
    assert!(rows[&20].comment_files.is_none());
    held.release().await;
    assert_eq!(world.settle().await.status, "finished");
    world.finish().await;

    // A file that is being downloaded keeps a run open.
    let _storage = ScratchStorage::new().await;
    let world = World::started(5, true).await;
    let held = world.mock.hold("GET /rest/api/3/attachment/content/{id}");
    let short = StepLimits {
        total: Duration::from_secs(2),
        ..limits()
    };
    let busy = run_step(
        &world.state,
        world.run,
        world.fx.user_id,
        &world.source(),
        &short,
    )
    .await
    .unwrap();
    assert_eq!(
        (busy.status.as_str(), busy.wait_reason),
        ("importing", Some("busy"))
    );
    let files: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM import_run_files WHERE run_id = $1 AND state = 'pending'",
    )
    .bind(world.run)
    .fetch_one(&world.pool)
    .await
    .unwrap();
    assert!(files > 0);
    held.release();
    assert_eq!(world.settle().await.status, "finished");
    world.finish().await;

    // Open files keep a run open without a download too, and so do sprints that are still to be
    // done.
    let world = World::started(5, true).await;
    settle_without_downloads(&world).await;
    assert_eq!(world.run_status().await, "importing");
    sqlx::query("UPDATE import_run_files SET state = 'done' WHERE run_id = $1")
        .bind(world.run)
        .execute(&world.pool)
        .await
        .unwrap();
    sqlx::query("UPDATE import_runs SET sprints_state = 'pending' WHERE id = $1")
        .bind(world.run)
        .execute(&world.pool)
        .await
        .unwrap();
    // A step does the sprints now. While that is held up the run stays open; after it, it ends.
    let holder = Holder::project(&world.pool, world.dest.id).await;
    let held_up = run_step(
        &world.state,
        world.run,
        world.fx.user_id,
        &world.source(),
        &short,
    )
    .await
    .unwrap();
    assert_eq!(held_up.status, "importing");
    holder.release().await;
    assert_eq!(world.settle().await.status, "finished");
    world.finish().await;
}

#[tokio::test]
async fn the_comments_state_follows_what_jira_embedded() {
    // 19 comments are complete, 20 and 21 may be cut short. Issues with none are complete. The
    // threads that may be cut short are read once the issues are in: the first read is held.
    let world = World::started(30, false).await;
    let held = ThreadHeld::start(&world).await;
    let rows = world.rows().await;
    for (n, row) in &rows {
        let expected = if comment_total(*n) >= 20 {
            "pending"
        } else {
            "done"
        };
        assert_eq!(row.comments_state, expected, "issue {n}");
        if expected == "pending" {
            let stored: i64 =
                sqlx::query_scalar("SELECT count(*) FROM comments WHERE issue_id = $1")
                    .bind(row.issue_id.unwrap())
                    .fetch_one(&world.pool)
                    .await
                    .unwrap();
            assert_eq!(
                stored, 0,
                "issue {n}: nothing of an unread thread is stored"
            );
        }
    }
    held.release().await;
    world.settle().await;
    assert!(world
        .rows()
        .await
        .values()
        .all(|row| row.comments_state == "done"));
    world.finish().await;

    // Server runs have no comments and no files: nothing was asked for.
    let mut world = World::bare(12, |mock| mock.set(|s| s.cloud = false)).await;
    world.read(JiraApi::Server).await;
    world.start(true).await;
    world.settle().await;
    let rows = world.rows().await;
    assert_eq!(rows.len(), 12);
    assert!(rows
        .values()
        .all(|row| row.state == "created" && row.comments_state == "none"));
    let files: i64 = sqlx::query_scalar("SELECT count(*) FROM import_run_files WHERE run_id = $1")
        .bind(world.run)
        .fetch_one(&world.pool)
        .await
        .unwrap();
    assert_eq!(files, 0);
    assert_eq!(world.run_status().await, "finished");
    world.finish().await;
}

// ---- the same result as the single import ---------------------------------------------

#[derive(Debug, PartialEq)]
struct Snapshot {
    issues: Vec<IssueRow>,
    comments: Vec<CommentRow>,
    counter: i32,
    /// Result per Jira key, as the single import reports it.
    outcomes: BTreeMap<String, String>,
}

/// The state of a run's destination project once the run has imported.
async fn run_snapshot(world: &World) -> (Snapshot, BTreeSet<String>) {
    let done: BTreeSet<String> = sqlx::query_scalar(
        "SELECT external_id FROM import_run_issues WHERE run_id = $1 AND comments_state = 'done'",
    )
    .bind(world.run)
    .fetch_all(&world.pool)
    .await
    .unwrap()
    .into_iter()
    .collect();
    let outcomes: BTreeMap<String, String> = sqlx::query_as::<_, (String, String)>(
        "SELECT external_id, state FROM import_run_issues
         WHERE run_id = $1 AND external_id IS NOT NULL",
    )
    .bind(world.run)
    .fetch_all(&world.pool)
    .await
    .unwrap()
    .into_iter()
    .collect();
    let snapshot = Snapshot {
        issues: issue_rows(&world.pool, world.dest.id, world.fx.user_id).await,
        comments: comment_rows(&world.pool, world.dest.id, world.fx.user_id, &done).await,
        counter: world.counter().await,
        outcomes,
    };
    (snapshot, done)
}

/// What the single import and `copy_comments` make of the same mock project, for the issues
/// whose threads `copy_keys` names (the run leaves the long ones to a later phase).
async fn single_snapshot(world: &World, copy_keys: &BTreeSet<String>) -> Snapshot {
    let client = reqwest::Client::new();
    let preview = preview_jira_with_client(&client, world.mock.base(), Some(EMAIL), TOKEN, "KEY")
        .await
        .unwrap();
    let request = world.dest.request();
    // Jira lists the newest issue first, as the run does, and the single import numbers the
    // positions in the order it is given. The mock's search without an order is ascending.
    let mut issues = preview.issues.clone();
    issues.reverse();
    let body = json!({
        "target_project_id": world.dest.id,
        "source_id": preview.source_id,
        "project_name": "Destination",
        "project_key": "KEY",
        "status_mapping": {
            "workflow_revision": request.status_mapping.workflow_revision,
            "status_ids": request.status_mapping.status_ids,
        },
        "issues": issues,
        "keep_source_ids": true,
    });
    let answer = json_request(
        &app_of(world),
        &world.fx.token,
        Method::POST,
        &format!("/api/v1/workspaces/{}/sync/import", world.fx.workspace_id),
        body,
        StatusCode::OK,
    )
    .await;
    let mut outcomes = BTreeMap::new();
    for outcome in answer["outcomes"].as_array().unwrap() {
        let key = outcome["external_id"].as_str().unwrap().to_string();
        let result = outcome["result"].as_str().unwrap();
        // The run says `created` and `updated` and `skipped`, as the single import does.
        outcomes.insert(key.clone(), result.to_string());
        if copy_keys.contains(&key) {
            let issue: Uuid = outcome["issue_id"].as_str().unwrap().parse().unwrap();
            copy_comments(
                &world.pool,
                world.fx.workspace_id,
                world.fx.user_id,
                issue,
                &key,
                &client,
                world.mock.base(),
                &JiraAuth {
                    email: Some(EMAIL),
                    token: TOKEN,
                },
                &ReadLimits::default(),
            )
            .await
            .unwrap();
        }
    }
    Snapshot {
        issues: issue_rows(&world.pool, world.dest.id, world.fx.user_id).await,
        comments: comment_rows(&world.pool, world.dest.id, world.fx.user_id, copy_keys).await,
        counter: world.counter().await,
        outcomes,
    }
}

/// Issues the destination already has: a plain one that a Jira number collides with, one that
/// an earlier import made (matched by its key), and one far away.
async fn add_the_usual_existing(world: &World) {
    world.existing(3, None, "Backlog").await;
    world.existing(10, Some("KEY-10"), "Doing").await;
    world.existing(1000, None, "Done").await;
}

/// The mock project the comparisons use: 130 issues, labels, comments, restricted comments,
/// threads of 19, 20 and 21 comments, files.
const COMPARED: u64 = 130;

#[derive(Clone, Copy, Debug)]
enum Interruption {
    None,
    BeforeJira,
    BeforeCommit,
    AfterCommit,
}

/// Imports the whole run, a lane being stopped at the given moment and a new one finishing.
async fn import_run(world: &World, interruption: Interruption) {
    let source = Arc::new(world.source());
    let spawn_step = || {
        tokio::spawn({
            let (state, source, user, run) = (
                world.state.clone(),
                source.clone(),
                world.fx.user_id,
                world.run,
            );
            async move { run_step(&state, run, user, &source, &limits()).await }
        })
    };
    match interruption {
        Interruption::None => {}
        Interruption::BeforeJira => {
            let held = hold_full_fetch(&world.mock);
            let lane = spawn_step();
            held.arrived().await;
            lane.abort();
            let _ = lane.await;
            assert!(claimed_rows(&world.pool, world.run).await > 0);
            expire_claims(&world.pool, world.run).await;
        }
        Interruption::BeforeCommit => {
            // The write waits for the project, so the lane is stopped before it can commit.
            let holder = Holder::project(&world.pool, world.dest.id).await;
            let lane = spawn_step();
            wait_until_blocked_by(&world.pool, holder.pid, 1).await;
            lane.abort();
            let _ = lane.await;
            holder.release().await;
            expire_claims(&world.pool, world.run).await;
            assert_eq!(
                world.states().await.get("created"),
                None,
                "nothing was committed"
            );
        }
        Interruption::AfterCommit => {
            // The first unit commits; the lane is stopped while it reads for the second.
            let held = hold_nth_full_fetch(&world.mock, 2);
            let lane = spawn_step();
            held.arrived().await;
            lane.abort();
            let _ = lane.await;
            assert!(world.states().await.get("created").copied().unwrap_or(0) > 0);
            expire_claims(&world.pool, world.run).await;
        }
    }
    world.settle().await;
}

/// Equal lists, or the first place where they differ.
fn assert_same<T: std::fmt::Debug + PartialEq>(run: &[T], single: &[T], what: &str) {
    assert_eq!(run.len(), single.len(), "{what}: how many");
    if let Some(at) = (0..run.len()).find(|at| run[*at] != single[*at]) {
        panic!(
            "{what}: row {at} differs\n run:    {:?}\n single: {:?}",
            run[at], single[at]
        );
    }
}

/// The run and the single import, each in a workspace of its own, give the same issues.
async fn compare_with_the_single_import(batch: i16, existing: bool, interruption: Interruption) {
    let run_world = World::ready(COMPARED).await;
    if existing {
        add_the_usual_existing(&run_world).await;
    }
    run_world.start(false).await;
    run_world.set_batch_size(batch).await;
    import_run(&run_world, interruption).await;
    let (from_run, done) = run_snapshot(&run_world).await;

    let single_world = World::ready_with(COMPARED, |_| {}).await;
    if existing {
        add_the_usual_existing(&single_world).await;
    }
    // Both runs came from the same site, so their source is the same as the preview's.
    let from_single = single_snapshot(&single_world, &done).await;

    assert!(
        done.len() > 100,
        "most threads are complete: {} of {COMPARED}",
        done.len()
    );
    assert_same(
        &from_run.issues,
        &from_single.issues,
        &format!("issues, batch {batch}"),
    );
    assert_same(
        &from_run.comments,
        &from_single.comments,
        &format!("comments, batch {batch}"),
    );
    assert_eq!(from_run.counter, from_single.counter, "batch {batch}");
    assert_eq!(from_run.outcomes, from_single.outcomes, "batch {batch}");
    assert!(!from_run.comments.is_empty());
    if existing {
        // The plain issue that a Jira number collided with was moved out of the way, and the
        // issue of an earlier import was updated in place.
        let moved = from_run
            .issues
            .iter()
            .find(|issue| issue.title == "Existing 3")
            .unwrap();
        assert!(moved.number > 3, "moved to {}", moved.number);
        assert_eq!(from_run.outcomes["KEY-10"], "updated");
        assert_eq!(from_run.outcomes["KEY-11"], "created");
    }
    run_world.finish().await;
    single_world.finish().await;
}

#[tokio::test]
async fn run_matches_single_import_for_batch_sizes_1_7_100() {
    for batch in [1, 7, 100] {
        // Once into an empty project, once as a re-import with moves and updates.
        compare_with_the_single_import(batch, false, Interruption::None).await;
        compare_with_the_single_import(batch, true, Interruption::None).await;
    }
}

#[tokio::test]
async fn an_interrupted_run_matches_the_single_import() {
    for interruption in [
        Interruption::BeforeJira,
        Interruption::BeforeCommit,
        Interruption::AfterCommit,
    ] {
        compare_with_the_single_import(7, true, interruption).await;
    }
}

#[tokio::test]
async fn interrupted_run_continues_without_duplicates() {
    for interruption in [
        Interruption::BeforeJira,
        Interruption::BeforeCommit,
        Interruption::AfterCommit,
    ] {
        let world = World::started(60, false).await;
        world.set_batch_size(10).await;
        import_run(&world, interruption).await;
        assert_eq!(
            world.states().await.get("created"),
            Some(&60),
            "{interruption:?}"
        );
        assert_eq!(world.issue_count().await, 60);
        let numbers: Vec<i64> = sqlx::query_scalar(
            "SELECT count(DISTINCT issue_number) FROM issues WHERE project_id = $1",
        )
        .bind(world.dest.id)
        .fetch_all(&world.pool)
        .await
        .unwrap();
        assert_eq!(numbers, [60]);
        assert_eq!(world.attempts().await, 0, "an interruption charges nobody");
        assert_eq!(claimed_rows(&world.pool, world.run).await, 0);
        world.finish().await;
    }
}

// ---- one issue, one savepoint ------------------------------------------------------------

#[tokio::test]
async fn failed_batch_keeps_earlier_batches() {
    let world = World::started(30, false).await;
    world.set_batch_size(10).await;
    // After the scan Jira can no longer read issue 5 (the last rows): batches that hold it fail.
    world.mock.set(|s| s.fail_ids = [5].into_iter().collect());
    for _ in 0..60 {
        match world.step().await {
            Ok(result) if result.units == 0 && result.wait_seconds == 0 => break,
            Ok(_) | Err(AppError::SourceUnavailable) => {}
            Err(other) => panic!("{other:?}"),
        }
    }
    // Everything but issue 5 is in; the batches that came first were never undone.
    let states = world.states().await;
    assert_eq!(states.get("created"), Some(&29));
    assert_eq!(states.get("failed"), Some(&1));
    let rows = world.rows().await;
    assert_eq!(rows[&5].state, "failed");
    assert!(rows[&5]
        .reason
        .as_deref()
        .is_some_and(|reason| !reason.contains("LEAK") && !reason.is_empty()));
    assert_eq!(world.issue_count().await, 29);
    assert_eq!(claimed_rows(&world.pool, world.run).await, 0);
    world.finish().await;
}

#[tokio::test]
async fn one_refused_issue_does_not_stop_its_batch() {
    let world = World::ready_with(18, |mock| {
        // Issue 15 has a label the column of a label cannot hold.
        let rule: LabelRule = Arc::new(|n| {
            if n == 15 {
                vec!["fine".into(), "x".repeat(65)]
            } else if n % 5 == 0 {
                vec!["backend".into()]
            } else {
                vec![]
            }
        });
        mock.set(|s| s.labels = Some(rule));
    })
    .await;
    // The destination already has issue 3 in a column that the workflow does not let it
    // leave for the mapped one (To Do is mapped to Backlog).
    let existing = world.existing(3, Some("KEY-3"), "Doing").await;
    let (doing, done) = (world.column("Doing").await, world.column("Done").await);
    sqlx::query("UPDATE projects SET transitions = $1 WHERE id = $2")
        .bind(json!([[doing, done]]))
        .bind(world.dest.id)
        .execute(&world.pool)
        .await
        .unwrap();
    world.start(false).await;
    world.set_batch_size(100).await;
    world.settle().await;

    let rows = world.rows().await;
    assert_eq!(rows[&3].state, "failed");
    assert_eq!(rows[&3].reason.as_deref(), Some(TRANSITION));
    assert_eq!(rows[&15].state, "failed");
    assert_eq!(rows[&15].reason.as_deref(), Some(LABEL_TOO_LONG));
    let others = rows.iter().filter(|(n, _)| **n != 3 && **n != 15);
    assert!(
        others.clone().count() == 16 && others.into_iter().all(|(_, row)| row.state == "created")
    );
    // The failed issues changed nothing: the existing one stayed where it was, and the issue
    // with the long label was not written.
    let column: Uuid = sqlx::query_scalar("SELECT status_id FROM issues WHERE id = $1")
        .bind(existing)
        .fetch_one(&world.pool)
        .await
        .unwrap();
    assert_eq!(column, doing);
    assert_eq!(
        sqlx::query_scalar::<_, i64>(
            "SELECT count(*) FROM issues WHERE project_id = $1 AND external_id = 'KEY-15'"
        )
        .bind(world.dest.id)
        .fetch_one(&world.pool)
        .await
        .unwrap(),
        0
    );
    // The name that is too long is left out of the labels of the batch, the others are made.
    let names: Vec<String> =
        sqlx::query_scalar("SELECT name FROM labels WHERE workspace_id = $1 ORDER BY name")
            .bind(world.fx.workspace_id)
            .fetch_all(&world.pool)
            .await
            .unwrap();
    assert_eq!(names, ["backend", "fine"]);
    assert_eq!(world.run_status().await, "finished");
    let text = rows
        .values()
        .filter_map(|row| row.reason.clone())
        .collect::<Vec<_>>()
        .join(" ");
    assert!(!text.to_lowercase().contains("violates") && !text.contains("varying"));
    world.finish().await;
}

#[tokio::test]
async fn a_comment_the_database_cannot_store_leaves_the_issue_imported_and_the_thread_pending() {
    let world = World::ready_with(8, |mock| {
        // Issue 3 has three comments; the second one holds a character no text column stores.
        mock.set(|s| {
            s.comment_texts.insert((3, 2), "bad\u{0}text".into());
        });
    })
    .await;
    world.start(false).await;
    // The thread that came with the issue is not written: it is read again by a job, whose
    // first request is held here.
    let held = ThreadHeld::start(&world).await;
    let rows = world.rows().await;
    assert_eq!(rows[&3].state, "created", "{:?}", rows[&3]);
    assert_eq!(rows[&3].comments_state, "pending");
    assert!(rows[&3].comment_files.is_none());
    let stored = comment_ids(&world.pool, rows[&3].issue_id.unwrap()).await;
    assert!(
        stored.is_empty(),
        "the thread is written whole or not at all: {stored:?}"
    );
    // The others are not touched by it.
    assert_eq!(rows[&4].comments_state, "done");
    held.release().await;
    world.settle().await;
    // Read again, it cannot be stored either: it fails, and the issue stays as it was.
    let rows = world.rows().await;
    assert_eq!(rows[&3].state, "created");
    assert_eq!(rows[&3].comments_state, "failed");
    assert!(comment_ids(&world.pool, rows[&3].issue_id.unwrap())
        .await
        .is_empty());
    assert_eq!(world.states().await.get("created"), Some(&8));
    world.finish().await;
}

#[tokio::test]
async fn the_labels_of_a_batch_are_created_once_in_their_own_transaction() {
    let world = World::started(40, false).await;
    world.set_batch_size(40).await;
    world.settle().await;
    let labels: Vec<String> =
        sqlx::query_scalar("SELECT name FROM labels WHERE workspace_id = $1 ORDER BY name")
            .bind(world.fx.workspace_id)
            .fetch_all(&world.pool)
            .await
            .unwrap();
    assert_eq!(labels, ["backend", "urgent"]);
    let attached: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM issue_labels il JOIN issues i ON i.id = il.issue_id
         WHERE i.project_id = $1",
    )
    .bind(world.dest.id)
    .fetch_one(&world.pool)
    .await
    .unwrap();
    assert_eq!(attached, 8 * 2, "issues 5, 10, ... 40 have both");
    world.finish().await;
}

// ---- what changed since the scan ----------------------------------------------------------

#[tokio::test]
async fn deleted_and_moved_issues_are_skipped_with_a_reason() {
    let world = World::started(18, false).await;
    world.mock.set(|s| {
        s.deleted = [5].into_iter().collect();
        s.moved = [8].into_iter().collect();
        s.renamed = [11].into_iter().collect();
    });
    world.settle().await;
    let rows = world.rows().await;
    assert_eq!(rows[&5].state, "skipped");
    assert_eq!(rows[&5].reason.as_deref(), Some(NO_LONGER));
    assert_eq!(rows[&8].state, "skipped");
    assert_eq!(rows[&8].reason.as_deref(), Some(MOVED));
    assert_eq!(rows[&11].state, "skipped");
    assert_eq!(
        rows[&11].reason.as_deref(),
        Some(MOVED),
        "the key is not the one that was scanned"
    );
    for n in [5, 8, 11] {
        assert!(
            rows[&n].issue_id.is_none() && rows[&n].comments_state == "none",
            "issue {n}"
        );
    }
    assert_eq!(world.states().await.get("created"), Some(&15));
    assert_eq!(world.issue_count().await, 15);
    assert_eq!(world.run_status().await, "finished");
    world.finish().await;

    // Jira no longer says which project the issues are in.
    let world = World::started(6, false).await;
    world.mock.set(|s| s.omit_project = true);
    world.settle().await;
    let rows = world.rows().await;
    assert!(rows
        .values()
        .all(|row| row.state == "skipped" && row.reason.as_deref() == Some(PROJECT_UNKNOWN)));
    assert_eq!(world.issue_count().await, 0);
    world.finish().await;
}

#[tokio::test]
async fn unmapped_new_status_uses_the_scanned_one() {
    let world = World::started(9, false).await;
    // Issue 3 was "To Do" when it was scanned, and is "Brand New" now: no column is mapped to
    // that. Issue 4 was "In Progress" and is "Done" now, which is mapped.
    world.mock.set(|s| {
        s.status_names.insert(3, "Brand New".into());
        s.status_names.insert(4, "Done".into());
    });
    world.settle().await;
    let columns: BTreeMap<String, String> =
        issue_rows(&world.pool, world.dest.id, world.fx.user_id)
            .await
            .into_iter()
            .map(|issue| (issue.key.unwrap(), issue.column))
            .collect();
    assert_eq!(columns["KEY-3"], "Backlog", "the status of the scan");
    assert_eq!(
        columns["KEY-4"], "Done",
        "the status read now, as it is mapped"
    );
    assert_eq!(columns["KEY-5"], "Done");
    assert_eq!(world.states().await.get("created"), Some(&9));
    world.finish().await;
}

#[tokio::test]
async fn an_issue_the_row_updates_that_was_deleted_after_the_start_fails_and_takes_no_number() {
    let world = World::ready(12).await;
    // KEY-4 exists already, so its row plans an update and no number.
    let existing = world.existing(4, Some("KEY-4"), "Backlog").await;
    world.start(false).await;
    assert_eq!(
        sqlx::query_scalar::<_, Option<i32>>(
            "SELECT planned_number FROM import_run_issues WHERE run_id = $1 AND source_issue_id = $2"
        )
        .bind(world.run)
        .bind(issue_id(4))
        .fetch_one(&world.pool)
        .await
        .unwrap(),
        None
    );
    let counter = world.counter().await;
    // Somebody deletes it before the row is reached.
    sqlx::query("DELETE FROM issues WHERE id = $1")
        .bind(existing)
        .execute(&world.pool)
        .await
        .unwrap();
    world.settle().await;
    let rows = world.rows().await;
    assert_eq!(rows[&4].state, "failed");
    assert_eq!(rows[&4].reason.as_deref(), Some(REMOVED));
    assert_eq!(rows[&4].comments_state, "none");
    assert_eq!(world.states().await.get("created"), Some(&11));
    let taken: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM issues WHERE project_id = $1 AND external_id = 'KEY-4'",
    )
    .bind(world.dest.id)
    .fetch_one(&world.pool)
    .await
    .unwrap();
    assert_eq!(taken, 0, "no number outside the plan was taken");
    assert_eq!(world.counter().await, counter);
    let highest: i32 =
        sqlx::query_scalar("SELECT max(issue_number) FROM issues WHERE project_id = $1")
            .bind(world.dest.id)
            .fetch_one(&world.pool)
            .await
            .unwrap();
    assert!(highest <= counter);
    world.finish().await;
}

// ---- comments ---------------------------------------------------------------------------------

#[tokio::test]
async fn restricted_embedded_comment_is_not_stored_and_old_copy_is_deleted() {
    let world = World::ready_with(30, |mock| {
        // Issue 7 has two comments, the second one an internal note of a service desk.
        mock.set(|s| {
            s.internal_notes.insert((7, 2));
            s.comment_media
                .insert((13, 1), vec!["public.png".into(), "both.png".into()]);
            s.comment_media
                .insert((13, 2), vec!["secret.png".into(), "both.png".into()]);
        });
    })
    .await;
    // A copy of the restricted comment 2 of issue 13 and of the note 2 of issue 7 from an
    // earlier import, and a comment Jira no longer has.
    let thirteen = world.existing(13, Some("KEY-13"), "Backlog").await;
    let seven = world.existing(7, Some("KEY-7"), "Backlog").await;
    for (issue, id) in [(thirteen, "130002"), (thirteen, "130999"), (seven, "70002")] {
        sqlx::query(
            "INSERT INTO comments (issue_id, author_id, body, external_id) VALUES ($1, $2, 'old copy', $3)",
        )
        .bind(issue)
        .bind(world.fx.user_id)
        .bind(id)
        .execute(&world.pool)
        .await
        .unwrap();
    }
    world.start(false).await;
    // The run stays open while the first long thread is read (held), so what the file phase
    // needs from the comments is still there.
    let held = ThreadHeld::start(&world).await;

    let rows = world.rows().await;
    assert_eq!(
        (rows[&13].state.as_str(), rows[&13].restricted),
        ("updated", 1)
    );
    assert_eq!(
        comment_ids(&world.pool, thirteen).await,
        ["130001".to_string(), "130003".to_string()]
            .into_iter()
            .collect(),
        "the restricted copy and the one Jira no longer has are gone"
    );
    assert_eq!(
        (rows[&7].state.as_str(), rows[&7].restricted),
        ("updated", 1)
    );
    assert_eq!(
        comment_ids(&world.pool, seven).await,
        ["70001".to_string()].into_iter().collect(),
        "an internal note is as restricted as a comment with a visibility"
    );
    // No text of a restricted comment is anywhere in the issue's comments.
    let leaked: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM comments c JOIN issues i ON i.id = c.issue_id
         WHERE i.project_id = $1 AND (c.body LIKE '%Comment 2 of KEY-13%' OR c.body LIKE '%Comment 2 of KEY-7%')",
    )
    .bind(world.dest.id)
    .fetch_one(&world.pool)
    .await
    .unwrap();
    assert_eq!(leaked, 0);
    // What the file phase needs: the files of the restricted comment, the ones a public comment
    // uses too and every name used publicly, per issue, in the shape the comments request gives.
    assert_eq!(
        rows[&13].comment_files,
        Some(json!({
            "restricted_files": ["secret.png"],
            "restricted_files_also_public": ["both.png"],
            "restricted_unnamed": false,
            // The names public comments use, which a restricted comment that names a file
            // matching none of the issue's files makes the only way to tell public files.
            "public_files": ["both.png", "public.png"],
        }))
    );
    assert_eq!(
        rows[&7].comment_files,
        Some(json!({
            "restricted_files": [],
            "restricted_files_also_public": [],
            "restricted_unnamed": false,
            "public_files": [],
        }))
    );
    // The run says how many it left out, and the run's answers say nothing else about them.
    let json = get_run(&app_of(&world), &world.fx, world.run).await;
    assert_eq!(
        json["comments"]["restricted"], 2,
        "the comment of issue 13 and the note of issue 7"
    );
    held.release().await;
    world.finish().await;
}

#[tokio::test]
async fn comments_that_the_bulk_answer_does_not_mark_as_restricted_are_stored_as_public() {
    // This documents what happens when Jira's bulk fetch leaves `visibility` out of embedded
    // comments (the mock's `bulk_visibility` switch): they look public, so a restricted
    // comment is stored. The import cannot tell, which is why the live check of that answer
    // has to pass before the import is released.
    let world = World::ready_with(13, |mock| mock.set(|s| s.bulk_visibility = false)).await;
    world.start(false).await;
    world.settle().await;
    let rows = world.rows().await;
    assert_eq!(rows[&13].restricted, 0);
    assert_eq!(
        comment_ids(&world.pool, rows[&13].issue_id.unwrap())
            .await
            .len(),
        3,
        "comment 2 of issue 13 is restricted in Jira and stored here"
    );
    // The same project with the switch on does leave it out.
    world.finish().await;
    let world = World::started(13, false).await;
    world.settle().await;
    let rows = world.rows().await;
    assert_eq!(rows[&13].restricted, 1);
    assert_eq!(
        comment_ids(&world.pool, rows[&13].issue_id.unwrap())
            .await
            .len(),
        2
    );
    world.finish().await;
}

#[tokio::test]
async fn every_outcome_adds_up_to_the_listed_ids() {
    let world = World::started(60, false).await;
    world.mock.set(|s| {
        s.deleted = [4, 40].into_iter().collect();
        s.moved = [9].into_iter().collect();
        s.renamed = [10].into_iter().collect();
    });
    world.settle().await;
    let states = world.states().await;
    let total: i64 = states.values().sum();
    assert_eq!(total, 60, "{states:?}");
    assert_eq!(
        states.get("pending"),
        None,
        "nothing is left open: {states:?}"
    );
    assert_eq!(states.get("created"), Some(&56));
    assert_eq!(states.get("skipped"), Some(&4));
    assert_eq!(claimed_rows(&world.pool, world.run).await, 0);
    let rows = world.rows().await;
    assert!(rows
        .values()
        .filter(|row| row.state == "skipped" || row.state == "failed")
        .all(|row| row
            .reason
            .as_deref()
            .is_some_and(|reason| !reason.is_empty())));
    // For every complete thread: stored + restricted + empty is the number Jira reports.
    for (n, row) in rows.iter().filter(|(_, row)| row.comments_state == "done") {
        let stored: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM comments WHERE issue_id = $1 AND external_id IS NOT NULL",
        )
        .bind(row.issue_id.unwrap())
        .fetch_one(&world.pool)
        .await
        .unwrap();
        assert_eq!(
            stored + i64::from(row.restricted),
            comment_total(*n) as i64,
            "issue {n}"
        );
    }
    world.finish().await;
}

// ---- files ---------------------------------------------------------------------------------------

#[tokio::test]
async fn the_files_of_created_and_updated_issues_are_recorded_in_jiras_order_once() {
    let _storage = ScratchStorage::new().await;
    let world = World::ready(14).await;
    // Issue 12 has two files called image.png, issue 7 one called spec.pdf.
    world.existing(12, Some("KEY-12"), "Backlog").await;
    world.start(true).await;
    world.mock.set(|s| s.deleted = [1].into_iter().collect());
    settle_without_downloads(&world).await;
    let rows = world.rows().await;
    assert_eq!(rows[&12].state, "updated");
    assert_eq!(rows[&1].state, "skipped");

    let files = || async {
        sqlx::query_as::<_, (i32, String, i32, String, i64, Option<String>, String)>(
            "SELECT f.seq, f.source_file_id, f.position, f.filename, f.size, f.mime_type, f.state
             FROM import_run_files f WHERE f.run_id = $1 ORDER BY f.seq, f.position",
        )
        .bind(world.run)
        .fetch_all(&world.pool)
        .await
        .unwrap()
    };
    let first = files().await;
    // n = 12 and 6 have two files each, n = 13 and 7 and 1 one each; issue 1 was skipped.
    let by_issue: BTreeMap<u64, Vec<(i32, String)>> =
        first.iter().fold(BTreeMap::new(), |mut map, file| {
            let n = 14 + 1 - file.0 as u64;
            map.entry(n).or_default().push((file.2, file.3.clone()));
            map
        });
    assert_eq!(by_issue.keys().copied().collect::<Vec<_>>(), [6, 7, 12, 13]);
    assert_eq!(
        by_issue[&12],
        [(0, "image.png".to_string()), (1, "image.png".to_string())]
    );
    assert_eq!(by_issue[&7], [(0, "spec.pdf".to_string())]);
    let twelve = first.iter().find(|file| file.1 == "1201").unwrap();
    assert_eq!((twelve.2, twelve.4), (0, 1201 % 50 + 1));
    assert!(first.iter().all(|file| file.6 == "pending"));

    // The same row imported again repeats nothing, and a file that is done stays done.
    sqlx::query(
        "UPDATE import_run_files SET state = 'done' WHERE run_id = $1 AND source_file_id = '1201'",
    )
    .bind(world.run)
    .execute(&world.pool)
    .await
    .unwrap();
    sqlx::query(
        "UPDATE import_run_issues SET state = 'pending', issue_id = NULL
         WHERE run_id = $1 AND source_issue_id = $2",
    )
    .bind(world.run)
    .bind(issue_id(12))
    .execute(&world.pool)
    .await
    .unwrap();
    world.settle().await;
    let second = files().await;
    assert_eq!(second.len(), first.len());
    assert_eq!(
        second.iter().find(|file| file.1 == "1201").unwrap().6,
        "done"
    );
    assert_eq!(world.rows().await[&12].state, "updated");
    world.finish().await;
}

/// Steps until the issues are in and every file was looked at, and starts no download: the files
/// are as the issue phase recorded them.
async fn settle_without_downloads(world: &World) {
    let limits = StepLimits {
        file_jobs_per_run: 0,
        ..limits()
    };
    for _ in 0..200 {
        run_step(
            &world.state,
            world.run,
            world.fx.user_id,
            &world.source(),
            &limits,
        )
        .await
        .unwrap();
        let open: i64 = sqlx::query_scalar(
            "SELECT (SELECT count(*) FROM import_run_issues WHERE run_id = $1 AND state = 'pending')
                  + (SELECT count(*) FROM import_run_files WHERE run_id = $1 AND NOT checked)",
        )
        .bind(world.run)
        .fetch_one(&world.pool)
        .await
        .unwrap();
        if open == 0 {
            return;
        }
    }
    panic!("the issues were never imported");
}

// ---- lanes, claims, cancel ----------------------------------------------------------------------

#[tokio::test]
async fn four_lanes_import_every_issue_exactly_once() {
    let world = World::started(400, false).await;
    world.set_batch_size(10).await;
    let source = Arc::new(world.source());
    let lanes: Vec<_> = (0..4)
        .map(|_| {
            let (state, source, user, run) = (
                world.state.clone(),
                source.clone(),
                world.fx.user_id,
                world.run,
            );
            tokio::spawn(async move {
                for _ in 0..4000 {
                    let result = run_step(&state, run, user, &source, &limits())
                        .await
                        .unwrap();
                    if result.units == 0 && result.wait_seconds == 0 {
                        return;
                    }
                    if result.wait_seconds > 0 {
                        tokio::time::sleep(Duration::from_millis(10)).await;
                    }
                }
                panic!("a lane never finished");
            })
        })
        .collect();
    for lane in lanes {
        lane.await.unwrap();
    }
    assert_eq!(world.states().await.get("created"), Some(&400));
    assert_eq!(
        world.run_status().await,
        "finished",
        "the threads of 20 comments or more were read as well"
    );
    assert_eq!(world.issue_count().await, 400);
    let distinct: i64 =
        sqlx::query_scalar("SELECT count(DISTINCT issue_number) FROM issues WHERE project_id = $1")
            .bind(world.dest.id)
            .fetch_one(&world.pool)
            .await
            .unwrap();
    assert_eq!(distinct, 400);
    // Every issue was read in full exactly once.
    let fetched = full_fetches(&world.mock);
    assert_eq!(fetched.len(), 400);
    assert_eq!(fetched.iter().collect::<HashSet<_>>().len(), 400);
    // Comments were written once: no external id twice, and the sums hold.
    let duplicates: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM (SELECT c.issue_id, c.external_id FROM comments c
            JOIN issues i ON i.id = c.issue_id WHERE i.project_id = $1 AND c.external_id IS NOT NULL
            GROUP BY 1, 2 HAVING count(*) > 1) d",
    )
    .bind(world.dest.id)
    .fetch_one(&world.pool)
    .await
    .unwrap();
    assert_eq!(duplicates, 0);
    world.finish().await;
}

#[tokio::test]
async fn a_stale_lane_writes_nothing() {
    let world = World::started(30, false).await;
    world.set_batch_size(10).await;
    // Lane A claims rows and is held while it reads from Jira.
    let held = hold_nth_full_fetch(&world.mock, 1);
    let source = Arc::new(world.source());
    let lane = tokio::spawn({
        let (state, source, user, run) = (
            world.state.clone(),
            source.clone(),
            world.fx.user_id,
            world.run,
        );
        async move { run_step(&state, run, user, &source, &limits()).await }
    });
    held.arrived().await;
    let claimed = claimed_rows(&world.pool, world.run).await;
    assert_eq!(claimed, 10);
    // Its claim runs out and the whole run is done by another lane.
    expire_claims(&world.pool, world.run).await;
    world.settle().await;
    assert_eq!(world.states().await.get("created"), Some(&30));
    let before = issue_rows(&world.pool, world.dest.id, world.fx.user_id).await;
    let comments_before: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM comments c JOIN issues i ON i.id = c.issue_id WHERE i.project_id = $1",
    )
    .bind(world.dest.id)
    .fetch_one(&world.pool)
    .await
    .unwrap();

    // Now lane A's answer comes. Its rows are no longer its own, so it writes nothing.
    held.release();
    let result = lane.await.unwrap().unwrap();
    assert_eq!(result.units, 0, "{result:?}");
    assert_eq!(
        issue_rows(&world.pool, world.dest.id, world.fx.user_id).await,
        before
    );
    let comments_after: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM comments c JOIN issues i ON i.id = c.issue_id WHERE i.project_id = $1",
    )
    .bind(world.dest.id)
    .fetch_one(&world.pool)
    .await
    .unwrap();
    assert_eq!(comments_after, comments_before);
    assert_eq!(world.attempts().await, 0);
    world.finish().await;
}

#[tokio::test]
async fn two_admins_driving_one_run_import_each_issue_once() {
    let world = World::started(120, false).await;
    world.set_batch_size(7).await;
    // The second admin has another token, so another login at Jira.
    let second = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO users(id, name, email, password_hash) VALUES ($1, 'Second', $2, 'test-hash')",
    )
    .bind(second)
    .bind(format!("{second}@endpoint-test.invalid"))
    .execute(&world.pool)
    .await
    .unwrap();
    let lanes: Vec<_> = [
        (world.fx.user_id, world.source()),
        (second, other_login(&world.mock)),
    ]
    .into_iter()
    .map(|(user, source)| {
        let (state, run) = (world.state.clone(), world.run);
        tokio::spawn(async move {
            for _ in 0..2000 {
                let result = run_step(&state, run, user, &source, &limits())
                    .await
                    .unwrap();
                if result.units == 0 && result.wait_seconds == 0 {
                    return;
                }
                if result.wait_seconds > 0 {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            }
            panic!("a lane never finished");
        })
    })
    .collect();
    for lane in lanes {
        lane.await.unwrap();
    }
    assert_eq!(world.states().await.get("created"), Some(&120));
    assert_eq!(world.issue_count().await, 120);
    let fetched = full_fetches(&world.mock);
    assert_eq!(fetched.len(), 120);
    assert_eq!(fetched.iter().collect::<HashSet<_>>().len(), 120);
    let pool = world.pool.clone();
    world.finish().await;
    sqlx::query("DELETE FROM users WHERE id = $1")
        .bind(second)
        .execute(&pool)
        .await
        .unwrap();
}

#[tokio::test]
async fn a_lane_that_lost_its_rows_while_it_waited_for_its_write_writes_nothing() {
    let world = World::started(12, false).await;
    world.set_batch_size(12).await;
    // The lane has its rows and waits for Jira. When Jira answers, its write waits for the run,
    // before it has locked a row.
    let held = hold_full_fetch(&world.mock);
    let source = Arc::new(world.source());
    let lane = tokio::spawn({
        let (state, source, user, run) = (
            world.state.clone(),
            source.clone(),
            world.fx.user_id,
            world.run,
        );
        async move { run_step(&state, run, user, &source, &limits()).await }
    });
    held.arrived().await;
    let holder = Holder::run(&world.pool, world.run).await;
    held.release();
    wait_until_blocked_by(&world.pool, holder.pid, 1).await;
    // Meanwhile another lane took the rows over: they carry its claim now.
    sqlx::query(
        "UPDATE import_run_issues SET claim = $2, claimed_until = now() + interval '1 hour'
         WHERE run_id = $1 AND claim IS NOT NULL",
    )
    .bind(world.run)
    .bind(Uuid::new_v4())
    .execute(&world.pool)
    .await
    .unwrap();
    holder.release().await;
    let result = lane.await.unwrap().unwrap();
    // Everything is held by the other claim: this lane wrote nothing and is told to wait.
    assert_eq!(result.units, 0);
    assert_eq!(result.wait_reason, Some("busy"));
    assert_eq!(world.issue_count().await, 0);
    assert_eq!(world.states().await.get("pending"), Some(&12));
    assert_eq!(world.attempts().await, 0);
    world.finish().await;
}

#[tokio::test]
async fn cancel_stops_further_writes() {
    let world = World::started(30, false).await;
    world.set_batch_size(10).await;
    // A unit is reading from Jira when the run is cancelled.
    let held = hold_full_fetch(&world.mock);
    let source = Arc::new(world.source());
    let lane = tokio::spawn({
        let (state, source, user, run) = (
            world.state.clone(),
            source.clone(),
            world.fx.user_id,
            world.run,
        );
        async move { run_step(&state, run, user, &source, &limits()).await }
    });
    held.arrived().await;
    store::cancel_run(&world.pool, world.fx.workspace_id, world.run)
        .await
        .unwrap();
    held.release();
    let result = lane.await.unwrap().unwrap();
    assert_eq!((result.status.as_str(), result.units), ("cancelled", 0));
    assert_eq!(
        world.issue_count().await,
        0,
        "nothing was written after the cancel"
    );
    assert_eq!(world.states().await.get("pending"), Some(&30));
    assert_eq!(claimed_rows(&world.pool, world.run).await, 0);
    assert_eq!(world.attempts().await, 0);
    // Later steps do nothing either.
    let later = world.step().await.unwrap();
    assert_eq!((later.status.as_str(), later.units), ("cancelled", 0));
    assert_eq!(world.issue_count().await, 0);
    world.finish().await;
}

#[tokio::test]
async fn cancel_forgets_the_files_of_restricted_comments_with_the_people() {
    // Files are still to be copied, so the run is open when it is cancelled: the first download
    // is held.
    let _storage = ScratchStorage::new().await;
    let world = World::started(8, true).await;
    let held = world.mock.hold("GET /rest/api/3/attachment/content/{id}");
    let lane = tokio::spawn({
        let (state, source, user, run) = (
            world.state.clone(),
            world.source(),
            world.fx.user_id,
            world.run,
        );
        async move { run_step(&state, run, user, &source, &limits()).await }
    });
    held.arrived().await;
    let before = world.rows().await;
    assert!(before.values().any(|row| row.comment_files.is_some()));
    assert!(super::sync_runs_step_test::people_count(&world.pool, world.run).await > 0);
    store::cancel_run(&world.pool, world.fx.workspace_id, world.run)
        .await
        .unwrap();
    assert!(world
        .rows()
        .await
        .values()
        .all(|row| row.comment_files.is_none()));
    assert_eq!(
        super::sync_runs_step_test::people_count(&world.pool, world.run).await,
        0
    );
    // What was imported stays.
    assert_eq!(world.issue_count().await, 8);
    held.release();
    lane.await.unwrap().unwrap();
    world.finish().await;
}

#[tokio::test]
async fn a_deadlock_in_the_write_transaction_charges_no_issue_and_the_run_still_completes() {
    let world = World::ready(6).await;
    // KEY-5 exists already, so the write of the batch that holds it locks that issue.
    let existing = world.existing(5, Some("KEY-5"), "Backlog").await;
    world.start(false).await;
    world.set_batch_size(3).await;

    // A second session holds the issue and then wants a row of the batch: a cycle.
    let mut other = world.pool.begin().await.unwrap();
    let pid: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
        .fetch_one(&mut *other)
        .await
        .unwrap();
    sqlx::query("SELECT id FROM issues WHERE id = $1 FOR UPDATE")
        .bind(existing)
        .fetch_one(&mut *other)
        .await
        .unwrap();
    let source = Arc::new(world.source());
    let lane = tokio::spawn({
        let (state, source, user, run) = (
            world.state.clone(),
            source.clone(),
            world.fx.user_id,
            world.run,
        );
        async move { run_step(&state, run, user, &source, &limits()).await }
    });
    // The write has locked its rows and waits for the issue.
    wait_until_blocked_by(&world.pool, pid, 1).await;
    let wants =
        sqlx::query("SELECT seq FROM import_run_issues WHERE run_id = $1 AND seq = 1 FOR UPDATE")
            .bind(world.run)
            .fetch_one(&mut *other);
    // PostgreSQL ends the cycle by aborting the write: only then does the second session get the
    // row it asked for.
    tokio::time::timeout(Duration::from_secs(20), wants)
        .await
        .expect("the deadlock was never resolved")
        .expect("the write must be the one that is aborted");
    other.rollback().await.unwrap();

    lane.await.unwrap().unwrap();
    world.settle().await;
    assert_eq!(world.states().await.get("created"), Some(&5));
    assert_eq!(world.states().await.get("updated"), Some(&1));
    assert_eq!(
        world.attempts().await,
        0,
        "a deadlock is not the issue's fault"
    );
    assert_eq!(world.issue_count().await, 6);
    assert_eq!(claimed_rows(&world.pool, world.run).await, 0);
    assert_eq!(world.run_status().await, "finished");
    world.finish().await;
}

#[tokio::test]
async fn a_deadlock_inside_the_savepoint_of_an_issue_is_not_the_issues_own() {
    let world = World::ready(6).await;
    // KEY-4 exists with an old copy of its first comment. The write of the batch waits for that
    // comment row when it reaches the thread of the issue, after the issue itself is written.
    let existing = world.existing(4, Some("KEY-4"), "Backlog").await;
    let comment: Uuid = sqlx::query_scalar(
        "INSERT INTO comments (issue_id, author_id, body, external_id)
         VALUES ($1, $2, 'old copy', '40001') RETURNING id",
    )
    .bind(existing)
    .bind(world.fx.user_id)
    .fetch_one(&world.pool)
    .await
    .unwrap();
    world.start(false).await;
    world.set_batch_size(6).await;

    let mut other = world.pool.begin().await.unwrap();
    let pid: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
        .fetch_one(&mut *other)
        .await
        .unwrap();
    sqlx::query("SELECT id FROM comments WHERE id = $1 FOR UPDATE")
        .bind(comment)
        .fetch_one(&mut *other)
        .await
        .unwrap();
    let source = Arc::new(world.source());
    let lane = tokio::spawn({
        let (state, source, user, run) = (
            world.state.clone(),
            source.clone(),
            world.fx.user_id,
            world.run,
        );
        async move { run_step(&state, run, user, &source, &limits()).await }
    });
    wait_until_blocked_by(&world.pool, pid, 1).await;
    let wants =
        sqlx::query("SELECT seq FROM import_run_issues WHERE run_id = $1 AND seq = 1 FOR UPDATE")
            .bind(world.run)
            .fetch_one(&mut *other);
    tokio::time::timeout(Duration::from_secs(20), wants)
        .await
        .expect("the deadlock was never resolved")
        .expect("the write must be the one that is aborted");
    other.rollback().await.unwrap();
    lane.await.unwrap().unwrap();
    world.settle().await;

    // The issue was not given up on, and its thread was not left for later, because of a
    // deadlock: the whole write was rolled back and done again.
    let rows = world.rows().await;
    assert_eq!(rows[&4].state, "updated");
    assert_eq!(rows[&4].comments_state, "done");
    assert_eq!(world.states().await.get("failed"), None);
    assert_eq!(world.attempts().await, 0);
    assert_eq!(comment_ids(&world.pool, existing).await.len(), 4);
    world.finish().await;
}

// ---- the destination changes ----------------------------------------------------------------------------

#[tokio::test]
async fn a_column_deleted_mid_run_ends_the_step_with_a_conflict_and_a_new_mapping_continues_it() {
    let world = World::started(9, false).await;
    world.set_batch_size(1).await;
    // The first unit imports issue 9 (To Do). The lane is held before it reads the second.
    let held = hold_nth_full_fetch(&world.mock, 2);
    let source = Arc::new(world.source());
    let lane = tokio::spawn({
        let (state, source, user, run) = (
            world.state.clone(),
            source.clone(),
            world.fx.user_id,
            world.run,
        );
        async move { run_step(&state, run, user, &source, &limits()).await }
    });
    held.arrived().await;
    assert_eq!(world.states().await.get("created"), Some(&1));
    // Nothing is in the column of In Progress yet, so it can be deleted.
    let doing = world.column("Doing").await;
    sqlx::query("DELETE FROM issue_statuses WHERE id = $1")
        .bind(doing)
        .execute(&world.pool)
        .await
        .unwrap();
    held.release();
    let error = lane.await.unwrap().unwrap_err();
    let AppError::CodedConflict("IMPORT_COLUMN_MISSING", message) = error else {
        panic!("expected the conflict of a missing column: {error:?}");
    };
    assert!(
        message.contains("In Progress"),
        "it names the Jira status: {message}"
    );
    assert!(!message.contains("violates"));
    assert_eq!(
        claimed_rows(&world.pool, world.run).await,
        0,
        "the claim was given back"
    );
    assert_eq!(world.attempts().await, 0, "nothing is charged");
    assert_eq!(world.states().await.get("created"), Some(&1));
    assert_eq!(world.run_status().await, "importing");

    // The page asks for another column and the run goes on.
    let backlog = world.column("Backlog").await;
    json_request(
        &app_of(&world),
        &world.fx.token,
        Method::PATCH,
        &format!("{}/mapping", run_path(&world.fx, world.run)),
        json!({"status_ids": {"In Progress": backlog}}),
        StatusCode::OK,
    )
    .await;
    let result = world.settle().await;
    assert_eq!(result.status, "finished");
    assert_eq!(world.states().await.get("created"), Some(&9));
    let columns: BTreeMap<String, String> =
        issue_rows(&world.pool, world.dest.id, world.fx.user_id)
            .await
            .into_iter()
            .map(|issue| (issue.key.unwrap(), issue.column))
            .collect();
    assert_eq!(
        columns["KEY-7"], "Backlog",
        "the issues of In Progress went to the new column"
    );
    assert_eq!(columns["KEY-4"], "Backlog");
    assert_eq!(columns["KEY-8"], "Done");
    assert_eq!(columns["KEY-9"], "Backlog");
    world.finish().await;
}

#[tokio::test]
async fn an_archived_destination_ends_the_step_with_a_conflict_and_changes_nothing() {
    let world = World::started(6, false).await;
    sqlx::query("UPDATE projects SET archived_at = now() WHERE id = $1")
        .bind(world.dest.id)
        .execute(&world.pool)
        .await
        .unwrap();
    let error = world.step().await.unwrap_err();
    let AppError::CodedConflict("IMPORT_PROJECT_ARCHIVED", message) = error else {
        panic!("expected the conflict of an archived destination: {error:?}");
    };
    assert!(message.to_lowercase().contains("archived"), "{message}");
    assert_eq!(world.issue_count().await, 0);
    assert_eq!(claimed_rows(&world.pool, world.run).await, 0);
    assert_eq!(world.attempts().await, 0);
    sqlx::query("UPDATE projects SET archived_at = NULL WHERE id = $1")
        .bind(world.dest.id)
        .execute(&world.pool)
        .await
        .unwrap();
    assert_eq!(world.settle().await.status, "finished");
    assert_eq!(world.issue_count().await, 6);
    world.finish().await;
}

#[tokio::test]
async fn issues_created_during_a_run_get_free_numbers() {
    let world = World::started(60, false).await;
    world.set_batch_size(10).await;
    let backlog = world.column("Backlog").await;
    let app = app_of(&world);
    let create = || async {
        let created = json_request(
            &app,
            &world.fx.token,
            Method::POST,
            &format!("/api/v1/projects/{}/issues", world.dest.id),
            json!({"title": "Made by a user", "status_id": backlog}),
            StatusCode::CREATED,
        )
        .await;
        created["issue_number"].as_i64().unwrap() as i32
    };
    // One before the first unit, one while the lane waits for Jira after its first, one at the end.
    let mut made = vec![create().await];
    let held = hold_nth_full_fetch(&world.mock, 2);
    let source = Arc::new(world.source());
    let lane = tokio::spawn({
        let (state, source, user, run) = (
            world.state.clone(),
            source.clone(),
            world.fx.user_id,
            world.run,
        );
        async move { run_step(&state, run, user, &source, &limits()).await }
    });
    held.arrived().await;
    assert!(world.states().await.get("created").copied().unwrap_or(0) >= 10);
    made.push(create().await);
    held.release();
    lane.await.unwrap().unwrap();
    world.settle().await;
    made.push(create().await);
    assert!(made.iter().all(|number| *number > 60), "{made:?}");
    assert_eq!(made.iter().collect::<HashSet<_>>().len(), 3);
    assert_eq!(world.states().await.get("created"), Some(&60));
    assert_eq!(world.issue_count().await, 60);
    let all: i64 =
        sqlx::query_scalar("SELECT count(DISTINCT issue_number) FROM issues WHERE project_id = $1")
            .bind(world.dest.id)
            .fetch_one(&world.pool)
            .await
            .unwrap();
    assert_eq!(all, 63);
    world.finish().await;
}

// ---- batch size -----------------------------------------------------------------------------------------

#[tokio::test]
async fn batch_size_halves_on_timeout_and_recovers() {
    let world = World::started(400, false).await;
    // Every request that holds issue 399 (row 2) is answered with 503 after the scan.
    world.mock.set(|s| s.fail_ids = [399].into_iter().collect());
    let error = world.step().await.unwrap_err();
    assert!(matches!(error, AppError::SourceUnavailable), "{error:?}");
    // Three failures in a row end the step: 100, 50 and 25 each failed.
    assert_eq!(world.batch_size().await, 12);
    assert_eq!(claimed_rows(&world.pool, world.run).await, 0);
    assert_eq!(world.attempts().await, 0);
    assert_eq!(world.states().await.get("pending"), Some(&400));
    assert_eq!(world.issue_count().await, 0);

    // Jira recovers: every full batch doubles the size, up to 100.
    world.mock.set(|s| s.fail_ids.clear());
    world.settle().await;
    assert_eq!(world.batch_size().await, 100);
    assert_eq!(world.states().await.get("created"), Some(&400));
    world.finish().await;
}

#[tokio::test]
async fn a_timeout_halves_the_batch_too() {
    let world = World::started(200, false).await;
    // Jira answers slower than a request may take.
    world.mock.set(|s| s.delay_ms = 600);
    let mut slow = world.source();
    slow.request_limit = Duration::from_millis(150);
    let started = Instant::now();
    let error = run_step(&world.state, world.run, world.fx.user_id, &slow, &limits())
        .await
        .unwrap_err();
    assert!(matches!(error, AppError::SourceUnavailable), "{error:?}");
    assert!(started.elapsed() < Duration::from_secs(10));
    assert_eq!(world.batch_size().await, 12);
    assert_eq!(world.attempts().await, 0);
    world.mock.set(|s| s.delay_ms = 0);
    world.settle().await;
    assert_eq!(world.batch_size().await, 100);
    assert_eq!(world.states().await.get("created"), Some(&200));
    world.finish().await;
}

// ---- the user who imports ------------------------------------------------------------------------------

#[tokio::test]
async fn the_user_who_calls_the_step_imports_when_the_user_who_started_the_run_is_gone() {
    let world = World::started(6, false).await;
    let caller = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO users(id, name, email, password_hash) VALUES ($1, 'Caller', $2, 'test-hash')",
    )
    .bind(caller)
    .bind(format!("{caller}@endpoint-test.invalid"))
    .execute(&world.pool)
    .await
    .unwrap();
    // The starter is gone: the column went back to NULL by its foreign key.
    sqlx::query("UPDATE import_runs SET started_by = NULL WHERE id = $1")
        .bind(world.run)
        .execute(&world.pool)
        .await
        .unwrap();
    let source = world.source();
    for _ in 0..50 {
        let result = run_step(&world.state, world.run, caller, &source, &limits())
            .await
            .unwrap();
        if result.units == 0 {
            break;
        }
    }
    assert_eq!(world.states().await.get("created"), Some(&6));
    let issues = issue_rows(&world.pool, world.dest.id, caller).await;
    assert_eq!(issues.len(), 6);
    assert!(
        issues.iter().all(|issue| issue.by_importer),
        "the caller is the reporter"
    );
    let pool = world.pool.clone();
    world.finish().await;
    sqlx::query("DELETE FROM users WHERE id = $1")
        .bind(caller)
        .execute(&pool)
        .await
        .unwrap();
}

// ---- privacy --------------------------------------------------------------------------------------------------

#[tokio::test]
async fn run_responses_never_contain_descriptions_or_comments() {
    let _storage = ScratchStorage::new().await;
    let world = World::started(18, true).await;
    world.settle().await;
    let app = app_of(&world);
    let single = get_run(&app, &world.fx, world.run).await;
    let list = json_request(
        &app,
        &world.fx.token,
        Method::GET,
        &format!(
            "/api/v1/workspaces/{}/sync/runs?open=true",
            world.fx.workspace_id
        ),
        json!({}),
        StatusCode::OK,
    )
    .await;
    for text in [single.to_string(), list.to_string()] {
        assert!(!text.contains("Description of"), "a description");
        assert!(!text.contains("Comment 1 of"), "a comment");
        assert!(!text.contains(TOKEN) && !text.contains(EMAIL));
    }
    assert_eq!(single["issues"]["created"], 18);
    world.finish().await;
}

#[tokio::test]
async fn no_table_contains_the_token_or_the_login_email_after_an_import() {
    let _storage = ScratchStorage::new().await;
    let world = World::started(30, true).await;
    world.mock.set(|s| s.deleted = [4].into_iter().collect());
    world.settle().await;
    assert!(world.states().await.get("created").copied().unwrap_or(0) > 20);

    let basic = base64_of(&format!("{EMAIL}:{TOKEN}"));
    let tables: Vec<String> = sqlx::query_scalar(
        "SELECT table_name::text FROM information_schema.tables
         WHERE table_schema = current_schema() AND table_type = 'BASE TABLE'",
    )
    .fetch_all(&world.pool)
    .await
    .unwrap();
    assert!(tables.len() > 20);
    for table in &tables {
        for needle in [TOKEN, EMAIL, basic.as_str()] {
            // The whole row as text, so that no column is missed.
            let sql =
                format!("SELECT count(*) FROM \"{table}\" t WHERE t::text ILIKE '%' || $1 || '%'");
            let hits: i64 = sqlx::query_scalar(sqlx::AssertSqlSafe(sql))
                .bind(needle)
                .fetch_one(&world.pool)
                .await
                .unwrap();
            assert_eq!(hits, 0, "{table} holds {needle}");
        }
    }
    world.finish().await;
}

fn base64_of(text: &str) -> String {
    use base64::Engine;
    base64::engine::general_purpose::STANDARD.encode(text)
}

#[tokio::test]
async fn a_cancel_answers_after_the_labels_of_a_batch_and_no_label_appears_after_it() {
    let world = World::started(10, false).await;
    let labels = |pool: PgPool, ws: Uuid| async move {
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM labels WHERE workspace_id = $1")
            .bind(ws)
            .fetch_one(&pool)
            .await
            .unwrap()
    };
    // Somebody else holds the workspace's label lock: the lane waits where it makes labels.
    let mut holder = Holder::new(&world.pool).await;
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1, 0))")
        .bind(format!("import-labels:{}", world.fx.workspace_id))
        .execute(&mut *holder.tx)
        .await
        .unwrap();
    let source = Arc::new(world.source());
    let lane = tokio::spawn({
        let (state, source, user, run) = (
            world.state.clone(),
            source.clone(),
            world.fx.user_id,
            world.run,
        );
        async move { run_step(&state, run, user, &source, &limits()).await }
    });
    wait_until_blocked_by(&world.pool, holder.pid, 1).await;
    assert_eq!(labels(world.pool.clone(), world.fx.workspace_id).await, 0);
    let cancel = cancel_in_background(&world);
    blocked_while_pending(
        &world.pool,
        holder.pid,
        2,
        &cancel,
        "cancel answered while the labels of a batch were being made",
    )
    .await;
    holder.release().await;
    cancel.await.unwrap().unwrap();
    let at_cancel = labels(world.pool.clone(), world.fx.workspace_id).await;
    lane.await.unwrap().unwrap();
    assert_eq!(world.run_status().await, "cancelled");
    assert_eq!(
        labels(world.pool.clone(), world.fx.workspace_id).await,
        at_cancel,
        "no label appears after cancel has answered"
    );
    assert_eq!(world.issue_count().await, 0, "no issue was written");
    world.finish().await;
}

// ---- one value the database cannot take does not block the batch ------------------------------

#[tokio::test]
async fn a_name_with_a_nul_character_in_a_restricted_comment_blocks_no_issue_of_its_batch() {
    let world = World::ready_with(13, |mock| {
        mock.set(|s| {
            // The second comment of issue 13 is restricted; the file name it embeds holds a NUL.
            s.comment_media
                .insert((13, 2), vec!["se\u{0}cret.png".into()]);
        })
    })
    .await;
    world.start(false).await;
    world.settle().await;
    assert_eq!(world.states().await.get("created"), Some(&13));
    let rows = world.rows().await;
    // The thread of issue 13 came whole with it, its restricted comment was counted and not
    // stored, and the name it embeds went into the row without its NUL character.
    assert_eq!(
        (rows[&13].comments_state.as_str(), rows[&13].restricted),
        ("done", 1)
    );
    assert!(rows.values().all(|row| row.state == "created"));
    world.finish().await;
}

// ---- the whole size ---------------------------------------------------------------------------------------------

/// The highest memory the test process has used so far, in KiB.
fn peak_memory_kib() -> u64 {
    std::fs::read_to_string("/proc/self/status")
        .ok()
        .and_then(|status| {
            status
                .lines()
                .find(|line| line.starts_with("VmHWM:"))
                .and_then(|line| line.split_whitespace().nth(1))
                .and_then(|kib| kib.parse().ok())
        })
        .unwrap_or(0)
}

/// 80,000 issues through list, scan, start and import, with four lanes. Run by hand:
/// `cargo test --test integration import_80000_issues -- --ignored --nocapture`.
#[tokio::test]
#[ignore = "takes minutes: run by hand before a release"]
async fn import_80000_issues() {
    const COUNT: u64 = 80_000;
    let begun = Instant::now();
    let world = World::ready(COUNT).await;
    let scanned = begun.elapsed();
    let started = Instant::now();
    world.start(false).await;
    let planned = started.elapsed();
    let imported = Instant::now();
    let source = Arc::new(world.source());
    let lanes: Vec<_> = (0..4)
        .map(|_| {
            let (state, source, user, run) = (
                world.state.clone(),
                source.clone(),
                world.fx.user_id,
                world.run,
            );
            tokio::spawn(async move {
                loop {
                    let result = run_step(&state, run, user, &source, &limits())
                        .await
                        .unwrap();
                    if result.units == 0 && result.wait_seconds == 0 {
                        return;
                    }
                    if result.wait_seconds > 0 {
                        tokio::time::sleep(Duration::from_millis(50)).await;
                    }
                }
            })
        })
        .collect();
    for lane in lanes {
        lane.await.unwrap();
    }
    let import_time = imported.elapsed();
    let states = world.states().await;
    println!(
        "80,000 issues: list and scan {scanned:?}, start {planned:?}, import {import_time:?}, \
         peak memory of the test process {} MiB, states {states:?}",
        peak_memory_kib() / 1024
    );
    assert_eq!(states.get("created"), Some(&(COUNT as i64)));
    assert_eq!(world.issue_count().await, COUNT as i64);
    world.finish().await;
}

// ---- an issue that is archived in Kanbrix is left alone ---------------------------------------

const ARCHIVED: &str = "The issue is archived in Kanbrix";

#[tokio::test]
async fn a_row_whose_issue_was_archived_in_kanbrix_is_skipped_and_the_issue_is_left_alone() {
    let mut world = World::bare(3, |_| {}).await;
    world.read(JiraApi::Cloud).await;
    world.start(false).await;
    world.settle().await;
    assert_eq!(world.states().await.get("created"), Some(&3));
    // Imported again, while somebody archived issue 3 (with a title of their own and a comment
    // that Jira does not have).
    world.read(JiraApi::Cloud).await;
    world.start(false).await;
    let archived: Uuid = sqlx::query_scalar(
        "UPDATE issues SET archived_at = now(), title = 'Archived copy'
         WHERE project_id = $1 AND external_id = 'KEY-3' RETURNING id",
    )
    .bind(world.dest.id)
    .fetch_one(&world.pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO comments (issue_id, author_id, body, external_id)
         VALUES ($1, $2, 'only here', 'not-in-jira')",
    )
    .bind(archived)
    .bind(world.fx.user_id)
    .execute(&world.pool)
    .await
    .unwrap();
    world.settle().await;
    let rows = world.rows().await;
    assert_eq!(rows[&3].state, "skipped");
    assert_eq!(rows[&3].reason.as_deref(), Some(ARCHIVED));
    assert_eq!(
        (rows[&3].comments_state.as_str(), rows[&3].issue_id),
        ("none", None),
        "no thread, no sprint, no file is looked at for it"
    );
    assert_eq!(
        (rows[&1].state.as_str(), rows[&2].state.as_str()),
        ("updated", "updated")
    );
    let (title, kept, stale): (String, i64, i64) = sqlx::query_as(
        "SELECT title, (SELECT count(*) FROM comments WHERE issue_id = $1),
                (SELECT count(*) FROM comments WHERE issue_id = $1 AND external_id = 'not-in-jira')
         FROM issues WHERE id = $1",
    )
    .bind(archived)
    .fetch_one(&world.pool)
    .await
    .unwrap();
    assert_eq!(title, "Archived copy", "not overwritten");
    // The three comments of the first import and the one that only Kanbrix has.
    assert_eq!((kept, stale), (4, 1), "no comment is deleted or replaced");
    world.finish().await;
}

#[tokio::test]
async fn when_jira_cannot_give_descriptions_to_anyone_no_issue_is_charged() {
    let world = World::started(5, false).await;
    // The fields of the scan can still be read, so a probe with those would blame the issues.
    world.mock.set(|s| s.description_outage = true);
    world.set_batch_size(1).await;
    for _ in 0..6 {
        let outcome = world.step().await;
        assert!(
            matches!(outcome, Err(AppError::SourceUnavailable)),
            "{outcome:?}"
        );
    }
    assert_eq!(world.attempts().await, 0);
    assert_eq!(world.states().await.get("pending"), Some(&5));
    world.mock.set(|s| s.description_outage = false);
    world.settle().await;
    assert_eq!(world.states().await.get("created"), Some(&5));
    world.finish().await;
}
