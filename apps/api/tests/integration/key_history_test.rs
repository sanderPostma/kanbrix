use super::support::{
    cleanup, fixture, json_request, test_pool, test_router, wait_until_blocked_by, Fixture,
};
use axum::{
    http::{Method, StatusCode},
    Router,
};
use chrono::{DateTime, Duration, TimeZone, Utc};
use kanbrix_api::domain::issues::key_history::is_trusted;
use serde_json::{json, Value};
use sqlx::PgPool;
use uuid::Uuid;

/// A project of the fixture's workspace and its first status.
#[derive(Clone, Copy)]
struct Project {
    id: Uuid,
    status: Uuid,
}

/// The fixture's project `TST`, with its counter covering the fixture's issue 1.
async fn home_project(pool: &PgPool, owner: &Fixture) -> Project {
    let (id, status): (Uuid, Uuid) =
        sqlx::query_as("SELECT project_id, status_id FROM issues WHERE id = $1")
            .bind(owner.issue_id)
            .fetch_one(pool)
            .await
            .unwrap();
    sqlx::query("UPDATE projects SET issue_counter = 1 WHERE id = $1")
        .bind(id)
        .execute(pool)
        .await
        .unwrap();
    Project { id, status }
}

async fn create_project(app: &Router, pool: &PgPool, owner: &Fixture, key: &str) -> Project {
    let project = json_request(
        app,
        &owner.token,
        Method::POST,
        &format!("/api/v1/workspaces/{}/projects", owner.workspace_id),
        json!({"name": key, "project_key": key}),
        StatusCode::CREATED,
    )
    .await;
    let id: Uuid = project["id"].as_str().unwrap().parse().unwrap();
    let status: Uuid = sqlx::query_scalar(
        "SELECT id FROM issue_statuses WHERE project_id = $1 AND category = 'Todo'",
    )
    .bind(id)
    .fetch_one(pool)
    .await
    .unwrap();
    Project { id, status }
}

async fn create_issue(app: &Router, owner: &Fixture, project: Project) -> Uuid {
    let issue = json_request(
        app,
        &owner.token,
        Method::POST,
        &format!("/api/v1/projects/{}/issues", project.id),
        json!({"title": "Created in Kanbrix", "status_id": project.status}),
        StatusCode::CREATED,
    )
    .await;
    issue["id"].as_str().unwrap().parse().unwrap()
}

async fn move_to(
    app: &Router,
    owner: &Fixture,
    issue: Uuid,
    target: Project,
    expected: StatusCode,
) -> Value {
    json_request(
        app,
        &owner.token,
        Method::POST,
        &format!("/api/v1/issues/{issue}/move"),
        json!({"target_project_id": target.id, "target_status_id": target.status}),
        expected,
    )
    .await
}

/// The issues recorded for `key`, oldest first.
async fn holders_of(pool: &PgPool, owner: &Fixture, key: &str) -> Vec<Option<Uuid>> {
    sqlx::query_scalar(
        "SELECT issue_id FROM issue_key_redirects
         WHERE workspace_id = $1 AND old_key = $2 ORDER BY created_at",
    )
    .bind(owner.workspace_id)
    .bind(key)
    .fetch_all(pool)
    .await
    .unwrap()
}

async fn import_key(app: &Router, owner: &Fixture, project: Project, key: &str) -> Value {
    json_request(
        app,
        &owner.token,
        Method::POST,
        &format!("/api/v1/workspaces/{}/sync/import", owner.workspace_id),
        json!({
            "target_project_id": project.id, "source_id": "jira:history",
            "project_name": "History", "project_key": "KEY",
            "issues": [{"external_id": key, "title": "Imported from Jira", "status": "Todo",
                        "issue_type": "task", "priority": "medium"}],
        }),
        StatusCode::OK,
    )
    .await
}

async fn number_of(pool: &PgPool, issue: &Value) -> i32 {
    let id: Uuid = issue.as_str().unwrap().parse().unwrap();
    sqlx::query_scalar("SELECT issue_number FROM issues WHERE id = $1")
        .bind(id)
        .fetch_one(pool)
        .await
        .unwrap()
}

/// When the key changed hands in the rows of `add_row`.
fn changed_at() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 3, 1, 12, 0, 0).unwrap()
}

