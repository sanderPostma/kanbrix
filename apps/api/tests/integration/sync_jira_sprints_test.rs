use super::support::{cleanup, fixture, json_request, test_pool, test_router, Fixture};
use axum::{
    http::{Method, StatusCode},
    Router,
};
use chrono::{DateTime, Utc};
use serde_json::{json, Value};
use sqlx::PgPool;
use std::collections::BTreeMap;
use uuid::Uuid;

const SOURCE: &str = "jira:https://example.atlassian.net:10001";

fn sprint(id: &str, status: &str, start: &str, end: &str) -> Value {
    json!({"external_id": id, "name": format!("Sprint {id}"), "goal": null, "status": status,
           "start_date": start, "end_date": end})
}

fn closed() -> Value {
    sprint(
        "11",
        "completed",
        "2026-01-05T09:00:00Z",
        "2026-01-19T09:00:00Z",
    )
}

fn active() -> Value {
    sprint(
        "12",
        "active",
        "2026-01-20T09:00:00Z",
        "2026-02-03T09:00:00Z",
    )
}

fn future() -> Value {
    json!({"external_id": "13", "name": "Sprint 13", "status": "planned"})
}

fn issue(key: &str, status: &str, sprints: Value) -> Value {
    json!({"external_id": key, "title": format!("Issue {key}"), "status": status,
           "issue_type": "task", "priority": "medium", "sprint_ids": sprints})
}

async fn import(
    app: &Router,
    owner: &Fixture,
    project: Option<Uuid>,
    sprints: Value,
    issues: Value,
) -> (Uuid, Value) {
    let result = json_request(
        app,
        &owner.token,
        Method::POST,
        &format!("/api/v1/workspaces/{}/sync/import", owner.workspace_id),
        json!({"target_project_id": project, "source_id": SOURCE, "project_name": "Sprints",
               "project_key": "KEY", "sprints": sprints, "issues": issues}),
        StatusCode::OK,
    )
    .await;
    let id = result["project_id"].as_str().unwrap().parse().unwrap();
    (id, result)
}

async fn sprint_statuses(pool: &PgPool, project: Uuid) -> Vec<(String, String)> {
    sqlx::query_as("SELECT name, status FROM sprints WHERE project_id = $1 ORDER BY created_at")
        .bind(project)
        .fetch_all(pool)
        .await
        .unwrap()
}

async fn placement(pool: &PgPool, project: Uuid) -> BTreeMap<String, Option<String>> {
    sqlx::query_as::<_, (String, Option<String>)>(
        "SELECT i.external_id, s.name FROM issues i LEFT JOIN sprints s ON s.id = i.sprint_id
         WHERE i.project_id = $1",
    )
    .bind(project)
    .fetch_all(pool)
    .await
    .unwrap()
    .into_iter()
    .collect()
}

async fn board_filters(pool: &PgPool, project: Uuid) -> Value {
    sqlx::query_scalar(
        "SELECT filter_params FROM project_boards WHERE project_id = $1 AND is_default",
    )
    .bind(project)
    .fetch_one(pool)
    .await
    .unwrap()
}

fn placed(entries: &[(&str, Option<&str>)]) -> BTreeMap<String, Option<String>> {
    entries
        .iter()
        .map(|(key, sprint)| (key.to_string(), sprint.map(str::to_string)))
        .collect()
}

fn owned(entries: &[(&str, &str)]) -> Vec<(String, String)> {
    entries
        .iter()
        .map(|(name, status)| (name.to_string(), status.to_string()))
        .collect()
}

