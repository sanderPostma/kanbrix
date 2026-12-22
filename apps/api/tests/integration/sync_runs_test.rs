use super::support::{
    approve_sites, cleanup, fixture, json_request, test_pool, test_router, Fixture,
};
use axum::{
    body::to_bytes,
    extract::{Path, State},
    http::{HeaderMap, Method, StatusCode},
    response::IntoResponse,
    routing::{get, post},
    Json, Router,
};
use chrono::{DateTime, Duration, Utc};
use kanbrix_api::common::error::AppError;
use kanbrix_api::domain::workspaces::import_runs::{create_jira_run, lookup_jira_project};
use kanbrix_api::domain::workspaces::jira_content::JiraAuth;
use serde_json::{json, Value};
use sqlx::PgPool;
use std::sync::{
    atomic::{AtomicUsize, Ordering},
    Arc, Mutex,
};
use uuid::Uuid;

const SITE: &str = "https://example.atlassian.net";
const TOKEN: &str = "tok-SECRET-123";
const EMAIL: &str = "jane@example.test";

// ---- helpers ---------------------------------------------------------------

async fn add_run(
    pool: &PgPool,
    ws: Uuid,
    status: &str,
    created_at: DateTime<Utc>,
    finished_at: Option<DateTime<Utc>>,
) -> Uuid {
    sqlx::query_scalar(
        "INSERT INTO import_runs (workspace_id, provider, source_id, base_url, api_version,
             source_project_id, source_project_key, source_project_name, status, estimated_total,
             created_at, finished_at)
         VALUES ($1, 'jira', 'jira:https://example.atlassian.net:10000', 'https://example.atlassian.net',
             3, '10000', 'KEY', 'Example project', $2, 80000, $3, $4)
         RETURNING id",
    )
    .bind(ws)
    .bind(status)
    .bind(created_at)
    .bind(finished_at)
    .fetch_one(pool)
    .await
    .unwrap()
}

async fn add_open_run(pool: &PgPool, ws: Uuid, status: &str) -> Uuid {
    add_run(pool, ws, status, Utc::now(), None).await
}

struct IssueRow<'a> {
    seq: i32,
    state: &'a str,
    key: Option<&'a str>,
    status: Option<&'a str>,
    attachments: (i32, i64),
    unknown: bool,
    comments_state: &'a str,
    restricted: i32,
}

fn issue(seq: i32, state: &'static str) -> IssueRow<'static> {
    IssueRow {
        seq,
        state,
        key: None,
        status: None,
        attachments: (0, 0),
        unknown: false,
        comments_state: "none",
        restricted: 0,
    }
}

async fn add_issue(pool: &PgPool, run: Uuid, row: &IssueRow<'_>) {
    sqlx::query(
        "INSERT INTO import_run_issues (run_id, seq, source_issue_id, external_id, title, issue_type,
             source_status, attachment_count, attachment_bytes, state, unknown_source,
             comments_state, restricted_comments)
         VALUES ($1, $2, $3, $4, $5, 'task', $6, $7, $8, $9, $10, $11, $12)",
    )
    .bind(run)
    .bind(row.seq)
    .bind(format!("{}", 20000 + row.seq))
    .bind(row.key)
    .bind(row.key.map(|key| format!("Title of {key}")))
    .bind(row.status)
    .bind(row.attachments.0)
    .bind(row.attachments.1)
    .bind(row.state)
    .bind(row.unknown)
    .bind(row.comments_state)
    .bind(row.restricted)
    .execute(pool)
    .await
    .unwrap();
}

async fn add_file(pool: &PgPool, run: Uuid, seq: i32, id: &str, state: &str) {
    sqlx::query(
        "INSERT INTO import_run_files (run_id, seq, source_file_id, position, filename, size, state)
         VALUES ($1, $2, $3, 1, 'shot.png', 10, $4)",
    )
    .bind(run)
    .bind(seq)
    .bind(id)
    .bind(state)
    .execute(pool)
    .await
    .unwrap();
}

async fn add_people(pool: &PgPool, run: Uuid, count: usize) {
    for n in 0..count {
        sqlx::query(
            "INSERT INTO import_run_people (run_id, account_id, display_name) VALUES ($1, $2, 'Jane Doe')",
        )
        .bind(run)
        .bind(format!("acc-{n}"))
        .execute(pool)
        .await
        .unwrap();
    }
}

async fn count_rows(pool: &PgPool, table: &str, run: Uuid) -> i64 {
    let sql = match table {
        "import_run_issues" => "SELECT count(*) FROM import_run_issues WHERE run_id = $1",
        "import_run_files" => "SELECT count(*) FROM import_run_files WHERE run_id = $1",
        "import_run_people" => "SELECT count(*) FROM import_run_people WHERE run_id = $1",
        other => panic!("unknown table {other}"),
    };
    sqlx::query_scalar(sql)
        .bind(run)
        .fetch_one(pool)
        .await
        .unwrap()
}

async fn run_exists(pool: &PgPool, run: Uuid) -> bool {
    sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM import_runs WHERE id = $1)")
        .bind(run)
        .fetch_one(pool)
        .await
        .unwrap()
}

fn runs_path(fx: &Fixture) -> String {
    format!("/api/v1/workspaces/{}/sync/runs", fx.workspace_id)
}

fn run_path(fx: &Fixture, run: Uuid) -> String {
    format!("{}/{run}", runs_path(fx))
}

