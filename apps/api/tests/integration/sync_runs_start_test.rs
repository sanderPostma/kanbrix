//! Import runs: starting an import. The numbers of all issues are planned once, over the whole
//! run, before the first issue is written.
//!
//! Where the order of two transactions matters, a test holds the project row (or an issue row)
//! itself and waits until PostgreSQL reports the other sessions as blocked, instead of sleeping.

use super::support::{
    cleanup, fixture, json_request, test_config, test_pool, test_router, wait_until_blocked_by,
    Fixture,
};
use super::sync_runs_step_test::{add_run, get_run, run_path};
use axum::http::{Method, StatusCode};
use kanbrix_api::common::error::AppError;
use kanbrix_api::common::state::AppState;
use kanbrix_api::domain::workspaces::import_runs::start::{
    start_run, StartMapping, StartOutcome, StartRequest,
};
use kanbrix_api::domain::workspaces::import_runs::store;
use rand::{rngs::StdRng, Rng, SeedableRng};
use serde_json::{json, Value};
use sqlx::{postgres::PgPoolOptions, PgPool};
use std::collections::{BTreeMap, HashMap};
use std::time::{Duration, Instant};
use uuid::Uuid;

/// The source `add_run` gives its runs.
const SOURCE: &str = "jira:https://example.atlassian.net:10000";
const WAIT: Duration = Duration::from_secs(30);

// ---- helpers ---------------------------------------------------------------

/// More connections than the other tests use: a held lock, two blocked transactions and the
/// polling of the test itself must not starve each other.
async fn pool_of_ten() -> PgPool {
    let url = std::env::var("DATABASE_URL").expect("DATABASE_URL");
    assert!(url.trim_end_matches('/').ends_with("_test"));
    PgPoolOptions::new()
        .max_connections(10)
        .connect(&url)
        .await
        .unwrap()
}

fn state_of(pool: &PgPool) -> AppState {
    AppState::new(pool.clone(), test_config())
}

#[derive(Clone)]
pub(super) struct Dest {
    pub(super) id: Uuid,
    revision: i64,
    /// By the name of the destination column.
    columns: HashMap<String, Uuid>,
}

impl Dest {
    /// The mapping of the statuses `To Do`, `In Progress` and `Done`.
    fn mapping(&self) -> HashMap<String, Uuid> {
        [
            ("To Do", "Backlog"),
            ("In Progress", "Doing"),
            ("Done", "Done"),
        ]
        .into_iter()
        .map(|(status, column)| (status.to_string(), self.columns[column]))
        .collect()
    }

    pub(super) fn request(&self) -> StartRequest {
        StartRequest {
            target_project_id: self.id,
            status_mapping: StartMapping {
                workflow_revision: self.revision,
                status_ids: self.mapping(),
            },
            keep_source_ids: true,
            import_attachments: true,
            import_sprints: true,
        }
    }

    fn body(&self) -> Value {
        json!({
            "target_project_id": self.id,
            "status_mapping": {"workflow_revision": self.revision, "status_ids": self.mapping()},
        })
    }
}

/// A destination project with the key `KEY` and three columns.
pub(super) async fn destination(pool: &PgPool, fx: &Fixture) -> Dest {
    destination_keyed(pool, fx, "KEY").await
}

/// A destination with another key, for a test that needs several in one workspace.
pub(super) async fn destination_keyed(pool: &PgPool, fx: &Fixture, key: &str) -> Dest {
    let id = Uuid::new_v4();
    sqlx::query("INSERT INTO projects(id, workspace_id, name, project_key) VALUES ($1, $2, 'Destination', $3)")
        .bind(id)
        .bind(fx.workspace_id)
        .bind(key)
        .execute(pool)
        .await
        .unwrap();
    let mut columns = HashMap::new();
    for (position, (name, category)) in [
        ("Backlog", "Todo"),
        ("Doing", "In Progress"),
        ("Done", "Done"),
    ]
    .into_iter()
    .enumerate()
    {
        let column: Uuid = sqlx::query_scalar(
            "INSERT INTO issue_statuses (project_id, name, category, position)
             VALUES ($1, $2, $3, $4) RETURNING id",
        )
        .bind(id)
        .bind(name)
        .bind(category)
        .bind(position as f64 * 1000.0)
        .fetch_one(pool)
        .await
        .unwrap();
        columns.insert(name.to_string(), column);
    }
    sqlx::query(
        "INSERT INTO project_boards(project_id, name, position, filter_params, is_default, created_by)
         VALUES ($1, 'Board', 1000, '{}'::jsonb, true, $2)",
    )
    .bind(id)
    .bind(fx.user_id)
    .execute(pool)
    .await
    .unwrap();
    // Adding the columns changed the workflow.
    let revision = revision_of(pool, id).await;
    Dest {
        id,
        revision,
        columns,
    }
}

async fn revision_of(pool: &PgPool, project: Uuid) -> i64 {
    sqlx::query_scalar("SELECT workflow_revision FROM projects WHERE id = $1")
        .bind(project)
        .fetch_one(pool)
        .await
        .unwrap()
}

/// Another admin of the fixture's workspace.
async fn another_admin(pool: &PgPool, fx: &Fixture) -> Uuid {
    let id = Uuid::new_v4();
    sqlx::query("INSERT INTO users(id, name, email, password_hash) VALUES ($1, 'Second Admin', $2, 'test-hash')")
        .bind(id)
        .bind(format!("{id}@endpoint-test.invalid"))
        .execute(pool)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO workspace_members(workspace_id, user_id, role) VALUES ($1, $2, 'Admin')",
    )
    .bind(fx.workspace_id)
    .bind(id)
    .execute(pool)
    .await
    .unwrap();
    id
}

/// An issue that is already in the destination.
#[derive(Clone, Debug)]
struct Existing {
    number: i32,
    external_id: Option<String>,
    source: Option<String>,
}

fn existing(number: i32, key: Option<&str>, source: Option<&str>) -> Existing {
    Existing {
        number,
        external_id: key.map(str::to_string),
        source: source.map(str::to_string),
    }
}

/// Adds the issues and sets the counter to `counter`. Returns their ids in the order given.
async fn add_existing(
    pool: &PgPool,
    fx: &Fixture,
    dest: &Dest,
    counter: i32,
    issues: &[Existing],
) -> Vec<Uuid> {
    let mut ids = Vec::new();
    for issue in issues {
        let id: Uuid = sqlx::query_scalar(
            "INSERT INTO issues (project_id, issue_number, title, status_id, reporter_id,
                                 external_id, external_source)
             VALUES ($1, $2, $3, $4, $5, $6, $7) RETURNING id",
        )
        .bind(dest.id)
        .bind(issue.number)
        .bind(format!("Existing {}", issue.number))
        .bind(dest.columns["Backlog"])
        .bind(fx.user_id)
        .bind(&issue.external_id)
        .bind(&issue.source)
        .fetch_one(pool)
        .await
        .unwrap();
        ids.push(id);
    }
    sqlx::query("UPDATE projects SET issue_counter = $2 WHERE id = $1")
        .bind(dest.id)
        .bind(counter)
        .execute(pool)
        .await
        .unwrap();
    ids
}

#[derive(Clone, Debug)]
struct Row {
    key: Option<String>,
    title: String,
    status: String,
    state: &'static str,
}

fn row(key: &str, status: &str) -> Row {
    Row {
        key: Some(key.to_string()),
        title: format!("Issue {key}"),
        status: status.to_string(),
        state: "pending",
    }
}

/// Rows with `seq` 1, 2, ... in the order given.
async fn add_rows(pool: &PgPool, run: Uuid, rows: &[Row]) {
    let seqs: Vec<i32> = (1..=rows.len() as i32).collect();
    let sources: Vec<String> = seqs.iter().map(|seq| (100_000 + seq).to_string()).collect();
    let keys: Vec<Option<&str>> = rows.iter().map(|r| r.key.as_deref()).collect();
    let titles: Vec<&str> = rows.iter().map(|r| r.title.as_str()).collect();
    let statuses: Vec<&str> = rows.iter().map(|r| r.status.as_str()).collect();
    let states: Vec<&str> = rows.iter().map(|r| r.state).collect();
    sqlx::query(
        "INSERT INTO import_run_issues (run_id, seq, source_issue_id, external_id, title,
             issue_type, source_status, state)
         SELECT $1, t.seq, t.source, t.key, t.title, 'task', t.status, t.state
         FROM unnest($2::int[], $3::text[], $4::text[], $5::text[], $6::text[], $7::text[])
              AS t(seq, source, key, title, status, state)",
    )
    .bind(run)
    .bind(&seqs)
    .bind(&sources)
    .bind(&keys)
    .bind(&titles)
    .bind(&statuses)
    .bind(&states)
    .execute(pool)
    .await
    .unwrap();
}

async fn ready_run(pool: &PgPool, ws: Uuid, rows: &[Row]) -> Uuid {
    let run = add_run(pool, ws, "ready").await;
    add_rows(pool, run, rows).await;
    run
}

/// Everything a start may change, to show that a refused one changed nothing.
#[derive(Debug, PartialEq)]
struct Snapshot {
    run: (String, Option<Uuid>, Option<Uuid>, Option<String>),
    counter: i32,
    issues: Vec<(String, i32)>,
    planned: Vec<Option<i32>>,
    requested: Vec<Option<i32>>,
}

async fn snapshot(pool: &PgPool, run: Uuid, project: Uuid) -> Snapshot {
    let run_row = sqlx::query_as(
        "SELECT status, project_id, started_by, prepare_error FROM import_runs WHERE id = $1",
    )
    .bind(run)
    .fetch_one(pool)
    .await
    .unwrap();
    Snapshot {
        run: run_row,
        counter: sqlx::query_scalar("SELECT issue_counter FROM projects WHERE id = $1")
            .bind(project)
            .fetch_one(pool)
            .await
            .unwrap(),
        issues: sqlx::query_as(
            "SELECT title, issue_number FROM issues WHERE project_id = $1 ORDER BY title",
        )
        .bind(project)
        .fetch_all(pool)
        .await
        .unwrap(),
        planned: planned(pool, run).await,
        requested: requested(pool, run).await,
    }
}

async fn requested(pool: &PgPool, run: Uuid) -> Vec<Option<i32>> {
    sqlx::query_scalar(
        "SELECT requested_number FROM import_run_issues WHERE run_id = $1 ORDER BY seq",
    )
    .bind(run)
    .fetch_all(pool)
    .await
    .unwrap()
}

async fn planned(pool: &PgPool, run: Uuid) -> Vec<Option<i32>> {
    sqlx::query_scalar(
        "SELECT planned_number FROM import_run_issues WHERE run_id = $1 ORDER BY seq",
    )
    .bind(run)
    .fetch_all(pool)
    .await
    .unwrap()
}