#[tokio::test]
async fn importing_creates_every_sprint_and_places_issues_as_jira_does() {
    let pool = test_pool().await;
    let owner = fixture(&pool, "Owner").await;
    let app = test_router(pool.clone());

    // The sprints arrive in no particular order.
    let (project, result) = import(
        &app,
        &owner,
        None,
        json!([future(), closed(), active()]),
        json!([
            issue("KEY-1", "Done", json!(["11"])),
            issue("KEY-2", "Todo", json!(["11"])),
            issue("KEY-3", "In Progress", json!(["11", "12"])),
            issue("KEY-4", "Todo", json!(["13"])),
            issue("KEY-5", "Todo", json!([])),
        ]),
    )
    .await;

    assert_eq!(result["sprint_count"], 3);
    assert_eq!(result["sprints_skipped"], Value::Null);
    assert_eq!(
        sprint_statuses(&pool, project).await,
        owned(&[
            ("Sprint 11", "completed"),
            ("Sprint 12", "active"),
            ("Sprint 13", "planned"),
        ])
    );
    assert_eq!(
        placement(&pool, project).await,
        placed(&[
            ("KEY-1", Some("Sprint 11")),
            ("KEY-2", None),
            ("KEY-3", Some("Sprint 12")),
            ("KEY-4", Some("Sprint 13")),
            ("KEY-5", None),
        ])
    );
    assert_eq!(
        board_filters(&pool, project).await,
        json!({"sprint": "active"})
    );
    let listed = json_request(
        &app,
        &owner.token,
        Method::GET,
        &format!("/api/v1/projects/{project}/sprints"),
        Value::Null,
        StatusCode::OK,
    )
    .await;
    assert_eq!(listed[2]["start_date"], "2026-01-05T09:00:00Z");
    assert_eq!(listed[2]["end_date"], "2026-01-19T09:00:00Z");
    cleanup(&pool, &[owner]).await;
}

#[tokio::test]
async fn importing_again_repairs_a_project_without_sprints_and_then_updates_them() {
    let pool = test_pool().await;
    let owner = fixture(&pool, "Owner").await;
    let app = test_router(pool.clone());
    let bare = |key: &str, status: &str| {
        json!({"external_id": key, "title": key, "status": status,
               "issue_type": "task", "priority": "medium"})
    };

    let (project, _) = import(
        &app,
        &owner,
        None,
        Value::Null,
        json!([bare("KEY-1", "Done"), bare("KEY-2", "Todo")]),
    )
    .await;
    assert!(sprint_statuses(&pool, project).await.is_empty());
    assert_eq!(board_filters(&pool, project).await, json!({}));

    let issues = json!([
        issue("KEY-1", "Done", json!(["11"])),
        issue("KEY-2", "Todo", json!(["12"])),
    ]);
    import(
        &app,
        &owner,
        Some(project),
        json!([closed(), active()]),
        issues,
    )
    .await;
    assert_eq!(
        placement(&pool, project).await,
        placed(&[("KEY-1", Some("Sprint 11")), ("KEY-2", Some("Sprint 12"))])
    );
    assert_eq!(
        board_filters(&pool, project).await,
        json!({"sprint": "active"})
    );

    // Someone clears the board filter, and in Jira sprint 12 closes with KEY-2 finished.
    // KEY-3 is new here but was finished in a sprint that is already completed.
    sqlx::query("UPDATE project_boards SET filter_params = '{}' WHERE project_id = $1")
        .bind(project)
        .execute(&pool)
        .await
        .unwrap();
    let mut ended = sprint(
        "12",
        "completed",
        "2026-01-21T09:00:00Z",
        "2026-02-05T09:00:00Z",
    );
    ended["name"] = json!("Sprint 12 (extended)");
    ended["goal"] = json!("Ship search");
    let mut next = future();
    next["status"] = json!("active");
    import(
        &app,
        &owner,
        Some(project),
        json!([closed(), ended, next]),
        json!([
            issue("KEY-1", "Todo", json!(["11", "13"])),
            issue("KEY-2", "Done", json!(["12"])),
            issue("KEY-3", "Done", json!(["11"])),
        ]),
    )
    .await;
    assert_eq!(
        sprint_statuses(&pool, project).await,
        owned(&[
            ("Sprint 11", "completed"),
            ("Sprint 12 (extended)", "completed"),
            ("Sprint 13", "active"),
        ])
    );
    let details: (String, DateTime<Utc>, DateTime<Utc>) = sqlx::query_as(
        "SELECT goal, start_date, end_date FROM sprints WHERE project_id = $1 AND external_id = '12'",
    )
    .bind(project)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(
        details,
        (
            "Ship search".to_string(),
            "2026-01-21T09:00:00Z".parse().unwrap(),
            "2026-02-05T09:00:00Z".parse().unwrap()
        )
    );
    assert_eq!(
        placement(&pool, project).await,
        placed(&[
            ("KEY-1", Some("Sprint 13")),
            ("KEY-2", Some("Sprint 12 (extended)")),
            ("KEY-3", Some("Sprint 11")),
        ])
    );
    assert_eq!(board_filters(&pool, project).await, json!({}));
    cleanup(&pool, &[owner]).await;
}