fn login(email: Option<&'static str>) -> JiraAuth<'static> {
    JiraAuth {
        email,
        token: TOKEN,
    }
}

fn create_body(site: &str) -> Value {
    json!({"provider": "jira", "base_url": site, "email": EMAIL, "token": TOKEN, "target": "KEY"})
}

/// Every route of the run API, so one test can check them all.
fn run_routes(fx: &Fixture, run: Uuid) -> Vec<(Method, String, Value)> {
    vec![
        (Method::POST, runs_path(fx), create_body(SITE)),
        (Method::GET, runs_path(fx), json!({})),
        (
            Method::GET,
            format!("{}?open=true", runs_path(fx)),
            json!({}),
        ),
        (Method::GET, run_path(fx, run), json!({})),
        (
            Method::POST,
            format!("{}/cancel", run_path(fx, run)),
            json!({}),
        ),
        (
            Method::POST,
            format!("{}/step", run_path(fx, run)),
            json!({"email": EMAIL, "token": TOKEN}),
        ),
        (
            Method::GET,
            format!("{}/people?limit=10", run_path(fx, run)),
            json!({}),
        ),
        (
            Method::POST,
            format!("{}/start", run_path(fx, run)),
            json!({"target_project_id": Uuid::new_v4(),
                   "status_mapping": {"workflow_revision": 0, "status_ids": {}}}),
        ),
        (
            Method::PATCH,
            format!("{}/mapping", run_path(fx, run)),
            json!({"status_ids": {}}),
        ),
        (
            Method::GET,
            format!("{}/report?section=outcomes&limit=10", run_path(fx, run)),
            json!({}),
        ),
        (
            Method::POST,
            format!("{}/retry", run_path(fx, run)),
            json!({}),
        ),
    ]
}

async fn error_parts(err: AppError) -> (StatusCode, String, String) {
    let response = err.into_response();
    let status = response.status();
    let body = to_bytes(response.into_body(), 64 * 1024).await.unwrap();
    let value: Value = serde_json::from_slice(&body).unwrap();
    (
        status,
        value["error"]["code"].as_str().unwrap().to_string(),
        value["error"]["message"].as_str().unwrap().to_string(),
    )
}

// ---- a loopback Jira -------------------------------------------------------

/// A request the mock saw: route, `Authorization` header, body.
type Seen = (String, Option<String>, String);

#[derive(Clone)]
struct MockJira {
    project_v3: u16,
    project_v2: u16,
    count: u16,
    delay_ms: u64,
    /// The project answer, instead of project 10000.
    project_body: Option<Value>,
    seen: Arc<Mutex<Vec<Seen>>>,
}

impl MockJira {
    fn new(project_v3: u16, project_v2: u16, count: u16) -> Self {
        Self {
            project_v3,
            project_v2,
            count,
            delay_ms: 0,
            project_body: None,
            seen: Arc::default(),
        }
    }

    fn routes(&self) -> Vec<String> {
        self.seen
            .lock()
            .unwrap()
            .iter()
            .map(|s| s.0.clone())
            .collect()
    }
}

fn answer(status: u16, ok: Value) -> (StatusCode, Json<Value>) {
    let code = StatusCode::from_u16(status).unwrap();
    if code.is_success() {
        (code, Json(ok))
    } else {
        (code, Json(json!({"errorMessages": ["SECRET JIRA TEXT"]})))
    }
}

async fn project_route(
    mock: MockJira,
    route: String,
    headers: HeaderMap,
    status: u16,
) -> (StatusCode, Json<Value>) {
    mock.seen.lock().unwrap().push((
        route,
        headers
            .get("authorization")
            .map(|v| v.to_str().unwrap().to_string()),
        String::new(),
    ));
    if mock.delay_ms > 0 {
        tokio::time::sleep(std::time::Duration::from_millis(mock.delay_ms)).await;
    }
    answer(
        status,
        mock.project_body.clone().unwrap_or_else(|| {
            json!({"id": "10000", "key": "KEY", "name": "Example project", "description": "Not kept"})
        }),
    )
}

async fn serve_mock(mock: MockJira) -> String {
    async fn v3(
        State(mock): State<MockJira>,
        headers: HeaderMap,
        Path(key): Path<String>,
    ) -> (StatusCode, Json<Value>) {
        let status = mock.project_v3;
        project_route(
            mock,
            format!("GET /rest/api/3/project/{key}"),
            headers,
            status,
        )
        .await
    }
    async fn v2(
        State(mock): State<MockJira>,
        headers: HeaderMap,
        Path(key): Path<String>,
    ) -> (StatusCode, Json<Value>) {
        let status = mock.project_v2;
        project_route(
            mock,
            format!("GET /rest/api/2/project/{key}"),
            headers,
            status,
        )
        .await
    }
    async fn count(
        State(mock): State<MockJira>,
        headers: HeaderMap,
        body: String,
    ) -> (StatusCode, Json<Value>) {
        mock.seen.lock().unwrap().push((
            "POST /rest/api/3/search/approximate-count".into(),
            headers
                .get("authorization")
                .map(|v| v.to_str().unwrap().to_string()),
            body,
        ));
        answer(mock.count, json!({"count": 80123}))
    }
    async fn server_count(
        State(mock): State<MockJira>,
        headers: HeaderMap,
        body: String,
    ) -> (StatusCode, Json<Value>) {
        mock.seen.lock().unwrap().push((
            "POST /rest/api/2/search".into(),
            headers
                .get("authorization")
                .map(|v| v.to_str().unwrap().to_string()),
            body,
        ));
        answer(mock.count, json!({"total": 4321, "issues": []}))
    }
    let app = Router::new()
        .route("/rest/api/2/search", post(server_count))
        .route("/rest/api/3/project/{key}", get(v3))
        .route("/rest/api/2/project/{key}", get(v2))
        .route("/rest/api/3/search/approximate-count", post(count))
        .with_state(mock);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    base
}

// ---- routes, permissions, workspaces ---------------------------------------

#[tokio::test]
async fn member_cannot_use_any_run_route() {
    let pool = test_pool().await;
    let app = test_router(pool.clone());
    let fx = fixture(&pool, "Member").await;
    approve_sites(&pool, &fx, &[SITE]).await;
    let run = add_open_run(&pool, fx.workspace_id, "ready").await;

    for (method, path, body) in run_routes(&fx, run) {
        json_request(
            &app,
            &fx.token,
            method.clone(),
            &path,
            body,
            StatusCode::FORBIDDEN,
        )
        .await;
        eprintln!("{method} {path}: 403");
    }
    let status: String = sqlx::query_scalar("SELECT status FROM import_runs WHERE id = $1")
        .bind(run)
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(status, "ready", "a refused cancel must not change the run");
    let runs: i64 = sqlx::query_scalar("SELECT count(*) FROM import_runs WHERE workspace_id = $1")
        .bind(fx.workspace_id)
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(runs, 1);
    cleanup(&pool, &[fx]).await;
}

#[tokio::test]
async fn run_of_another_workspace_is_not_found() {
    let pool = test_pool().await;
    let app = test_router(pool.clone());
    let mine = fixture(&pool, "Owner").await;
    let other = fixture(&pool, "Owner").await;
    let run = add_open_run(&pool, other.workspace_id, "importing").await;

    // Asked for through my own workspace, the other workspace's run does not exist.
    for (method, path) in [
        (Method::GET, run_path(&mine, run)),
        (Method::POST, format!("{}/cancel", run_path(&mine, run))),
        (
            Method::GET,
            format!("{}/report?section=outcomes", run_path(&mine, run)),
        ),
        (Method::POST, format!("{}/retry", run_path(&mine, run))),
    ] {
        json_request(
            &app,
            &mine.token,
            method,
            &path,
            json!({}),
            StatusCode::NOT_FOUND,
        )
        .await;
    }
    let listed = json_request(
        &app,
        &mine.token,
        Method::GET,
        &runs_path(&mine),
        json!({}),
        StatusCode::OK,
    )
    .await;
    assert_eq!(listed["runs"], json!([]));
    // And I cannot reach it through its own workspace either.
    json_request(
        &app,
        &mine.token,
        Method::GET,
        &run_path(&other, run),
        json!({}),
        StatusCode::FORBIDDEN,
    )
    .await;
    let status: String = sqlx::query_scalar("SELECT status FROM import_runs WHERE id = $1")
        .bind(run)
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(status, "importing");
    // An unknown id is the same 404.
    json_request(
        &app,
        &mine.token,
        Method::GET,
        &run_path(&mine, Uuid::new_v4()),
        json!({}),
        StatusCode::NOT_FOUND,
    )
    .await;
    cleanup(&pool, &[mine, other]).await;
}

#[tokio::test]
async fn list_returns_unfinished_runs_newest_first_at_most_50() {
    let pool = test_pool().await;
    let app = test_router(pool.clone());
    let fx = fixture(&pool, "Owner").await;
    let now = Utc::now();
    let mut newest = Uuid::nil();
    for n in 0..52 {
        newest = add_run(
            &pool,
            fx.workspace_id,
            "listing",
            now - Duration::minutes(100 - n),
            None,
        )
        .await;
    }
    add_run(&pool, fx.workspace_id, "finished", now, Some(now)).await;
    add_run(&pool, fx.workspace_id, "cancelled", now, Some(now)).await;

    let open = json_request(
        &app,
        &fx.token,
        Method::GET,
        &format!("{}?open=true", runs_path(&fx)),
        json!({}),
        StatusCode::OK,
    )
    .await;
    let runs = open["runs"].as_array().unwrap();
    assert_eq!(runs.len(), 50);
    assert_eq!(runs[0]["id"], json!(newest.to_string()));
    let times: Vec<&str> = runs
        .iter()
        .map(|r| r["created_at"].as_str().unwrap())
        .collect();
    assert!(times.windows(2).all(|w| w[0] >= w[1]), "newest first");
    assert!(runs
        .iter()
        .all(|r| r["status"] != "finished" && r["status"] != "cancelled"));

    let all = json_request(
        &app,
        &fx.token,
        Method::GET,
        &runs_path(&fx),
        json!({}),
        StatusCode::OK,
    )
    .await;
    assert_eq!(all["runs"].as_array().unwrap().len(), 50);
    let statuses: Vec<&str> = all["runs"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["status"].as_str().unwrap())
        .collect();
    assert!(
        statuses[..2]
            .iter()
            .all(|s| *s == "finished" || *s == "cancelled"),
        "without open=true finished runs are listed too"
    );
    cleanup(&pool, &[fx]).await;
}

// ---- cancel ----------------------------------------------------------------

#[tokio::test]
async fn cancelled_run_keeps_its_outcomes() {
    let pool = test_pool().await;
    let app = test_router(pool.clone());
    let fx = fixture(&pool, "Owner").await;
    let run = add_open_run(&pool, fx.workspace_id, "importing").await;
    for (seq, state) in [
        (1, "created"),
        (2, "created"),
        (3, "failed"),
        (4, "pending"),
    ] {
        add_issue(
            &pool,
            run,
            &IssueRow {
                key: Some("KEY-1"),
                ..issue(seq, state)
            },
        )
        .await;
    }
    add_file(&pool, run, 1, "f1", "done").await;

    let before = json_request(
        &app,
        &fx.token,
        Method::GET,
        &run_path(&fx, run),
        json!({}),
        StatusCode::OK,
    )
    .await;
    let cancel_path = format!("{}/cancel", run_path(&fx, run));
    let cancelled = json_request(
        &app,
        &fx.token,
        Method::POST,
        &cancel_path,
        json!({}),
        StatusCode::OK,
    )
    .await;
    assert_eq!(cancelled["status"], "cancelled");
    assert_eq!(cancelled["issues"], before["issues"]);
    assert_eq!(cancelled["issues"]["created"], 2);
    assert_eq!(cancelled["issues"]["failed"], 1);
    assert_eq!(cancelled["files"], before["files"]);
    assert_eq!(count_rows(&pool, "import_run_issues", run).await, 4);
    assert_eq!(count_rows(&pool, "import_run_files", run).await, 1);
    let (status, finished_at): (String, Option<DateTime<Utc>>) =
        sqlx::query_as("SELECT status, finished_at FROM import_runs WHERE id = $1")
            .bind(run)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(status, "cancelled");
    let finished_at = finished_at.expect("cancel sets finished_at");

    // Cancelling again changes nothing and answers the same run.
    let again = json_request(
        &app,
        &fx.token,
        Method::POST,
        &cancel_path,
        json!({}),
        StatusCode::OK,
    )
    .await;
    assert_eq!(again, cancelled);
    let later: Option<DateTime<Utc>> =
        sqlx::query_scalar("SELECT finished_at FROM import_runs WHERE id = $1")
            .bind(run)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(later, Some(finished_at));

    // Every unfinished state can be cancelled.
    for state in ["uploading", "listing", "scanning", "ready", "importing"] {
        let other = add_open_run(&pool, fx.workspace_id, state).await;
        let result = json_request(
            &app,
            &fx.token,
            Method::POST,
            &format!("{}/cancel", run_path(&fx, other)),
            json!({}),
            StatusCode::OK,
        )
        .await;
        assert_eq!(result["status"], "cancelled", "from {state}");
    }

    // A finished run cannot be cancelled and stays as it was.
    let done = add_run(
        &pool,
        fx.workspace_id,
        "finished",
        Utc::now(),
        Some(Utc::now()),
    )
    .await;
    json_request(
        &app,
        &fx.token,
        Method::POST,
        &format!("{}/cancel", run_path(&fx, done)),
        json!({}),
        StatusCode::CONFLICT,
    )
    .await;
    let status: String = sqlx::query_scalar("SELECT status FROM import_runs WHERE id = $1")
        .bind(done)
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(status, "finished");
    cleanup(&pool, &[fx]).await;
}

#[tokio::test]
async fn people_are_deleted_on_cancel() {
    let pool = test_pool().await;
    let app = test_router(pool.clone());
    let fx = fixture(&pool, "Owner").await;
    let run = add_open_run(&pool, fx.workspace_id, "ready").await;
    let other = add_open_run(&pool, fx.workspace_id, "ready").await;
    add_people(&pool, run, 3).await;
    add_people(&pool, other, 2).await;
    assert_eq!(count_rows(&pool, "import_run_people", run).await, 3);

    json_request(
        &app,
        &fx.token,
        Method::POST,
        &format!("{}/cancel", run_path(&fx, run)),
        json!({}),
        StatusCode::OK,
    )
    .await;
    assert_eq!(count_rows(&pool, "import_run_people", run).await, 0);
    assert_eq!(
        count_rows(&pool, "import_run_people", other).await,
        2,
        "another run keeps its people"
    );
    cleanup(&pool, &[fx]).await;
}

// ---- the Run JSON ----------------------------------------------------------

const RUN_FIELDS: [&str; 24] = [
    "attachments",
    "comments",
    "content_copy",
    "created_at",
    "created_by_name",
    "destination",
    "files",
    "finished_at",
    "id",
    "issues",
    "mapping",
    "number_collision_count",
    "options",
    "provider",
    "sample",
    "scanned",
    "source",
    "sprints",
    "started_by_name",
    "statuses",
    "status",
    "total",
    "total_is_estimate",
    "unknown_source_count",
];

fn sorted_keys(value: &Value) -> Vec<&str> {
    let mut keys: Vec<&str> = value
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    keys.sort_unstable();
    keys
}

#[tokio::test]
async fn run_json_has_every_field_of_a_run() {
    let pool = test_pool().await;
    let app = test_router(pool.clone());
    let fx = fixture(&pool, "Owner").await;
    let run = add_open_run(&pool, fx.workspace_id, "importing").await;
    let project: Uuid = sqlx::query_scalar("SELECT id FROM projects WHERE workspace_id = $1")
        .bind(fx.workspace_id)
        .fetch_one(&pool)
        .await
        .unwrap();
    sqlx::query(
        "UPDATE import_runs SET created_by = $2, project_id = $3, keep_source_ids = true,
             import_attachments = false WHERE id = $1",
    )
    .bind(run)
    .bind(fx.user_id)
    .bind(project)
    .execute(&pool)
    .await
    .unwrap();
    let rows = [
        IssueRow {
            seq: 1,
            ..issue(1, "listed")
        },
        IssueRow {
            key: Some("KEY-2"),
            status: Some("To Do"),
            attachments: (2, 100),
            comments_state: "pending",
            ..issue(2, "pending")
        },
        IssueRow {
            key: Some("KEY-3"),
            status: Some("To Do"),
            attachments: (1, 50),
            comments_state: "done",
            restricted: 3,
            ..issue(3, "created")
        },
        IssueRow {
            key: Some("KEY-4"),
            status: Some("In Progress"),
            unknown: true,
            ..issue(4, "created")
        },
        IssueRow {
            key: Some("KEY-5"),
            status: Some("Done"),
            ..issue(5, "updated")
        },
        IssueRow {
            key: Some("KEY-6"),
            status: Some("Done"),
            ..issue(6, "skipped")
        },
        IssueRow {
            key: Some("KEY-7"),
            status: Some("Done"),
            comments_state: "failed",
            ..issue(7, "failed")
        },
    ];
    for row in &rows {
        add_issue(&pool, run, row).await;
    }
    for (id, state) in [
        ("a", "pending"),
        ("b", "pending"),
        ("c", "done"),
        ("d", "failed"),
        ("e", "left_out"),
    ] {
        add_file(&pool, run, 2, id, state).await;
    }
    // Two created issues did not get the number of their key; a row that has not created an issue
    // is no collision, whatever it wanted.
    for (state, limit) in [("created", 2), ("pending", 1)] {
        sqlx::query(
            "UPDATE import_run_issues SET requested_number = seq, planned_number = 90000 + seq
             WHERE run_id = $1 AND seq IN (SELECT seq FROM import_run_issues
                                           WHERE run_id = $1 AND state = $2 ORDER BY seq LIMIT $3)",
        )
        .bind(run)
        .bind(state)
        .bind(limit)
        .execute(&pool)
        .await
        .unwrap();
    }

    let json = json_request(
        &app,
        &fx.token,
        Method::GET,
        &run_path(&fx, run),
        json!({}),
        StatusCode::OK,
    )
    .await;
    let mut expected = RUN_FIELDS.to_vec();
    expected.sort_unstable();
    assert_eq!(sorted_keys(&json), expected);
    assert_eq!(json["id"], json!(run.to_string()));
    assert_eq!(json["provider"], "jira");
    assert_eq!(json["status"], "importing");
    assert_eq!(
        json["source"],
        json!({"id": "jira:https://example.atlassian.net:10000", "base_url": "https://example.atlassian.net",
               "project_key": "KEY", "project_name": "Example project"})
    );
    assert_eq!(json["content_copy"], true);
    assert_eq!(json["created_by_name"], "Endpoint Test User");
    assert!(json["created_at"].is_string());
    assert_eq!(json["total"], 7, "the exact count once listing is over");
    assert_eq!(json["total_is_estimate"], false);
    assert_eq!(json["scanned"], 6);
    assert_eq!(
        json["issues"],
        json!({"pending": 2, "created": 2, "updated": 1, "skipped": 1, "failed": 1})
    );
    assert_eq!(json["unknown_source_count"], 1);
    assert_eq!(
        json["comments"],
        json!({
            "pending_issues": 1, "total_issues": 2, "restricted": 3, "removed": 0,
            "failed_issues": 1
        })
    );
    assert_eq!(
        json["files"],
        json!({"pending": 2, "copied": 1, "failed": 1, "failed_issues": 1, "left_out": 1, "removed": 0})
    );
    assert_eq!(
        json["statuses"],
        json!([{"name": "Done", "count": 3}, {"name": "To Do", "count": 2}, {"name": "In Progress", "count": 1}])
    );
    assert_eq!(json["attachments"], json!({"count": 3, "bytes": 150}));
    assert_eq!(json["sample"].as_array().unwrap().len(), 6);
    assert_eq!(
        json["sample"][0],
        json!({"external_id": "KEY-2", "title": "Title of KEY-2", "issue_type": "task", "status": "To Do"})
    );
    assert_eq!(
        json["destination"],
        json!({"project_id": project.to_string(), "project_key": "TST"})
    );
    assert_eq!(
        json["options"],
        json!({"keep_source_ids": true, "import_attachments": false, "import_sprints": false})
    );
    assert_eq!(json["number_collision_count"], 2);
    assert_eq!(
        json["sprints"],
        json!({"known": false, "active": 0, "planned": 0, "completed": 0, "unknown_issues": 0, "empty_issues": 0, "state": "none", "reason": null, "imported": 0})
    );
    let text = json.to_string();
    for secret in [TOKEN, EMAIL, "token", "password"] {
        assert!(!text.contains(secret), "{secret} in the run JSON");
    }
    cleanup(&pool, &[fx]).await;
}

#[tokio::test]
async fn a_new_run_has_empty_values_for_the_later_phases() {
    let pool = test_pool().await;
    let app = test_router(pool.clone());
    let fx = fixture(&pool, "Owner").await;
    let run = add_open_run(&pool, fx.workspace_id, "listing").await;

    let json = json_request(
        &app,
        &fx.token,
        Method::GET,
        &run_path(&fx, run),
        json!({}),
        StatusCode::OK,
    )
    .await;
    let mut expected = RUN_FIELDS.to_vec();
    expected.sort_unstable();
    assert_eq!(sorted_keys(&json), expected);
    assert_eq!(json["total"], 80000, "Jira's estimate while listing");
    assert_eq!(json["total_is_estimate"], true);
    assert_eq!(json["scanned"], 0);
    assert_eq!(
        json["issues"],
        json!({"pending": 0, "created": 0, "updated": 0, "skipped": 0, "failed": 0})
    );
    assert_eq!(json["unknown_source_count"], 0);
    assert_eq!(
        json["comments"],
        json!({
            "pending_issues": 0, "total_issues": 0, "restricted": 0, "removed": 0,
            "failed_issues": 0
        })
    );
    assert_eq!(
        json["files"],
        json!({"pending": 0, "copied": 0, "failed": 0, "failed_issues": 0, "left_out": 0, "removed": 0})
    );
    assert_eq!(json["mapping"], Value::Null);
    assert_eq!(json["statuses"], json!([]));
    assert_eq!(json["attachments"], json!({"count": 0, "bytes": 0}));
    assert_eq!(json["sample"], json!([]));
    assert_eq!(json["destination"], Value::Null);
    assert_eq!(json["options"], Value::Null);
    assert_eq!(json["number_collision_count"], 0);
    assert_eq!(
        json["sprints"],
        json!({"known": false, "active": 0, "planned": 0, "completed": 0, "unknown_issues": 0, "empty_issues": 0, "state": "none", "reason": null, "imported": 0})
    );
    assert_eq!(json["created_by_name"], Value::Null);

    // No estimate known: the total is null.
    sqlx::query("UPDATE import_runs SET estimated_total = NULL WHERE id = $1")
        .bind(run)
        .execute(&pool)
        .await
        .unwrap();
    let json = json_request(
        &app,
        &fx.token,
        Method::GET,
        &run_path(&fx, run),
        json!({}),
        StatusCode::OK,
    )
    .await;
    assert_eq!(json["total"], Value::Null);
    cleanup(&pool, &[fx]).await;
}

// ---- create ----------------------------------------------------------------

#[tokio::test]
async fn create_rejects_an_unapproved_site_before_any_request() {
    let pool = test_pool().await;
    let app = test_router(pool.clone());
    let fx = fixture(&pool, "Owner").await;
    approve_sites(&pool, &fx, &[SITE]).await;

    // A listener that counts connections: nothing may reach it.
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let accepted = Arc::new(AtomicUsize::new(0));
    let counter = accepted.clone();
    tokio::spawn(async move {
        while listener.accept().await.is_ok() {
            counter.fetch_add(1, Ordering::SeqCst);
        }
    });

    let response = json_request(
        &app,
        &fx.token,
        Method::POST,
        &runs_path(&fx),
        create_body(&format!("https://127.0.0.1:{port}")),
        StatusCode::FORBIDDEN,
    )
    .await;
    assert!(
        response["error"]["message"]
            .as_str()
            .unwrap()
            .contains("not approved"),
        "{response}"
    );
    tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    assert_eq!(accepted.load(Ordering::SeqCst), 0, "no connection was made");
    let runs: i64 = sqlx::query_scalar("SELECT count(*) FROM import_runs WHERE workspace_id = $1")
        .bind(fx.workspace_id)
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(runs, 0);
    cleanup(&pool, &[fx]).await;
}

#[tokio::test]
async fn create_validates_input_before_any_request() {
    let pool = test_pool().await;
    let app = test_router(pool.clone());
    let fx = fixture(&pool, "Owner").await;
    approve_sites(&pool, &fx, &[SITE]).await;
    let post = |body: Value| {
        let app = app.clone();
        let token = fx.token.clone();
        let path = runs_path(&fx);
        async move {
            json_request(
                &app,
                &token,
                Method::POST,
                &path,
                body,
                StatusCode::BAD_REQUEST,
            )
            .await
        }
    };
    // Another provider.
    let mut body = create_body(SITE);
    body["provider"] = json!("github");
    post(body).await;
    // Targets outside [A-Za-z][A-Za-z0-9_]*.
    for target in [
        "",
        "1KEY",
        "_KEY",
        "KE Y",
        "KEY\" OR 1=1",
        "KEY/../x",
        "KEY-1",
        "KÉY",
    ] {
        let mut body = create_body(SITE);
        body["target"] = json!(target);
        post(body).await;
    }
    // No token.
    let mut body = create_body(SITE);
    body["token"] = json!("  ");
    post(body).await;
    let runs: i64 = sqlx::query_scalar("SELECT count(*) FROM import_runs WHERE workspace_id = $1")
        .bind(fx.workspace_id)
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(runs, 0);
    cleanup(&pool, &[fx]).await;
}

#[tokio::test]
async fn create_maps_jira_401_and_403_to_source_credentials() {
    let pool = test_pool().await;
    let fx = fixture(&pool, "Owner").await;
    for status in [401, 403] {
        let mock = MockJira::new(status, 200, 200);
        let base = serve_mock(mock.clone()).await;
        let err = create_jira_run(
            &pool,
            fx.workspace_id,
            fx.user_id,
            &reqwest::Client::new(),
            &base,
            &login(Some(EMAIL)),
            "KEY",
        )
        .await
        .unwrap_err();
        let (code, error, message) = error_parts(err).await;
        assert_eq!(code, StatusCode::BAD_REQUEST, "HTTP {status}");
        assert_eq!(error, "SOURCE_CREDENTIALS", "HTTP {status}");
        assert!(
            !message.contains("SECRET"),
            "Jira's text is not passed on: {message}"
        );
        assert_eq!(
            mock.routes(),
            vec!["GET /rest/api/3/project/KEY"],
            "no v2 retry"
        );
    }
    let runs: i64 = sqlx::query_scalar("SELECT count(*) FROM import_runs WHERE workspace_id = $1")
        .bind(fx.workspace_id)
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(runs, 0, "a failed lookup creates no run");
    cleanup(&pool, &[fx]).await;
}

#[tokio::test]
async fn create_maps_unreachable_jira_to_source_unavailable() {
    let pool = test_pool().await;
    let fx = fixture(&pool, "Owner").await;
    let lookup = |base: String, client: reqwest::Client| async move {
        lookup_jira_project(&client, &base, &login(Some(EMAIL)), "KEY")
            .await
            .unwrap_err()
    };
    // 5xx
    let base = serve_mock(MockJira::new(503, 200, 200)).await;
    let err = lookup(base, reqwest::Client::new()).await;
    let (code, error, message) = error_parts(err).await;
    assert_eq!(
        (code, error.as_str()),
        (StatusCode::BAD_REQUEST, "SOURCE_UNAVAILABLE")
    );
    assert!(!message.contains("SECRET"));
    // Nothing listens.
    let closed = {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        format!("http://{}", listener.local_addr().unwrap())
    };
    let (code, error, _) = error_parts(lookup(closed, reqwest::Client::new()).await).await;
    assert_eq!(
        (code, error.as_str()),
        (StatusCode::BAD_REQUEST, "SOURCE_UNAVAILABLE")
    );
    // Jira hangs.
    let mut slow = MockJira::new(200, 200, 200);
    slow.delay_ms = 2_000;
    let base = serve_mock(slow).await;
    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_millis(150))
        .build()
        .unwrap();
    let (code, error, _) = error_parts(lookup(base, client).await).await;
    assert_eq!(
        (code, error.as_str()),
        (StatusCode::BAD_REQUEST, "SOURCE_UNAVAILABLE")
    );
    cleanup(&pool, &[fx]).await;
}