async fn status_of(pool: &PgPool, run: Uuid) -> String {
    sqlx::query_scalar("SELECT status FROM import_runs WHERE id = $1")
        .bind(run)
        .fetch_one(pool)
        .await
        .unwrap()
}

async fn started(state: &AppState, run: Uuid, user: Uuid, request: StartRequest) -> StartOutcome {
    start_run(state, run, user, request, WAIT).await.unwrap()
}

fn refused(outcome: Result<StartOutcome, AppError>) -> AppError {
    match outcome {
        Err(error) => error,
        Ok(StartOutcome::Started(_)) => panic!("the start went through"),
        Ok(StartOutcome::Preparing) => panic!("the start was still preparing"),
    }
}

fn is_conflict(error: &AppError, text: &str) -> bool {
    matches!(error, AppError::Conflict(message) if message.contains(text))
}

/// A conflict that has a code of its own, with this text.
fn is_coded_conflict(error: &AppError, code: &str, text: &str) -> bool {
    matches!(error, AppError::CodedConflict(own, message) if *own == code && message.contains(text))
}

/// A held lock on the destination project row, as another transaction would hold it.
struct HeldProject {
    tx: sqlx::Transaction<'static, sqlx::Postgres>,
    pid: i32,
}

async fn hold_project(pool: &PgPool, project: Uuid) -> HeldProject {
    let mut tx = pool.begin().await.unwrap();
    let pid: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
        .fetch_one(&mut *tx)
        .await
        .unwrap();
    sqlx::query("SELECT id FROM projects WHERE id = $1 FOR UPDATE")
        .bind(project)
        .fetch_one(&mut *tx)
        .await
        .unwrap();
    HeldProject { tx, pid }
}

impl HeldProject {
    async fn release(self) {
        self.tx.rollback().await.unwrap();
    }
}

