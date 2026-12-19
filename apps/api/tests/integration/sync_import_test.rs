use super::support::{
    cleanup, fixture, json_request, test_pool, test_router, wait_until_blocked_by,
};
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
async fn keep_source_ids_off_numbers_sequentially() {
    let pool = test_pool().await;
    let owner = fixture(&pool, "Owner").await;
    let app = test_router(pool.clone());
    let route = format!("/api/v1/workspaces/{}/sync/import", owner.workspace_id);
    let issue = |key: &str| {
        json!({"external_id": key, "title": format!("Issue {key}"), "status": "Todo",
               "issue_type": "task", "priority": "medium"})
    };
    let response = json_request(
        &app,
        &owner.token,
        Method::POST,
        &route,
        json!({
            "source_id": "jira:keys", "project_name": "Sequential import", "project_key": "KEYS",
            "keep_source_ids": false,
            "issues": [issue("KEYS-7"), issue("KEYS-3")],
        }),
        StatusCode::OK,
    )
    .await;
    let project = response["project_id"]
        .as_str()
        .unwrap()
        .parse::<Uuid>()
        .unwrap();
    assert_eq!(response["renumbered"], json!([]));

    let numbers: Vec<(String, i32)> = sqlx::query_as(
        "SELECT external_id, issue_number FROM issues WHERE project_id = $1 ORDER BY issue_number",
    )
    .bind(project)
    .fetch_all(&pool)
    .await
    .unwrap();
    assert_eq!(
        numbers,
        vec![("KEYS-7".to_string(), 1), ("KEYS-3".to_string(), 2)]
    );
    cleanup(&pool, &[owner]).await;
}

#[tokio::test]
async fn keep_source_ids_renumbers_previous_import_and_moves_manual_issue() {
    let pool = test_pool().await;
    let owner = fixture(&pool, "Owner").await;
    let app = test_router(pool.clone());
    let route = format!("/api/v1/workspaces/{}/sync/import", owner.workspace_id);
    let issue = json!({"external_id": "KEYS-2", "title": "Imported", "status": "Todo",
                       "issue_type": "task", "priority": "medium"});
    let first = json_request(
        &app,
        &owner.token,
        Method::POST,
        &route,
        json!({
            "source_id": "jira:keys", "project_name": "Renumbered import", "project_key": "KEYS",
            "keep_source_ids": false, "issues": [issue.clone()],
        }),
        StatusCode::OK,
    )
    .await;
    let project = first["project_id"]
        .as_str()
        .unwrap()
        .parse::<Uuid>()
        .unwrap();
    let imported_id: Uuid = first["outcomes"][0]["issue_id"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap();

    let manual_id = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO issues (id, project_id, issue_number, title, status_id, reporter_id)
         SELECT $1, project_id, 2, 'Manual issue', status_id, reporter_id FROM issues WHERE id = $2",
    )
    .bind(manual_id)
    .bind(imported_id)
    .execute(&pool)
    .await
    .unwrap();

    let second = json_request(
        &app,
        &owner.token,
        Method::POST,
        &route,
        json!({
            "target_project_id": project, "source_id": "jira:keys",
            "project_name": "Renumbered import", "project_key": "KEYS",
            "keep_source_ids": true, "issues": [issue],
        }),
        StatusCode::OK,
    )
    .await;
    assert_eq!(second["outcomes"][0]["result"], "updated");
    assert_eq!(
        second["renumbered"],
        json!([
            {"issue_id": imported_id, "from": 1, "to": 2, "reason": "jira_id"},
            {"issue_id": manual_id, "from": 2, "to": 3, "reason": "moved_for_jira_id"},
        ])
    );

    let numbers: Vec<(Uuid, i32)> =
        sqlx::query_as("SELECT id, issue_number FROM issues WHERE project_id = $1")
            .bind(project)
            .fetch_all(&pool)
            .await
            .unwrap();
    let number_of = |id: Uuid| numbers.iter().find(|(i, _)| *i == id).unwrap().1;
    assert_eq!(number_of(imported_id), 2);
    assert_eq!(number_of(manual_id), 3);
    let counter: i32 = sqlx::query_scalar("SELECT issue_counter FROM projects WHERE id = $1")
        .bind(project)
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(counter, 3);
    cleanup(&pool, &[owner]).await;
}

#[tokio::test]
async fn new_jira_issue_takes_a_manual_issues_number_without_gaps() {
    let pool = test_pool().await;
    let owner = fixture(&pool, "Owner").await;
    let app = test_router(pool.clone());
    let route = format!("/api/v1/workspaces/{}/sync/import", owner.workspace_id);
    let issue = |key: &str| {
        json!({"external_id": key, "title": format!("Issue {key}"), "status": "Todo",
               "issue_type": "task", "priority": "medium"})
    };
    let first = json_request(
        &app,
        &owner.token,
        Method::POST,
        &route,
        json!({
            "source_id": "jira:keys", "project_name": "Gapless import", "project_key": "KEYS",
            "issues": [issue("KEYS-1")],
        }),
        StatusCode::OK,
    )
    .await;
    let project = first["project_id"]
        .as_str()
        .unwrap()
        .parse::<Uuid>()
        .unwrap();
    let imported_id: Uuid = first["outcomes"][0]["issue_id"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap();
    let manual_id = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO issues (id, project_id, issue_number, title, status_id, reporter_id)
         SELECT $1, project_id, 2, 'Manual issue', status_id, reporter_id FROM issues WHERE id = $2",
    )
    .bind(manual_id)
    .bind(imported_id)
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query("UPDATE projects SET issue_counter = 2 WHERE id = $1")
        .bind(project)
        .execute(&pool)
        .await
        .unwrap();

    let second = json_request(
        &app,
        &owner.token,
        Method::POST,
        &route,
        json!({
            "target_project_id": project, "source_id": "jira:keys",
            "project_name": "Gapless import", "project_key": "KEYS",
            "issues": [issue("KEYS-2")],
        }),
        StatusCode::OK,
    )
    .await;
    assert_eq!(second["outcomes"][0]["result"], "created");
    assert_eq!(
        second["renumbered"],
        json!([{"issue_id": manual_id, "from": 2, "to": 3, "reason": "moved_for_jira_id"}])
    );
    let numbers: Vec<(String, i32)> = sqlx::query_as(
        "SELECT title, issue_number FROM issues WHERE project_id = $1 ORDER BY issue_number",
    )
    .bind(project)
    .fetch_all(&pool)
    .await
    .unwrap();
    assert_eq!(
        numbers,
        vec![
            ("Issue KEYS-1".to_string(), 1),
            ("Issue KEYS-2".to_string(), 2),
            ("Manual issue".to_string(), 3),
        ]
    );
    let counter: i32 = sqlx::query_scalar("SELECT issue_counter FROM projects WHERE id = $1")
        .bind(project)
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(counter, 3);
    cleanup(&pool, &[owner]).await;
}