#[tokio::test]
async fn create_reads_project_and_estimate_from_jira_cloud() {
    let pool = test_pool().await;
    let fx = fixture(&pool, "Owner").await;
    let mock = MockJira::new(200, 404, 200);
    let base = serve_mock(mock.clone()).await;

    let run = create_jira_run(
        &pool,
        fx.workspace_id,
        fx.user_id,
        &reqwest::Client::new(),
        &base,
        &login(Some(EMAIL)),
        "KEY",
    )
    .await
    .unwrap();
    assert_eq!(run.status, "listing");
    assert_eq!(run.provider, "jira");
    assert_eq!(run.api_version, Some(3));
    assert_eq!(run.estimated_total, Some(80123));
    // The same format the preview gives, because re-imports match on it.
    assert_eq!(
        run.source_id.as_deref(),
        Some(format!("jira:{base}:10000").as_str())
    );
    assert_eq!(run.base_url.as_deref(), Some(base.as_str()));
    assert_eq!(run.source_project_id.as_deref(), Some("10000"));
    assert_eq!(run.source_project_key, "KEY");
    assert_eq!(run.source_project_name, "Example project");
    assert_eq!(run.created_by, Some(fx.user_id));
    assert_eq!(run.batch_size, 100);

    let seen = mock.seen.lock().unwrap().clone();
    assert_eq!(
        seen.iter().map(|s| s.0.as_str()).collect::<Vec<_>>(),
        vec![
            "GET /rest/api/3/project/KEY",
            "POST /rest/api/3/search/approximate-count"
        ]
    );
    assert!(seen[0].1.as_deref().unwrap().starts_with("Basic "));
    let body: Value = serde_json::from_str(&seen[1].2).unwrap();
    assert_eq!(body, json!({"jql": "project = 10000"}));

    // The run row holds neither the token nor the login email.
    let row: String =
        sqlx::query_scalar("SELECT row_to_json(r)::text FROM import_runs r WHERE id = $1")
            .bind(run.id)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert!(
        !row.contains(TOKEN) && !row.contains(EMAIL) && !row.contains("Not kept"),
        "{row}"
    );
    assert!(!format!("{run:?}").contains(TOKEN));
    cleanup(&pool, &[fx]).await;
}