#[tokio::test]
async fn importing_keeps_board_filters_and_sprints_made_in_kanbrix() {
    let pool = test_pool().await;
    let owner = fixture(&pool, "Owner").await;
    let app = test_router(pool.clone());
    let (project, _) = import(
        &app,
        &owner,
        None,
        Value::Null,
        json!([
            issue("KEY-1", "Todo", Value::Null),
            issue("KEY-2", "Todo", Value::Null)
        ]),
    )
    .await;
    let local: Uuid = sqlx::query_scalar(
        "INSERT INTO sprints (project_id, name) VALUES ($1, 'Local sprint') RETURNING id",
    )
    .bind(project)
    .fetch_one(&pool)
    .await
    .unwrap();
    sqlx::query("UPDATE issues SET sprint_id = $2 WHERE project_id = $1")
        .bind(project)
        .bind(local)
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query(
        "UPDATE project_boards SET filter_params = '{\"type\":\"bug\"}' WHERE project_id = $1",
    )
    .bind(project)
    .execute(&pool)
    .await
    .unwrap();

    import(
        &app,
        &owner,
        Some(project),
        json!([active()]),
        json!([
            issue("KEY-1", "Todo", json!([])),
            issue("KEY-2", "Todo", json!(["12"])),
        ]),
    )
    .await;
    assert_eq!(
        placement(&pool, project).await,
        placed(&[
            ("KEY-1", Some("Local sprint")),
            ("KEY-2", Some("Sprint 12"))
        ])
    );
    assert_eq!(board_filters(&pool, project).await, json!({"type": "bug"}));
    cleanup(&pool, &[owner]).await;
}

#[tokio::test]
async fn an_issue_taken_out_of_its_jira_sprint_returns_to_the_backlog() {
    let pool = test_pool().await;
    let owner = fixture(&pool, "Owner").await;
    let app = test_router(pool.clone());
    let both = json!([
        issue("KEY-1", "Todo", json!(["12"])),
        issue("KEY-2", "Todo", json!(["12"])),
    ]);
    let (project, _) = import(&app, &owner, None, json!([active()]), both).await;
    // KEY-2 says nothing about sprints, so it stays where it is.
    import(
        &app,
        &owner,
        Some(project),
        json!([active()]),
        json!([
            issue("KEY-1", "Todo", json!([])),
            issue("KEY-2", "Todo", Value::Null),
        ]),
    )
    .await;
    assert_eq!(
        placement(&pool, project).await,
        placed(&[("KEY-1", None), ("KEY-2", Some("Sprint 12"))])
    );
    // The last issue leaves too, so Jira returns no sprint at all.
    let none = json!([issue("KEY-2", "Todo", json!([]))]);
    import(&app, &owner, Some(project), json!([]), none).await;
    assert_eq!(
        placement(&pool, project).await,
        placed(&[("KEY-1", None), ("KEY-2", None)])
    );
    cleanup(&pool, &[owner]).await;
}

#[tokio::test]
async fn a_project_with_sprints_turned_off_gets_none() {
    let pool = test_pool().await;
    let owner = fixture(&pool, "Owner").await;
    let app = test_router(pool.clone());
    let issues = || json!([issue("KEY-1", "Todo", json!(["12"]))]);
    let (project, _) = import(&app, &owner, None, Value::Null, issues()).await;
    sqlx::query("UPDATE projects SET sprint_enabled = false WHERE id = $1")
        .bind(project)
        .execute(&pool)
        .await
        .unwrap();
    let (_, result) = import(&app, &owner, Some(project), json!([active()]), issues()).await;
    assert_eq!(result["sprint_count"], 0);
    assert_eq!(result["sprints_skipped"], "disabled");
    assert!(sprint_statuses(&pool, project).await.is_empty());
    assert_eq!(board_filters(&pool, project).await, json!({}));
    cleanup(&pool, &[owner]).await;
}