/// Waits (without a fixed pause) until `check` holds, for at most 20 seconds.
async fn eventually<F, Fut>(what: &str, mut check: F)
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = bool>,
{
    for _ in 0..2000 {
        if check().await {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("{what} never happened");
}

fn start_path(fx: &Fixture, run: Uuid) -> String {
    format!("{}/start", run_path(fx, run))
}

fn mapping_path(fx: &Fixture, run: Uuid) -> String {
    format!("{}/mapping", run_path(fx, run))
}

/// The status of an answer, whatever it is.
async fn status_of_request(app: &axum::Router, token: &str, path: &str, body: Value) -> StatusCode {
    tower::ServiceExt::oneshot(
        app.clone(),
        axum::http::Request::builder()
            .method(Method::POST)
            .uri(path)
            .header("authorization", format!("Bearer {token}"))
            .header("content-type", "application/json")
            .body(axum::body::Body::from(body.to_string()))
            .unwrap(),
    )
    .await
    .unwrap()
    .status()
}

// ---- what a start does ------------------------------------------------------------

#[tokio::test]
async fn start_plans_numbers_and_counter_moves_no_issue_and_opens_the_import() {
    let pool = test_pool().await;
    let state = state_of(&pool);
    let app = test_router(pool.clone());
    let fx = fixture(&pool, "Owner").await;
    let dest = destination(&pool, &fx).await;
    // Two issues stand on the numbers 1 and 2, which the new KEY-1 and KEY-2 want.
    let before = add_existing(
        &pool,
        &fx,
        &dest,
        2,
        &[existing(1, None, None), existing(2, None, None)],
    )
    .await;
    let run = ready_run(
        &pool,
        fx.workspace_id,
        &[
            row("KEY-1", "To Do"),
            row("KEY-2", "In Progress"),
            row("KEY-3", "Done"),
        ],
    )
    .await;

    let StartOutcome::Started(opened) = started(&state, run, fx.user_id, dest.request()).await
    else {
        panic!("not started");
    };
    assert_eq!(opened.status, "importing");
    assert_eq!(opened.project_id, Some(dest.id));
    assert_eq!(opened.started_by, Some(fx.user_id));

    // The two issues stay; KEY-1 and KEY-2 get numbers after every one the run reserves.
    assert_eq!(planned(&pool, run).await, [Some(4), Some(5), Some(3)]);
    assert_eq!(requested(&pool, run).await, [Some(1), Some(2), None]);
    let numbers: Vec<i32> =
        sqlx::query_scalar("SELECT issue_number FROM issues WHERE id = ANY($1) ORDER BY title")
            .bind(&before)
            .fetch_all(&pool)
            .await
            .unwrap();
    assert_eq!(numbers, [1, 2]);
    let counter: i32 = sqlx::query_scalar("SELECT issue_counter FROM projects WHERE id = $1")
        .bind(dest.id)
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(counter, 5);
    // Nothing is imported yet: the rows wait, and no issue was created.
    let states: Vec<String> =
        sqlx::query_scalar("SELECT DISTINCT state FROM import_run_issues WHERE run_id = $1")
            .bind(run)
            .fetch_all(&pool)
            .await
            .unwrap();
    assert_eq!(states, ["pending"]);
    let created: i64 = sqlx::query_scalar("SELECT count(*) FROM issues WHERE project_id = $1")
        .bind(dest.id)
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(created, 2);

    // What was stored, and what the Run says of it.
    let (status_ids, keep, attachments, sprints, error): (Value, bool, bool, bool, Option<String>) =
        sqlx::query_as(
            "SELECT status_ids, keep_source_ids, import_attachments, import_sprints, prepare_error
             FROM import_runs WHERE id = $1",
        )
        .bind(run)
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(status_ids["In Progress"], json!(dest.columns["Doing"]));
    assert_eq!(status_ids.as_object().unwrap().len(), 3);
    assert!(keep && attachments && sprints);
    assert_eq!(error, None);
    let json = get_run(&app, &fx, run).await;
    assert_eq!(json["status"], "importing");
    assert_eq!(json["destination"]["project_id"], json!(dest.id));
    assert_eq!(json["destination"]["project_key"], "KEY");
    assert_eq!(
        json["options"],
        json!({"keep_source_ids": true, "import_attachments": true, "import_sprints": true})
    );
    // Collisions are counted once their issues exist.
    assert_eq!(json["number_collision_count"], 0);
    cleanup(&pool, &[fx]).await;
}

#[tokio::test]
async fn without_source_ids_the_numbers_continue_from_the_counter() {
    let pool = test_pool().await;
    let state = state_of(&pool);
    let fx = fixture(&pool, "Owner").await;
    let dest = destination(&pool, &fx).await;
    add_existing(
        &pool,
        &fx,
        &dest,
        2,
        &[existing(1, None, None), existing(2, None, None)],
    )
    .await;
    let run = ready_run(
        &pool,
        fx.workspace_id,
        &[
            row("KEY-7", "To Do"),
            row("KEY-1", "To Do"),
            row("KEY-9", "To Do"),
        ],
    )
    .await;
    let mut request = dest.request();
    request.keep_source_ids = false;
    request.import_attachments = false;
    request.import_sprints = false;

    started(&state, run, fx.user_id, request).await;
    assert_eq!(planned(&pool, run).await, [Some(3), Some(4), Some(5)]);
    let counter: i32 = sqlx::query_scalar("SELECT issue_counter FROM projects WHERE id = $1")
        .bind(dest.id)
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(counter, 5);
    // Numbering in order is no collision, whatever the keys say.
    assert_eq!(requested(&pool, run).await, [None, None, None]);
    let options: (bool, bool, bool) = sqlx::query_as(
        "SELECT keep_source_ids, import_attachments, import_sprints FROM import_runs WHERE id = $1",
    )
    .bind(run)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(options, (false, false, false));
    cleanup(&pool, &[fx]).await;
}

#[tokio::test]
async fn rows_with_an_unknown_source_match_or_a_repeated_key_get_no_number() {
    let pool = test_pool().await;
    let state = state_of(&pool);
    let fx = fixture(&pool, "Owner").await;
    let dest = destination(&pool, &fx).await;
    add_existing(
        &pool,
        &fx,
        &dest,
        6,
        &[
            // Of this source: a row with its key updates it.
            existing(4, Some("KEY-4"), Some(SOURCE)),
            // Of no known source: the writer skips a row with its key, and tells why.
            existing(6, Some("KEY-6"), None),
            // Of another source: not a match.
            existing(5, Some("KEY-5"), Some("jira:https://other.example.test:1")),
        ],
    )
    .await;
    let mut empty = row("KEY-8", "To Do");
    empty.title = "  ".into();
    let run = ready_run(
        &pool,
        fx.workspace_id,
        &[
            row("KEY-4", "To Do"), // updates
            row("KEY-6", "To Do"), // unknown source
            row("KEY-6", "To Do"), // the same again
            row("KEY-9", "To Do"), // new
            row("KEY-9", "To Do"), // repeated: updates the first
            row("KEY-5", "To Do"), // the other source's number is taken: renumbered
            empty,                 // no title: nothing is created, the number is still kept free
        ],
    )
    .await;

    started(&state, run, fx.user_id, dest.request()).await;
    let numbers = planned(&pool, run).await;
    assert_eq!(numbers[..5], [None, None, None, Some(9), None]);
    // KEY-5 wants 5, which an issue of another source holds, and that one is no claimant of it.
    assert!(numbers[5].is_some_and(|n| n >= 5), "{numbers:?}");
    assert_eq!(numbers[6], None);
    // The rows are not decided here: every one of them is still to be written.
    let pending: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM import_run_issues WHERE run_id = $1 AND state = 'pending'
         AND NOT unknown_source",
    )
    .bind(run)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(pending, 7);
    cleanup(&pool, &[fx]).await;
}

#[tokio::test]
async fn a_status_that_only_skipped_or_failed_rows_have_needs_no_mapping() {
    let pool = test_pool().await;
    let state = state_of(&pool);
    let fx = fixture(&pool, "Owner").await;
    let dest = destination(&pool, &fx).await;
    let mut skipped = row("KEY-2", "Only Skipped");
    skipped.state = "skipped";
    let mut failed = row("KEY-3", "Only Failed");
    failed.state = "failed";
    let run = ready_run(
        &pool,
        fx.workspace_id,
        &[row("KEY-1", "To Do"), skipped, failed],
    )
    .await;

    started(&state, run, fx.user_id, dest.request()).await;
    // Only the pending row has a number.
    assert_eq!(planned(&pool, run).await, [Some(1), None, None]);
    cleanup(&pool, &[fx]).await;
}

#[tokio::test]
async fn unmapped_status_is_refused() {
    let pool = test_pool().await;
    let state = state_of(&pool);
    let app = test_router(pool.clone());
    let fx = fixture(&pool, "Owner").await;
    let dest = destination(&pool, &fx).await;
    add_existing(&pool, &fx, &dest, 1, &[existing(1, None, None)]).await;
    let run = ready_run(
        &pool,
        fx.workspace_id,
        &[row("KEY-1", "To Do"), row("KEY-2", "Waiting")],
    )
    .await;
    let before = snapshot(&pool, run, dest.id).await;

    // Through the route: 400, naming the status.
    let body = json_request(
        &app,
        &fx.token,
        Method::POST,
        &start_path(&fx, run),
        dest.body(),
        StatusCode::BAD_REQUEST,
    )
    .await;
    assert!(
        body.to_string()
            .contains("Choose a destination column for Waiting"),
        "{body}"
    );
    assert_eq!(snapshot(&pool, run, dest.id).await, before);

    // A mapped column that is none of the destination's is a conflict. (A name that no issue of
    // the run has is not looked at: see the test of the mapping that is kept.)
    let gone = Uuid::new_v4();
    for (name, target) in [("Waiting", gone)] {
        let mut request = dest.request();
        request
            .status_mapping
            .status_ids
            .insert("Waiting".into(), dest.columns["Done"]);
        request
            .status_mapping
            .status_ids
            .insert(name.into(), target);
        let error = refused(start_run(&state, run, fx.user_id, request, WAIT).await);
        assert!(
            is_coded_conflict(&error, "IMPORT_COLUMN_MISSING", "no longer available"),
            "{name}: {error:?}"
        );
        assert_eq!(snapshot(&pool, run, dest.id).await, before, "{name}");
    }

    // A workflow that changed since the mapping was made.
    let mut request = dest.request();
    request
        .status_mapping
        .status_ids
        .insert("Waiting".into(), dest.columns["Done"]);
    request.status_mapping.workflow_revision += 1;
    let error = refused(start_run(&state, run, fx.user_id, request, WAIT).await);
    assert!(is_conflict(&error, "workflow changed"), "{error:?}");
    assert_eq!(snapshot(&pool, run, dest.id).await, before);
    cleanup(&pool, &[fx]).await;
}

#[tokio::test]
async fn the_destination_must_be_an_active_project_of_the_workspace_of_the_run() {
    let pool = test_pool().await;
    let state = state_of(&pool);
    let fx = fixture(&pool, "Owner").await;
    let other = fixture(&pool, "Owner").await;
    let dest = destination(&pool, &fx).await;
    let foreign = destination(&pool, &other).await;
    let run = ready_run(&pool, fx.workspace_id, &[row("KEY-1", "To Do")]).await;
    let before = snapshot(&pool, run, dest.id).await;

    // A project of another workspace, one that does not exist, an archived one: 404.
    for (what, request) in [
        ("another workspace", foreign.request()),
        ("no such project", {
            let mut request = dest.request();
            request.target_project_id = Uuid::new_v4();
            request
        }),
    ] {
        let error = refused(start_run(&state, run, fx.user_id, request, WAIT).await);
        assert!(matches!(error, AppError::NotFound(_)), "{what}: {error:?}");
    }
    sqlx::query("UPDATE projects SET archived_at = now() WHERE id = $1")
        .bind(dest.id)
        .execute(&pool)
        .await
        .unwrap();
    let error = refused(start_run(&state, run, fx.user_id, dest.request(), WAIT).await);
    assert!(
        matches!(&error, AppError::NotFound(m) if m.contains("archived")),
        "{error:?}"
    );
    assert_eq!(snapshot(&pool, run, dest.id).await, before);
    let foreign_issues: i64 =
        sqlx::query_scalar("SELECT count(*) FROM issues WHERE project_id = $1")
            .bind(foreign.id)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(foreign_issues, 0);
    cleanup(&pool, &[fx, other]).await;
}

#[tokio::test]
async fn only_a_ready_jira_run_can_be_started() {
    let pool = test_pool().await;
    let state = state_of(&pool);
    let app = test_router(pool.clone());
    let fx = fixture(&pool, "Owner").await;
    let dest = destination(&pool, &fx).await;
    for status in ["listing", "scanning", "finished", "cancelled"] {
        let run = add_run(&pool, fx.workspace_id, status).await;
        let error = refused(start_run(&state, run, fx.user_id, dest.request(), WAIT).await);
        assert!(
            matches!(error, AppError::Conflict(_)),
            "{status}: {error:?}"
        );
        assert_eq!(status_of(&pool, run).await, status);
    }
    // Other providers belong to a later piece of work: a clear 400.
    let run = ready_run(&pool, fx.workspace_id, &[row("KEY-1", "To Do")]).await;
    sqlx::query("UPDATE import_runs SET provider = 'github' WHERE id = $1")
        .bind(run)
        .execute(&pool)
        .await
        .unwrap();
    let body = json_request(
        &app,
        &fx.token,
        Method::POST,
        &start_path(&fx, run),
        dest.body(),
        StatusCode::BAD_REQUEST,
    )
    .await;
    assert!(body.to_string().contains("Jira"), "{body}");
    assert_eq!(status_of(&pool, run).await, "ready");
    cleanup(&pool, &[fx]).await;
}

// ---- repeating -------------------------------------------------------------------

#[tokio::test]
async fn start_is_repeatable() {
    let pool = test_pool().await;
    let state = state_of(&pool);
    let app = test_router(pool.clone());
    let fx = fixture(&pool, "Owner").await;
    let dest = destination(&pool, &fx).await;
    add_existing(&pool, &fx, &dest, 1, &[existing(1, None, None)]).await;
    let run = ready_run(
        &pool,
        fx.workspace_id,
        &[row("KEY-1", "To Do"), row("KEY-2", "To Do")],
    )
    .await;
    started(&state, run, fx.user_id, dest.request()).await;
    let after_first = snapshot(&pool, run, dest.id).await;

    // The same request again: the Run, and nothing changes.
    let again = json_request(
        &app,
        &fx.token,
        Method::POST,
        &start_path(&fx, run),
        dest.body(),
        StatusCode::OK,
    )
    .await;
    assert_eq!(again["status"], "importing");
    assert_eq!(again["destination"]["project_id"], json!(dest.id));
    assert_eq!(snapshot(&pool, run, dest.id).await, after_first);
    // Also by another admin, and with a mapping that differs: the mapping is changed with
    // PATCH, not by a repeated start.
    let admin = another_admin(&pool, &fx).await;
    let mut request = dest.request();
    request.status_mapping.status_ids.clear();
    request.status_mapping.workflow_revision = 99;
    started(&state, run, admin, request).await;
    assert_eq!(snapshot(&pool, run, dest.id).await, after_first);

    // A different destination, or different options, is refused.
    let other_dest = destination_keyed(&pool, &fx, "OTHER").await;
    let mut cases: Vec<(&str, StartRequest)> = Vec::new();
    let mut request = dest.request();
    request.target_project_id = other_dest.id;
    cases.push(("destination", request));
    for (what, change) in [
        ("keep_source_ids", 0),
        ("import_attachments", 1),
        ("import_sprints", 2),
    ] {
        let mut request = dest.request();
        match change {
            0 => request.keep_source_ids = false,
            1 => request.import_attachments = false,
            _ => request.import_sprints = false,
        }
        cases.push((what, request));
    }
    for (what, request) in cases {
        let error = refused(start_run(&state, run, fx.user_id, request, WAIT).await);
        assert!(matches!(error, AppError::Conflict(_)), "{what}: {error:?}");
        assert_eq!(snapshot(&pool, run, dest.id).await, after_first, "{what}");
    }
    cleanup(&pool, &[fx]).await;
    sqlx::query("DELETE FROM users WHERE id = $1")
        .bind(admin)
        .execute(&pool)
        .await
        .unwrap();
}

#[tokio::test]
async fn slow_start_answers_preparing() {
    let pool = pool_of_ten().await;
    let state = state_of(&pool);
    let app = test_router(pool.clone());
    let fx = fixture(&pool, "Owner").await;
    let dest = destination(&pool, &fx).await;
    let run = ready_run(&pool, fx.workspace_id, &[row("KEY-1", "To Do")]).await;

    // Another transaction holds the project, so the planning cannot finish.
    let held = hold_project(&pool, dest.id).await;
    let outcome = start_run(
        &state,
        run,
        fx.user_id,
        dest.request(),
        Duration::from_millis(50),
    )
    .await
    .unwrap();
    assert!(matches!(outcome, StartOutcome::Preparing));
    wait_until_blocked_by(&pool, held.pid, 1).await;

    // A repeated start sees the locked run and answers at once, whatever time it may wait.
    let repeated = tokio::time::timeout(
        Duration::from_secs(5),
        json_request(
            &app,
            &fx.token,
            Method::POST,
            &start_path(&fx, run),
            dest.body(),
            StatusCode::ACCEPTED,
        ),
    )
    .await
    .expect("a repeated start must not wait for the planning");
    assert_eq!(repeated, json!({"status": "preparing"}));
    let still = tokio::time::timeout(
        Duration::from_secs(5),
        start_run(&state, run, fx.user_id, dest.request(), WAIT),
    )
    .await
    .expect("and neither must the function");
    assert!(matches!(still.unwrap(), StartOutcome::Preparing));
    assert_eq!(status_of(&pool, run).await, "ready");

    // When the project is free the planning that was started goes on and finishes.
    held.release().await;
    eventually("the planning", || async {
        status_of(&pool, run).await == "importing"
    })
    .await;
    assert_eq!(planned(&pool, run).await, [Some(1)]);
    let again = started(&state, run, fx.user_id, dest.request()).await;
    assert!(matches!(again, StartOutcome::Started(_)));
    cleanup(&pool, &[fx]).await;
}

// ---- a failed plan -----------------------------------------------------------------

/// Makes the plan fail after it has moved the issues: another transaction holds the first row of
/// the run, so that the plan waits for it when it writes the numbers, and the session of the plan
/// is ended there. Nothing but the run's own rows and the sessions waiting for them are touched, so
/// tests that run side by side are not in each other's way.
async fn hold_first_row_of_the_run(pool: &PgPool, run: Uuid) -> HeldProject {
    let mut tx = pool.begin().await.unwrap();
    let pid: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
        .fetch_one(&mut *tx)
        .await
        .unwrap();
    sqlx::query("SELECT seq FROM import_run_issues WHERE run_id = $1 AND seq = 1 FOR UPDATE")
        .bind(run)
        .fetch_one(&mut *tx)
        .await
        .unwrap();
    HeldProject { tx, pid }
}

/// Ends the sessions that wait for the one that holds the lock.
async fn end_the_waiting_sessions(pool: &PgPool, holder: i32) {
    let ended: Vec<bool> = sqlx::query_scalar(
        "SELECT pg_terminate_backend(pid) FROM pg_stat_activity WHERE $1 = ANY(pg_blocking_pids(pid))",
    )
    .bind(holder)
    .fetch_all(pool)
    .await
    .unwrap();
    assert_eq!(ended, [true], "the plan was waiting for the lock");
}

async fn prepare_error_of(pool: &PgPool, run: Uuid) -> Option<String> {
    sqlx::query_scalar("SELECT prepare_error FROM import_runs WHERE id = $1")
        .bind(run)
        .fetch_one(pool)
        .await
        .unwrap()
}

#[tokio::test]
async fn failed_start_is_reported_once_and_changes_nothing() {
    let pool = pool_of_ten().await;
    let state = state_of(&pool);
    let fx = fixture(&pool, "Owner").await;
    let dest = destination(&pool, &fx).await;
    // The plan moves this issue, and then fails.
    add_existing(&pool, &fx, &dest, 1, &[existing(1, None, None)]).await;
    let run = ready_run(&pool, fx.workspace_id, &[row("KEY-1", "To Do")]).await;
    let before = snapshot(&pool, run, dest.id).await;

    // The caller that waited for the plan is told, and nothing is kept for later.
    let held = hold_first_row_of_the_run(&pool, run).await;
    let plan = tokio::spawn({
        let (state, user, request) = (state.clone(), fx.user_id, dest.request());
        async move { start_run(&state, run, user, request, WAIT).await }
    });
    wait_until_blocked_by(&pool, held.pid, 1).await;
    end_the_waiting_sessions(&pool, held.pid).await;
    let error = refused(plan.await.unwrap());
    held.release().await;
    let message = match &error {
        AppError::Conflict(message) => message.clone(),
        other => panic!("{other:?}"),
    };
    assert!(!message.is_empty());
    assert_eq!(
        snapshot(&pool, run, dest.id).await,
        before,
        "nothing changed"
    );
    assert_eq!(prepare_error_of(&pool, run).await, None);

    // A caller that did not wait learns of it from the next start, once. The plan fails in the
    // same way after its caller has stopped waiting.
    let held = hold_first_row_of_the_run(&pool, run).await;
    let outcome = start_run(
        &state,
        run,
        fx.user_id,
        dest.request(),
        Duration::from_millis(50),
    )
    .await
    .unwrap();
    assert!(matches!(outcome, StartOutcome::Preparing));
    wait_until_blocked_by(&pool, held.pid, 1).await;
    end_the_waiting_sessions(&pool, held.pid).await;
    held.release().await;
    eventually("the failure to be kept", || async {
        prepare_error_of(&pool, run).await.is_some()
    })
    .await;
    let stored = prepare_error_of(&pool, run).await.unwrap();
    assert_eq!(snapshot(&pool, run, dest.id).await.issues, before.issues);
    // A message for people: nothing of the database.
    for forbidden in [
        "duplicate",
        "constraint",
        "key value",
        "sql",
        "postgres",
        "database",
    ] {
        assert!(
            !stored.to_lowercase().contains(forbidden),
            "{forbidden} in {stored:?}"
        );
    }

    // The cause is gone. The next start only reports: it does not plan in that call.
    let reported = refused(start_run(&state, run, fx.user_id, dest.request(), WAIT).await);
    assert!(is_conflict(&reported, &stored), "{reported:?}");
    assert_eq!(
        status_of(&pool, run).await,
        "ready",
        "not planned in that call"
    );
    assert_eq!(prepare_error_of(&pool, run).await, None, "and cleared");
    assert_eq!(snapshot(&pool, run, dest.id).await.issues, before.issues);

    // The one after plans again.
    let StartOutcome::Started(run_row) = started(&state, run, fx.user_id, dest.request()).await
    else {
        panic!("not started");
    };
    assert_eq!(run_row.status, "importing");
    assert_eq!(planned(&pool, run).await, [Some(2)]);
    cleanup(&pool, &[fx]).await;
}

// ---- one import per project ---------------------------------------------------------

#[tokio::test]
async fn second_run_into_the_project_is_refused() {
    let pool = test_pool().await;
    let state = state_of(&pool);
    let app = test_router(pool.clone());
    let fx = fixture(&pool, "Owner").await;
    let dest = destination(&pool, &fx).await;
    let first = ready_run(&pool, fx.workspace_id, &[row("KEY-1", "To Do")]).await;
    let second = ready_run(&pool, fx.workspace_id, &[row("KEY-2", "To Do")]).await;
    started(&state, first, fx.user_id, dest.request()).await;
    let before = snapshot(&pool, second, dest.id).await;

    // The message names who started the first.
    let body = json_request(
        &app,
        &fx.token,
        Method::POST,
        &start_path(&fx, second),
        dest.body(),
        StatusCode::CONFLICT,
    )
    .await;
    assert!(body.to_string().contains("Endpoint Test User"), "{body}");
    assert_eq!(snapshot(&pool, second, dest.id).await, before);

    // When that user is gone, it says so.
    sqlx::query("UPDATE users SET name = 'Gone' WHERE id = $1")
        .bind(fx.user_id)
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query("UPDATE import_runs SET started_by = NULL WHERE id = $1")
        .bind(first)
        .execute(&pool)
        .await
        .unwrap();
    let body = json_request(
        &app,
        &fx.token,
        Method::POST,
        &start_path(&fx, second),
        dest.body(),
        StatusCode::CONFLICT,
    )
    .await;
    assert!(body.to_string().contains("another admin"), "{body}");

    // Once the first is cancelled the project is free.
    store::cancel_run(&pool, fx.workspace_id, first)
        .await
        .unwrap();
    let StartOutcome::Started(_) = started(&state, second, fx.user_id, dest.request()).await else {
        panic!("not started");
    };
    cleanup(&pool, &[fx]).await;
}

#[tokio::test]
async fn two_runs_started_into_one_project_at_the_same_moment_open_only_one() {
    let pool = pool_of_ten().await;
    let state = state_of(&pool);
    let fx = fixture(&pool, "Owner").await;
    let dest = destination(&pool, &fx).await;
    let a = ready_run(&pool, fx.workspace_id, &[row("KEY-1", "To Do")]).await;
    let b = ready_run(&pool, fx.workspace_id, &[row("KEY-2", "To Do")]).await;

    // Both starts are waiting for the project when it is let go.
    let held = hold_project(&pool, dest.id).await;
    let mut results = Vec::new();
    for (run, waiting) in [(a, 1), (b, 2)] {
        let (state, request, user) = (state.clone(), dest.request(), fx.user_id);
        results.push(tokio::spawn(async move {
            start_run(&state, run, user, request, WAIT).await
        }));
        wait_until_blocked_by(&pool, held.pid, waiting).await;
    }
    held.release().await;
    let first = results.remove(0).await.unwrap();
    let second = results.remove(0).await.unwrap();

    // The one that asked first opened its import; the other is told who is importing.
    assert!(matches!(first, Ok(StartOutcome::Started(_))), "{first:?}");
    let error = refused(second);
    assert!(is_conflict(&error, "Endpoint Test User"), "{error:?}");
    assert_eq!(status_of(&pool, a).await, "importing");
    assert_eq!(status_of(&pool, b).await, "ready");
    assert_eq!(planned(&pool, b).await, [None]);
    let importing: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM import_runs WHERE project_id = $1 AND status = 'importing'",
    )
    .bind(dest.id)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(importing, 1);
    cleanup(&pool, &[fx]).await;
}