#[tokio::test]
async fn create_survives_a_failed_count() {
    let pool = test_pool().await;
    let fx = fixture(&pool, "Owner").await;
    for count_status in [500, 401, 404] {
        let mock = MockJira::new(200, 200, count_status);
        let base = serve_mock(mock.clone()).await;
        let run = create_jira_run(
            &pool,
            fx.workspace_id,
            fx.user_id,
            &reqwest::Client::new(),
            &base,
            &login(Some(EMAIL)),
            "KEY",
        )
        .await
        .unwrap();
        assert_eq!(run.estimated_total, None, "count answered {count_status}");
        assert_eq!(run.status, "listing");
    }
    cleanup(&pool, &[fx]).await;
}

#[tokio::test]
async fn create_falls_back_to_api_v2_with_the_search_total() {
    let pool = test_pool().await;
    let fx = fixture(&pool, "Owner").await;
    let mock = MockJira::new(404, 200, 200);
    let base = serve_mock(mock.clone()).await;
    let run = create_jira_run(
        &pool,
        fx.workspace_id,
        fx.user_id,
        &reqwest::Client::new(),
        &base,
        &login(None),
        "KEY",
    )
    .await
    .unwrap();
    assert_eq!(run.api_version, Some(2));
    assert_eq!(
        run.estimated_total,
        Some(4321),
        "Server runs get an estimate too"
    );
    assert_eq!(
        run.source_id.as_deref(),
        Some(format!("jira:{base}:10000").as_str())
    );
    assert_eq!(
        mock.routes(),
        vec![
            "GET /rest/api/3/project/KEY",
            "GET /rest/api/2/project/KEY",
            "POST /rest/api/2/search"
        ],
        "the count is Server's search total"
    );
    let count_body: Value = serde_json::from_str(&mock.seen.lock().unwrap()[2].2).unwrap();
    assert_eq!(count_body["jql"], "project = 10000");
    assert_eq!(count_body["maxResults"], 0);
    assert!(mock.seen.lock().unwrap()[1]
        .1
        .as_deref()
        .unwrap()
        .starts_with("Bearer "));
    assert_eq!(run.status, "listing");

    // A project that neither API knows is a plain 400.
    let base = serve_mock(MockJira::new(404, 404, 200)).await;
    let err = create_jira_run(
        &pool,
        fx.workspace_id,
        fx.user_id,
        &reqwest::Client::new(),
        &base,
        &login(None),
        "KEY",
    )
    .await
    .unwrap_err();
    let (code, error, message) = error_parts(err).await;
    assert_eq!(
        (code, error.as_str()),
        (StatusCode::BAD_REQUEST, "BAD_REQUEST")
    );
    assert!(!message.contains("SECRET"));
    cleanup(&pool, &[fx]).await;
}

