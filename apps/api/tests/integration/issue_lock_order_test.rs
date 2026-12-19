//! The order in which people's edits of issues take their locks: the project, then the issues in
//! id order, then whatever the triggers ask for. An import holds the project and then asks for
//! issues, so an edit that held an issue while it waited for the project would end in a deadlock.
//!
//! The tests hold locks in sessions of their own and wait until PostgreSQL reports who is blocked.
//! The session that stands for the import looks for a deadlock first, so it is the one that
//! PostgreSQL would end.

use super::support::{
    cleanup, fixture, json_request, test_pool, test_router, wait_until_blocked_by, Fixture,
};
use axum::http::{Method, StatusCode};
use serde_json::{json, Value};
use sqlx::{PgPool, Postgres, Transaction};
use tokio::task::JoinHandle;
use uuid::Uuid;

struct Session {
    tx: Transaction<'static, Postgres>,
    pid: i32,
}

impl Session {
    async fn new(pool: &PgPool) -> Session {
        let mut tx = pool.begin().await.unwrap();
        let pid = sqlx::query_scalar("SELECT pg_backend_pid()")
            .fetch_one(&mut *tx)
            .await
            .unwrap();
        sqlx::query("SET LOCAL deadlock_timeout = '10ms'")
            .execute(&mut *tx)
            .await
            .unwrap();
        Session { tx, pid }
    }

    /// Locks a row of the project or of an issue, as an import does.
    async fn lock(&mut self, table: &str, id: Uuid) -> Result<(), sqlx::Error> {
        let sql = format!("SELECT id FROM {table} WHERE id = $1 FOR NO KEY UPDATE");
        sqlx::query(sqlx::AssertSqlSafe(sql))
            .bind(id)
            .fetch_one(&mut *self.tx)
            .await
            .map(|_| ())
    }
}

async fn project_of(pool: &PgPool, fx: &Fixture) -> Uuid {
    sqlx::query_scalar("SELECT project_id FROM issues WHERE id = $1")
        .bind(fx.issue_id)
        .fetch_one(pool)
        .await
        .unwrap()
}

/// A second issue of the project. The answer holds both, the lower id first.
async fn two_issues(pool: &PgPool, fx: &Fixture) -> [Uuid; 2] {
    let second: Uuid = sqlx::query_scalar(
        "INSERT INTO issues (project_id, issue_number, title, status_id, reporter_id)
         SELECT project_id, 2, 'Second', status_id, reporter_id FROM issues WHERE id = $1
         RETURNING id",
    )
    .bind(fx.issue_id)
    .fetch_one(pool)
    .await
    .unwrap();
    let mut both = [fx.issue_id, second];
    both.sort();
    both
}

/// Puts the issue in a new project of the workspace.
async fn move_away(session: &mut Session, fx: &Fixture, issue: Uuid) {
    sqlx::query(
        "WITH other AS (INSERT INTO projects (workspace_id, name, project_key)
                        VALUES ($1, 'Other', 'OTH') RETURNING id),
              status AS (INSERT INTO issue_statuses (project_id, name, category)
                         SELECT id, 'Open', 'Todo' FROM other RETURNING id, project_id)
         UPDATE issues SET project_id = status.project_id, status_id = status.id
         FROM status WHERE issues.id = $2",
    )
    .bind(fx.workspace_id)
    .bind(issue)
    .execute(&mut *session.tx)
    .await
    .unwrap();
}

fn request(
    pool: &PgPool,
    fx: &Fixture,
    method: Method,
    path: String,
    body: Value,
    expected: StatusCode,
) -> JoinHandle<Value> {
    let (app, token) = (test_router(pool.clone()), fx.token.clone());
    tokio::spawn(async move { json_request(&app, &token, method, &path, body, expected).await })
}

fn start_timer(pool: &PgPool, fx: &Fixture, expected: StatusCode) -> JoinHandle<Value> {
    let path = format!("/api/v1/issues/{}/time/start", fx.issue_id);
    request(pool, fx, Method::POST, path, json!({}), expected)
}

fn bulk_edit(pool: &PgPool, fx: &Fixture, project: Uuid, issues: &[Uuid]) -> JoinHandle<Value> {
    let path = format!("/api/v1/projects/{project}/issues/bulk");
    let body = json!({"issue_ids": issues, "priority": "High"});
    request(pool, fx, Method::PATCH, path, body, StatusCode::OK)
}

#[tokio::test]
async fn a_timer_that_waits_for_the_project_holds_no_issue() {
    let pool = test_pool().await;
    let fx = fixture(&pool, "Owner").await;
    let mut import = Session::new(&pool).await;
    import
        .lock("projects", project_of(&pool, &fx).await)
        .await
        .unwrap();
    let timer = start_timer(&pool, &fx, StatusCode::OK);
    wait_until_blocked_by(&pool, import.pid, 1).await;
    let got = import.lock("issues", fx.issue_id).await;
    assert!(got.is_ok(), "the two waited for each other: {got:?}");
    import.tx.commit().await.unwrap();
    assert!(timer.await.unwrap()["started_at"].is_string());
    cleanup(&pool, &[fx]).await;
}