async fn add_row(pool: &PgPool, owner: &Fixture, key: &str, issue: Option<Uuid>, reason: &str) {
    sqlx::query(
        "INSERT INTO issue_key_redirects (workspace_id, old_key, issue_id, reason, created_at)
         VALUES ($1, $2, $3, $4, $5)",
    )
    .bind(owner.workspace_id)
    .bind(key)
    .bind(issue)
    .bind(reason)
    .bind(changed_at())
    .execute(pool)
    .await
    .unwrap();
}

async fn trusted(
    pool: &PgPool,
    owner: &Fixture,
    holder: Uuid,
    written_at: Option<DateTime<Utc>>,
) -> bool {
    let mut conn = pool.acquire().await.unwrap();
    is_trusted(&mut conn, owner.workspace_id, "KEY-7", holder, written_at)
        .await
        .unwrap()
}

#[tokio::test]
async fn a_key_without_history_is_trusted_without_a_date() {
    let pool = test_pool().await;
    let owner = fixture(&pool, "Owner").await;

    assert!(trusted(&pool, &owner, owner.issue_id, None).await);
    cleanup(&pool, &[owner]).await;
}

#[tokio::test]
async fn a_reference_older_than_the_change_is_not_trusted() {
    let pool = test_pool().await;
    let owner = fixture(&pool, "Owner").await;
    add_row(&pool, &owner, "KEY-7", Some(owner.issue_id), "renumbered").await;
    let holder = Uuid::new_v4();
    let second = Duration::seconds(1);

    assert!(!trusted(&pool, &owner, holder, Some(changed_at() - second)).await);
    assert!(!trusted(&pool, &owner, holder, Some(changed_at())).await);
    assert!(trusted(&pool, &owner, holder, Some(changed_at() + second)).await);
    assert!(!trusted(&pool, &owner, holder, None).await);
    cleanup(&pool, &[owner]).await;
}

#[tokio::test]
async fn the_former_holder_is_trusted_when_it_has_the_key_again() {
    let pool = test_pool().await;
    let owner = fixture(&pool, "Owner").await;
    add_row(&pool, &owner, "KEY-7", Some(owner.issue_id), "moved").await;

    assert!(trusted(&pool, &owner, owner.issue_id, None).await);
    cleanup(&pool, &[owner]).await;
}

#[tokio::test]
async fn a_deleted_former_holder_still_counts() {
    let pool = test_pool().await;
    let owner = fixture(&pool, "Owner").await;
    add_row(&pool, &owner, "KEY-7", Some(owner.issue_id), "moved").await;
    sqlx::query("DELETE FROM issues WHERE id = $1")
        .bind(owner.issue_id)
        .execute(&pool)
        .await
        .unwrap();

    assert_eq!(holders_of(&pool, &owner, "KEY-7").await, [None]);
    let older = changed_at() - Duration::seconds(1);
    assert!(!trusted(&pool, &owner, Uuid::new_v4(), Some(older)).await);
    cleanup(&pool, &[owner]).await;
}

#[tokio::test]
async fn an_assigned_key_does_not_trust_older_references() {
    let pool = test_pool().await;
    let owner = fixture(&pool, "Owner").await;
    add_row(&pool, &owner, "KEY-7", None, "assigned").await;
    let second = Duration::seconds(1);

    assert!(!trusted(&pool, &owner, owner.issue_id, Some(changed_at() - second)).await);
    assert!(trusted(&pool, &owner, owner.issue_id, Some(changed_at() + second)).await);
    cleanup(&pool, &[owner]).await;
}

#[tokio::test]
async fn moving_an_issue_twice_from_the_same_key_keeps_both_rows() {
    let pool = test_pool().await;
    let owner = fixture(&pool, "Owner").await;
    let app = test_router(pool.clone());
    let home = home_project(&pool, &owner).await;
    let source = create_project(&app, &pool, &owner, "KEY").await;
    let first = create_issue(&app, &owner, source).await;
    move_to(&app, &owner, first, home, StatusCode::OK).await;
    // A second issue gets the number the first one gave up.
    sqlx::query("UPDATE projects SET issue_counter = 0 WHERE id = $1")
        .bind(source.id)
        .execute(&pool)
        .await
        .unwrap();
    let second = create_issue(&app, &owner, source).await;
    move_to(&app, &owner, second, home, StatusCode::OK).await;

    assert_eq!(
        holders_of(&pool, &owner, "KEY-1").await,
        [Some(first), Some(second)]
    );
    cleanup(&pool, &[owner]).await;
}