#[tokio::test]
async fn create_survives_a_failed_server_count() {
    let pool = test_pool().await;
    let fx = fixture(&pool, "Owner").await;
    for count_status in [500, 401, 404] {
        let mock = MockJira::new(404, 200, count_status);
        let base = serve_mock(mock.clone()).await;
        let run = create_jira_run(
            &pool,
            fx.workspace_id,
            fx.user_id,
            &reqwest::Client::new(),
            &base,
            &login(None),
            "KEY",
        )
        .await
        .unwrap();
        assert_eq!(run.api_version, Some(2));
        assert_eq!(run.estimated_total, None, "count answered {count_status}");
        assert_eq!(run.status, "listing");
    }
    cleanup(&pool, &[fx]).await;
}

#[tokio::test]
async fn create_refuses_a_project_without_a_numeric_id_and_stores_no_run() {
    let pool = test_pool().await;
    let fx = fixture(&pool, "Owner").await;
    let bodies = [
        json!({"key": "KEY", "name": "No id"}),
        json!({"id": "", "key": "KEY", "name": "Empty id"}),
        json!({"id": "abc", "key": "KEY", "name": "Not numeric"}),
        json!({"id": "10 000", "key": "KEY", "name": "Spaces"}),
        json!({"id": 10000, "key": "KEY", "name": "A JSON number"}),
        json!({"id": null, "key": "KEY", "name": "Null"}),
    ];
    for body in bodies {
        let mut mock = MockJira::new(200, 200, 200);
        mock.project_body = Some(body.clone());
        let base = serve_mock(mock.clone()).await;
        let err = create_jira_run(
            &pool,
            fx.workspace_id,
            fx.user_id,
            &reqwest::Client::new(),
            &base,
            &login(Some(EMAIL)),
            "KEY",
        )
        .await
        .unwrap_err();
        let (code, error, message) = error_parts(err).await;
        assert_eq!(
            (code, error.as_str(), message.as_str()),
            (
                StatusCode::BAD_REQUEST,
                "BAD_REQUEST",
                "Invalid Jira project response"
            ),
            "{body}"
        );
        assert_eq!(
            mock.routes(),
            vec!["GET /rest/api/3/project/KEY"],
            "no count for a project that cannot list: {body}"
        );
    }
    let runs: i64 = sqlx::query_scalar("SELECT count(*) FROM import_runs WHERE workspace_id = $1")
        .bind(fx.workspace_id)
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(runs, 0);
    cleanup(&pool, &[fx]).await;
}