#[tokio::test]
async fn the_index_stops_a_run_that_slipped_past_the_check() {
    let pool = pool_of_ten().await;
    let state = state_of(&pool);
    let fx = fixture(&pool, "Owner").await;
    let dest = destination(&pool, &fx).await;
    add_existing(
        &pool,
        &fx,
        &dest,
        5,
        &[existing(5, Some("KEY-5"), Some(SOURCE))],
    )
    .await;
    let run = ready_run(&pool, fx.workspace_id, &[row("KEY-5", "To Do")]).await;
    let rival = add_run(&pool, fx.workspace_id, "ready").await;

    // The planning waits for a lock on the issue it matches, after it has seen that no run is
    // importing. Meanwhile another import opens. Opening one needs a share lock on the project
    // row, which the plan holds, so this switches the foreign key checks off for its one
    // statement: it stands for any path that ever gets past the lock.
    let mut holder = pool.begin().await.unwrap();
    let pid: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
        .fetch_one(&mut *holder)
        .await
        .unwrap();
    sqlx::query("SELECT id FROM issues WHERE project_id = $1 AND external_id = 'KEY-5' FOR UPDATE")
        .bind(dest.id)
        .fetch_one(&mut *holder)
        .await
        .unwrap();
    let task = tokio::spawn({
        let (state, request, user) = (state.clone(), dest.request(), fx.user_id);
        async move { start_run(&state, run, user, request, WAIT).await }
    });
    wait_until_blocked_by(&pool, pid, 1).await;
    let mut other = pool.begin().await.unwrap();
    sqlx::query("SET LOCAL session_replication_role = replica")
        .execute(&mut *other)
        .await
        .unwrap();
    sqlx::query("UPDATE import_runs SET status = 'importing', project_id = $2, started_by = $3 WHERE id = $1")
        .bind(rival)
        .bind(dest.id)
        .bind(fx.user_id)
        .execute(&mut *other)
        .await
        .unwrap();
    other.commit().await.unwrap();
    holder.rollback().await.unwrap();

    let error = refused(task.await.unwrap());
    assert!(is_conflict(&error, "Endpoint Test User"), "{error:?}");
    assert_eq!(status_of(&pool, run).await, "ready");
    assert_eq!(planned(&pool, run).await, [None]);
    assert_eq!(
        prepare_error_of(&pool, run).await,
        None,
        "a refusal, not a failure"
    );
    cleanup(&pool, &[fx]).await;
}

#[tokio::test]
async fn single_import_is_refused_while_a_run_imports_into_the_project() {
    let pool = test_pool().await;
    let state = state_of(&pool);
    let app = test_router(pool.clone());
    let fx = fixture(&pool, "Owner").await;
    let dest = destination(&pool, &fx).await;
    let run = ready_run(&pool, fx.workspace_id, &[row("KEY-1", "To Do")]).await;
    let single = |expected: StatusCode| {
        let path = format!("/api/v1/workspaces/{}/sync/import", fx.workspace_id);
        let (app, token) = (app.clone(), fx.token.clone());
        let body = json!({"target_project_id": dest.id, "source_id": SOURCE,
                          "project_name": "Imported", "project_key": "KEY", "issues": [{
                              "external_id": "KEY-9", "title": "Single", "status": "Todo",
                              "issue_type": "task", "priority": "medium"}]});
        async move { json_request(&app, &token, Method::POST, &path, body, expected).await }
    };
    // Without a run the import works.
    single(StatusCode::OK).await;
    started(&state, run, fx.user_id, dest.request()).await;
    let before = snapshot(&pool, run, dest.id).await;

    let body = single(StatusCode::CONFLICT).await;
    let message = body.to_string();
    assert!(message.contains("Endpoint Test User"), "{message}");
    assert_eq!(snapshot(&pool, run, dest.id).await, before);

    // The same message the run's own conflict has.
    let other = ready_run(&pool, fx.workspace_id, &[row("KEY-2", "To Do")]).await;
    let error = refused(start_run(&state, other, fx.user_id, dest.request(), WAIT).await);
    let AppError::Conflict(run_message) = error else {
        panic!("not a conflict");
    };
    assert_eq!(body["error"]["message"], json!(run_message));

    // A cancelled run no longer stands in the way.
    store::cancel_run(&pool, fx.workspace_id, run)
        .await
        .unwrap();
    single(StatusCode::OK).await;
    cleanup(&pool, &[fx]).await;
}