#[tokio::test]
async fn an_import_does_not_reserve_a_number_given_up_by_renumbering() {
    let pool = test_pool().await;
    let owner = fixture(&pool, "Owner").await;
    let app = test_router(pool.clone());
    let project = create_project(&app, &pool, &owner, "KEY").await;
    sqlx::query(
        "INSERT INTO issue_key_redirects (workspace_id, old_key, issue_id, reason)
         VALUES ($1, 'KEY-12', $2, 'renumbered')",
    )
    .bind(owner.workspace_id)
    .bind(owner.issue_id)
    .execute(&pool)
    .await
    .unwrap();

    let response = import_key(&app, &owner, project, "KEY-12").await;

    assert_eq!(response["number_collisions"], json!([]));
    assert_eq!(
        number_of(&pool, &response["outcomes"][0]["issue_id"]).await,
        12
    );
    cleanup(&pool, &[owner]).await;
}

#[tokio::test]
async fn an_import_reserves_the_number_of_an_issue_that_was_moved_away_and_back() {
    let pool = test_pool().await;
    let owner = fixture(&pool, "Owner").await;
    let app = test_router(pool.clone());
    let home = home_project(&pool, &owner).await;
    let project = create_project(&app, &pool, &owner, "KEY").await;
    let issue = create_issue(&app, &owner, project).await;
    move_to(&app, &owner, issue, home, StatusCode::OK).await;
    move_to(&app, &owner, issue, project, StatusCode::OK).await;

    let response = import_key(&app, &owner, project, "KEY-1").await;

    assert_eq!(response["number_collisions"][0]["requested_number"], 1);
    assert_eq!(response["number_collisions"][0]["assigned_number"], 3);
    cleanup(&pool, &[owner]).await;
}

#[tokio::test]
async fn a_move_waits_for_the_lock_on_the_source_project() {
    let pool = test_pool().await;
    let owner = fixture(&pool, "Owner").await;
    let app = test_router(pool.clone());
    let home = home_project(&pool, &owner).await;
    let source = create_project(&app, &pool, &owner, "KEY").await;
    sqlx::query("UPDATE projects SET issue_counter = 339 WHERE id = $1")
        .bind(source.id)
        .execute(&pool)
        .await
        .unwrap();
    let issue = create_issue(&app, &owner, source).await;

    let mut holder = pool.begin().await.unwrap();
    let pid: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
        .fetch_one(&mut *holder)
        .await
        .unwrap();
    sqlx::query("SELECT id FROM projects WHERE id = $1 FOR UPDATE")
        .bind(source.id)
        .execute(&mut *holder)
        .await
        .unwrap();
    let moving = move_to(&app, &owner, issue, home, StatusCode::OK);
    let renumbering = async {
        wait_until_blocked_by(&pool, pid, 1).await;
        sqlx::query("UPDATE issues SET issue_number = 350 WHERE id = $1")
            .bind(issue)
            .execute(&mut *holder)
            .await
            .unwrap();
        holder.commit().await.unwrap();
    };
    tokio::join!(moving, renumbering);

    assert_eq!(holders_of(&pool, &owner, "KEY-350").await, [Some(issue)]);
    assert_eq!(holders_of(&pool, &owner, "KEY-340").await, []);
    cleanup(&pool, &[owner]).await;
}