#[tokio::test]
async fn old_finished_runs_are_removed() {
    let pool = test_pool().await;
    let fx = fixture(&pool, "Owner").await;
    let other = fixture(&pool, "Owner").await;
    let now = Utc::now();
    let days = |n: i64| now - Duration::days(n);

    let old_finished = add_run(&pool, fx.workspace_id, "finished", days(60), Some(days(31))).await;
    let old_cancelled = add_run(
        &pool,
        fx.workspace_id,
        "cancelled",
        days(60),
        Some(days(45)),
    )
    .await;
    // Judged by finished_at, not by when the run began.
    let recent_finished =
        add_run(&pool, fx.workspace_id, "finished", days(90), Some(days(29))).await;
    let recent_cancelled =
        add_run(&pool, fx.workspace_id, "cancelled", days(2), Some(days(1))).await;
    // Unfinished runs are never removed, however old.
    let old_open = add_run(&pool, fx.workspace_id, "importing", days(90), None).await;
    let other_old = add_run(
        &pool,
        other.workspace_id,
        "finished",
        days(60),
        Some(days(40)),
    )
    .await;
    add_issue(&pool, old_finished, &issue(1, "created")).await;
    add_file(&pool, old_finished, 1, "f", "done").await;
    add_people(&pool, old_finished, 1).await;
    add_issue(&pool, recent_finished, &issue(1, "created")).await;

    let base = serve_mock(MockJira::new(200, 200, 200)).await;
    let created = create_jira_run(
        &pool,
        fx.workspace_id,
        fx.user_id,
        &reqwest::Client::new(),
        &base,
        &login(None),
        "KEY",
    )
    .await
    .unwrap();

    assert!(!run_exists(&pool, old_finished).await);
    assert!(!run_exists(&pool, old_cancelled).await);
    for kept in [recent_finished, recent_cancelled, old_open, created.id] {
        assert!(run_exists(&pool, kept).await);
    }
    assert!(
        run_exists(&pool, other_old).await,
        "another workspace is left alone"
    );
    for table in ["import_run_issues", "import_run_files", "import_run_people"] {
        assert_eq!(count_rows(&pool, table, old_finished).await, 0, "{table}");
    }
    assert_eq!(
        count_rows(&pool, "import_run_issues", recent_finished).await,
        1
    );
    cleanup(&pool, &[fx, other]).await;
}