#[tokio::test]
async fn issues_can_be_listed_for_the_running_sprints_only() {
    let pool = test_pool().await;
    let owner = fixture(&pool, "Owner").await;
    let app = test_router(pool.clone());
    let parallel = sprint(
        "14",
        "active",
        "2026-01-21T09:00:00Z",
        "2026-02-04T09:00:00Z",
    );
    let (project, _) = import(
        &app,
        &owner,
        None,
        json!([closed(), active(), parallel, future()]),
        json!([
            issue("KEY-1", "Done", json!(["11"])),
            issue("KEY-2", "Todo", json!(["12"])),
            issue("KEY-3", "Todo", json!(["13"])),
            issue("KEY-4", "Todo", json!([])),
            issue("KEY-5", "Todo", json!(["14"])),
        ]),
    )
    .await;
    let keys = |query: &'static str| {
        let (app, token) = (app.clone(), owner.token.clone());
        async move {
            let listed = json_request(
                &app,
                &token,
                Method::GET,
                &format!("/api/v1/projects/{project}/issues{query}"),
                Value::Null,
                StatusCode::OK,
            )
            .await;
            let keys = listed.as_array().unwrap().iter();
            keys.map(|issue| issue["identifier"].as_str().unwrap().to_owned())
                .collect::<Vec<_>>()
        }
    };
    assert_eq!(keys("?active_sprint=true").await, ["KEY-2", "KEY-5"]);
    assert_eq!(keys("?active_sprint=false").await.len(), 5);
    assert_eq!(
        keys("?exclude_completed_sprints=true").await,
        ["KEY-2", "KEY-3", "KEY-4", "KEY-5"]
    );
    assert_eq!(keys("").await.len(), 5);
    cleanup(&pool, &[owner]).await;
}

#[tokio::test]
async fn the_velocity_report_shows_the_latest_sprints_oldest_first() {
    let pool = test_pool().await;
    let owner = fixture(&pool, "Owner").await;
    let app = test_router(pool.clone());
    let sprints: Vec<Value> = (1..=22)
        .map(|day| {
            let start = format!("2026-01-{day:02}T09:00:00Z");
            sprint(&day.to_string(), "completed", &start, &start)
        })
        .collect();
    let (project, _) = import(
        &app,
        &owner,
        None,
        json!(sprints),
        json!([issue("KEY-1", "Done", json!(["22"]))]),
    )
    .await;
    let report = json_request(
        &app,
        &owner.token,
        Method::GET,
        &format!("/api/v1/projects/{project}/reports/velocity"),
        Value::Null,
        StatusCode::OK,
    )
    .await;
    let names: Vec<&str> = report
        .as_array()
        .unwrap()
        .iter()
        .map(|row| row["sprint_name"].as_str().unwrap())
        .collect();
    assert_eq!(names.len(), 20);
    assert_eq!((names[0], names[19]), ("Sprint 3", "Sprint 22"));
    cleanup(&pool, &[owner]).await;
}

#[tokio::test]
async fn an_admin_who_may_not_manage_sprints_imports_the_issues_only() {
    let pool = test_pool().await;
    let admin = fixture(&pool, "Admin").await;
    let app = test_router(pool.clone());
    let issues = || json!([issue("KEY-1", "Todo", json!(["12"]))]);
    let (project, _) = import(&app, &admin, None, json!([active()]), issues()).await;
    sqlx::query(
        "INSERT INTO configuration_revisions (workspace_id, revision, configuration)
         VALUES ($1, (SELECT COALESCE(MAX(revision), 0) + 1 FROM configuration_revisions WHERE workspace_id = $1), $2)",
    )
    .bind(admin.workspace_id)
    .bind(json!({"restrictions": {"Admin": ["manage_sprints"]}}))
    .execute(&pool)
    .await
    .unwrap();

    let ended = sprint(
        "12",
        "completed",
        "2026-01-20T09:00:00Z",
        "2026-02-03T09:00:00Z",
    );
    let (_, result) = import(
        &app,
        &admin,
        Some(project),
        json!([ended, future()]),
        json!([
            issue("KEY-1", "Todo", json!([])),
            issue("KEY-2", "Todo", json!(["13"])),
        ]),
    )
    .await;
    assert_eq!(result["imported_count"], 2);
    assert_eq!(result["sprint_count"], 0);
    assert_eq!(result["sprints_skipped"], "forbidden");
    assert_eq!(
        sprint_statuses(&pool, project).await,
        owned(&[("Sprint 12", "active")])
    );
    assert_eq!(
        placement(&pool, project).await,
        placed(&[("KEY-1", Some("Sprint 12")), ("KEY-2", None)])
    );
    cleanup(&pool, &[admin]).await;
}

