use super::support::{cleanup, fixture, json_request, test_pool, test_router};
use axum::http::{Method, StatusCode};
use serde_json::json;
use uuid::Uuid;

#[tokio::test]
async fn remote_imports_match_by_source_and_leave_ambiguous_legacy_issues_untouched() {
    let pool = test_pool().await;
    let owner = fixture(&pool, "Owner").await;
    let app = test_router(pool.clone());
    let route = format!("/api/v1/workspaces/{}/sync/import", owner.workspace_id);
    let import = |project, source, key, title| {
        json_request(
            &app,
            &owner.token,
            Method::POST,
            &route,
            json!({
                "target_project_id": project,
                "source_id": source,
                "project_name": "Imported issues",
                "project_key": "IMP",
                "issues": [{
                    "external_id": key, "title": title, "status": "Todo",
                    "issue_type": "task", "priority": "medium",
                }],
            }),
            StatusCode::OK,
        )
    };

    let first = import(None::<Uuid>, Some("github:1"), "#42", "First issue").await;
    let project = first["project_id"]
        .as_str()
        .unwrap()
        .parse::<Uuid>()
        .unwrap();
    let second = import(Some(project), Some("github:2"), "#42", "Second issue").await;
    let repeat = import(
        Some(project),
        Some("github:1"),
        "#42",
        "First issue revised",
    )
    .await;
    assert_eq!(first["outcomes"][0]["result"], "created");
    assert_eq!(second["outcomes"][0]["result"], "created");
    assert_ne!(
        first["outcomes"][0]["issue_id"],
        second["outcomes"][0]["issue_id"]
    );
    assert_eq!(repeat["outcomes"][0]["result"], "updated");
    assert_eq!(
        repeat["outcomes"][0]["issue_id"],
        first["outcomes"][0]["issue_id"]
    );

    let legacy = import(Some(project), None, "#43", "Legacy issue").await;
    let attempted = import(Some(project), Some("github:1"), "#43", "Unrelated issue").await;
    assert_eq!(legacy["outcomes"][0]["result"], "created");
    assert_eq!(attempted["outcomes"][0]["result"], "skipped");
    assert_eq!(attempted["unknown_source_count"], 1);
    let titles: Vec<String> =
        sqlx::query_scalar("SELECT title FROM issues WHERE project_id = $1 ORDER BY title")
            .bind(project)
            .fetch_all(&pool)
            .await
            .unwrap();
    assert_eq!(
        titles,
        ["First issue revised", "Legacy issue", "Second issue"]
    );
    cleanup(&pool, &[owner]).await;
}

#[tokio::test]
async fn imported_issues_keep_their_source_key_numbers() {
    let pool = test_pool().await;
    let owner = fixture(&pool, "Owner").await;
    let app = test_router(pool.clone());
    let route = format!("/api/v1/workspaces/{}/sync/import", owner.workspace_id);
    let issue = |key: &str| {
        json!({"external_id": key, "title": format!("Issue {key}"), "status": "Todo",
               "issue_type": "task", "priority": "medium"})
    };

    // Jira returns newest first with gaps in the keys; one row has a foreign key.
    let first = json_request(
        &app,
        &owner.token,
        Method::POST,
        &route,
        json!({
            "source_id": "jira:keys", "project_name": "Keyed import", "project_key": "KEYD",
            "issues": [issue("KEYD-7"), issue("OTHER-1"), issue("KEYD-3")],
        }),
        StatusCode::OK,
    )
    .await;
    let project = first["project_id"]
        .as_str()
        .unwrap()
        .parse::<Uuid>()
        .unwrap();
    let second = json_request(
        &app,
        &owner.token,
        Method::POST,
        &route,
        json!({
            "target_project_id": project, "source_id": "jira:keys",
            "project_name": "Keyed import", "project_key": "KEYD",
            "issues": [issue("KEYD-3"), issue("KEYD-5")],
        }),
        StatusCode::OK,
    )
    .await;
    assert_eq!(second["outcomes"][0]["result"], "updated");

    let numbers: Vec<(String, i32)> = sqlx::query_as(
        "SELECT external_id, issue_number FROM issues WHERE project_id = $1 ORDER BY issue_number",
    )
    .bind(project)
    .fetch_all(&pool)
    .await
    .unwrap();
    assert_eq!(
        numbers,
        vec![
            ("KEYD-3".to_string(), 3),
            ("KEYD-5".to_string(), 5),
            ("KEYD-7".to_string(), 7),
            ("OTHER-1".to_string(), 8),
        ]
    );
    let counter: i32 = sqlx::query_scalar("SELECT issue_counter FROM projects WHERE id = $1")
        .bind(project)
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(counter, 8);
    cleanup(&pool, &[owner]).await;
}

#[tokio::test]
async fn large_imports_are_accepted_beyond_the_default_body_limit() {
    let pool = test_pool().await;
    let owner = fixture(&pool, "Owner").await;
    let app = test_router(pool.clone());
    let route = format!("/api/v1/workspaces/{}/sync/import", owner.workspace_id);
    // About 3 MiB of rich-text descriptions: over axum's 2 MiB default, like a real
    // 500-issue Jira project.
    let description = format!("<p>{}</p>", "Lorem ipsum dolor sit amet. ".repeat(375));
    let issues: Vec<_> = (1..=300)
        .map(|n| {
            json!({"external_id": format!("BIG-{n}"), "title": format!("Issue {n}"),
                   "description": description, "status": "Todo",
                   "issue_type": "task", "priority": "medium"})
        })
        .collect();
    let body = json!({
        "source_id": "jira:big", "project_name": "Large import", "project_key": "BIG",
        "issues": issues,
    });
    assert!(body.to_string().len() > 2 * 1024 * 1024);

    let response = json_request(
        &app,
        &owner.token,
        Method::POST,
        &route,
        body,
        StatusCode::OK,
    )
    .await;
    assert_eq!(response["imported_count"], 300);
    cleanup(&pool, &[owner]).await;
}