#[tokio::test]
async fn sizes_that_add_up_to_more_than_fits_stop_at_the_largest_number() {
    let pool = test_pool().await;
    let app = test_router(pool.clone());
    let fx = fixture(&pool, "Owner").await;
    let run = add_run(&pool, fx.workspace_id, "ready", Utc::now(), None).await;
    // Two issues in the same state are added up by the database, the third by the server.
    for (seq, state, bytes) in [
        (1, "pending", i64::MAX),
        (2, "pending", 1),
        (3, "skipped", 1),
    ] {
        let row = IssueRow {
            attachments: (1, bytes),
            ..issue(seq, state)
        };
        add_issue(&pool, run, &row).await;
    }
    let expected = json!({"count": 3, "bytes": i64::MAX});
    let get = |path: String| {
        let (app, token) = (app.clone(), fx.token.clone());
        async move { json_request(&app, &token, Method::GET, &path, json!({}), StatusCode::OK).await }
    };
    assert_eq!(get(run_path(&fx, run)).await["attachments"], expected);
    let list = get(runs_path(&fx)).await;
    assert_eq!(list["runs"][0]["attachments"], expected);
    cleanup(&pool, &[fx]).await;
}

// ---- who started a run, and when it ended ----------------------------------

#[tokio::test]
async fn the_run_names_who_started_it_beside_who_created_it() {
    let pool = test_pool().await;
    let app = test_router(pool.clone());
    let fx = fixture(&pool, "Owner").await;
    let run = add_open_run(&pool, fx.workspace_id, "ready").await;
    let path = run_path(&fx, run);
    let get = || {
        json_request(
            &app,
            &fx.token,
            Method::GET,
            &path,
            json!({}),
            StatusCode::OK,
        )
    };
    assert_eq!(get().await["started_by_name"], Value::Null, "not started");

    let starter: Uuid = sqlx::query_scalar(
        "INSERT INTO users (name, email, password_hash) VALUES ('Jane Doe', $1, 'test-hash')
         RETURNING id",
    )
    .bind(format!("{}@endpoint-test.invalid", Uuid::new_v4()))
    .fetch_one(&pool)
    .await
    .unwrap();
    sqlx::query("UPDATE import_runs SET created_by = $2, started_by = $3 WHERE id = $1")
        .bind(run)
        .bind(fx.user_id)
        .bind(starter)
        .execute(&pool)
        .await
        .unwrap();
    let json = get().await;
    assert_eq!(json["created_by_name"], "Endpoint Test User");
    assert_eq!(json["started_by_name"], "Jane Doe");

    sqlx::query("DELETE FROM users WHERE id = $1")
        .bind(starter)
        .execute(&pool)
        .await
        .unwrap();
    assert_eq!(
        get().await["started_by_name"],
        Value::Null,
        "that user is gone"
    );
    cleanup(&pool, &[fx]).await;
}