#[tokio::test]
async fn an_import_that_waits_for_a_timer_gets_its_locks_after_it() {
    let pool = test_pool().await;
    let fx = fixture(&pool, "Owner").await;
    // Another request of the same person is starting a timer: this one waits for it, with its own
    // locks taken.
    let mut other = Session::new(&pool).await;
    sqlx::query("INSERT INTO issue_time_entries (issue_id, user_id) VALUES ($1, $2)")
        .bind(fx.issue_id)
        .bind(fx.user_id)
        .execute(&mut *other.tx)
        .await
        .unwrap();
    let timer = start_timer(&pool, &fx, StatusCode::OK);
    wait_until_blocked_by(&pool, other.pid, 1).await;
    let project = project_of(&pool, &fx).await;
    let issue = fx.issue_id;
    let mut import = Session::new(&pool).await;
    let waiting = tokio::spawn(async move {
        import.lock("projects", project).await.unwrap();
        import.lock("issues", issue).await.unwrap();
        import.tx.commit().await.unwrap();
    });
    wait_until_blocked_by(&pool, other.pid, 2).await;
    other.tx.rollback().await.unwrap();
    timer.await.unwrap();
    waiting.await.unwrap();
    cleanup(&pool, &[fx]).await;
}

#[tokio::test]
async fn a_timer_on_an_issue_that_moved_while_it_waited_is_refused() {
    let pool = test_pool().await;
    let fx = fixture(&pool, "Owner").await;
    let mut mover = Session::new(&pool).await;
    mover
        .lock("projects", project_of(&pool, &fx).await)
        .await
        .unwrap();
    let timer = start_timer(&pool, &fx, StatusCode::NOT_FOUND);
    wait_until_blocked_by(&pool, mover.pid, 1).await;
    move_away(&mut mover, &fx, fx.issue_id).await;
    mover.tx.commit().await.unwrap();
    timer.await.unwrap();
    cleanup(&pool, &[fx]).await;
}

#[tokio::test]
async fn a_bulk_edit_that_waits_holds_nothing_an_import_asks_for_next() {
    let pool = test_pool().await;
    // Whichever of the two issues the edit comes to first, the import holds one and asks for the
    // other.
    for held in [0, 1] {
        let fx = fixture(&pool, "Owner").await;
        let issues = two_issues(&pool, &fx).await;
        let project = project_of(&pool, &fx).await;
        let mut import = Session::new(&pool).await;
        import.lock("projects", project).await.unwrap();
        import.lock("issues", issues[held]).await.unwrap();
        let edit = bulk_edit(&pool, &fx, project, &[issues[1], issues[0]]);
        wait_until_blocked_by(&pool, import.pid, 1).await;
        let got = import.lock("issues", issues[1 - held]).await;
        assert!(got.is_ok(), "the two waited for each other: {got:?}");
        import.tx.commit().await.unwrap();
        assert_eq!(edit.await.unwrap()["updated_count"], 2);
        cleanup(&pool, &[fx]).await;
    }
}

#[tokio::test]
async fn an_import_that_waits_for_a_bulk_edit_gets_its_locks_after_it() {
    let pool = test_pool().await;
    let fx = fixture(&pool, "Owner").await;
    let issues = two_issues(&pool, &fx).await;
    let project = project_of(&pool, &fx).await;
    // Somebody edits the issue with the higher id: the bulk edit has the other one and waits.
    let mut editor = Session::new(&pool).await;
    editor.lock("issues", issues[1]).await.unwrap();
    let edit = bulk_edit(&pool, &fx, project, &[issues[1], issues[0]]);
    wait_until_blocked_by(&pool, editor.pid, 1).await;
    let mut import = Session::new(&pool).await;
    let waiting = tokio::spawn(async move {
        import.lock("projects", project).await.unwrap();
        for issue in issues {
            import.lock("issues", issue).await.unwrap();
        }
        import.tx.commit().await.unwrap();
    });
    wait_until_blocked_by(&pool, editor.pid, 2).await;
    editor.tx.commit().await.unwrap();
    assert_eq!(edit.await.unwrap()["updated_count"], 2);
    waiting.await.unwrap();
    cleanup(&pool, &[fx]).await;
}

#[tokio::test]
async fn a_bulk_edit_leaves_out_an_issue_that_moved_while_it_waited() {
    let pool = test_pool().await;
    let fx = fixture(&pool, "Owner").await;
    let issues = two_issues(&pool, &fx).await;
    let project = project_of(&pool, &fx).await;
    let mut mover = Session::new(&pool).await;
    mover.lock("projects", project).await.unwrap();
    let edit = bulk_edit(&pool, &fx, project, &issues);
    wait_until_blocked_by(&pool, mover.pid, 1).await;
    move_away(&mut mover, &fx, issues[0]).await;
    mover.tx.commit().await.unwrap();
    assert_eq!(edit.await.unwrap()["updated_count"], 1);
    cleanup(&pool, &[fx]).await;
}