/// A single import and a start into the same project, queued for it in this order: the one
/// that asked first goes first, and the other sees what it left.
async fn single_import_and_start(single_first: bool) {
    let pool = pool_of_ten().await;
    let state = state_of(&pool);
    let app = test_router(pool.clone());
    let fx = fixture(&pool, "Owner").await;
    let dest = destination(&pool, &fx).await;
    add_existing(&pool, &fx, &dest, 1, &[existing(1, None, None)]).await;
    let run = ready_run(
        &pool,
        fx.workspace_id,
        &[row("KEY-1", "To Do"), row("KEY-2", "To Do")],
    )
    .await;

    let held = hold_project(&pool, dest.id).await;
    let single = || {
        let (app, token, path, body) = (
            app.clone(),
            fx.token.clone(),
            format!("/api/v1/workspaces/{}/sync/import", fx.workspace_id),
            json!({"target_project_id": dest.id, "source_id": SOURCE,
                   "project_name": "Imported", "project_key": "KEY",
                   "issues": [{"external_id": "KEY-1", "title": "Single",
                               "status": "Todo", "issue_type": "task", "priority": "medium"}]}),
        );
        tokio::spawn(async move { status_of_request(&app, &token, &path, body).await })
    };
    let start = || {
        let (state, request, user) = (state.clone(), dest.request(), fx.user_id);
        tokio::spawn(async move { start_run(&state, run, user, request, WAIT).await })
    };
    let (single_task, start_task);
    if single_first {
        single_task = single();
        wait_until_blocked_by(&pool, held.pid, 1).await;
        start_task = start();
        wait_until_blocked_by(&pool, held.pid, 2).await;
    } else {
        start_task = start();
        wait_until_blocked_by(&pool, held.pid, 1).await;
        single_task = single();
        wait_until_blocked_by(&pool, held.pid, 2).await;
    }
    held.release().await;
    let single_status = single_task.await.unwrap();
    let started = start_task.await.unwrap();

    let numbers: Vec<(String, i32)> = sqlx::query_as(
        "SELECT COALESCE(external_id, title), issue_number FROM issues WHERE project_id = $1
         ORDER BY issue_number",
    )
    .bind(dest.id)
    .fetch_all(&pool)
    .await
    .unwrap();
    if single_first {
        // The single import went first and imported KEY-1 on another number; the start then
        // planned over the project as it was left: KEY-1 is that issue, KEY-2 is new and finds
        // its number taken.
        assert_eq!(single_status, StatusCode::OK);
        assert!(
            matches!(started, Ok(StartOutcome::Started(_))),
            "{started:?}"
        );
        assert_eq!(planned(&pool, run).await, [None, Some(3)]);
        assert_eq!(requested(&pool, run).await, [None, Some(2)]);
        let distinct: i64 = sqlx::query_scalar(
            "SELECT count(DISTINCT issue_number) FROM issues WHERE project_id = $1",
        )
        .bind(dest.id)
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(distinct, numbers.len() as i64);
    } else {
        // The start went first and opened its import: the single import is refused and left
        // nothing behind.
        assert_eq!(single_status, StatusCode::CONFLICT);
        assert!(
            matches!(started, Ok(StartOutcome::Started(_))),
            "{started:?}"
        );
        assert_eq!(planned(&pool, run).await, [Some(3), Some(2)]);
        assert_eq!(requested(&pool, run).await, [Some(1), None]);
        let singles: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM issues WHERE project_id = $1 AND title = 'Single'",
        )
        .bind(dest.id)
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(singles, 0);
    }
    cleanup(&pool, &[fx]).await;
}

#[tokio::test]
async fn a_single_import_that_asked_first_goes_first_and_the_start_plans_over_its_issues() {
    single_import_and_start(true).await;
}

#[tokio::test]
async fn a_start_that_asked_first_goes_first_and_the_single_import_is_refused() {
    single_import_and_start(false).await;
}

// ---- cancelling ----------------------------------------------------------------------

#[tokio::test]
async fn cancel_while_the_plan_runs_is_refused_and_after_the_start_it_keeps_what_was_planned() {
    let pool = pool_of_ten().await;
    let state = state_of(&pool);
    let app = test_router(pool.clone());
    let fx = fixture(&pool, "Owner").await;
    let dest = destination(&pool, &fx).await;
    let before = add_existing(&pool, &fx, &dest, 1, &[existing(1, None, None)]).await;
    let run = ready_run(&pool, fx.workspace_id, &[row("KEY-1", "To Do")]).await;

    let held = hold_project(&pool, dest.id).await;
    let outcome = start_run(
        &state,
        run,
        fx.user_id,
        dest.request(),
        Duration::from_millis(50),
    )
    .await
    .unwrap();
    assert!(matches!(outcome, StartOutcome::Preparing));
    wait_until_blocked_by(&pool, held.pid, 1).await;
    // The plan holds the run: cancelling is a conflict, not a wait.
    json_request(
        &app,
        &fx.token,
        Method::POST,
        &format!("{}/cancel", run_path(&fx, run)),
        json!({}),
        StatusCode::CONFLICT,
    )
    .await;
    assert_eq!(status_of(&pool, run).await, "ready");
    // So is a change of the mapping.
    json_request(
        &app,
        &fx.token,
        Method::PATCH,
        &mapping_path(&fx, run),
        json!({"status_ids": {}}),
        StatusCode::CONFLICT,
    )
    .await;

    held.release().await;
    eventually("the planning", || async {
        status_of(&pool, run).await == "importing"
    })
    .await;
    let planned_before = snapshot(&pool, run, dest.id).await;
    // After the start, cancel works, and the planned numbers stay.
    let cancelled = json_request(
        &app,
        &fx.token,
        Method::POST,
        &format!("{}/cancel", run_path(&fx, run)),
        json!({}),
        StatusCode::OK,
    )
    .await;
    assert_eq!(cancelled["status"], "cancelled");
    let mut after = snapshot(&pool, run, dest.id).await;
    assert_eq!(after.run.0, "cancelled");
    after.run.0 = "importing".into();
    assert_eq!(after, planned_before);
    let number: i32 = sqlx::query_scalar("SELECT issue_number FROM issues WHERE id = $1")
        .bind(before[0])
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(number, 1, "the existing issue did not move");
    // A start of a cancelled run is refused.
    let error = refused(start_run(&state, run, fx.user_id, dest.request(), WAIT).await);
    assert!(matches!(error, AppError::Conflict(_)), "{error:?}");
    cleanup(&pool, &[fx]).await;
}

// ---- numbers never change after the start ------------------------------------------------

#[tokio::test]
async fn no_issue_changes_number_after_start() {
    let pool = test_pool().await;
    let state = state_of(&pool);
    let app = test_router(pool.clone());
    let fx = fixture(&pool, "Owner").await;
    let dest = destination(&pool, &fx).await;
    add_existing(
        &pool,
        &fx,
        &dest,
        4,
        &[
            existing(1, None, None),
            existing(3, Some("KEY-8"), Some(SOURCE)),
            existing(4, None, None),
        ],
    )
    .await;
    let rows: Vec<Row> = (1..=12)
        .map(|n| row(&format!("KEY-{n}"), "To Do"))
        .collect();
    let run = ready_run(&pool, fx.workspace_id, &rows).await;
    started(&state, run, fx.user_id, dest.request()).await;
    let planned_once = snapshot(&pool, run, dest.id).await;

    // Repeating, a refused start, a mapping change: the numbers stay where the plan put them.
    started(&state, run, fx.user_id, dest.request()).await;
    let mut other = dest.request();
    other.keep_source_ids = false;
    let _ = start_run(&state, run, fx.user_id, other, WAIT).await;
    json_request(
        &app,
        &fx.token,
        Method::PATCH,
        &mapping_path(&fx, run),
        json!({"status_ids": {"To Do": dest.columns["Done"]}}),
        StatusCode::OK,
    )
    .await;
    assert_eq!(snapshot(&pool, run, dest.id).await, planned_once);
    // No two issues share a number, and the issue of KEY-8 keeps the one it was on.
    let numbers: Vec<i32> =
        sqlx::query_scalar("SELECT issue_number FROM issues WHERE project_id = $1")
            .bind(dest.id)
            .fetch_all(&pool)
            .await
            .unwrap();
    assert_eq!(
        numbers
            .iter()
            .collect::<std::collections::HashSet<_>>()
            .len(),
        numbers.len()
    );
    let kept: i32 = sqlx::query_scalar(
        "SELECT issue_number FROM issues WHERE project_id = $1 AND external_id = 'KEY-8'",
    )
    .bind(dest.id)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(kept, 3);
    cleanup(&pool, &[fx]).await;
}

#[tokio::test]
async fn a_planned_number_is_not_handed_to_an_issue_created_after_start() {
    let pool = test_pool().await;
    let state = state_of(&pool);
    let app = test_router(pool.clone());
    let fx = fixture(&pool, "Owner").await;
    let dest = destination(&pool, &fx).await;
    add_existing(&pool, &fx, &dest, 3, &[existing(3, None, None)]).await;
    // The new issues keep their numbers, up to 40 000.
    let run = ready_run(
        &pool,
        fx.workspace_id,
        &[
            row("KEY-40000", "To Do"),
            row("KEY-20", "To Do"),
            row("KEY-3", "To Do"),
        ],
    )
    .await;
    started(&state, run, fx.user_id, dest.request()).await;
    let reserved: Vec<i32> = planned(&pool, run).await.into_iter().flatten().collect();
    assert_eq!(reserved, [40_000, 20, 40_001]);

    // A user creates issues while the import runs.
    for _ in 0..3 {
        let created = json_request(
            &app,
            &fx.token,
            Method::POST,
            &format!("/api/v1/projects/{}/issues", dest.id),
            json!({"title": "Made by a user", "status_id": dest.columns["Backlog"]}),
            StatusCode::CREATED,
        )
        .await;
        let number = created["issue_number"].as_i64().unwrap() as i32;
        assert!(number > 40_001, "{number} is below a reserved number");
        assert!(!reserved.contains(&number));
    }
    cleanup(&pool, &[fx]).await;
}