#[tokio::test]
async fn a_move_of_an_issue_that_left_its_project_meanwhile_is_a_conflict() {
    let pool = test_pool().await;
    let owner = fixture(&pool, "Owner").await;
    let app = test_router(pool.clone());
    let home = home_project(&pool, &owner).await;
    let source = create_project(&app, &pool, &owner, "KEY").await;
    let other = create_project(&app, &pool, &owner, "OTHER").await;
    let issue = create_issue(&app, &owner, source).await;

    let mut holder = pool.begin().await.unwrap();
    let pid: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
        .fetch_one(&mut *holder)
        .await
        .unwrap();
    sqlx::query("SELECT id FROM projects WHERE id = $1 FOR UPDATE")
        .bind(source.id)
        .execute(&mut *holder)
        .await
        .unwrap();
    let moving = move_to(&app, &owner, issue, home, StatusCode::CONFLICT);
    let moving_first = async {
        wait_until_blocked_by(&pool, pid, 1).await;
        sqlx::query("UPDATE issues SET project_id = $2, status_id = $3 WHERE id = $1")
            .bind(issue)
            .bind(other.id)
            .bind(other.status)
            .execute(&mut *holder)
            .await
            .unwrap();
        holder.commit().await.unwrap();
    };
    tokio::join!(moving, moving_first);

    assert_eq!(holders_of(&pool, &owner, "KEY-1").await, []);
    cleanup(&pool, &[owner]).await;
}

#[tokio::test]
async fn a_move_and_a_status_change_do_not_deadlock() {
    let pool = test_pool().await;
    let owner = fixture(&pool, "Owner").await;
    let app = test_router(pool.clone());
    let home = home_project(&pool, &owner).await;
    let source = create_project(&app, &pool, &owner, "KEY").await;
    let issue = create_issue(&app, &owner, source).await;
    let done: Uuid = sqlx::query_scalar(
        "SELECT id FROM issue_statuses WHERE project_id = $1 AND category = 'Done'",
    )
    .bind(source.id)
    .fetch_one(&pool)
    .await
    .unwrap();

    let mut editor = pool.begin().await.unwrap();
    let pid: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
        .fetch_one(&mut *editor)
        .await
        .unwrap();
    sqlx::query("UPDATE issues SET title = 'Edited' WHERE id = $1")
        .bind(issue)
        .execute(&mut *editor)
        .await
        .unwrap();
    let moving = move_to(&app, &owner, issue, home, StatusCode::OK);
    let changing_status = async {
        // The move holds its project locks and waits for the issue row. The status change
        // adds to the issue history, which needs a key-share lock on the source project.
        wait_until_blocked_by(&pool, pid, 1).await;
        sqlx::query("UPDATE issues SET status_id = $2 WHERE id = $1")
            .bind(issue)
            .bind(done)
            .execute(&mut *editor)
            .await
            .unwrap();
        editor.commit().await.unwrap();
    };
    tokio::join!(moving, changing_status);

    cleanup(&pool, &[owner]).await;
}

#[tokio::test]
async fn opposite_moves_do_not_deadlock() {
    let pool = test_pool().await;
    let owner = fixture(&pool, "Owner").await;
    let app = test_router(pool.clone());
    let a = home_project(&pool, &owner).await;
    let b = create_project(&app, &pool, &owner, "KEY").await;
    let first = owner.issue_id;
    let second = create_issue(&app, &owner, b).await;

    for round in 0..10 {
        let (first_target, second_target) = if round % 2 == 0 { (b, a) } else { (a, b) };
        tokio::join!(
            move_to(&app, &owner, first, first_target, StatusCode::OK),
            move_to(&app, &owner, second, second_target, StatusCode::OK),
        );
    }
    cleanup(&pool, &[owner]).await;
}

#[tokio::test]
async fn a_move_to_a_project_that_cannot_take_the_issue_is_not_found() {
    let pool = test_pool().await;
    let owner = fixture(&pool, "Owner").await;
    let stranger = fixture(&pool, "Owner").await;
    let app = test_router(pool.clone());
    let archived = create_project(&app, &pool, &owner, "KEY").await;
    sqlx::query("UPDATE projects SET archived_at = NOW() WHERE id = $1")
        .bind(archived.id)
        .execute(&pool)
        .await
        .unwrap();
    let foreign = home_project(&pool, &stranger).await;
    let missing = Project {
        id: Uuid::new_v4(),
        status: archived.status,
    };

    for target in [archived, foreign, missing] {
        let body = move_to(&app, &owner, owner.issue_id, target, StatusCode::NOT_FOUND).await;
        assert!(body.to_string().contains("Target project not found"));
    }
    cleanup(&pool, &[owner, stranger]).await;
}