#[tokio::test]
async fn non_jira_imports_never_renumber_existing_issues() {
    let pool = test_pool().await;
    let owner = fixture(&pool, "Owner").await;
    let app = test_router(pool.clone());
    let route = format!("/api/v1/workspaces/{}/sync/import", owner.workspace_id);
    let issue = json!({"external_id": "KEYS-2", "title": "Imported", "status": "Todo",
                       "issue_type": "task", "priority": "medium"});
    let first = json_request(
        &app,
        &owner.token,
        Method::POST,
        &route,
        json!({
            "source_id": "linear:team", "project_name": "Linear import", "project_key": "KEYS",
            "keep_source_ids": false, "issues": [issue.clone()],
        }),
        StatusCode::OK,
    )
    .await;
    let project = first["project_id"]
        .as_str()
        .unwrap()
        .parse::<Uuid>()
        .unwrap();
    let imported_id: Uuid = first["outcomes"][0]["issue_id"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap();
    let manual_id = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO issues (id, project_id, issue_number, title, status_id, reporter_id)
         SELECT $1, project_id, 2, 'Manual issue', status_id, reporter_id FROM issues WHERE id = $2",
    )
    .bind(manual_id)
    .bind(imported_id)
    .execute(&pool)
    .await
    .unwrap();

    let second = json_request(
        &app,
        &owner.token,
        Method::POST,
        &route,
        json!({
            "target_project_id": project, "source_id": "linear:team",
            "project_name": "Linear import", "project_key": "KEYS",
            "keep_source_ids": true, "issues": [issue],
        }),
        StatusCode::OK,
    )
    .await;
    assert_eq!(second["outcomes"][0]["result"], "updated");
    assert_eq!(second["renumbered"], json!([]));
    let numbers: Vec<(Uuid, i32)> =
        sqlx::query_as("SELECT id, issue_number FROM issues WHERE project_id = $1")
            .bind(project)
            .fetch_all(&pool)
            .await
            .unwrap();
    let number_of = |id: Uuid| numbers.iter().find(|(i, _)| *i == id).unwrap().1;
    assert_eq!(number_of(imported_id), 1);
    assert_eq!(number_of(manual_id), 2);
    cleanup(&pool, &[owner]).await;
}