// ---- the same plan as the single import ---------------------------------------------------

/// What a random project and a random run look like.
struct Case {
    counter: i32,
    existing: Vec<Existing>,
    rows: Vec<Row>,
    keep_source_ids: bool,
    /// Numbers of issues that were moved out of the project: their old keys reserve them.
    moved_away: Vec<i32>,
}

fn random_case(seed: u64) -> Case {
    let mut rng = StdRng::seed_from_u64(seed);
    let mut numbers: Vec<i32> = (1..=60).collect();
    let mut existing_issues = Vec::new();
    let mut taken = std::collections::HashSet::new();
    for _ in 0..rng.gen_range(0..30) {
        let number = numbers.swap_remove(rng.gen_range(0..numbers.len()));
        let k = rng.gen_range(1..=70);
        let (key, source) = match rng.gen_range(0..10) {
            0..=3 => (None, None),
            4..=6 => (Some(format!("KEY-{k}")), Some(SOURCE.to_string())),
            7 => (Some(format!("KEY-{k}")), None),
            8 => (
                Some(format!("KEY-{k}")),
                Some("jira:https://other.example.test:1".to_string()),
            ),
            _ => (Some(format!("OTHER-{k}")), Some(SOURCE.to_string())),
        };
        // One issue per key and source, as the table allows.
        if key
            .as_ref()
            .is_some_and(|key| !taken.insert((key.clone(), source.clone())))
        {
            continue;
        }
        existing_issues.push(Existing {
            number,
            external_id: key,
            source,
        });
    }
    let highest = existing_issues.iter().map(|e| e.number).max().unwrap_or(0);
    let mut rows = Vec::new();
    for _ in 0..rng.gen_range(1..40) {
        let k = rng.gen_range(1..=80);
        let key = match rng.gen_range(0..10) {
            0 => format!("XYZ-{k}"),
            _ => format!("KEY-{k}"),
        };
        let mut next = row(&key, "To Do");
        if rng.gen_range(0..20) == 0 {
            next.title = String::new();
        }
        rows.push(next);
        // Some keys come twice.
        if rng.gen_range(0..8) == 0 {
            rows.push(row(&key, "To Do"));
        }
    }
    let moved_away = numbers.iter().copied().take(rng.gen_range(0..6)).collect();
    Case {
        moved_away,
        counter: highest.max(rng.gen_range(0..70)),
        existing: existing_issues,
        rows,
        keep_source_ids: rng.gen_range(0..4) != 0,
    }
}

#[tokio::test]
async fn the_plan_equals_the_single_import_for_random_projects() {
    let pool = test_pool().await;
    let state = state_of(&pool);
    let app = test_router(pool.clone());
    // What the cases cover in all: new issues, collisions, rows that get no number.
    let (mut numbered, mut collided, mut unnumbered) = (0usize, 0usize, 0usize);
    for seed in 0..16u64 {
        let case = random_case(seed);
        let (run_fx, single_fx) = (fixture(&pool, "Owner").await, fixture(&pool, "Owner").await);
        let (run_dest, single_dest) = (
            destination(&pool, &run_fx).await,
            destination(&pool, &single_fx).await,
        );
        let run_issues =
            add_existing(&pool, &run_fx, &run_dest, case.counter, &case.existing).await;
        let single_issues = add_existing(
            &pool,
            &single_fx,
            &single_dest,
            case.counter,
            &case.existing,
        )
        .await;
        let run = ready_run(&pool, run_fx.workspace_id, &case.rows).await;
        for fx in [&run_fx, &single_fx] {
            for number in &case.moved_away {
                sqlx::query(
                    "INSERT INTO issue_key_redirects (workspace_id, old_key, issue_id, reason)
                     VALUES ($1, $2, NULL, 'moved')",
                )
                .bind(fx.workspace_id)
                .bind(format!("KEY-{number}"))
                .execute(&pool)
                .await
                .unwrap();
            }
        }

        let mut request = run_dest.request();
        request.keep_source_ids = case.keep_source_ids;
        started(&state, run, run_fx.user_id, request).await;

        let items: Vec<Value> = case
            .rows
            .iter()
            .map(|r| {
                json!({"external_id": r.key, "title": r.title, "status": r.status,
                       "issue_type": "task", "priority": "medium"})
            })
            .collect();
        let response = json_request(
            &app,
            &single_fx.token,
            Method::POST,
            &format!("/api/v1/workspaces/{}/sync/import", single_fx.workspace_id),
            json!({"target_project_id": single_dest.id, "source_id": SOURCE,
                   "project_name": "Imported", "project_key": "KEY", "issues": items,
                   "keep_source_ids": case.keep_source_ids,
                   "status_mapping": {"workflow_revision": single_dest.revision,
                                      "status_ids": {"To Do": single_dest.columns["Backlog"]}}}),
            StatusCode::OK,
        )
        .await;

        // The number every created row got.
        let mut single_numbers: Vec<Option<i32>> = Vec::new();
        for outcome in response["outcomes"].as_array().unwrap() {
            single_numbers.push(if outcome["result"] == "created" {
                let id: Uuid = outcome["issue_id"].as_str().unwrap().parse().unwrap();
                Some(
                    sqlx::query_scalar("SELECT issue_number FROM issues WHERE id = $1")
                        .bind(id)
                        .fetch_one(&pool)
                        .await
                        .unwrap(),
                )
            } else {
                None
            });
        }
        assert_eq!(
            planned(&pool, run).await,
            single_numbers,
            "seed {seed}: numbers"
        );
        numbered += single_numbers.iter().flatten().count();
        unnumbered += single_numbers.iter().filter(|n| n.is_none()).count();

        // The same rows wanted a number that was taken.
        let mut single_requested: Vec<Option<i32>> = vec![None; case.rows.len()];
        for collision in response["number_collisions"].as_array().unwrap() {
            let row = collision["row"].as_u64().unwrap() as usize;
            single_requested[row - 1] =
                Some(collision["requested_number"].as_i64().unwrap() as i32);
        }
        assert_eq!(
            requested(&pool, run).await,
            single_requested,
            "seed {seed}: collisions"
        );
        collided += single_requested.iter().flatten().count();

        let counter = |project: Uuid| {
            let pool = pool.clone();
            async move {
                sqlx::query_scalar::<_, i32>("SELECT issue_counter FROM projects WHERE id = $1")
                    .bind(project)
                    .fetch_one(&pool)
                    .await
                    .unwrap()
            }
        };
        assert_eq!(
            counter(run_dest.id).await,
            counter(single_dest.id).await,
            "seed {seed}: counter"
        );
        // The issues that were there before stand on the same numbers.
        let numbers_of = |ids: Vec<Uuid>| {
            let pool = pool.clone();
            async move {
                let mut numbers = Vec::new();
                for id in ids {
                    numbers.push(
                        sqlx::query_scalar::<_, i32>(
                            "SELECT issue_number FROM issues WHERE id = $1",
                        )
                        .bind(id)
                        .fetch_one(&pool)
                        .await
                        .unwrap(),
                    );
                }
                numbers
            }
        };
        let before: Vec<i32> = case.existing.iter().map(|issue| issue.number).collect();
        for ids in [run_issues, single_issues] {
            assert_eq!(
                numbers_of(ids).await,
                before,
                "seed {seed}: the issues that were there"
            );
        }
        cleanup(&pool, &[run_fx, single_fx]).await;
    }
    assert!(
        numbered > 100 && collided > 20 && unnumbered > 20,
        "the cases cover too little: {numbered} numbered, {collided} collided, {unnumbered} not"
    );
}

#[tokio::test]
async fn an_issue_another_transaction_moves_away_is_waited_for_and_then_not_matched() {
    let pool = pool_of_ten().await;
    let state = state_of(&pool);
    let fx = fixture(&pool, "Owner").await;
    let dest = destination(&pool, &fx).await;
    let ids = add_existing(
        &pool,
        &fx,
        &dest,
        5,
        &[existing(5, Some("KEY-5"), Some(SOURCE))],
    )
    .await;
    let run = ready_run(&pool, fx.workspace_id, &[row("KEY-5", "To Do")]).await;
    // Another transaction is moving that issue to another project.
    let target = fixture(&pool, "Owner").await;
    let target_dest = destination(&pool, &target).await;
    let mut mover = pool.begin().await.unwrap();
    let pid: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
        .fetch_one(&mut *mover)
        .await
        .unwrap();
    sqlx::query(
        "UPDATE issues SET project_id = $2, status_id = $3, issue_number = 1 WHERE id = $1",
    )
    .bind(ids[0])
    .bind(target_dest.id)
    .bind(target_dest.columns["Backlog"])
    .execute(&mut *mover)
    .await
    .unwrap();

    let task = tokio::spawn({
        let (state, request, user) = (state.clone(), dest.request(), fx.user_id);
        async move { start_run(&state, run, user, request, WAIT).await }
    });
    wait_until_blocked_by(&pool, pid, 1).await;
    mover.commit().await.unwrap();
    task.await.unwrap().unwrap();

    // The row was waiting for the issue to be settled, and then found it gone: it is new.
    assert_eq!(planned(&pool, run).await, [Some(5)]);
    cleanup(&pool, &[target, fx]).await;
}

// ---- who may start -----------------------------------------------------------------------

#[tokio::test]
async fn an_admin_whose_workspace_denies_manage_integrations_gets_403_on_both_routes() {
    let pool = test_pool().await;
    let app = test_router(pool.clone());
    let admin = fixture(&pool, "Admin").await;
    let dest = destination(&pool, &admin).await;
    let run = ready_run(&pool, admin.workspace_id, &[row("KEY-1", "To Do")]).await;
    sqlx::query(
        "INSERT INTO configuration_revisions(workspace_id, revision, configuration)
         VALUES ($1, 1, '{\"restrictions\": {\"Admin\": [\"manage_integrations\"]}}')",
    )
    .bind(admin.workspace_id)
    .execute(&pool)
    .await
    .unwrap();
    let before = snapshot(&pool, run, dest.id).await;
    for (method, path, body) in [
        (Method::POST, start_path(&admin, run), dest.body()),
        (
            Method::PATCH,
            mapping_path(&admin, run),
            json!({"status_ids": {}}),
        ),
    ] {
        let answer = json_request(
            &app,
            &admin.token,
            method,
            &path,
            body,
            StatusCode::FORBIDDEN,
        )
        .await;
        assert!(
            answer
                .to_string()
                .contains("Your organization restricts this action"),
            "{answer}"
        );
    }
    assert_eq!(snapshot(&pool, run, dest.id).await, before);
    cleanup(&pool, &[admin]).await;
}