#[tokio::test]
async fn a_sprint_that_closed_in_jira_sends_unfinished_kanbrix_issues_to_the_backlog() {
    let pool = test_pool().await;
    let owner = fixture(&pool, "Owner").await;
    let app = test_router(pool.clone());
    let (project, _) = import(
        &app,
        &owner,
        None,
        json!([active()]),
        json!([
            issue("KEY-1", "Done", json!(["12"])),
            issue("LOCAL-TODO", "Todo", json!([])),
            issue("LOCAL-DONE", "Done", json!([])),
        ]),
    )
    .await;
    // Issues made in Kanbrix, added to the imported sprint by hand.
    sqlx::query(
        "UPDATE issues SET external_id = NULL, external_source = NULL, title = external_id,
             sprint_id = (SELECT id FROM sprints WHERE project_id = $1)
         WHERE project_id = $1 AND external_id LIKE 'LOCAL-%'",
    )
    .bind(project)
    .execute(&pool)
    .await
    .unwrap();
    let local = || async {
        sqlx::query_as::<_, (String, Option<String>)>(
            "SELECT i.title, s.name FROM issues i LEFT JOIN sprints s ON s.id = i.sprint_id
             WHERE i.project_id = $1 AND i.external_id IS NULL ORDER BY i.title",
        )
        .bind(project)
        .fetch_all(&pool)
        .await
        .unwrap()
    };
    let ended = || {
        sprint(
            "12",
            "completed",
            "2026-01-20T09:00:00Z",
            "2026-02-03T09:00:00Z",
        )
    };
    let issues = || json!([issue("KEY-1", "Done", json!(["12"]))]);
    import(&app, &owner, Some(project), json!([ended()]), issues()).await;
    assert_eq!(
        local().await,
        [
            ("LOCAL-DONE".to_string(), Some("Sprint 12".to_string())),
            ("LOCAL-TODO".to_string(), None),
        ]
    );

    // An issue reopened after its sprint closed stays where it was.
    sqlx::query(
        "UPDATE issues SET status_id = (SELECT id FROM issue_statuses WHERE project_id = $1 AND name = 'Todo')
         WHERE project_id = $1 AND title = 'LOCAL-DONE'",
    )
    .bind(project)
    .execute(&pool)
    .await
    .unwrap();
    import(&app, &owner, Some(project), json!([ended()]), issues()).await;
    assert_eq!(local().await[0].1.as_deref(), Some("Sprint 12"));
    cleanup(&pool, &[owner]).await;
}

#[tokio::test]
async fn completing_a_sprint_waits_for_a_running_import() {
    let pool = test_pool().await;
    let owner = fixture(&pool, "Owner").await;
    let app = test_router(pool.clone());
    let issues = json!([issue("KEY-1", "Todo", json!(["12"]))]);
    let (project, _) = import(&app, &owner, None, json!([active()]), issues).await;
    let id: Uuid = sqlx::query_scalar("SELECT id FROM sprints WHERE project_id = $1")
        .bind(project)
        .fetch_one(&pool)
        .await
        .unwrap();

    // An import holds the project row, then its issues, then the sprints.
    let mut running = pool.begin().await.unwrap();
    sqlx::query("SELECT id FROM projects WHERE id = $1 FOR UPDATE")
        .bind(project)
        .execute(&mut *running)
        .await
        .unwrap();
    let complete = tokio::spawn({
        let (app, token) = (app.clone(), owner.token.clone());
        async move {
            let path = format!("/api/v1/sprints/{id}/complete");
            json_request(&app, &token, Method::POST, &path, json!({}), StatusCode::OK).await
        }
    });
    tokio::time::sleep(std::time::Duration::from_millis(500)).await;
    let status: String =
        sqlx::query_scalar("SELECT status FROM sprints WHERE id = $1 FOR UPDATE NOWAIT")
            .bind(id)
            .fetch_one(&mut *running)
            .await
            .expect("completing must not lock the sprint before the project");
    assert_eq!(status, "active");
    running.commit().await.unwrap();
    complete.await.unwrap();
    assert_eq!(
        sprint_statuses(&pool, project).await,
        owned(&[("Sprint 12", "completed")])
    );
    cleanup(&pool, &[owner]).await;
}