#[tokio::test]
async fn the_list_is_in_the_order_in_which_runs_ended_or_were_created() {
    let pool = test_pool().await;
    let app = test_router(pool.clone());
    let fx = fixture(&pool, "Owner").await;
    let ago = |hours: i64| Utc::now() - Duration::hours(hours);
    let ws = fx.workspace_id;
    let ended_last = add_run(&pool, ws, "finished", ago(90), Some(ago(1))).await;
    let open_new = add_run(&pool, ws, "ready", ago(2), None).await;
    let cancelled = add_run(&pool, ws, "cancelled", ago(80), Some(ago(3))).await;
    let ended_early = add_run(&pool, ws, "finished", ago(50), Some(ago(40))).await;
    let open_old = add_run(&pool, ws, "importing", ago(70), None).await;
    for (query, expected) in [
        (
            "",
            vec![ended_last, open_new, cancelled, ended_early, open_old],
        ),
        ("?open=true", vec![open_new, open_old]),
    ] {
        let path = format!("{}{query}", runs_path(&fx));
        let list = json_request(
            &app,
            &fx.token,
            Method::GET,
            &path,
            json!({}),
            StatusCode::OK,
        )
        .await;
        let ids: Vec<Value> = list["runs"]
            .as_array()
            .unwrap()
            .iter()
            .map(|run| run["id"].clone())
            .collect();
        assert_eq!(json!(ids), json!(expected), "{query}");
    }
    cleanup(&pool, &[fx]).await;
}