#[tokio::test]
async fn a_member_cannot_start_a_run_or_change_its_mapping() {
    let pool = test_pool().await;
    let app = test_router(pool.clone());
    let member = fixture(&pool, "Member").await;
    let dest = destination(&pool, &member).await;
    let run = ready_run(&pool, member.workspace_id, &[row("KEY-1", "To Do")]).await;
    let before = snapshot(&pool, run, dest.id).await;
    for (method, path, body) in [
        (Method::POST, start_path(&member, run), dest.body()),
        (
            Method::PATCH,
            mapping_path(&member, run),
            json!({"status_ids": {}}),
        ),
    ] {
        json_request(
            &app,
            &member.token,
            method,
            &path,
            body,
            StatusCode::FORBIDDEN,
        )
        .await;
    }
    assert_eq!(snapshot(&pool, run, dest.id).await, before);
    cleanup(&pool, &[member]).await;
}

#[tokio::test]
async fn a_run_of_another_workspace_cannot_be_started_or_remapped() {
    let pool = test_pool().await;
    let app = test_router(pool.clone());
    let mine = fixture(&pool, "Owner").await;
    let other = fixture(&pool, "Owner").await;
    let dest = destination(&pool, &mine).await;
    let run = ready_run(&pool, other.workspace_id, &[row("KEY-1", "To Do")]).await;
    for (method, path, body) in [
        (Method::POST, start_path(&mine, run), dest.body()),
        (
            Method::PATCH,
            mapping_path(&mine, run),
            json!({"status_ids": {}}),
        ),
    ] {
        let answer = json_request(
            &app,
            &mine.token,
            method,
            &path,
            body,
            StatusCode::NOT_FOUND,
        )
        .await;
        assert_eq!(answer["error"]["message"], "Import run not found", "{path}");
    }
    assert_eq!(status_of(&pool, run).await, "ready");
    cleanup(&pool, &[mine, other]).await;
}

// ---- the mapping --------------------------------------------------------------------------

#[tokio::test]
async fn the_mapping_is_changed_only_while_importing_and_only_to_columns_of_the_destination() {
    let pool = test_pool().await;
    let state = state_of(&pool);
    let app = test_router(pool.clone());
    let fx = fixture(&pool, "Owner").await;
    let dest = destination(&pool, &fx).await;
    let run = ready_run(
        &pool,
        fx.workspace_id,
        &[row("KEY-1", "To Do"), row("KEY-2", "In Progress")],
    )
    .await;
    let patch = |body: Value, expected: StatusCode| {
        let path = mapping_path(&fx, run);
        let (app, token) = (app.clone(), fx.token.clone());
        async move { json_request(&app, &token, Method::PATCH, &path, body, expected).await }
    };

    // Not before the start.
    patch(
        json!({"status_ids": {"To Do": dest.columns["Done"]}}),
        StatusCode::CONFLICT,
    )
    .await;
    started(&state, run, fx.user_id, dest.request()).await;

    // The given statuses are merged into the stored mapping.
    let changed = patch(
        json!({"status_ids": {"To Do": dest.columns["Done"]}}),
        StatusCode::OK,
    )
    .await;
    assert_eq!(changed["status"], "importing");
    let stored: Value = sqlx::query_scalar("SELECT status_ids FROM import_runs WHERE id = $1")
        .bind(run)
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(stored["To Do"], json!(dest.columns["Done"]));
    assert_eq!(
        stored["In Progress"],
        json!(dest.columns["Doing"]),
        "the others stay"
    );

    // A column that is none of the destination's, and a status the run does not have.
    patch(
        json!({"status_ids": {"To Do": Uuid::new_v4()}}),
        StatusCode::CONFLICT,
    )
    .await;
    let unknown = patch(
        json!({"status_ids": {"Never heard of": dest.columns["Done"]}}),
        StatusCode::BAD_REQUEST,
    )
    .await;
    assert!(unknown.to_string().contains("Never heard of"), "{unknown}");
    // Nothing of a refused change is kept, not even its valid part.
    patch(
        json!({"status_ids": {"In Progress": dest.columns["Done"], "Never heard of": dest.columns["Done"]}}),
        StatusCode::BAD_REQUEST,
    )
    .await;
    let after: Value = sqlx::query_scalar("SELECT status_ids FROM import_runs WHERE id = $1")
        .bind(run)
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(after, stored);

    // Not once the run is over.
    store::cancel_run(&pool, fx.workspace_id, run)
        .await
        .unwrap();
    patch(
        json!({"status_ids": {"To Do": dest.columns["Done"]}}),
        StatusCode::CONFLICT,
    )
    .await;
    cleanup(&pool, &[fx]).await;
}

// ---- sprints ---------------------------------------------------------------------------------

async fn sprints_of(pool: &PgPool, run: Uuid) -> (String, Option<String>) {
    sqlx::query_as("SELECT sprints_state, sprints_reason FROM import_runs WHERE id = $1")
        .bind(run)
        .fetch_one(pool)
        .await
        .unwrap()
}

async fn add_sprint(pool: &PgPool, run: Uuid) {
    sqlx::query(
        "INSERT INTO import_run_sprints (run_id, external_id, name, status, seq)
         VALUES ($1, '12', 'Sprint 12', 'active', 1)",
    )
    .bind(run)
    .execute(pool)
    .await
    .unwrap();
}

#[tokio::test]
async fn the_state_of_the_sprints_is_decided_at_the_start() {
    let pool = test_pool().await;
    let state = state_of(&pool);
    let fx = fixture(&pool, "Owner").await;

    // (name, the site's sprint field is known, a sprint was found, the user wants them)
    let mut results: BTreeMap<&str, (String, Option<String>)> = BTreeMap::new();
    for (index, (name, known, found, wanted)) in [
        ("pending", true, true, true),
        ("left out", true, true, false),
        ("none found", true, false, true),
        ("not known", false, false, true),
        ("not known and left out", false, false, false),
    ]
    .into_iter()
    .enumerate()
    {
        let dest = destination_keyed(&pool, &fx, &format!("SP{index}")).await;
        let run = ready_run(&pool, fx.workspace_id, &[row("KEY-1", "To Do")]).await;
        if known {
            know_the_field(&pool, run).await;
        }
        if found {
            add_sprint(&pool, run).await;
        }
        let mut request = dest.request();
        request.import_sprints = wanted;
        started(&state, run, fx.user_id, request).await;
        results.insert(name, sprints_of(&pool, run).await);
    }
    assert_eq!(results["pending"], ("pending".to_string(), None));
    assert_eq!(results["left out"], ("none".to_string(), None));
    assert_eq!(results["none found"], ("none".to_string(), None));
    // Not knowing says why; leaving them out needs no reason.
    let (state_unknown, reason) = &results["not known"];
    assert_eq!(state_unknown, "none");
    assert!(
        reason
            .as_deref()
            .is_some_and(|text| text.contains("sprint")),
        "{reason:?}"
    );
    assert_eq!(
        results["not known and left out"],
        ("none".to_string(), None)
    );
    cleanup(&pool, &[fx]).await;
}

async fn know_the_field(pool: &PgPool, run: Uuid) {
    sqlx::query("UPDATE import_runs SET sprint_field = 'customfield_10104', sprint_field_known = true WHERE id = $1")
        .bind(run)
        .execute(pool)
        .await
        .unwrap();
}

#[tokio::test]
async fn sprints_are_skipped_when_the_user_may_not_manage_them_or_the_project_has_them_off() {
    let pool = test_pool().await;
    let state = state_of(&pool);
    let admin = fixture(&pool, "Admin").await;
    let forbidden_text = "You may not manage sprints in this workspace, so none were imported.";
    let disabled_text = "Sprints are turned off for this project, so none were imported.";

    // Turned off in the project.
    let dest = destination(&pool, &admin).await;
    sqlx::query("UPDATE projects SET sprint_enabled = false WHERE id = $1")
        .bind(dest.id)
        .execute(&pool)
        .await
        .unwrap();
    let run = ready_run(&pool, admin.workspace_id, &[row("KEY-1", "To Do")]).await;
    add_sprint(&pool, run).await;
    know_the_field(&pool, run).await;
    started(&state, run, admin.user_id, dest.request()).await;
    assert_eq!(
        sprints_of(&pool, run).await,
        ("skipped".to_string(), Some(disabled_text.to_string()))
    );

    // An admin who may not manage sprints: the import goes on without them.
    sqlx::query(
        "INSERT INTO configuration_revisions (workspace_id, revision, configuration)
         VALUES ($1, 1, $2)",
    )
    .bind(admin.workspace_id)
    .bind(json!({"restrictions": {"Admin": ["manage_sprints"]}}))
    .execute(&pool)
    .await
    .unwrap();
    let dest = destination_keyed(&pool, &admin, "OTHER").await;
    let run = ready_run(&pool, admin.workspace_id, &[row("KEY-1", "To Do")]).await;
    add_sprint(&pool, run).await;
    know_the_field(&pool, run).await;
    let StartOutcome::Started(opened) = started(&state, run, admin.user_id, dest.request()).await
    else {
        panic!("not started");
    };
    assert_eq!(opened.status, "importing");
    assert_eq!(
        sprints_of(&pool, run).await,
        ("skipped".to_string(), Some(forbidden_text.to_string()))
    );
    cleanup(&pool, &[admin]).await;
}

// ---- the size ---------------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "measures a plan over 50,000 existing issues and old keys; run by hand"]
async fn plan_over_50000_existing_issues_where_every_number_is_taken() {
    let pool = test_pool().await;
    let state = state_of(&pool);
    let fx = fixture(&pool, "Owner").await;
    let dest = destination(&pool, &fx).await;
    // Issue j sits on number j, which the Jira issue KEY-j of the run wants.
    let moved_away = 25_000;
    sqlx::query(
        "INSERT INTO issues (project_id, issue_number, title, status_id, reporter_id,
                             external_id, external_source)
         SELECT $1, g, 'Existing ' || g, $2, $3, 'KEY-' || (g + 50000), $4
         FROM generate_series(1, 50000) g",
    )
    .bind(dest.id)
    .bind(dest.columns["Backlog"])
    .bind(fx.user_id)
    .bind(SOURCE)
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query("UPDATE projects SET issue_counter = 50000 WHERE id = $1")
        .bind(dest.id)
        .execute(&pool)
        .await
        .unwrap();
    // Half as many issues were moved to another project: their old keys, above the issues here,
    // reserve their numbers too.
    sqlx::query(
        "INSERT INTO issue_key_redirects (workspace_id, old_key, issue_id, reason)
         SELECT $1, 'KEY-' || (50000 + g), NULL, 'moved' FROM generate_series(1, $2::int) g",
    )
    .bind(fx.workspace_id)
    .bind(moved_away)
    .execute(&pool)
    .await
    .unwrap();
    let rows: Vec<Row> = (1..=100)
        .map(|n| row(&format!("KEY-{n}"), "To Do"))
        .collect();
    let run = ready_run(&pool, fx.workspace_id, &rows).await;

    let started_at = Instant::now();
    started(&state, run, fx.user_id, dest.request()).await;
    eprintln!(
        "plan_over_50000_existing_issues_where_every_number_is_taken: {:?}",
        started_at.elapsed()
    );
    assert_eq!(requested(&pool, run).await.iter().flatten().count(), 100);
    let numbers: Vec<i32> = planned(&pool, run).await.into_iter().flatten().collect();
    assert_eq!(numbers.len(), 100);
    assert!(numbers.iter().all(|number| *number > 50_000 + moved_away));
    cleanup(&pool, &[fx]).await;
}