#[tokio::test]
async fn jira_import_takes_a_number_held_by_another_sources_issue() {
    let pool = test_pool().await;
    let owner = fixture(&pool, "Owner").await;
    let app = test_router(pool.clone());
    let route = format!("/api/v1/workspaces/{}/sync/import", owner.workspace_id);
    let issue = json!({"external_id": "KEYS-2", "title": "Imported", "status": "Todo",
                       "issue_type": "task", "priority": "medium"});
    // A Linear import keeps its own key numbers, so its issue sits on number 2.
    let first = json_request(
        &app,
        &owner.token,
        Method::POST,
        &route,
        json!({
            "source_id": "linear:team", "project_name": "Mixed sources", "project_key": "KEYS",
            "keep_source_ids": true, "issues": [issue.clone()],
        }),
        StatusCode::OK,
    )
    .await;
    let project = first["project_id"]
        .as_str()
        .unwrap()
        .parse::<Uuid>()
        .unwrap();
    let linear_id: Uuid = first["outcomes"][0]["issue_id"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap();

    let second = json_request(
        &app,
        &owner.token,
        Method::POST,
        &route,
        json!({
            "target_project_id": project, "source_id": "jira:keys",
            "project_name": "Mixed sources", "project_key": "KEYS",
            "keep_source_ids": true, "issues": [issue],
        }),
        StatusCode::OK,
    )
    .await;
    assert_eq!(second["outcomes"][0]["result"], "created");
    let jira_id: Uuid = second["outcomes"][0]["issue_id"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap();
    assert_eq!(
        second["renumbered"],
        json!([{"issue_id": linear_id, "from": 2, "to": 3, "reason": "moved_for_jira_id"}])
    );
    let numbers: Vec<(Uuid, i32)> =
        sqlx::query_as("SELECT id, issue_number FROM issues WHERE project_id = $1")
            .bind(project)
            .fetch_all(&pool)
            .await
            .unwrap();
    let number_of = |id: Uuid| numbers.iter().find(|(i, _)| *i == id).unwrap().1;
    assert_eq!(number_of(jira_id), 2);
    assert_eq!(number_of(linear_id), 3);
    cleanup(&pool, &[owner]).await;
}

#[tokio::test]
async fn jira_import_does_not_renumber_an_issue_of_unknown_source() {
    let pool = test_pool().await;
    let owner = fixture(&pool, "Owner").await;
    let app = test_router(pool.clone());
    let route = format!("/api/v1/workspaces/{}/sync/import", owner.workspace_id);
    let issue = |key: &str| {
        json!({"external_id": key, "title": format!("Issue {key}"), "status": "Todo",
               "issue_type": "task", "priority": "medium"})
    };
    let first = json_request(
        &app,
        &owner.token,
        Method::POST,
        &route,
        json!({
            "source_id": "jira:keys", "project_name": "Legacy source", "project_key": "KEYS",
            "keep_source_ids": false, "issues": [issue("KEYS-9")],
        }),
        StatusCode::OK,
    )
    .await;
    let project = first["project_id"]
        .as_str()
        .unwrap()
        .parse::<Uuid>()
        .unwrap();
    let legacy_id: Uuid = first["outcomes"][0]["issue_id"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap();
    // A legacy issue: it has an external ID but no recorded source.
    sqlx::query("UPDATE issues SET external_id = 'KEYS-2', external_source = NULL WHERE id = $1")
        .bind(legacy_id)
        .execute(&pool)
        .await
        .unwrap();

    let second = json_request(
        &app,
        &owner.token,
        Method::POST,
        &route,
        json!({
            "target_project_id": project, "source_id": "jira:keys",
            "project_name": "Legacy source", "project_key": "KEYS",
            "keep_source_ids": true, "issues": [issue("KEYS-2")],
        }),
        StatusCode::OK,
    )
    .await;
    assert_eq!(second["outcomes"][0]["result"], "skipped");
    assert_eq!(second["unknown_source_count"], 1);
    assert_eq!(second["renumbered"], json!([]));
    let number: i32 = sqlx::query_scalar("SELECT issue_number FROM issues WHERE id = $1")
        .bind(legacy_id)
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(number, 1);
    cleanup(&pool, &[owner]).await;
}

async fn add_member(pool: &sqlx::PgPool, workspace_id: Uuid, name: &str, email: &str) -> Uuid {
    let id = Uuid::new_v4();
    sqlx::query("INSERT INTO users(id,name,email,password_hash) VALUES($1,$2,$3,'test-hash')")
        .bind(id)
        .bind(name)
        .bind(email)
        .execute(pool)
        .await
        .unwrap();
    sqlx::query("INSERT INTO workspace_members(workspace_id,user_id,role) VALUES($1,$2,'member')")
        .bind(workspace_id)
        .bind(id)
        .execute(pool)
        .await
        .unwrap();
    id
}

async fn drop_users(pool: &sqlx::PgPool, ids: &[Uuid]) {
    for id in ids {
        sqlx::query("DELETE FROM users WHERE id = $1")
            .bind(*id)
            .execute(pool)
            .await
            .unwrap();
    }
}

fn person(name: &str, email: Option<&str>) -> serde_json::Value {
    json!({"account_id": format!("acc-{name}"), "display_name": name, "email": email})
}

/// `None` omits the field (unknown); `Some(Value::Null)` sends an explicit
/// null (unassigned in Jira).
fn jira_issue(
    key: &str,
    reporter: Option<serde_json::Value>,
    assignee: Option<serde_json::Value>,
) -> serde_json::Value {
    let mut item = json!({
        "external_id": key, "title": format!("Issue {key}"), "status": "Todo",
        "issue_type": "task", "priority": "medium", "description": "<p>Body</p>",
    });
    if let Some(reporter) = reporter {
        item["reporter"] = reporter;
    }
    if let Some(assignee) = assignee {
        item["assignee"] = assignee;
    }
    item
}

fn unassigned() -> Option<serde_json::Value> {
    Some(serde_json::Value::Null)
}

async fn import(
    app: &axum::Router,
    token: &str,
    workspace_id: Uuid,
    project: Option<Uuid>,
    issues: Vec<serde_json::Value>,
) -> serde_json::Value {
    json_request(
        app,
        token,
        Method::POST,
        &format!("/api/v1/workspaces/{workspace_id}/sync/import"),
        json!({
            "target_project_id": project, "source_id": "jira:people",
            "project_name": "People import", "project_key": "PPL", "issues": issues,
        }),
        StatusCode::OK,
    )
    .await
}

async fn people_of(
    pool: &sqlx::PgPool,
    project: Uuid,
    key: &str,
) -> (Uuid, Option<Uuid>, Option<String>) {
    sqlx::query_as(
        "SELECT reporter_id, assignee_id, description FROM issues
         WHERE project_id = $1 AND external_id = $2",
    )
    .bind(project)
    .bind(key)
    .fetch_one(pool)
    .await
    .unwrap()
}

fn project_of(response: &serde_json::Value) -> Uuid {
    response["project_id"].as_str().unwrap().parse().unwrap()
}

#[tokio::test]
async fn reporter_and_assignee_map_to_members_by_email() {
    let pool = test_pool().await;
    let owner = fixture(&pool, "Owner").await;
    let app = test_router(pool.clone());
    let tag = Uuid::new_v4();
    let jane_email = format!("jane-{tag}@example.test");
    let john_email = format!("john-{tag}@example.test");
    let jane = add_member(&pool, owner.workspace_id, "Jane Doe", &jane_email).await;
    let john = add_member(&pool, owner.workspace_id, "John Roe", &john_email).await;

    let response = import(
        &app,
        &owner.token,
        owner.workspace_id,
        None,
        vec![jira_issue(
            "PPL-1",
            Some(person("Someone", Some(&jane_email.to_uppercase()))),
            Some(person("Other", Some(&john_email))),
        )],
    )
    .await;
    let (reporter, assignee, description) = people_of(&pool, project_of(&response), "PPL-1").await;
    assert_eq!(reporter, jane);
    assert_eq!(assignee, Some(john));
    assert_eq!(description.as_deref(), Some("<p>Body</p>"));

    cleanup(&pool, &[owner]).await;
    drop_users(&pool, &[jane, john]).await;
}

#[tokio::test]
async fn unknown_reporter_falls_back_to_importer_with_originally_line() {
    let pool = test_pool().await;
    let owner = fixture(&pool, "Owner").await;
    let app = test_router(pool.clone());

    let response = import(
        &app,
        &owner.token,
        owner.workspace_id,
        None,
        vec![
            jira_issue(
                "PPL-1",
                Some(person("Jane Doe", Some("nobody@example.test"))),
                Some(person("John Roe", Some("nobody2@example.test"))),
            ),
            jira_issue("PPL-2", Some(person("<b>Eve</b>", None)), None),
        ],
    )
    .await;
    let project = project_of(&response);
    let (reporter, assignee, description) = people_of(&pool, project, "PPL-1").await;
    assert_eq!(reporter, owner.user_id);
    assert_eq!(assignee, None);
    assert_eq!(
        description.as_deref(),
        Some("<p><em>Originally reported by Jane Doe in Jira</em></p><p>Body</p>")
    );
    let (_, _, escaped) = people_of(&pool, project, "PPL-2").await;
    assert_eq!(
        escaped.as_deref(),
        Some("<p><em>Originally reported by &lt;b&gt;Eve&lt;/b&gt; in Jira</em></p><p>Body</p>")
    );

    cleanup(&pool, &[owner]).await;
}

#[tokio::test]
async fn ambiguous_display_name_does_not_match() {
    let pool = test_pool().await;
    let owner = fixture(&pool, "Owner").await;
    let app = test_router(pool.clone());
    let tag = Uuid::new_v4();
    let first = add_member(
        &pool,
        owner.workspace_id,
        "Jane Doe",
        &format!("jane1-{tag}@example.test"),
    )
    .await;
    let second = add_member(
        &pool,
        owner.workspace_id,
        "Jane Doe",
        &format!("jane2-{tag}@example.test"),
    )
    .await;

    let response = import(
        &app,
        &owner.token,
        owner.workspace_id,
        None,
        vec![jira_issue(
            "PPL-1",
            Some(person("Jane Doe", None)),
            Some(person("Jane Doe", None)),
        )],
    )
    .await;
    let (reporter, assignee, description) = people_of(&pool, project_of(&response), "PPL-1").await;
    assert_eq!(reporter, owner.user_id);
    assert_eq!(assignee, None);
    assert!(description
        .unwrap()
        .starts_with("<p><em>Originally reported by Jane Doe in Jira</em></p>"));

    cleanup(&pool, &[owner]).await;
    drop_users(&pool, &[first, second]).await;
}

#[tokio::test]
async fn reimport_after_account_exists_fixes_reporter_and_drops_line() {
    let pool = test_pool().await;
    let owner = fixture(&pool, "Owner").await;
    let app = test_router(pool.clone());
    let jane_email = format!("jane-{}@example.test", Uuid::new_v4());
    let item = || {
        jira_issue(
            "PPL-1",
            Some(person("Jane Doe", Some(&jane_email))),
            Some(person("Jane Doe", Some(&jane_email))),
        )
    };

    let first = import(&app, &owner.token, owner.workspace_id, None, vec![item()]).await;
    let project = project_of(&first);
    let (reporter, assignee, description) = people_of(&pool, project, "PPL-1").await;
    assert_eq!(reporter, owner.user_id);
    assert_eq!(assignee, None);
    assert!(description
        .unwrap()
        .contains("Originally reported by Jane Doe"));

    let jane = add_member(&pool, owner.workspace_id, "Jane Doe", &jane_email).await;
    let again = import(
        &app,
        &owner.token,
        owner.workspace_id,
        Some(project),
        vec![item()],
    )
    .await;
    assert_eq!(again["outcomes"][0]["result"], "updated");
    let (reporter, assignee, description) = people_of(&pool, project, "PPL-1").await;
    assert_eq!(reporter, jane);
    assert_eq!(assignee, Some(jane));
    assert_eq!(description.as_deref(), Some("<p>Body</p>"));

    cleanup(&pool, &[owner]).await;
    drop_users(&pool, &[jane]).await;
}

#[tokio::test]
async fn items_without_people_keep_their_reporter_and_assignee() {
    let pool = test_pool().await;
    let owner = fixture(&pool, "Owner").await;
    let app = test_router(pool.clone());
    let jane_email = format!("jane-{}@example.test", Uuid::new_v4());
    let jane = add_member(&pool, owner.workspace_id, "Jane Doe", &jane_email).await;
    let person_item = || {
        jira_issue(
            "PPL-1",
            Some(person("Jane Doe", Some(&jane_email))),
            Some(person("Jane Doe", Some(&jane_email))),
        )
    };

    let first = import(
        &app,
        &owner.token,
        owner.workspace_id,
        None,
        vec![person_item()],
    )
    .await;
    let project = project_of(&first);
    // A provider that has no people (for example GitHub) re-sends the issue.
    import(
        &app,
        &owner.token,
        owner.workspace_id,
        Some(project),
        vec![jira_issue("PPL-1", None, None)],
    )
    .await;
    let (reporter, assignee, _) = people_of(&pool, project, "PPL-1").await;
    assert_eq!(reporter, jane);
    assert_eq!(assignee, Some(jane));

    // A Jira issue whose assignee was removed clears the assignee.
    import(
        &app,
        &owner.token,
        owner.workspace_id,
        Some(project),
        vec![jira_issue(
            "PPL-1",
            Some(person("Jane Doe", Some(&jane_email))),
            unassigned(),
        )],
    )
    .await;
    let (reporter, assignee, _) = people_of(&pool, project, "PPL-1").await;
    assert_eq!(reporter, jane);
    assert_eq!(assignee, None);

    cleanup(&pool, &[owner]).await;
    drop_users(&pool, &[jane]).await;
}

async fn assignee_rows(pool: &sqlx::PgPool, project: Uuid, key: &str) -> Vec<Uuid> {
    sqlx::query_scalar(
        "SELECT a.user_id FROM issue_assignees a JOIN issues i ON i.id = a.issue_id
         WHERE i.project_id = $1 AND i.external_id = $2 ORDER BY a.position",
    )
    .bind(project)
    .bind(key)
    .fetch_all(pool)
    .await
    .unwrap()
}

#[tokio::test]
async fn reimport_replaces_issue_assignees_with_the_jira_assignee() {
    let pool = test_pool().await;
    let owner = fixture(&pool, "Owner").await;
    let app = test_router(pool.clone());
    let tag = Uuid::new_v4();
    let jane_email = format!("jane-{tag}@example.test");
    let jane = add_member(&pool, owner.workspace_id, "Jane Doe", &jane_email).await;
    let john = add_member(
        &pool,
        owner.workspace_id,
        "John Roe",
        &format!("john-{tag}@example.test"),
    )
    .await;

    let first = import(
        &app,
        &owner.token,
        owner.workspace_id,
        None,
        vec![jira_issue(
            "PPL-1",
            Some(person("Jane Doe", Some(&jane_email))),
            None,
        )],
    )
    .await;
    let project = project_of(&first);
    assert!(assignee_rows(&pool, project, "PPL-1").await.is_empty());

    // Someone assigns the issue in the UI: both representations are written.
    sqlx::query(
        "INSERT INTO issue_assignees (issue_id, user_id, position)
         SELECT id, $2, 0 FROM issues WHERE project_id = $1 AND external_id = 'PPL-1'",
    )
    .bind(project)
    .bind(john)
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query(
        "UPDATE issues SET assignee_id = $2 WHERE project_id = $1 AND external_id = 'PPL-1'",
    )
    .bind(project)
    .bind(john)
    .execute(&pool)
    .await
    .unwrap();

    // A re-import without people leaves the UI assignment alone.
    import(
        &app,
        &owner.token,
        owner.workspace_id,
        Some(project),
        vec![jira_issue("PPL-1", None, None)],
    )
    .await;
    assert_eq!(assignee_rows(&pool, project, "PPL-1").await, vec![john]);

    // Jira says Jane: the stale UI assignee is replaced in both places.
    import(
        &app,
        &owner.token,
        owner.workspace_id,
        Some(project),
        vec![jira_issue(
            "PPL-1",
            Some(person("Jane Doe", Some(&jane_email))),
            Some(person("Jane Doe", Some(&jane_email))),
        )],
    )
    .await;
    assert_eq!(assignee_rows(&pool, project, "PPL-1").await, vec![jane]);
    assert_eq!(people_of(&pool, project, "PPL-1").await.1, Some(jane));

    // Unassigned in Jira: both are cleared.
    import(
        &app,
        &owner.token,
        owner.workspace_id,
        Some(project),
        vec![jira_issue(
            "PPL-1",
            Some(person("Jane Doe", Some(&jane_email))),
            unassigned(),
        )],
    )
    .await;
    assert!(assignee_rows(&pool, project, "PPL-1").await.is_empty());
    assert_eq!(people_of(&pool, project, "PPL-1").await.1, None);

    // First import of a new issue with an assignee writes both as well.
    import(
        &app,
        &owner.token,
        owner.workspace_id,
        Some(project),
        vec![jira_issue(
            "PPL-2",
            None,
            Some(person(
                "John Roe",
                Some(&format!("john-{tag}@example.test")),
            )),
        )],
    )
    .await;
    assert_eq!(assignee_rows(&pool, project, "PPL-2").await, vec![john]);
    assert_eq!(people_of(&pool, project, "PPL-2").await.1, Some(john));

    cleanup(&pool, &[owner]).await;
    drop_users(&pool, &[jane, john]).await;
}

/// Imports PPL-1 assigned to Jane (both columns), returning what the next
/// re-import needs.
async fn assigned_issue(
    pool: &sqlx::PgPool,
    app: &axum::Router,
    owner: &super::support::Fixture,
    jane_email: &str,
) -> Uuid {
    let first = import(
        app,
        &owner.token,
        owner.workspace_id,
        None,
        vec![jira_issue(
            "PPL-1",
            Some(person("Jane Doe", Some(jane_email))),
            Some(person("Jane Doe", Some(jane_email))),
        )],
    )
    .await;
    let project = project_of(&first);
    assert_eq!(assignee_rows(pool, project, "PPL-1").await.len(), 1);
    project
}

#[tokio::test]
async fn explicit_null_assignee_clears_both_places_without_a_reporter() {
    let pool = test_pool().await;
    let owner = fixture(&pool, "Owner").await;
    let app = test_router(pool.clone());
    let jane_email = format!("jane-{}@example.test", Uuid::new_v4());
    let jane = add_member(&pool, owner.workspace_id, "Jane Doe", &jane_email).await;
    let project = assigned_issue(&pool, &app, &owner, &jane_email).await;
    assert_eq!(people_of(&pool, project, "PPL-1").await.1, Some(jane));

    import(
        &app,
        &owner.token,
        owner.workspace_id,
        Some(project),
        vec![jira_issue("PPL-1", None, unassigned())],
    )
    .await;
    assert!(assignee_rows(&pool, project, "PPL-1").await.is_empty());
    let (reporter, assignee, _) = people_of(&pool, project, "PPL-1").await;
    assert_eq!(assignee, None);
    assert_eq!(reporter, jane);

    cleanup(&pool, &[owner]).await;
    drop_users(&pool, &[jane]).await;
}

#[tokio::test]
async fn reporter_without_assignee_field_keeps_the_assignee_in_both_places() {
    let pool = test_pool().await;
    let owner = fixture(&pool, "Owner").await;
    let app = test_router(pool.clone());
    let jane_email = format!("jane-{}@example.test", Uuid::new_v4());
    let jane = add_member(&pool, owner.workspace_id, "Jane Doe", &jane_email).await;
    let project = assigned_issue(&pool, &app, &owner, &jane_email).await;

    import(
        &app,
        &owner.token,
        owner.workspace_id,
        Some(project),
        vec![jira_issue(
            "PPL-1",
            Some(person("Jane Doe", Some(&jane_email))),
            None,
        )],
    )
    .await;
    assert_eq!(assignee_rows(&pool, project, "PPL-1").await, vec![jane]);
    assert_eq!(people_of(&pool, project, "PPL-1").await.1, Some(jane));

    cleanup(&pool, &[owner]).await;
    drop_users(&pool, &[jane]).await;
}

#[tokio::test]
async fn unmatched_assignee_clears_both_places() {
    let pool = test_pool().await;
    let owner = fixture(&pool, "Owner").await;
    let app = test_router(pool.clone());
    let jane_email = format!("jane-{}@example.test", Uuid::new_v4());
    let jane = add_member(&pool, owner.workspace_id, "Jane Doe", &jane_email).await;
    let project = assigned_issue(&pool, &app, &owner, &jane_email).await;

    import(
        &app,
        &owner.token,
        owner.workspace_id,
        Some(project),
        vec![jira_issue(
            "PPL-1",
            None,
            Some(person("Nobody", Some("nobody@example.test"))),
        )],
    )
    .await;
    assert!(assignee_rows(&pool, project, "PPL-1").await.is_empty());
    assert_eq!(people_of(&pool, project, "PPL-1").await.1, None);

    cleanup(&pool, &[owner]).await;
    drop_users(&pool, &[jane]).await;
}

#[tokio::test]
async fn import_with_people_needs_only_one_pool_connection() {
    let pool = test_pool().await;
    let owner = fixture(&pool, "Owner").await;
    let jane_email = format!("jane-{}@example.test", Uuid::new_v4());
    let jane = add_member(&pool, owner.workspace_id, "Jane Doe", &jane_email).await;

    let single = sqlx::postgres::PgPoolOptions::new()
        .max_connections(1)
        .acquire_timeout(std::time::Duration::from_secs(2))
        .connect(&std::env::var("DATABASE_URL").unwrap())
        .await
        .unwrap();
    let app = test_router(single);
    let response = import(
        &app,
        &owner.token,
        owner.workspace_id,
        None,
        vec![jira_issue(
            "PPL-1",
            Some(person("Jane Doe", Some(&jane_email))),
            Some(person("Jane Doe", Some(&jane_email))),
        )],
    )
    .await;
    let (reporter, assignee, _) = people_of(&pool, project_of(&response), "PPL-1").await;
    assert_eq!(reporter, jane);
    assert_eq!(assignee, Some(jane));

    cleanup(&pool, &[owner]).await;
    drop_users(&pool, &[jane]).await;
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

fn issue_with_description(
    key: &str,
    reporter: serde_json::Value,
    description: Option<&str>,
) -> serde_json::Value {
    let mut item = jira_issue(key, Some(reporter), None);
    item["description"] = json!(description);
    item
}

#[tokio::test]
async fn unmatched_reporter_note_keeps_plain_text_descriptions_plain() {
    let pool = test_pool().await;
    let owner = fixture(&pool, "Owner").await;
    let app = test_router(pool.clone());
    let literal = "Example: <img src=\"https://example.test/pixel\">\nSecond line";

    let response = import(
        &app,
        &owner.token,
        owner.workspace_id,
        None,
        vec![
            issue_with_description(
                "PPL-1",
                person("Jane Doe", Some("nobody@example.test")),
                Some(literal),
            ),
            issue_with_description("PPL-2", person("*A_b* [c] <d>", None), Some("Plain text")),
            issue_with_description("PPL-3", person("Jane Doe", None), None),
            issue_with_description("PPL-4", person("Jane Doe", None), Some("  ")),
            issue_with_description("PPL-5", person("Jane Doe", None), Some("  <p>Body</p>")),
        ],
    )
    .await;
    let project = project_of(&response);
    let description = |key: &'static str| {
        let pool = pool.clone();
        async move { people_of(&pool, project, key).await.2 }
    };
    assert_eq!(
        description("PPL-1").await.as_deref(),
        Some(format!("*Originally reported by Jane Doe in Jira*\n\n{literal}").as_str())
    );
    assert_eq!(
        description("PPL-2").await.as_deref(),
        Some("*Originally reported by \\*A\\_b\\* \\[c\\] \\<d\\> in Jira*\n\nPlain text")
    );
    assert_eq!(
        description("PPL-3").await.as_deref(),
        Some("<p><em>Originally reported by Jane Doe in Jira</em></p>")
    );
    assert_eq!(
        description("PPL-4").await.as_deref(),
        Some("<p><em>Originally reported by Jane Doe in Jira</em></p>")
    );
    assert_eq!(
        description("PPL-5").await.as_deref(),
        Some("<p><em>Originally reported by Jane Doe in Jira</em></p>  <p>Body</p>")
    );

    // Importing again replaces the description; the note is not stacked.
    let again = import(
        &app,
        &owner.token,
        owner.workspace_id,
        Some(project),
        vec![issue_with_description(
            "PPL-1",
            person("Jane Doe", Some("nobody@example.test")),
            Some(literal),
        )],
    )
    .await;
    assert_eq!(again["outcomes"][0]["result"], "updated");
    assert_eq!(
        description("PPL-1").await.as_deref(),
        Some(format!("*Originally reported by Jane Doe in Jira*\n\n{literal}").as_str())
    );

    cleanup(&pool, &[owner]).await;
}

#[tokio::test]
async fn skipped_rows_create_no_labels() {
    let pool = test_pool().await;
    let owner = fixture(&pool, "Owner").await;
    let app = test_router(pool.clone());
    let route = format!("/api/v1/workspaces/{}/sync/import", owner.workspace_id);
    let send = |project: Option<Uuid>, source: Option<&str>, issues: serde_json::Value| {
        json_request(
            &app,
            &owner.token,
            Method::POST,
            &route,
            json!({
                "target_project_id": project, "source_id": source,
                "project_name": "Label import", "project_key": "LBL", "issues": issues,
            }),
            StatusCode::OK,
        )
    };
    let row = |key: &str, title: &str, labels: &[&str]| {
        json!({
            "external_id": key, "title": title, "status": "Todo",
            "issue_type": "task", "priority": "medium", "labels": labels,
        })
    };

    // A legacy issue without a source: a later import from a named source must leave it alone.
    let legacy = send(None, None, json!([row("LBL-2", "Legacy", &[])])).await;
    let project = project_of(&legacy);
    let response = send(
        Some(project),
        Some("jira:labels"),
        json!([
            row("LBL-1", "   ", &["Empty title label"]),
            row("LBL-2", "Would overwrite", &["Unknown source label"]),
            row("LBL-3", "Kept", &["Kept", "  kept  ", ""]),
        ]),
    )
    .await;
    assert_eq!(response["outcomes"][0]["result"], "skipped");
    assert_eq!(response["outcomes"][1]["result"], "skipped");
    assert_eq!(response["outcomes"][2]["result"], "created");
    assert_eq!(response["unknown_source_count"], 1);

    let names: Vec<String> =
        sqlx::query_scalar("SELECT name FROM labels WHERE workspace_id = $1 ORDER BY name")
            .bind(owner.workspace_id)
            .fetch_all(&pool)
            .await
            .unwrap();
    assert_eq!(names, ["Kept"]);

    cleanup(&pool, &[owner]).await;
}

#[tokio::test]
async fn a_forbidden_transition_is_reported_before_a_later_rows_label_fails() {
    let pool = test_pool().await;
    let owner = fixture(&pool, "Owner").await;
    let app = test_router(pool.clone());
    let route = format!("/api/v1/workspaces/{}/sync/import", owner.workspace_id);
    let row = |key: &str, status: &str, labels: &[String]| {
        json!({
            "external_id": key, "title": format!("Issue {key}"), "status": status,
            "issue_type": "task", "priority": "medium", "labels": labels,
        })
    };
    let first = json_request(
        &app,
        &owner.token,
        Method::POST,
        &route,
        json!({
            "target_project_id": null, "source_id": "jira:flow",
            "project_name": "Flow", "project_key": "FLW", "issues": [row("FLW-1", "Todo", &[])],
        }),
        StatusCode::OK,
    )
    .await;
    let project = project_of(&first);

    // The workflow only allows In Progress -> Done, so moving the Todo issue to Done is refused.
    let status = |name: &str| {
        let pool = pool.clone();
        let name = name.to_string();
        async move {
            sqlx::query_scalar::<_, Uuid>(
                "SELECT id FROM issue_statuses WHERE project_id = $1 AND name = $2",
            )
            .bind(project)
            .bind(name)
            .fetch_one(&pool)
            .await
            .unwrap()
        }
    };
    let rules = json!([[status("In Progress").await, status("Done").await]]);
    sqlx::query("UPDATE projects SET transitions = $1 WHERE id = $2")
        .bind(rules)
        .bind(project)
        .execute(&pool)
        .await
        .unwrap();

    // Row 1 is refused by the workflow. Row 2 has a label the column cannot hold.
    let long_label = "l".repeat(65);
    let body = json_request(
        &app,
        &owner.token,
        Method::POST,
        &route,
        json!({
            "target_project_id": project, "source_id": "jira:flow",
            "project_name": "Flow", "project_key": "FLW",
            "issues": [row("FLW-1", "Done", &[]), row("FLW-2", "Todo", &[long_label])],
        }),
        StatusCode::BAD_REQUEST,
    )
    .await;
    assert_eq!(body["error"]["code"], "INVALID_TRANSITION");

    let titles: Vec<String> = sqlx::query_scalar(
        "SELECT external_id FROM issues WHERE project_id = $1 ORDER BY issue_number",
    )
    .bind(project)
    .fetch_all(&pool)
    .await
    .unwrap();
    assert_eq!(titles, ["FLW-1"]);

    // An external ID the database cannot store (it holds a NUL character) belongs to a later
    // row: the refused transition of row 1 is still what the request reports.
    let with_nul = json_request(
        &app,
        &owner.token,
        Method::POST,
        &route,
        json!({
            "target_project_id": project, "source_id": "jira:flow",
            "project_name": "Flow", "project_key": "FLW",
            "issues": [row("FLW-1", "Done", &[]), row("FLW-2\u{0}", "Todo", &[])],
        }),
        StatusCode::BAD_REQUEST,
    )
    .await;
    assert_eq!(with_nul["error"]["code"], "INVALID_TRANSITION");
    cleanup(&pool, &[owner]).await;
}

/// An external ID with a NUL character cannot be stored. It fails when its own row is reached,
/// and the rows before it are rolled back with it.
#[tokio::test]
async fn an_external_id_with_a_nul_character_fails_at_its_own_row_and_stores_nothing() {
    let pool = test_pool().await;
    let owner = fixture(&pool, "Owner").await;
    let app = test_router(pool.clone());
    let route = format!("/api/v1/workspaces/{}/sync/import", owner.workspace_id);
    let row = |key: &str| {
        json!({
            "external_id": key, "title": format!("Issue {key}"), "status": "Todo",
            "issue_type": "task", "priority": "medium",
        })
    };
    let body = json_request(
        &app,
        &owner.token,
        Method::POST,
        &route,
        json!({
            "target_project_id": null, "source_id": "jira:nul",
            "project_name": "Nul", "project_key": "NUL",
            "issues": [row("NUL-1"), row("NUL-2\u{0}")],
        }),
        StatusCode::INTERNAL_SERVER_ERROR,
    )
    .await;
    assert_eq!(body["error"]["code"], "DATABASE_ERROR");
    let stored: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM issues i JOIN projects p ON p.id = i.project_id
         WHERE p.workspace_id = $1 AND p.project_key = 'NUL'",
    )
    .bind(owner.workspace_id)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(stored, 0);
    cleanup(&pool, &[owner]).await;
}

/// The import must not read, match and later update an issue that another connection is moving
/// to another project. The move is open and uncommitted while the import starts.
#[tokio::test]
async fn an_issue_moved_out_while_the_import_waits_is_created_again_in_its_own_project() {
    let pool = test_pool().await;
    let owner = fixture(&pool, "Owner").await;
    let app = test_router(pool.clone());
    let first = import(
        &app,
        &owner.token,
        owner.workspace_id,
        None,
        vec![
            jira_issue("PPL-1", None, None),
            jira_issue("PPL-2", None, None),
        ],
    )
    .await;
    let project = project_of(&first);
    let moved: Uuid =
        sqlx::query_scalar("SELECT id FROM issues WHERE project_id = $1 AND external_id = 'PPL-2'")
            .bind(project)
            .fetch_one(&pool)
            .await
            .unwrap();
    let (other_project, other_status): (Uuid, Uuid) = sqlx::query_as(
        "SELECT p.id, s.id FROM projects p JOIN issue_statuses s ON s.project_id = p.id
         WHERE p.workspace_id = $1 AND p.project_key = 'TST'",
    )
    .bind(owner.workspace_id)
    .fetch_one(&pool)
    .await
    .unwrap();

    let mut mover = pool.begin().await.unwrap();
    let mover_pid: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
        .fetch_one(&mut *mover)
        .await
        .unwrap();
    sqlx::query(
        "UPDATE issues SET project_id = $2, status_id = $3, issue_number = 999 WHERE id = $1",
    )
    .bind(moved)
    .bind(other_project)
    .bind(other_status)
    .execute(&mut *mover)
    .await
    .unwrap();

    let importer = tokio::spawn({
        let (app, token, ws) = (app.clone(), owner.token.clone(), owner.workspace_id);
        async move {
            import(
                &app,
                &token,
                ws,
                Some(project),
                vec![
                    jira_issue("PPL-1", None, None),
                    jira_issue("PPL-2", None, None),
                ],
            )
            .await
        }
    });
    // Wait until a backend is blocked by the open move, instead of sleeping a guessed time.
    wait_until_blocked_by(&pool, mover_pid, 1).await;
    mover.commit().await.unwrap();

    let response = importer.await.unwrap();
    assert_eq!(response["outcomes"][0]["result"], "updated");
    assert_eq!(response["outcomes"][1]["result"], "created");
    let homes: Vec<(Uuid, String)> = sqlx::query_as(
        "SELECT i.project_id, i.title FROM issues i JOIN projects p ON p.id = i.project_id
         WHERE p.workspace_id = $1 AND i.external_id = 'PPL-2' ORDER BY i.issue_number",
    )
    .bind(owner.workspace_id)
    .fetch_all(&pool)
    .await
    .unwrap();
    assert_eq!(homes.len(), 2, "the moved issue and a new one: {homes:?}");
    assert!(homes.iter().any(|(p, _)| *p == other_project));
    assert!(homes.iter().any(|(p, _)| *p == project));
    cleanup(&pool, &[owner]).await;
}

/// Sends one row per `(source, key)` to `project` in one request that must not wait for a lock.
async fn import_without_waiting(
    app: &axum::Router,
    owner: &super::support::Fixture,
    project: Option<Uuid>,
    source: Option<&str>,
    keys: &[&str],
) -> serde_json::Value {
    let issues: Vec<serde_json::Value> = keys
        .iter()
        .map(|key| {
            json!({
                "external_id": key, "title": format!("Issue {key}"), "status": "Todo",
                "issue_type": "task", "priority": "medium",
            })
        })
        .collect();
    let route = format!("/api/v1/workspaces/{}/sync/import", owner.workspace_id);
    let request = json_request(
        app,
        &owner.token,
        Method::POST,
        &route,
        json!({
            "target_project_id": project, "source_id": source,
            "project_name": "Locks", "project_key": "LCK", "issues": issues,
        }),
        StatusCode::OK,
    );
    tokio::time::timeout(std::time::Duration::from_secs(10), request)
        .await
        .expect("the import waited for a lock on an issue it does not write")
}

/// Holds `FOR UPDATE` on the issues with these external IDs until the returned transaction ends.
async fn hold_issues(
    pool: &sqlx::PgPool,
    project: Uuid,
    keys: &[&str],
) -> sqlx::Transaction<'static, sqlx::Postgres> {
    let mut holder = pool.begin().await.unwrap();
    let held: Vec<Uuid> = sqlx::query_scalar(
        "SELECT id FROM issues WHERE project_id = $1 AND external_id = ANY($2) FOR UPDATE",
    )
    .bind(project)
    .bind(keys)
    .fetch_all(&mut *holder)
    .await
    .unwrap();
    assert_eq!(held.len(), keys.len());
    holder
}

/// A row that matches an issue of unknown source is skipped, and an issue of another source is
/// not a match. Neither is written, so neither is waited for.
#[tokio::test]
async fn a_remote_import_does_not_wait_for_a_legacy_issue_or_one_of_another_source() {
    let pool = test_pool().await;
    let owner = fixture(&pool, "Owner").await;
    let app = test_router(pool.clone());
    let first =
        import_without_waiting(&app, &owner, None, Some("github:1"), &["#1", "#2", "#3"]).await;
    let project = project_of(&first);
    // "#2" becomes a legacy issue (unknown source) and "#3" belongs to another source.
    sqlx::query(
        "UPDATE issues SET external_source = NULL WHERE project_id = $1 AND external_id = '#2'",
    )
    .bind(project)
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query(
        "UPDATE issues SET external_source = 'github:2' WHERE project_id = $1 AND external_id = '#3'",
    )
    .bind(project)
    .execute(&pool)
    .await
    .unwrap();

    let holder = hold_issues(&pool, project, &["#2", "#3"]).await;
    let again = import_without_waiting(
        &app,
        &owner,
        Some(project),
        Some("github:1"),
        &["#1", "#2", "#3"],
    )
    .await;
    holder.rollback().await.unwrap();
    let results: Vec<&str> = again["outcomes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|outcome| outcome["result"].as_str().unwrap())
        .collect();
    assert_eq!(results, ["updated", "skipped", "created"]);
    assert_eq!(again["unknown_source_count"], 1);
    cleanup(&pool, &[owner]).await;
}

/// A file import matches only issues without a source: an issue of a known source is not waited
/// for.
#[tokio::test]
async fn a_file_import_does_not_wait_for_an_issue_that_has_a_source() {
    let pool = test_pool().await;
    let owner = fixture(&pool, "Owner").await;
    let app = test_router(pool.clone());
    let first = import_without_waiting(&app, &owner, None, Some("github:1"), &["#1"]).await;
    let project = project_of(&first);
    let legacy = import_without_waiting(&app, &owner, Some(project), None, &["#2"]).await;
    assert_eq!(legacy["outcomes"][0]["result"], "created");

    let holder = hold_issues(&pool, project, &["#1"]).await;
    let again = import_without_waiting(&app, &owner, Some(project), None, &["#1", "#2"]).await;
    holder.rollback().await.unwrap();
    // "#1" has a source, so the file row creates its own issue; "#2" has none and is updated.
    assert_eq!(again["outcomes"][0]["result"], "created");
    assert_eq!(again["outcomes"][1]["result"], "updated");
    cleanup(&pool, &[owner]).await;
}
