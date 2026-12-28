use super::support::{
    add_session, cleanup, fixture, import_keyed, json_request, keyed_issue, project_with_issue_340,
    test_pool, test_router, wait_until_blocked_by, webhook, Fixture,
};
use axum::{
    body::{to_bytes, Body},
    http::{header, Method, Request, StatusCode},
    Router,
};
use chrono::{DateTime, Utc};
use serde_json::{json, Value};
use sqlx::PgPool;
use std::time::Instant;
use tower::ServiceExt;
use uuid::Uuid;

const CHANGED: &str = "The issues changed since you checked. Check the numbers again.";

fn route(owner: &Fixture, project: Uuid) -> String {
    format!(
        "/api/v1/workspaces/{}/projects/{project}/renumber",
        owner.workspace_id
    )
}

/// Sends a request whose answer may be far larger than `json_request` reads.
async fn send(
    app: &Router,
    token: &str,
    method: Method,
    path: &str,
    payload: Value,
) -> (StatusCode, Value) {
    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .method(method)
                .uri(path)
                .header(header::AUTHORIZATION, format!("Bearer {token}"))
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(payload.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    let status = response.status();
    let body = to_bytes(response.into_body(), 16 * 1024 * 1024)
        .await
        .unwrap();
    (status, serde_json::from_slice(&body).unwrap_or(Value::Null))
}

async fn preview(app: &Router, owner: &Fixture, project: Uuid) -> Value {
    json_request(
        app,
        &owner.token,
        Method::GET,
        &route(owner, project),
        Value::Null,
        StatusCode::OK,
    )
    .await
}

async fn renumber(
    app: &Router,
    owner: &Fixture,
    project: Uuid,
    plan: &Value,
    expected: StatusCode,
) -> Value {
    json_request(
        app,
        &owner.token,
        Method::POST,
        &route(owner, project),
        json!({"plan_id": plan["plan_id"]}),
        expected,
    )
    .await
}

/// A project `KEY` where a Kanbrix issue has number 340, so the imported KEY-340 got 342
/// and KEY-341 kept 341.
async fn collision(app: &Router, pool: &PgPool, owner: &Fixture) -> Uuid {
    let project = project_with_issue_340(app, pool, owner).await;
    import(app, owner, project, &["KEY-340", "KEY-341"]).await;
    project
}

async fn import(app: &Router, owner: &Fixture, project: Uuid, keys: &[&str]) -> Value {
    let issues = keys.iter().map(|key| keyed_issue(key, key)).collect();
    import_keyed(app, owner, project, None, issues).await
}

async fn create_issue(app: &Router, pool: &PgPool, owner: &Fixture, project: Uuid) -> Uuid {
    let todo = status_of(pool, project, "Todo").await;
    let issue = json_request(
        app,
        &owner.token,
        Method::POST,
        &format!("/api/v1/projects/{project}/issues"),
        json!({"title": "Created in Kanbrix", "status_id": todo}),
        StatusCode::CREATED,
    )
    .await;
    issue["id"].as_str().unwrap().parse().unwrap()
}

async fn status_of(pool: &PgPool, project: Uuid, category: &str) -> Uuid {
    sqlx::query_scalar("SELECT id FROM issue_statuses WHERE project_id = $1 AND category = $2")
        .bind(project)
        .bind(category)
        .fetch_one(pool)
        .await
        .unwrap()
}

/// The issue with `external_id`, or the one created in Kanbrix for `None`.
async fn issue_of(pool: &PgPool, project: Uuid, external_id: Option<&str>) -> Uuid {
    sqlx::query_scalar(
        "SELECT id FROM issues WHERE project_id = $1 AND external_id IS NOT DISTINCT FROM $2",
    )
    .bind(project)
    .bind(external_id)
    .fetch_one(pool)
    .await
    .unwrap()
}

/// `(external_id or title, issue_number)` of every issue in the project, by number.
async fn numbers_of(pool: &PgPool, project: Uuid) -> Vec<(String, i32)> {
    sqlx::query_as(
        "SELECT COALESCE(external_id, title), issue_number FROM issues
         WHERE project_id = $1 ORDER BY issue_number",
    )
    .bind(project)
    .fetch_all(pool)
    .await
    .unwrap()
}

fn numbered(expected: &[(&str, i32)]) -> Vec<(String, i32)> {
    expected
        .iter()
        .map(|(name, number)| (name.to_string(), *number))
        .collect()
}

async fn counter_of(pool: &PgPool, project: Uuid) -> i32 {
    sqlx::query_scalar("SELECT issue_counter FROM projects WHERE id = $1")
        .bind(project)
        .fetch_one(pool)
        .await
        .unwrap()
}

/// `(old_key, issue_id, reason)` of the workspace's key history, by key.
async fn history_of(pool: &PgPool, owner: &Fixture) -> Vec<(String, Option<Uuid>, String)> {
    sqlx::query_as(
        "SELECT old_key, issue_id, reason FROM issue_key_redirects
         WHERE workspace_id = $1 ORDER BY old_key, reason",
    )
    .bind(owner.workspace_id)
    .fetch_all(pool)
    .await
    .unwrap()
}

async fn activity_of(pool: &PgPool, owner: &Fixture) -> Vec<(String, Uuid, String, Value)> {
    sqlx::query_as(
        "SELECT entity_type, entity_id, action, metadata FROM activity_logs
         WHERE workspace_id = $1 AND action = 'issues_renumbered'",
    )
    .bind(owner.workspace_id)
    .fetch_all(pool)
    .await
    .unwrap()
}

/// Everything a renumbering may write.
async fn written(pool: &PgPool, owner: &Fixture, project: Uuid) -> Vec<String> {
    sqlx::query_scalar(
        "SELECT concat_ws(' ', id, issue_number, updated_at) FROM issues WHERE project_id = $2
         UNION ALL SELECT concat_ws(' ', 'counter', issue_counter) FROM projects WHERE id = $2
         UNION ALL SELECT concat_ws(' ', old_key, issue_id, reason, created_at)
             FROM issue_key_redirects WHERE workspace_id = $1
         UNION ALL SELECT concat_ws(' ', action, id) FROM activity_logs WHERE workspace_id = $1
         ORDER BY 1",
    )
    .bind(owner.workspace_id)
    .bind(project)
    .fetch_all(pool)
    .await
    .unwrap()
}

#[tokio::test]
async fn a_preview_writes_nothing() {
    let pool = test_pool().await;
    let owner = fixture(&pool, "Owner").await;
    let app = test_router(pool.clone());
    let project = collision(&app, &pool, &owner).await;
    let local = issue_of(&pool, project, None).await;
    let imported = issue_of(&pool, project, Some("KEY-340")).await;
    let before = written(&pool, &owner, project).await;

    let first = preview(&app, &owner, project).await;

    assert_eq!(
        first,
        json!({
            "project_key": "KEY",
            "plan_id": first["plan_id"],
            "moves": [
                {"issue_id": local, "title": "Created in Kanbrix", "external_id": null,
                 "from": 340, "to": 343, "reason": "moved_for_jira_id"},
                {"issue_id": imported, "title": "KEY-340", "external_id": "KEY-340",
                 "from": 342, "to": 340, "reason": "jira_id"},
            ],
            "conflicts": [],
        })
    );
    assert_eq!(first["plan_id"].as_str().unwrap().len(), 64);
    assert_eq!(preview(&app, &owner, project).await, first);
    assert_eq!(written(&pool, &owner, project).await, before);
    cleanup(&pool, &[owner]).await;
}

/// When each issue of the project was last updated.
async fn updates_of(pool: &PgPool, project: Uuid) -> Vec<(Uuid, DateTime<Utc>)> {
    sqlx::query_as("SELECT id, updated_at FROM issues WHERE project_id = $1 ORDER BY id")
        .bind(project)
        .fetch_all(pool)
        .await
        .unwrap()
}

#[tokio::test]
async fn a_renumbering_does_what_the_preview_said() {
    let pool = test_pool().await;
    let owner = fixture(&pool, "Owner").await;
    let app = test_router(pool.clone());
    let project = collision(&app, &pool, &owner).await;
    let local = issue_of(&pool, project, None).await;
    let imported = issue_of(&pool, project, Some("KEY-340")).await;
    let plan = preview(&app, &owner, project).await;
    let updated = updates_of(&pool, project).await;

    let done = renumber(&app, &owner, project, &plan, StatusCode::OK).await;

    assert_eq!(done, plan);
    assert_eq!(updates_of(&pool, project).await, updated);
    assert_eq!(
        numbers_of(&pool, project).await,
        numbered(&[
            ("KEY-340", 340),
            ("KEY-341", 341),
            ("Created in Kanbrix", 343)
        ])
    );
    assert_eq!(
        history_of(&pool, &owner).await,
        [
            ("KEY-340".into(), Some(local), "renumbered".into()),
            ("KEY-342".into(), Some(imported), "renumbered".into()),
            ("KEY-343".into(), None, "assigned".into()),
        ]
    );
    assert_eq!(counter_of(&pool, project).await, 343);
    assert_eq!(
        activity_of(&pool, &owner).await,
        [(
            "project".into(),
            project,
            "issues_renumbered".into(),
            json!({"moves": 2})
        )]
    );
    cleanup(&pool, &[owner]).await;
}

#[tokio::test]
async fn a_losing_claim_is_listed() {
    let pool = test_pool().await;
    let owner = fixture(&pool, "Owner").await;
    let app = test_router(pool.clone());
    let project = collision(&app, &pool, &owner).await;
    let local = issue_of(&pool, project, None).await;
    sqlx::query(
        "UPDATE issues SET external_id = 'KEY-341', external_source = 'jira:other' WHERE id = $1",
    )
    .bind(local)
    .execute(&pool)
    .await
    .unwrap();

    let plan = preview(&app, &owner, project).await;

    assert_eq!(
        plan["conflicts"],
        json!([{"issue_id": local, "title": "Created in Kanbrix",
                "external_id": "KEY-341", "number": 340}])
    );
    cleanup(&pool, &[owner]).await;
}

#[tokio::test]
async fn a_losing_claim_that_makes_room_is_reported_on_its_new_number() {
    let pool = test_pool().await;
    let owner = fixture(&pool, "Owner").await;
    let app = test_router(pool.clone());
    let project = collision(&app, &pool, &owner).await;
    let local = issue_of(&pool, project, None).await;
    sqlx::query(
        "UPDATE issues SET external_id = 'KEY-341', external_source = 'jira:other' WHERE id = $1",
    )
    .bind(local)
    .execute(&pool)
    .await
    .unwrap();
    let plan = preview(&app, &owner, project).await;
    assert_eq!(plan["conflicts"][0]["number"], 340);

    let done = renumber(&app, &owner, project, &plan, StatusCode::OK).await;

    assert_eq!(done["conflicts"][0]["number"], 343);
    assert_eq!(done["moves"], plan["moves"]);
    cleanup(&pool, &[owner]).await;
}

#[tokio::test]
async fn a_deadlock_with_another_transaction_is_a_conflict() {
    let pool = test_pool().await;
    let owner = fixture(&pool, "Owner").await;
    let app = test_router(pool.clone());
    let project = collision(&app, &pool, &owner).await;
    let moved = issue_of(&pool, project, Some("KEY-340")).await;
    let plan = preview(&app, &owner, project).await;
    let before = written(&pool, &owner, project).await;

    // PostgreSQL aborts the session whose deadlock check runs once the cycle is closed. The
    // gate makes that the renumbering: both queue for the project, the renumbering first, so
    // it closes the cycle itself, and the editor does not check within the test.
    let mut gate = pool.begin().await.unwrap();
    let gate_pid: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
        .fetch_one(&mut *gate)
        .await
        .unwrap();
    sqlx::query("SELECT id FROM projects WHERE id = $1 FOR UPDATE")
        .bind(project)
        .execute(&mut *gate)
        .await
        .unwrap();
    let mut editor = pool.begin().await.unwrap();
    sqlx::query("SET LOCAL deadlock_timeout = '1min'")
        .execute(&mut *editor)
        .await
        .unwrap();
    sqlx::query("UPDATE issues SET title = title WHERE id = $1")
        .bind(moved)
        .execute(&mut *editor)
        .await
        .unwrap();

    let renumbering = renumber(&app, &owner, project, &plan, StatusCode::CONFLICT);
    let editing = async {
        wait_until_blocked_by(&pool, gate_pid, 1).await;
        sqlx::query("SELECT id FROM projects WHERE id = $1 FOR UPDATE")
            .bind(project)
            .execute(&mut *editor)
            .await
            .unwrap();
        editor.rollback().await.unwrap();
    };
    let opening_the_gate = async {
        wait_until_blocked_by(&pool, gate_pid, 1).await;
        let renumbering_pid: i32 = sqlx::query_scalar(
            "SELECT pid FROM pg_stat_activity WHERE $1 = ANY(pg_blocking_pids(pid))",
        )
        .bind(gate_pid)
        .fetch_one(&pool)
        .await
        .unwrap();
        wait_until_blocked_by(&pool, renumbering_pid, 1).await;
        gate.rollback().await.unwrap();
    };
    let (body, (), ()) = tokio::join!(renumbering, editing, opening_the_gate);

    assert!(body.to_string().contains(CHANGED), "{body}");
    assert_eq!(written(&pool, &owner, project).await, before);
    cleanup(&pool, &[owner]).await;
}

#[tokio::test]
async fn numbers_in_the_history_are_not_used_again() {
    let pool = test_pool().await;
    let owner = fixture(&pool, "Owner").await;
    let app = test_router(pool.clone());
    let project = collision(&app, &pool, &owner).await;
    for key in ["KEY-900", "KEY-unknown", "KEYS-5000"] {
        sqlx::query(
            "INSERT INTO issue_key_redirects (workspace_id, old_key, reason)
             VALUES ($1, $2, 'assigned')",
        )
        .bind(owner.workspace_id)
        .bind(key)
        .execute(&pool)
        .await
        .unwrap();
    }

    let plan = preview(&app, &owner, project).await;

    assert_eq!(plan["moves"][0]["to"], 901);
    cleanup(&pool, &[owner]).await;
}

#[tokio::test]
async fn a_project_out_of_numbers_is_refused() {
    let pool = test_pool().await;
    let owner = fixture(&pool, "Owner").await;
    let app = test_router(pool.clone());
    let project = collision(&app, &pool, &owner).await;
    sqlx::query("UPDATE projects SET issue_counter = $2 WHERE id = $1")
        .bind(project)
        .bind(i32::MAX)
        .execute(&pool)
        .await
        .unwrap();

    let body = json_request(
        &app,
        &owner.token,
        Method::GET,
        &route(&owner, project),
        Value::Null,
        StatusCode::BAD_REQUEST,
    )
    .await;

    assert!(body.to_string().contains("no issue numbers left"), "{body}");
    cleanup(&pool, &[owner]).await;
}

#[tokio::test]
async fn a_changed_project_is_refused() {
    let pool = test_pool().await;
    let owner = fixture(&pool, "Owner").await;
    let app = test_router(pool.clone());
    let project = collision(&app, &pool, &owner).await;
    let plan = preview(&app, &owner, project).await;
    create_issue(&app, &pool, &owner, project).await;
    let before = written(&pool, &owner, project).await;

    let body = renumber(&app, &owner, project, &plan, StatusCode::CONFLICT).await;

    assert!(body.to_string().contains(CHANGED), "{body}");
    assert_eq!(written(&pool, &owner, project).await, before);
    cleanup(&pool, &[owner]).await;
}

#[tokio::test]
async fn the_same_plan_cannot_run_twice() {
    let pool = test_pool().await;
    let owner = fixture(&pool, "Owner").await;
    let app = test_router(pool.clone());
    let project = collision(&app, &pool, &owner).await;
    let plan = preview(&app, &owner, project).await;
    let path = route(&owner, project);
    let body = json!({"plan_id": plan["plan_id"]});
    let post = || send(&app, &owner.token, Method::POST, &path, body.clone());

    let (first, second) = tokio::join!(post(), post());

    let mut statuses = [first.0, second.0];
    statuses.sort();
    assert_eq!(statuses, [StatusCode::OK, StatusCode::CONFLICT]);
    let numbers = numbers_of(&pool, project).await;
    let after = written(&pool, &owner, project).await;
    renumber(&app, &owner, project, &plan, StatusCode::CONFLICT).await;
    assert_eq!(numbers_of(&pool, project).await, numbers);
    assert_eq!(written(&pool, &owner, project).await, after);
    assert_eq!(history_of(&pool, &owner).await.len(), 3);
    cleanup(&pool, &[owner]).await;
}

#[tokio::test]
async fn an_empty_plan_changes_nothing() {
    let pool = test_pool().await;
    let owner = fixture(&pool, "Owner").await;
    let app = test_router(pool.clone());
    let project = project_with_issue_340(&app, &pool, &owner).await;
    let plan = preview(&app, &owner, project).await;
    assert_eq!(plan["moves"], json!([]));
    let before = written(&pool, &owner, project).await;

    let done = renumber(&app, &owner, project, &plan, StatusCode::OK).await;

    assert_eq!(done, plan);
    assert_eq!(written(&pool, &owner, project).await, before);
    cleanup(&pool, &[owner]).await;
}

/// A further member of `owner`'s workspace.
async fn member(pool: &PgPool, owner: &Fixture, role: &str) -> (Uuid, String) {
    let id = Uuid::new_v4();
    let token = format!("renumber-{id}");
    sqlx::query("INSERT INTO users(id,name,email,password_hash) VALUES($1,$2,$3,'test-hash')")
        .bind(id)
        .bind("Jane Doe")
        .bind(format!("{id}@example.test"))
        .execute(pool)
        .await
        .unwrap();
    sqlx::query("INSERT INTO workspace_members(workspace_id,user_id,role) VALUES($1,$2,$3)")
        .bind(owner.workspace_id)
        .bind(id)
        .bind(role)
        .execute(pool)
        .await
        .unwrap();
    add_session(pool, id, &token).await;
    (id, token)
}

async fn assert_refused(app: &Router, token: &str, path: &str, expected: StatusCode) {
    for (method, body) in [
        (Method::GET, Value::Null),
        (Method::POST, json!({"plan_id": "0"})),
    ] {
        json_request(app, token, method, path, body, expected).await;
    }
}

#[tokio::test]
async fn only_owners_and_admins() {
    let pool = test_pool().await;
    let owner = fixture(&pool, "Owner").await;
    let stranger = fixture(&pool, "Owner").await;
    let app = test_router(pool.clone());
    let project = collision(&app, &pool, &owner).await;
    let path = route(&owner, project);
    let mut users = Vec::new();
    for role in ["Member", "Viewer"] {
        let (id, token) = member(&pool, &owner, role).await;
        assert_refused(&app, &token, &path, StatusCode::FORBIDDEN).await;
        users.push(id);
    }

    let (admin, token) = member(&pool, &owner, "Admin").await;
    users.push(admin);
    let plan = json_request(
        &app,
        &token,
        Method::GET,
        &path,
        Value::Null,
        StatusCode::OK,
    )
    .await;
    let body = json!({"plan_id": plan["plan_id"]});
    json_request(&app, &token, Method::POST, &path, body, StatusCode::OK).await;
    assert_eq!(
        numbers_of(&pool, project).await,
        numbered(&[
            ("KEY-340", 340),
            ("KEY-341", 341),
            ("Created in Kanbrix", 343)
        ])
    );
    sqlx::query(
        "INSERT INTO configuration_revisions (workspace_id, revision, configuration)
         VALUES ($1, 1, $2)",
    )
    .bind(owner.workspace_id)
    .bind(json!({"restrictions": {"Admin": ["manage_integrations"]}}))
    .execute(&pool)
    .await
    .unwrap();
    assert_refused(&app, &token, &path, StatusCode::FORBIDDEN).await;

    let foreign = route(&stranger, project);
    assert_refused(&app, &stranger.token, &foreign, StatusCode::NOT_FOUND).await;
    sqlx::query("UPDATE projects SET archived_at = NOW() WHERE id = $1")
        .bind(project)
        .execute(&pool)
        .await
        .unwrap();
    assert_refused(&app, &owner.token, &path, StatusCode::NOT_FOUND).await;

    cleanup(&pool, &[owner, stranger]).await;
    for id in users {
        sqlx::query("DELETE FROM users WHERE id = $1")
            .bind(id)
            .execute(&pool)
            .await
            .unwrap();
    }
}

#[tokio::test]
async fn archived_issues_are_renumbered_too() {
    let pool = test_pool().await;
    let owner = fixture(&pool, "Owner").await;
    let app = test_router(pool.clone());
    let project = collision(&app, &pool, &owner).await;
    sqlx::query("UPDATE issues SET archived_at = NOW() WHERE project_id = $1")
        .bind(project)
        .execute(&pool)
        .await
        .unwrap();
    let plan = preview(&app, &owner, project).await;

    renumber(&app, &owner, project, &plan, StatusCode::OK).await;

    assert_eq!(
        numbers_of(&pool, project).await,
        numbered(&[
            ("KEY-340", 340),
            ("KEY-341", 341),
            ("Created in Kanbrix", 343)
        ])
    );
    cleanup(&pool, &[owner]).await;
}

/// The status and comment count of an issue.
async fn state_of(pool: &PgPool, issue: Uuid) -> (String, i64) {
    sqlx::query_as(
        "SELECT s.name, (SELECT count(*) FROM comments WHERE issue_id = i.id)
         FROM issues i JOIN issue_statuses s ON s.id = i.status_id WHERE i.id = $1",
    )
    .bind(issue)
    .fetch_one(pool)
    .await
    .unwrap()
}

fn merge_event(title: &str, created_at: DateTime<Utc>) -> Value {
    json!({"action": "closed", "pull_request": {
        "title": title, "merged": true, "created_at": created_at.to_rfc3339(),
    }})
}

#[tokio::test]
async fn a_merge_after_a_collision_and_a_renumbering() {
    let pool = test_pool().await;
    let owner = fixture(&pool, "Owner").await;
    let app = test_router(pool.clone());
    let project = collision(&app, &pool, &owner).await;
    let local = issue_of(&pool, project, None).await;
    let imported = issue_of(&pool, project, Some("KEY-340")).await;
    let before = Utc::now();
    let plan = preview(&app, &owner, project).await;
    renumber(&app, &owner, project, &plan, StatusCode::OK).await;
    let untouched = (
        state_of(&pool, local).await,
        state_of(&pool, imported).await,
    );

    for key in ["KEY-340", "KEY-343"] {
        let answer = webhook(&app, &pool, &owner, merge_event(key, before)).await;

        assert_eq!(
            answer,
            json!({"linked_issues": [], "ambiguous_issues": [key]})
        );
        assert_eq!(
            (
                state_of(&pool, local).await,
                state_of(&pool, imported).await
            ),
            untouched
        );
    }

    let answer = webhook(&app, &pool, &owner, merge_event("KEY-340", Utc::now())).await;

    assert_eq!(
        answer,
        json!({"linked_issues": ["KEY-340"], "ambiguous_issues": []})
    );
    assert_eq!(state_of(&pool, imported).await, ("Done".into(), 1));
    assert_eq!(state_of(&pool, local).await, untouched.0);
    cleanup(&pool, &[owner]).await;
}

#[tokio::test]
async fn a_vacated_number_goes_to_its_jira_issue() {
    let pool = test_pool().await;
    let owner = fixture(&pool, "Owner").await;
    let app = test_router(pool.clone());
    let project = collision(&app, &pool, &owner).await;
    let plan = preview(&app, &owner, project).await;
    renumber(&app, &owner, project, &plan, StatusCode::OK).await;

    let response = import(&app, &owner, project, &["KEY-342"]).await;

    assert_eq!(response["number_collisions"], json!([]));
    assert_eq!(
        numbers_of(&pool, project).await,
        numbered(&[
            ("KEY-340", 340),
            ("KEY-341", 341),
            ("KEY-342", 342),
            ("Created in Kanbrix", 343),
        ])
    );
    cleanup(&pool, &[owner]).await;
}

#[tokio::test]
async fn import_and_renumber_again() {
    let pool = test_pool().await;
    let owner = fixture(&pool, "Owner").await;
    let app = test_router(pool.clone());
    let project = collision(&app, &pool, &owner).await;
    let plan = preview(&app, &owner, project).await;
    renumber(&app, &owner, project, &plan, StatusCode::OK).await;
    create_issue(&app, &pool, &owner, project).await;
    import(&app, &owner, project, &["KEY-343", "KEY-344"]).await;
    let counter = counter_of(&pool, project).await;

    let plan = preview(&app, &owner, project).await;
    renumber(&app, &owner, project, &plan, StatusCode::OK).await;

    assert_eq!(
        numbers_of(&pool, project).await,
        numbered(&[
            ("KEY-340", 340),
            ("KEY-341", 341),
            ("KEY-343", 343),
            ("KEY-344", 344),
            ("Created in Kanbrix", 347),
            ("Created in Kanbrix", 348),
        ])
    );
    assert!(counter_of(&pool, project).await >= counter);
    assert_eq!(counter_of(&pool, project).await, 348);
    cleanup(&pool, &[owner]).await;
}

#[tokio::test]
async fn a_status_change_during_a_renumbering_does_not_deadlock() {
    let pool = test_pool().await;
    let owner = fixture(&pool, "Owner").await;
    let app = test_router(pool.clone());
    let project = collision(&app, &pool, &owner).await;
    let moved = issue_of(&pool, project, Some("KEY-340")).await;
    let done = status_of(&pool, project, "Done").await;
    let plan = preview(&app, &owner, project).await;

    let mut editor = pool.begin().await.unwrap();
    let pid: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
        .fetch_one(&mut *editor)
        .await
        .unwrap();
    sqlx::query("UPDATE issues SET title = 'Edited' WHERE id = $1")
        .bind(moved)
        .execute(&mut *editor)
        .await
        .unwrap();
    let renumbering = renumber(&app, &owner, project, &plan, StatusCode::OK);
    let changing_status = async {
        // The renumbering holds its project lock and waits for the issue row. The status
        // change adds to the issue history, which needs a key-share lock on the project.
        wait_until_blocked_by(&pool, pid, 1).await;
        sqlx::query("UPDATE issues SET status_id = $2 WHERE id = $1")
            .bind(moved)
            .bind(done)
            .execute(&mut *editor)
            .await
            .unwrap();
        let edited: DateTime<Utc> = sqlx::query_scalar("SELECT clock_timestamp()")
            .fetch_one(&mut *editor)
            .await
            .unwrap();
        editor.commit().await.unwrap();
        edited
    };
    let (_, edited) = tokio::join!(renumbering, changing_status);

    // The history is dated when it is written, not when the renumbering began.
    let first_change: DateTime<Utc> = sqlx::query_scalar(
        "SELECT MIN(created_at) FROM issue_key_redirects WHERE workspace_id = $1",
    )
    .bind(owner.workspace_id)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert!(first_change > edited);
    cleanup(&pool, &[owner]).await;
}

/// How often the issues of a project were reported to history, webhooks, automations and people.
async fn reports_of(pool: &PgPool, owner: &Fixture, project: Uuid) -> (i64, i64, i64, i64) {
    sqlx::query_as(
        "SELECT (SELECT count(*) FROM issue_history WHERE project_id = $2),
                (SELECT count(*) FROM integration_events WHERE workspace_id = $1),
                (SELECT count(*) FROM automation_events WHERE workspace_id = $1),
                (SELECT count(*) FROM notifications WHERE recipient_id = $3)",
    )
    .bind(owner.workspace_id)
    .bind(project)
    .bind(owner.user_id)
    .fetch_one(pool)
    .await
    .unwrap()
}

#[tokio::test]
async fn five_thousand_issues() {
    let pool = test_pool().await;
    let owner = fixture(&pool, "Owner").await;
    let app = test_router(pool.clone());
    let project = project_with_issue_340(&app, &pool, &owner).await;
    // The Kanbrix issue takes number 1 and every Jira issue sits one above its own.
    sqlx::query("UPDATE issues SET issue_number = 1 WHERE project_id = $1")
        .bind(project)
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO issues (project_id, issue_number, title, status_id, reporter_id,
                             assignee_id, external_id, external_source)
         SELECT $1, n + 1, 'Issue ' || n, $2, $3, $3, 'KEY-' || n, 'jira:many'
         FROM generate_series(1, 5000) AS n",
    )
    .bind(project)
    .bind(status_of(&pool, project, "Todo").await)
    .bind(owner.user_id)
    .execute(&pool)
    .await
    .unwrap();
    let reported = reports_of(&pool, &owner, project).await;
    let path = route(&owner, project);

    let started = Instant::now();
    let (status, plan) = send(&app, &owner.token, Method::GET, &path, Value::Null).await;
    let preview_time = started.elapsed();
    assert_eq!(status, StatusCode::OK, "{plan}");
    assert_eq!(plan["moves"].as_array().unwrap().len(), 5001);

    let started = Instant::now();
    let body = json!({"plan_id": plan["plan_id"]});
    let (status, done) = send(&app, &owner.token, Method::POST, &path, body).await;
    let apply_time = started.elapsed();
    assert_eq!(status, StatusCode::OK, "{done}");
    assert_eq!(done, plan);
    eprintln!("5000 issues: preview {preview_time:?}, apply {apply_time:?}");

    let right: (i64, i64) = sqlx::query_as(
        "SELECT count(*) FILTER (WHERE external_id = 'KEY-' || issue_number),
                count(*) FILTER (WHERE external_id IS NULL AND issue_number = 5002)
         FROM issues WHERE project_id = $1",
    )
    .bind(project)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(right, (5000, 1));
    assert_eq!(history_of(&pool, &owner).await.len(), 5002);
    assert_eq!(reports_of(&pool, &owner, project).await, reported);
    cleanup(&pool, &[owner]).await;
}