// ---- the project lock of a start --------------------------------------------------------------

/// A transaction that holds a matching issue the way the editor of issues does, and what a start
/// of its own does meanwhile: it plans the numbers holding the project, and waits for the issue.
struct StartBehindAnEdit {
    pool: PgPool,
    fx: Fixture,
    dest: Dest,
    editor: sqlx::Transaction<'static, sqlx::Postgres>,
    editor_pid: i32,
    issue: Uuid,
    run: Uuid,
    start: tokio::task::JoinHandle<Result<StartOutcome, AppError>>,
}

impl StartBehindAnEdit {
    async fn new() -> Self {
        let pool = pool_of_ten().await;
        let state = state_of(&pool);
        let fx = fixture(&pool, "Owner").await;
        let dest = destination(&pool, &fx).await;
        let ids = add_existing(
            &pool,
            &fx,
            &dest,
            5,
            &[existing(5, Some("KEY-5"), Some(SOURCE))],
        )
        .await;
        let run = ready_run(&pool, fx.workspace_id, &[row("KEY-5", "To Do")]).await;
        let mut editor = pool.begin().await.unwrap();
        let editor_pid: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
            .fetch_one(&mut *editor)
            .await
            .unwrap();
        sqlx::query("SELECT id FROM issues WHERE id = $1 FOR UPDATE")
            .bind(ids[0])
            .fetch_one(&mut *editor)
            .await
            .unwrap();
        let start = tokio::spawn({
            let (request, user) = (dest.request(), fx.user_id);
            async move { start_run(&state, run, user, request, WAIT).await }
        });
        wait_until_blocked_by(&pool, editor_pid, 1).await;
        StartBehindAnEdit {
            pool,
            fx,
            dest,
            editor,
            editor_pid,
            issue: ids[0],
            run,
            start,
        }
    }
}

#[tokio::test]
async fn an_edit_that_needs_the_project_does_not_wait_for_a_start_that_waits_for_the_issue() {
    let mut behind = StartBehindAnEdit::new().await;
    // Archiving the issue writes a row of its history, which references the project.
    let edit = sqlx::query("UPDATE issues SET archived_at = now() WHERE id = $1")
        .bind(behind.issue)
        .execute(&mut *behind.editor)
        .await;
    assert!(edit.is_ok(), "the edit was chosen as the victim: {edit:?}");
    behind.editor.commit().await.unwrap();
    let outcome = behind.start.await.unwrap();
    assert!(
        matches!(outcome, Ok(StartOutcome::Started(_))),
        "the start was the victim: {outcome:?}"
    );
    cleanup(&behind.pool, &[behind.fx]).await;
}

#[tokio::test]
async fn a_start_that_loses_a_deadlock_with_an_edit_is_repeated_before_it_reports_anything() {
    let mut behind = StartBehindAnEdit::new().await;
    // An edit that really needs the project as the start has it (it hands out a number): the two
    // wait for each other. PostgreSQL ends one of them; whichever it is, the other goes through,
    // and a start that was ended is made again by its task, so the caller hears nothing of it.
    let edit = sqlx::query("UPDATE projects SET issue_counter = issue_counter + 1 WHERE id = $1")
        .bind(behind.dest.id)
        .execute(&mut *behind.editor)
        .await;
    match edit {
        Ok(_) => behind.editor.commit().await.unwrap(),
        Err(sqlx::Error::Database(error)) => {
            assert_eq!(error.code().as_deref(), Some("40P01"), "{error}");
            behind.editor.rollback().await.unwrap();
        }
        Err(other) => panic!("{other:?}"),
    }
    let outcome = behind.start.await.unwrap();
    assert!(
        matches!(outcome, Ok(StartOutcome::Started(_))),
        "{outcome:?}"
    );
    let numbers = planned(&behind.pool, behind.run).await;
    assert_eq!(numbers.len(), 1);
    let _ = behind.editor_pid;
    cleanup(&behind.pool, &[behind.fx]).await;
}

/// Whether a lock of this strength on the project is granted at once to another session.
async fn lock_is_granted(pool: &PgPool, project: Uuid, lock: &str) -> bool {
    let mut tx = pool.begin().await.unwrap();
    let granted = sqlx::query(sqlx::AssertSqlSafe(format!(
        "SELECT id FROM projects WHERE id = $1 FOR {lock} NOWAIT"
    )))
    .bind(project)
    .fetch_one(&mut *tx)
    .await
    .is_ok();
    let _ = tx.rollback().await;
    granted
}

#[tokio::test]
async fn the_project_lock_of_a_start_excludes_what_must_wait_and_lets_the_history_of_an_edit_pass()
{
    let behind = StartBehindAnEdit::new().await;
    let project = behind.dest.id;
    // Another start, the sprint unit, the single import, the workflow, the boards and the
    // addresses of the project (all `FOR UPDATE` or `FOR NO KEY UPDATE`), the timer and the
    // sprint routes (`FOR SHARE`).
    for lock in ["UPDATE", "NO KEY UPDATE", "SHARE"] {
        assert!(
            !lock_is_granted(&behind.pool, project, lock).await,
            "FOR {lock} must wait for a start"
        );
    }
    // A new issue number is an update of the counter of the project.
    let mut creator = behind.pool.begin().await.unwrap();
    sqlx::query("SET LOCAL lock_timeout = '200ms'")
        .execute(&mut *creator)
        .await
        .unwrap();
    let counter =
        sqlx::query("UPDATE projects SET issue_counter = issue_counter + 1 WHERE id = $1")
            .bind(project)
            .execute(&mut *creator)
            .await;
    assert!(counter.is_err(), "a new number must wait for a start");
    let _ = creator.rollback().await;
    // What the history of an edit needs is the key of the project: not excluded.
    assert!(lock_is_granted(&behind.pool, project, "KEY SHARE").await);
    behind.editor.rollback().await.unwrap();
    let outcome = behind.start.await.unwrap();
    assert!(
        matches!(outcome, Ok(StartOutcome::Started(_))),
        "{outcome:?}"
    );
    cleanup(&behind.pool, &[behind.fx]).await;
}

// ---- no second connection while a transaction is open ------------------------------------------

async fn pool_of_one() -> PgPool {
    let url = std::env::var("DATABASE_URL").expect("DATABASE_URL");
    assert!(url.trim_end_matches('/').ends_with("_test"));
    PgPoolOptions::new()
        .max_connections(1)
        .acquire_timeout(Duration::from_millis(500))
        .connect(&url)
        .await
        .unwrap()
}

#[tokio::test]
async fn a_start_that_finds_the_run_locked_answers_preparing_with_a_pool_of_one() {
    let pool = pool_of_ten().await;
    let fx = fixture(&pool, "Owner").await;
    let dest = destination(&pool, &fx).await;
    let run = ready_run(&pool, fx.workspace_id, &[row("KEY-1", "To Do")]).await;
    // Another call holds the run: a plan is under way.
    let mut other = pool.begin().await.unwrap();
    sqlx::query("SELECT id FROM import_runs WHERE id = $1 FOR UPDATE")
        .bind(run)
        .fetch_one(&mut *other)
        .await
        .unwrap();
    let one = pool_of_one().await;
    let wait = Duration::from_secs(10);
    let asked = Instant::now();
    let outcome = start_run(&state_of(&one), run, fx.user_id, dest.request(), wait).await;
    assert!(
        matches!(outcome, Ok(StartOutcome::Preparing)),
        "{outcome:?}"
    );
    // The task saw the lock and said so: it did not wait for a second connection, and then for
    // the lock on the run again, until the caller gave up.
    assert!(asked.elapsed() < wait / 2, "{:?}", asked.elapsed());
    other.rollback().await.unwrap();
    assert_eq!(prepare_error_of(&pool, run).await, None);
    cleanup(&pool, &[fx]).await;
}

// ---- a run with nothing to do ----------------------------------------------------------------

#[tokio::test]
async fn a_start_with_nothing_to_import_finishes_the_run_at_once_and_frees_the_project() {
    let pool = pool_of_ten().await;
    let state = state_of(&pool);
    let fx = fixture(&pool, "Owner").await;
    let dest = destination(&pool, &fx).await;
    let done = Row {
        state: "skipped",
        ..row("KEY-1", "To Do")
    };
    let run = ready_run(&pool, fx.workspace_id, &[done]).await;
    let StartOutcome::Started(opened) = started(&state, run, fx.user_id, dest.request()).await
    else {
        panic!("not started");
    };
    // No step came: the start itself saw that nothing is open.
    assert_eq!(opened.status, "finished");
    assert_eq!(status_of(&pool, run).await, "finished");
    // Nothing keeps another run out of the project.
    let next = ready_run(&pool, fx.workspace_id, &[row("KEY-2", "To Do")]).await;
    started(&state, next, fx.user_id, dest.request()).await;
    assert_eq!(status_of(&pool, next).await, "importing");
    // The same request again changes nothing.
    let again = started(&state, run, fx.user_id, dest.request()).await;
    assert!(matches!(again, StartOutcome::Started(run) if run.status == "finished"));
    cleanup(&pool, &[fx]).await;
}

// ---- the mapping --------------------------------------------------------------------------------

#[tokio::test]
async fn the_start_keeps_the_mapping_of_the_statuses_the_run_has_and_ignores_the_others() {
    let pool = pool_of_ten().await;
    let state = state_of(&pool);
    let fx = fixture(&pool, "Owner").await;
    let dest = destination(&pool, &fx).await;
    let run = ready_run(&pool, fx.workspace_id, &[row("KEY-1", "To Do")]).await;
    // The request maps a status no issue has, and one that is no status of the project at all.
    let mut request = dest.request();
    request
        .status_mapping
        .status_ids
        .insert("Reopened".into(), Uuid::new_v4());
    started(&state, run, fx.user_id, request).await;
    let stored: Value = sqlx::query_scalar("SELECT status_ids FROM import_runs WHERE id = $1")
        .bind(run)
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(
        stored,
        json!({"To Do": dest.columns["Backlog"]}),
        "only the status of the rows"
    );
    cleanup(&pool, &[fx]).await;
}