#[tokio::test]
async fn unfinished_work_moves_to_the_sprint_that_starts_first() {
    let pool = test_pool().await;
    let owner = fixture(&pool, "Owner").await;
    let app = test_router(pool.clone());
    let planned = |id: &str, start: &str| sprint(id, "planned", start, start);
    let (project, _) = import(
        &app,
        &owner,
        None,
        json!([
            active(),
            planned("13", "2026-02-04T09:00:00Z"),
            planned("14", "2026-02-18T09:00:00Z")
        ]),
        json!([issue("KEY-1", "Todo", json!(["12"]))]),
    )
    .await;
    // Sprint 14 is moved forward in Jira.
    import(
        &app,
        &owner,
        Some(project),
        json!([planned("14", "2026-02-03T09:00:00Z")]),
        json!([]),
    )
    .await;
    let id: Uuid =
        sqlx::query_scalar("SELECT id FROM sprints WHERE project_id = $1 AND external_id = '12'")
            .bind(project)
            .fetch_one(&pool)
            .await
            .unwrap();
    json_request(
        &app,
        &owner.token,
        Method::POST,
        &format!("/api/v1/sprints/{id}/complete"),
        json!({"move_incomplete_to": "next_sprint"}),
        StatusCode::OK,
    )
    .await;
    assert_eq!(
        placement(&pool, project).await,
        placed(&[("KEY-1", Some("Sprint 14"))])
    );
    cleanup(&pool, &[owner]).await;
}

#[tokio::test]
async fn sprints_that_cannot_be_stored_are_refused_before_anything_is_imported() {
    let pool = test_pool().await;
    let owner = fixture(&pool, "Owner").await;
    let app = test_router(pool.clone());
    let with = |key: &str, value: Value| {
        let mut sprint = active();
        sprint[key] = value;
        sprint
    };
    let cases = [
        (SOURCE, with("external_id", json!(" "))),
        (SOURCE, with("external_id", json!("1".repeat(129)))),
        (SOURCE, with("name", json!(""))),
        (SOURCE, with("name", json!("n".repeat(256)))),
        (SOURCE, with("goal", json!("a\0b"))),
        ("", active()),
    ];
    for (source, sprint) in cases {
        let source = (!source.is_empty()).then_some(source);
        json_request(
            &app,
            &owner.token,
            Method::POST,
            &format!("/api/v1/workspaces/{}/sync/import", owner.workspace_id),
            json!({"source_id": source, "project_name": "Refused", "project_key": "REF",
                   "sprints": [sprint], "issues": []}),
            StatusCode::BAD_REQUEST,
        )
        .await;
    }
    cleanup(&pool, &[owner]).await;
}

#[tokio::test]
async fn the_last_word_counts_when_an_import_repeats_itself() {
    let pool = test_pool().await;
    let owner = fixture(&pool, "Owner").await;
    let app = test_router(pool.clone());
    let ended = sprint(
        "12",
        "completed",
        "2026-01-20T09:00:00Z",
        "2026-02-03T09:00:00Z",
    );
    let (project, _) = import(
        &app,
        &owner,
        None,
        json!([active(), ended, future()]),
        json!([
            issue("KEY-1", "Done", json!(["12"])),
            issue("KEY-1", "Done", json!(["13"])),
        ]),
    )
    .await;
    assert_eq!(board_filters(&pool, project).await, json!({}));
    assert_eq!(
        placement(&pool, project).await,
        placed(&[("KEY-1", Some("Sprint 13"))])
    );
    cleanup(&pool, &[owner]).await;
}
