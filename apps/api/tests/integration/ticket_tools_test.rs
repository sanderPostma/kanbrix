use super::support::{
    cleanup, fixture, json_request, test_pool, test_router, wait_until_blocked_by,
};
use axum::http::{Method, StatusCode};
use serde_json::{json, Value};
use uuid::Uuid;

#[tokio::test]
async fn ticket_timer_and_automation_are_scoped_and_persistent() {
    let pool = test_pool().await;
    let author = fixture(&pool, "Owner").await;
    let viewer = fixture(&pool, "Viewer").await;
    sqlx::query(
        "INSERT INTO workspace_members (workspace_id, user_id, role) VALUES ($1, $2, 'Viewer')",
    )
    .bind(author.workspace_id)
    .bind(viewer.user_id)
    .execute(&pool)
    .await
    .unwrap();

    let next_issue = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO issues (id, project_id, issue_number, title, status_id, reporter_id)
         SELECT $2, project_id, 2, 'Another ticket', status_id, reporter_id FROM issues WHERE id = $1",
    )
    .bind(author.issue_id)
    .bind(next_issue)
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO integration_events (workspace_id, issue_id, event, payload, destination)
         VALUES ($1, $2, 'issue.created', '{}', 'private-webhook'),
                ($1, $3, 'issue.status_changed', '{}', '')",
    )
    .bind(author.workspace_id)
    .bind(author.issue_id)
    .bind(next_issue)
    .execute(&pool)
    .await
    .unwrap();

    let app = test_router(pool.clone());
    let issue = format!("/api/v1/issues/{}", author.issue_id);
    let another = format!("/api/v1/issues/{next_issue}");
    let url = |suffix: &str| format!("{issue}/{suffix}");
    let estimate = url("time/estimate");
    let start = url("time/start");
    let stop = url("time/stop");
    let auth = &author.token;
    let set = json_request(
        &app,
        auth,
        Method::PUT,
        &estimate,
        json!(45),
        StatusCode::OK,
    )
    .await;
    assert_eq!(set["original_estimate_minutes"], json!(45));
    json_request(
        &app,
        auth,
        Method::PUT,
        &estimate,
        json!(-1),
        StatusCode::BAD_REQUEST,
    )
    .await;
    json_request(
        &app,
        &viewer.token,
        Method::POST,
        &start,
        Value::Null,
        StatusCode::FORBIDDEN,
    )
    .await;
    let started = json_request(
        &app,
        auth,
        Method::POST,
        &start,
        Value::Null,
        StatusCode::OK,
    )
    .await;
    assert!(started["started_at"].is_string());
    let repeated = json_request(
        &app,
        auth,
        Method::POST,
        &start,
        Value::Null,
        StatusCode::OK,
    )
    .await;
    assert_eq!(started["started_at"], repeated["started_at"]);
    json_request(
        &app,
        auth,
        Method::POST,
        &format!("{another}/time/start"),
        Value::Null,
        StatusCode::CONFLICT,
    )
    .await;

    sqlx::query("UPDATE issue_time_entries SET started_at = clock_timestamp() - interval '90 seconds' WHERE issue_id = $1")
        .bind(author.issue_id)
        .execute(&pool)
        .await
        .unwrap();
    let viewer_state = json_request(
        &app,
        &viewer.token,
        Method::GET,
        &url("time"),
        Value::Null,
        StatusCode::OK,
    )
    .await;
    assert!(viewer_state["started_at"].is_null());
    let logged = json_request(&app, auth, Method::POST, &stop, Value::Null, StatusCode::OK).await;
    assert!(logged["started_at"].is_null());
    assert!(logged["logged_seconds"].as_i64().unwrap() >= 90);
    let repeated = json_request(&app, auth, Method::POST, &stop, Value::Null, StatusCode::OK).await;
    assert_eq!(logged["logged_seconds"], repeated["logged_seconds"]);
    let cleared = json_request(
        &app,
        auth,
        Method::PUT,
        &estimate,
        Value::Null,
        StatusCode::OK,
    )
    .await;
    assert!(cleared["original_estimate_minutes"].is_null());

    let history = json_request(
        &app,
        &viewer.token,
        Method::GET,
        &url("automation"),
        Value::Null,
        StatusCode::OK,
    )
    .await;
    assert_eq!(history.as_array().unwrap().len(), 1);
    assert_eq!(history[0]["event"], "issue.created");
    assert_eq!(history[0]["status"], "pending");
    assert!(history[0].get("destination").is_none());
    json_request(
        &app,
        auth,
        Method::GET,
        &format!("/api/v1/issues/{}/automation", viewer.issue_id),
        Value::Null,
        StatusCode::NOT_FOUND,
    )
    .await;

    json_request(
        &app,
        auth,
        Method::POST,
        &start,
        Value::Null,
        StatusCode::OK,
    )
    .await;
    json_request(
        &app,
        auth,
        Method::DELETE,
        &issue,
        Value::Null,
        StatusCode::NO_CONTENT,
    )
    .await;
    json_request(
        &app,
        auth,
        Method::POST,
        &format!("{another}/time/start"),
        Value::Null,
        StatusCode::OK,
    )
    .await;
    sqlx::query("UPDATE projects SET archived_at = now() WHERE id = (SELECT project_id FROM issues WHERE id = $1)")
        .bind(next_issue)
        .execute(&pool)
        .await
        .unwrap();
    let project_timer_stopped: bool = sqlx::query_scalar(
        "SELECT stopped_at IS NOT NULL FROM issue_time_entries WHERE issue_id = $1",
    )
    .bind(next_issue)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert!(project_timer_stopped);
    cleanup(&pool, &[author, viewer]).await;
}

#[tokio::test]
async fn starting_a_timer_waits_for_a_project_lock_without_a_deadlock() {
    let pool = test_pool().await;
    let owner = fixture(&pool, "Owner").await;
    let app = test_router(pool.clone());

    // The order of an import: the project first, then its issues.
    let mut holder = pool.begin().await.unwrap();
    let pid: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
        .fetch_one(&mut *holder)
        .await
        .unwrap();
    sqlx::query(
        "SELECT id FROM projects
         WHERE id = (SELECT project_id FROM issues WHERE id = $1) FOR NO KEY UPDATE",
    )
    .bind(owner.issue_id)
    .execute(&mut *holder)
    .await
    .unwrap();
    let path = format!("/api/v1/issues/{}/time/start", owner.issue_id);
    let starting = json_request(
        &app,
        &owner.token,
        Method::POST,
        &path,
        Value::Null,
        StatusCode::OK,
    );
    let updating = async {
        wait_until_blocked_by(&pool, pid, 1).await;
        sqlx::query("UPDATE issues SET title = 'Updated' WHERE id = $1")
            .bind(owner.issue_id)
            .execute(&mut *holder)
            .await
            .unwrap();
        holder.commit().await.unwrap();
    };
    let (started, ()) = tokio::join!(starting, updating);

    assert!(started["started_at"].is_string());
    cleanup(&pool, &[owner]).await;
}
