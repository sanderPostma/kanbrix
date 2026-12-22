use super::support::{
    approve_sites, cleanup, fixture, json_request, mark_imported, test_pool, test_router,
    wait_until_blocked_by, Fixture,
};
use axum::http::{Method, StatusCode};
use chrono::{DateTime, Utc};
use kanbrix_api::domain::workspaces::import_people::{Member, MemberIndex, SourcePerson};
use kanbrix_api::domain::workspaces::jira_content::{upsert_comments, CommentCounts, JiraComment};
use serde_json::json;
use sqlx::PgPool;
use uuid::Uuid;

fn ts(raw: &str) -> DateTime<Utc> {
    raw.parse().unwrap()
}

fn person(account: &str, name: &str, email: Option<&str>) -> SourcePerson {
    SourcePerson {
        account_id: account.into(),
        display_name: name.into(),
        email: email.map(str::to_string),
    }
}

fn comment(id: &str, author: Option<SourcePerson>, body: Option<&str>) -> JiraComment {
    JiraComment {
        id: id.into(),
        author,
        body_html: body.map(str::to_string),
        created: ts("2024-03-05T10:15:30Z"),
        updated: ts("2024-03-06T11:16:31Z"),
        restricted: false,
        media: Vec::new(),
        media_unnamed: false,
    }
}

async fn add_member(pool: &PgPool, ws: Uuid, name: &str, email: &str) -> Uuid {
    let id = Uuid::new_v4();
    sqlx::query("INSERT INTO users(id,name,email,password_hash) VALUES($1,$2,$3,'test-hash')")
        .bind(id)
        .bind(name)
        .bind(email)
        .execute(pool)
        .await
        .unwrap();
    sqlx::query("INSERT INTO workspace_members(workspace_id,user_id,role) VALUES($1,$2,'Member')")
        .bind(ws)
        .bind(id)
        .execute(pool)
        .await
        .unwrap();
    id
}

async fn run(
    pool: &PgPool,
    fx: &Fixture,
    members: &[Member],
    comments: &[JiraComment],
) -> CommentCounts {
    let mut tx = pool.begin().await.unwrap();
    let index = MemberIndex::new(members);
    let counts = upsert_comments(&mut tx, fx.issue_id, fx.user_id, &index, comments)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    counts
}

fn counts(imported: usize, updated: usize, restricted: usize) -> CommentCounts {
    full_counts(imported, updated, restricted, 0, 0)
}

fn full_counts(
    imported: usize,
    updated: usize,
    restricted: usize,
    empty: usize,
    removed: usize,
) -> CommentCounts {
    CommentCounts {
        imported,
        updated,
        restricted,
        empty,
        removed,
        ..CommentCounts::default()
    }
}

type Row = (Option<String>, Uuid, String, DateTime<Utc>, DateTime<Utc>);

async fn rows(pool: &PgPool, fx: &Fixture) -> Vec<Row> {
    sqlx::query_as(
        "SELECT external_id, author_id, body, created_at, updated_at
         FROM comments WHERE issue_id = $1 ORDER BY external_id",
    )
    .bind(fx.issue_id)
    .fetch_all(pool)
    .await
    .unwrap()
}

#[tokio::test]
async fn comments_keep_author_date_and_body() {
    let pool = test_pool().await;
    let fx = fixture(&pool, "Owner").await;
    let email = format!("{}@endpoint-test.invalid", Uuid::new_v4());
    let member_id = add_member(&pool, fx.workspace_id, "Jane Doe", &email).await;
    let members = vec![Member {
        user_id: member_id,
        name: "Jane Doe".into(),
        email: email.clone(),
    }];
    let result = run(
        &pool,
        &fx,
        &members,
        &[comment(
            "10001",
            Some(person("acc-1", "Jane D.", Some(&email))),
            Some("<p>Hello</p>"),
        )],
    )
    .await;
    assert_eq!(result, counts(1, 0, 0));
    let stored = rows(&pool, &fx).await;
    assert_eq!(stored.len(), 1);
    assert_eq!(stored[0].0.as_deref(), Some("10001"));
    assert_eq!(stored[0].1, member_id);
    assert_eq!(stored[0].2, "<p>Hello</p>");
    assert_eq!(stored[0].3, ts("2024-03-05T10:15:30Z"));
    assert_eq!(stored[0].4, ts("2024-03-06T11:16:31Z"));
    cleanup(&pool, &[fx]).await;
    sqlx::query("DELETE FROM users WHERE id=$1")
        .bind(member_id)
        .execute(&pool)
        .await
        .unwrap();
}

#[tokio::test]
async fn unknown_author_falls_back_with_originally_line() {
    let pool = test_pool().await;
    let fx = fixture(&pool, "Owner").await;
    let result = run(
        &pool,
        &fx,
        &[],
        &[
            comment(
                "1",
                Some(person("acc-9", "Sam <Ghost>", None)),
                Some("<p>Hi</p>"),
            ),
            comment("2", None, Some("<p>Anonymous</p>")),
        ],
    )
    .await;
    assert_eq!(result, counts(2, 0, 0));
    let stored = rows(&pool, &fx).await;
    assert_eq!(stored[0].1, fx.user_id);
    assert_eq!(
        stored[0].2,
        "<p><em>Originally by Sam &lt;Ghost&gt; in Jira</em></p><p>Hi</p>"
    );
    assert_eq!(stored[1].1, fx.user_id);
    assert_eq!(
        stored[1].2,
        "<p><em>Originally by Unknown user in Jira</em></p><p>Anonymous</p>"
    );
    cleanup(&pool, &[fx]).await;
}

fn restricted_comment(id: &str, body: Option<&str>) -> JiraComment {
    let mut restricted = comment(id, Some(person("acc-9", "Sam", None)), body);
    restricted.restricted = true;
    restricted
}

async fn external_ids(pool: &PgPool, fx: &Fixture) -> Vec<Option<String>> {
    sqlx::query_scalar("SELECT external_id FROM comments WHERE issue_id = $1 ORDER BY external_id")
        .bind(fx.issue_id)
        .fetch_all(pool)
        .await
        .unwrap()
}

#[tokio::test]
async fn restricted_comments_are_counted_and_not_stored() {
    let pool = test_pool().await;
    let fx = fixture(&pool, "Owner").await;
    let result = run(
        &pool,
        &fx,
        &[],
        &[
            comment("1", Some(person("a", "Sam", None)), Some("<p>Public</p>")),
            restricted_comment("2", Some("<p>Secret</p>")),
            restricted_comment("3", None),
        ],
    )
    .await;
    assert_eq!(result, counts(1, 0, 2));
    assert_eq!(external_ids(&pool, &fx).await, [Some("1".to_string())]);
    cleanup(&pool, &[fx]).await;
}

#[tokio::test]
async fn a_comment_that_became_restricted_is_removed_but_other_comments_stay() {
    let pool = test_pool().await;
    let fx = fixture(&pool, "Owner").await;
    sqlx::query(
        "INSERT INTO comments (issue_id, author_id, body) VALUES ($1, $2, '<p>Manual</p>')",
    )
    .bind(fx.issue_id)
    .bind(fx.user_id)
    .execute(&pool)
    .await
    .unwrap();
    let public = |id: &str| comment(id, Some(person("a", "Sam", None)), Some("<p>Visible</p>"));
    assert_eq!(
        run(&pool, &fx, &[], &[public("1"), public("2")]).await,
        counts(2, 0, 0)
    );

    let result = run(
        &pool,
        &fx,
        &[],
        &[
            public("1"),
            restricted_comment("2", Some("<p>Now secret</p>")),
        ],
    )
    .await;
    assert_eq!(result, counts(0, 1, 1));
    assert_eq!(
        external_ids(&pool, &fx).await,
        [Some("1".to_string()), None]
    );
    let manual: String =
        sqlx::query_scalar("SELECT body FROM comments WHERE issue_id = $1 AND external_id IS NULL")
            .bind(fx.issue_id)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(manual, "<p>Manual</p>");

    // An id that was never copied changes nothing, manual comments included.
    let result = run(
        &pool,
        &fx,
        &[],
        &[public("1"), restricted_comment("999", None)],
    )
    .await;
    assert_eq!(result, counts(0, 1, 1));
    assert_eq!(external_ids(&pool, &fx).await.len(), 2);
    cleanup(&pool, &[fx]).await;
}

#[tokio::test]
async fn comment_without_any_content_is_skipped() {
    let pool = test_pool().await;
    let fx = fixture(&pool, "Owner").await;
    let email = format!("{}@endpoint-test.invalid", Uuid::new_v4());
    let member_id = add_member(&pool, fx.workspace_id, "Jane Doe", &email).await;
    let members = vec![Member {
        user_id: member_id,
        name: "Jane Doe".into(),
        email: email.clone(),
    }];
    let result = run(
        &pool,
        &fx,
        &members,
        &[comment(
            "1",
            Some(person("acc-1", "Jane Doe", Some(&email))),
            None,
        )],
    )
    .await;
    assert_eq!(result, full_counts(0, 0, 0, 1, 0));
    assert!(rows(&pool, &fx).await.is_empty());
    cleanup(&pool, &[fx]).await;
    sqlx::query("DELETE FROM users WHERE id=$1")
        .bind(member_id)
        .execute(&pool)
        .await
        .unwrap();
}

#[tokio::test]
async fn second_run_is_a_no_op() {
    let pool = test_pool().await;
    let fx = fixture(&pool, "Owner").await;
    let input = vec![
        comment("1", Some(person("a", "Sam", None)), Some("<p>One</p>")),
        comment("2", Some(person("a", "Sam", None)), Some("<p>Two</p>")),
        comment("3", None, Some("<p>Three</p>")),
    ];
    assert_eq!(run(&pool, &fx, &[], &input).await, counts(3, 0, 0));
    let first = rows(&pool, &fx).await;
    assert_eq!(run(&pool, &fx, &[], &input).await, counts(0, 3, 0));
    assert_eq!(rows(&pool, &fx).await, first);

    // A changed Jira comment is updated in place.
    let mut edited = comment("1", Some(person("a", "Sam", None)), Some("<p>One v2</p>"));
    edited.updated = ts("2024-04-01T00:00:00Z");
    let all = [
        edited,
        comment("2", Some(person("a", "Sam", None)), Some("<p>Two</p>")),
        comment("3", None, Some("<p>Three</p>")),
    ];
    assert_eq!(run(&pool, &fx, &[], &all).await, counts(0, 3, 0));
    let after = rows(&pool, &fx).await;
    assert_eq!(after.len(), 3);
    assert!(after[0].2.ends_with("<p>One v2</p>"));
    assert_eq!(after[0].4, ts("2024-04-01T00:00:00Z"));
    assert_eq!(after[0].3, first[0].3);
    assert_eq!(after[1..], first[1..]);
    cleanup(&pool, &[fx]).await;
}

#[tokio::test]
async fn comment_over_10000_characters_is_imported() {
    let pool = test_pool().await;
    let fx = fixture(&pool, "Owner").await;
    let long = format!("<p>{}</p>", "x".repeat(12_000));
    assert_eq!(
        run(
            &pool,
            &fx,
            &[],
            &[comment("1", Some(person("a", "Sam", None)), Some(&long))]
        )
        .await,
        counts(1, 0, 0)
    );
    let stored = rows(&pool, &fx).await;
    assert!(stored[0].2.len() > 12_000);
    assert!(stored[0].2.ends_with(&long));
    cleanup(&pool, &[fx]).await;
}

fn request(issue_id: Uuid) -> serde_json::Value {
    json!({
        "base_url": "https://example.atlassian.net",
        "email": "jane@example.test",
        "token": "fixture",
        "issue_id": issue_id,
        "issue_key": "KEY-1",
    })
}

#[tokio::test]
async fn route_rejects_issue_from_another_workspace() {
    let pool = test_pool().await;
    let owner = fixture(&pool, "Owner").await;
    let other = fixture(&pool, "Owner").await;
    let app = test_router(pool.clone());
    json_request(
        &app,
        &owner.token,
        Method::POST,
        &format!(
            "/api/v1/workspaces/{}/sync/jira/comments",
            owner.workspace_id
        ),
        request(other.issue_id),
        StatusCode::NOT_FOUND,
    )
    .await;
    cleanup(&pool, &[owner, other]).await;
}

#[tokio::test]
async fn route_requires_manage_integrations() {
    let pool = test_pool().await;
    let member = fixture(&pool, "Member").await;
    let app = test_router(pool.clone());
    json_request(
        &app,
        &member.token,
        Method::POST,
        &format!(
            "/api/v1/workspaces/{}/sync/jira/comments",
            member.workspace_id
        ),
        request(member.issue_id),
        StatusCode::FORBIDDEN,
    )
    .await;
    cleanup(&pool, &[member]).await;
}

const SITE: &str = "https://example.atlassian.net";
const OTHER_SITE: &str = "https://other.atlassian.net";

async fn copy_comments_is_refused(pool: &PgPool, fx: &Fixture) {
    let app = test_router(pool.clone());
    let body = json_request(
        &app,
        &fx.token,
        Method::POST,
        &format!("/api/v1/workspaces/{}/sync/jira/comments", fx.workspace_id),
        request(fx.issue_id),
        StatusCode::BAD_REQUEST,
    )
    .await;
    assert!(
        body.to_string()
            .contains("This issue was not imported from that Jira issue"),
        "unexpected body: {body}"
    );
}

#[tokio::test]
async fn route_rejects_an_issue_imported_under_another_key() {
    let pool = test_pool().await;
    let fx = fixture(&pool, "Owner").await;
    approve_sites(&pool, &fx, &[SITE]).await;
    mark_imported(
        &pool,
        &fx,
        Some("KEY-2"),
        Some(&format!("jira:{SITE}:10001")),
    )
    .await;
    copy_comments_is_refused(&pool, &fx).await;
    cleanup(&pool, &[fx]).await;
}

#[tokio::test]
async fn route_rejects_an_issue_imported_from_another_approved_site() {
    let pool = test_pool().await;
    let fx = fixture(&pool, "Owner").await;
    approve_sites(&pool, &fx, &[SITE, OTHER_SITE]).await;
    mark_imported(
        &pool,
        &fx,
        Some("KEY-1"),
        Some(&format!("jira:{OTHER_SITE}:10001")),
    )
    .await;
    copy_comments_is_refused(&pool, &fx).await;
    cleanup(&pool, &[fx]).await;
}

#[tokio::test]
async fn route_rejects_a_manually_created_issue() {
    let pool = test_pool().await;
    let fx = fixture(&pool, "Owner").await;
    approve_sites(&pool, &fx, &[SITE]).await;
    copy_comments_is_refused(&pool, &fx).await;
    mark_imported(&pool, &fx, Some("KEY-1"), None).await;
    copy_comments_is_refused(&pool, &fx).await;
    cleanup(&pool, &[fx]).await;
}

// ---- A re-import mirrors what Jira returns ----

use axum::{
    extract::{Query, State},
    routing::get,
    Json, Router,
};
use kanbrix_api::domain::workspaces::jira_content::{copy_comments, JiraAuth, ReadLimits};
use serde_json::Value;
use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

const AUTH: JiraAuth = JiraAuth {
    email: None,
    token: "fixture",
};

/// A member without manage rights who reads what the importer stored.
struct Reader {
    id: Uuid,
    token: String,
}

async fn reader(pool: &PgPool, fx: &Fixture) -> Reader {
    let id = add_member(
        pool,
        fx.workspace_id,
        "Reader",
        &format!("{}@endpoint-test.invalid", Uuid::new_v4()),
    )
    .await;
    let token = format!("endpoint-test-{id}");
    super::support::add_session(pool, id, &token).await;
    Reader { id, token }
}

/// Bodies of the comments a second member sees on the issue, oldest first.
async fn visible_bodies(app: &Router, reader: &Reader, fx: &Fixture) -> Vec<String> {
    let list = json_request(
        app,
        &reader.token,
        Method::GET,
        &format!("/api/v1/issues/{}/comments", fx.issue_id),
        json!(null),
        StatusCode::OK,
    )
    .await;
    let mut bodies: Vec<String> = list
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["body"].as_str().unwrap().to_string())
        .collect();
    bodies.sort();
    bodies
}

async fn add_native(pool: &PgPool, fx: &Fixture) {
    sqlx::query(
        "INSERT INTO comments (issue_id, author_id, body) VALUES ($1, $2, '<p>Native</p>')",
    )
    .bind(fx.issue_id)
    .bind(fx.user_id)
    .execute(pool)
    .await
    .unwrap();
}

fn public(id: &str, text: &str) -> JiraComment {
    comment(
        id,
        Some(person("a", "Sam", Some("sam@example.test"))),
        Some(&format!("<p>{text}</p>")),
    )
}

async fn drop_reader(pool: &PgPool, reader: &Reader) {
    sqlx::query("DELETE FROM users WHERE id=$1")
        .bind(reader.id)
        .execute(pool)
        .await
        .unwrap();
}

#[tokio::test]
async fn a_comment_restricted_since_the_last_import_and_returned_is_not_readable() {
    let pool = test_pool().await;
    let fx = fixture(&pool, "Owner").await;
    let app = test_router(pool.clone());
    let who = reader(&pool, &fx).await;
    add_native(&pool, &fx).await;
    run(&pool, &fx, &[], &[public("1", "One"), public("2", "Two")]).await;
    assert_eq!(visible_bodies(&app, &who, &fx).await.len(), 3);

    let result = run(
        &pool,
        &fx,
        &[],
        &[
            public("1", "One"),
            restricted_comment("2", Some("<p>Two</p>")),
        ],
    )
    .await;
    assert_eq!(result, full_counts(0, 1, 1, 0, 0));
    let seen = visible_bodies(&app, &who, &fx).await;
    assert!(seen.iter().all(|b| !b.contains("Two")), "{seen:?}");
    assert!(seen.iter().any(|b| b.contains("Native")));
    assert!(seen.iter().any(|b| b.contains("One")));
    cleanup(&pool, &[fx]).await;
    drop_reader(&pool, &who).await;
}

#[tokio::test]
async fn a_comment_jira_no_longer_returns_is_removed() {
    let pool = test_pool().await;
    let fx = fixture(&pool, "Owner").await;
    let app = test_router(pool.clone());
    let who = reader(&pool, &fx).await;
    add_native(&pool, &fx).await;
    run(&pool, &fx, &[], &[public("1", "One"), public("2", "Two")]).await;

    let result = run(&pool, &fx, &[], &[public("1", "One")]).await;
    assert_eq!(result, full_counts(0, 1, 0, 0, 1));
    let seen = visible_bodies(&app, &who, &fx).await;
    assert_eq!(seen.len(), 2, "{seen:?}");
    assert!(seen.iter().all(|b| !b.contains("Two")));
    assert!(seen.iter().any(|b| b.contains("Native")));
    cleanup(&pool, &[fx]).await;
    drop_reader(&pool, &who).await;
}

#[tokio::test]
async fn a_comment_both_public_and_restricted_in_one_read_counts_once_as_restricted() {
    let pool = test_pool().await;
    let fx = fixture(&pool, "Owner").await;
    let app = test_router(pool.clone());
    let who = reader(&pool, &fx).await;
    add_native(&pool, &fx).await;
    run(&pool, &fx, &[], &[public("2", "Two")]).await;

    for list in [
        vec![
            public("2", "Two"),
            restricted_comment("2", Some("<p>Two</p>")),
        ],
        vec![
            restricted_comment("2", Some("<p>Two</p>")),
            public("2", "Two"),
        ],
    ] {
        let result = run(&pool, &fx, &[], &list).await;
        assert_eq!(result, full_counts(0, 0, 1, 0, 0));
        let seen = visible_bodies(&app, &who, &fx).await;
        assert_eq!(seen, ["<p>Native</p>".to_string()]);
    }
    // Nothing is stored for it either when it was never copied before.
    cleanup(&pool, &[fx]).await;
    drop_reader(&pool, &who).await;
}

#[tokio::test]
async fn zero_comments_left_in_jira_removes_all_copies_but_not_native_comments() {
    let pool = test_pool().await;
    let fx = fixture(&pool, "Owner").await;
    let app = test_router(pool.clone());
    let who = reader(&pool, &fx).await;
    add_native(&pool, &fx).await;
    run(&pool, &fx, &[], &[public("1", "One"), public("2", "Two")]).await;

    let result = run(&pool, &fx, &[], &[]).await;
    assert_eq!(result, full_counts(0, 0, 0, 0, 2));
    assert_eq!(
        visible_bodies(&app, &who, &fx).await,
        ["<p>Native</p>".to_string()]
    );
    cleanup(&pool, &[fx]).await;
    drop_reader(&pool, &who).await;
}

/// A fake Jira comment endpoint on a local port.
#[derive(Default)]
struct Mock {
    comments: Vec<Value>,
    /// Reported total; `None` reports the number of comments, `Some(None)` none.
    total: Option<Option<usize>>,
    /// Never return more than this per page.
    max_items: Option<usize>,
    /// Ignore `startAt` and always serve the first items.
    ignore_start: bool,
    /// Answer 500 from this request on (counted from 0).
    fail_from: Option<usize>,
    /// Run this statement (bound to an issue id) while serving: archives the target.
    archive: Option<(PgPool, &'static str, Uuid)>,
    sizes: Mutex<Vec<(usize, usize)>>,
    hits: AtomicUsize,
    /// Answer request n with page n (the last repeats) instead of slicing `comments`.
    pages: Vec<Value>,
}

async fn mock_page(
    State(mock): State<Arc<Mock>>,
    Query(params): Query<HashMap<String, String>>,
) -> axum::response::Response {
    use axum::response::IntoResponse;
    let hit = mock.hits.fetch_add(1, Ordering::SeqCst);
    if let Some((pool, sql, issue)) = &mock.archive {
        sqlx::query(*sql).bind(issue).execute(pool).await.unwrap();
    }
    if mock.fail_from.is_some_and(|from| hit >= from) {
        return axum::http::StatusCode::INTERNAL_SERVER_ERROR.into_response();
    }
    let start = params["startAt"].parse::<usize>().unwrap();
    let asked = params["maxResults"].parse::<usize>().unwrap();
    mock.sizes.lock().unwrap().push((start, asked));
    if !mock.pages.is_empty() {
        return Json(mock.pages[hit.min(mock.pages.len() - 1)].clone()).into_response();
    }
    let count = asked.min(mock.max_items.unwrap_or(usize::MAX));
    let from = if mock.ignore_start { 0 } else { start };
    let items: Vec<&Value> = mock.comments.iter().skip(from).take(count).collect();
    let mut body = json!({"startAt": start, "maxResults": asked, "comments": items});
    match mock.total {
        None => body["total"] = json!(mock.comments.len()),
        Some(Some(total)) => body["total"] = json!(total),
        Some(None) => {}
    }
    Json(body).into_response()
}

async fn serve_mock(mock: Mock) -> (String, Arc<Mock>) {
    let mock = Arc::new(mock);
    let app = Router::new()
        .route("/rest/api/3/issue/{key}/comment", get(mock_page))
        .with_state(mock.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (base, mock)
}

fn adf(text: &str) -> Value {
    json!({"type": "doc", "version": 1, "content": [
        {"type": "paragraph", "content": [{"type": "text", "text": text}]}
    ]})
}

/// Jira comment `n`: author alternates between two people, one second apart.
fn jira_comment(n: usize, text: &str) -> Value {
    json!({
        "id": format!("{}", 10_000 + n),
        "author": {"accountId": format!("acc-{}", n % 2), "displayName": format!("Person {}", n % 2)},
        "body": adf(text),
        "created": format!("2024-03-05T10:{:02}:{:02}.000+0000", (n / 60) % 60, n % 60),
        "updated": format!("2024-03-06T10:{:02}:{:02}.000+0000", (n / 60) % 60, n % 60),
    })
}

async fn copy(
    pool: &PgPool,
    fx: &Fixture,
    base: &str,
    limits: &ReadLimits,
) -> Result<CommentCounts, kanbrix_api::common::error::AppError> {
    copy_comments(
        pool,
        fx.workspace_id,
        fx.user_id,
        fx.issue_id,
        "KEY-1",
        &reqwest::Client::new(),
        base,
        &AUTH,
        limits,
    )
    .await
}

fn fixed_text(err: kanbrix_api::common::error::AppError) -> String {
    match err {
        kanbrix_api::common::error::AppError::BadRequest(message) => message,
        other => panic!("expected a bad request, got {other:?}"),
    }
}

#[tokio::test]
async fn a_thread_whose_pages_exceed_the_size_cap_arrives_complete_in_order() {
    let pool = test_pool().await;
    let fx = fixture(&pool, "Owner").await;
    let text = "x".repeat(1000);
    let comments: Vec<Value> = (0..250).map(|n| jira_comment(n, &text)).collect();
    let (base, mock) = serve_mock(Mock {
        comments,
        ..Mock::default()
    })
    .await;
    // 100 comments are about 130 KB, 50 about 65 KB, 25 about 32 KB.
    let limits = ReadLimits {
        page_bytes: 50_000,
        ..ReadLimits::default()
    };
    let result = copy(&pool, &fx, &base, &limits).await.unwrap();
    assert_eq!(result, full_counts(250, 0, 0, 0, 0));

    // The size is halved from the same startAt, then kept.
    let sizes = mock.sizes.lock().unwrap().clone();
    assert_eq!(sizes[..4], [(0, 100), (0, 50), (0, 25), (25, 25)]);
    assert!(
        sizes[3..].iter().all(|(_, asked)| *asked == 25),
        "{sizes:?}"
    );

    let stored: Vec<(String, String, DateTime<Utc>, DateTime<Utc>)> = sqlx::query_as(
        "SELECT external_id, body, created_at, updated_at FROM comments
         WHERE issue_id = $1 ORDER BY created_at ASC",
    )
    .bind(fx.issue_id)
    .fetch_all(&pool)
    .await
    .unwrap();
    assert_eq!(stored.len(), 250);
    for (n, (id, body, created, updated)) in stored.iter().enumerate() {
        assert_eq!(id, &format!("{}", 10_000 + n));
        assert!(body.contains(&format!("Person {}", n % 2)), "{body}");
        assert!(body.ends_with(&format!("<p>{text}</p>")));
        assert_eq!(
            *created,
            ts(&format!(
                "2024-03-05T10:{:02}:{:02}Z",
                (n / 60) % 60,
                n % 60
            ))
        );
        assert_eq!(
            *updated,
            ts(&format!(
                "2024-03-06T10:{:02}:{:02}Z",
                (n / 60) % 60,
                n % 60
            ))
        );
    }
    cleanup(&pool, &[fx]).await;
}

#[tokio::test]
async fn a_server_that_returns_fewer_comments_than_asked_for_loses_none() {
    let pool = test_pool().await;
    let fx = fixture(&pool, "Owner").await;
    let comments: Vec<Value> = (0..130).map(|n| jira_comment(n, "short")).collect();
    for total in [Some(Some(130)), Some(None)] {
        let (base, _) = serve_mock(Mock {
            comments: comments.clone(),
            max_items: Some(37),
            total,
            ..Mock::default()
        })
        .await;
        let result = copy(&pool, &fx, &base, &ReadLimits::default())
            .await
            .unwrap();
        assert_eq!(result.imported + result.updated, 130);
        assert_eq!(
            result.imported + result.updated + result.restricted + result.empty,
            130
        );
    }
    let stored: i64 = sqlx::query_scalar("SELECT count(*) FROM comments WHERE issue_id = $1")
        .bind(fx.issue_id)
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(stored, 130);
    cleanup(&pool, &[fx]).await;
}

#[tokio::test]
async fn the_counts_add_up_to_the_comments_jira_has() {
    let pool = test_pool().await;
    let fx = fixture(&pool, "Owner").await;
    let mut restricted = jira_comment(1, "secret");
    restricted["visibility"] = json!({"type": "role", "value": "Developers"});
    // The author matches the importer by name, so no note is added and the
    // comment has no content at all.
    let mut empty = jira_comment(2, "x");
    empty["body"] = Value::Null;
    empty["author"] = json!({"accountId": "acc-x", "displayName": "Endpoint Test User"});
    let mut no_text = jira_comment(3, "x");
    no_text["body"] = json!({"type": "doc", "version": 1, "content": []});
    // The same restricted comment twice and a public one twice.
    let comments = vec![
        jira_comment(0, "public"),
        restricted.clone(),
        empty,
        no_text,
        jira_comment(0, "public"),
        restricted,
    ];
    let (base, _) = serve_mock(Mock {
        comments,
        total: Some(Some(4)),
        ..Mock::default()
    })
    .await;
    let limits = ReadLimits {
        page_size: 3,
        ..ReadLimits::default()
    };
    let result = copy(&pool, &fx, &base, &limits).await.unwrap();
    // Comment 3 has no text but an unmatched author, so its note is stored.
    assert_eq!(result, full_counts(2, 0, 1, 1, 0));
    cleanup(&pool, &[fx]).await;
}

/// Every way a read can fail leaves the earlier copies exactly as they were and
/// names the reason.
#[tokio::test]
async fn a_failing_read_changes_nothing_and_says_why() {
    let pool = test_pool().await;
    let fx = fixture(&pool, "Owner").await;
    add_native(&pool, &fx).await;
    run(&pool, &fx, &[], &[public("1", "One"), public("2", "Two")]).await;
    let before = rows(&pool, &fx).await;
    let thread = |n: usize| -> Vec<Value> { (0..n).map(|i| jira_comment(i, "text")).collect() };
    let big = |bytes: usize| -> Vec<Value> { vec![jira_comment(0, &"y".repeat(bytes))] };
    let small = ReadLimits {
        page_bytes: 4_000,
        text_bytes: 3_000,
        max_comments: 50,
        ..ReadLimits::default()
    };
    let cases: Vec<(&str, Mock, ReadLimits, &str)> = vec![
        (
            "one comment over the page cap",
            Mock {
                comments: big(5_000),
                ..Mock::default()
            },
            small.clone(),
            "larger than",
        ),
        (
            "text cap",
            Mock {
                comments: (0..4).map(|i| jira_comment(i, &"z".repeat(900))).collect(),
                ..Mock::default()
            },
            ReadLimits {
                page_bytes: 100_000,
                ..small.clone()
            },
            "more text than",
        ),
        (
            "too many comments",
            Mock {
                comments: thread(60),
                ..Mock::default()
            },
            ReadLimits {
                page_bytes: 100_000,
                text_bytes: 100_000,
                ..small.clone()
            },
            "more than 50 comments",
        ),
        (
            "no progress",
            Mock {
                comments: thread(30),
                ignore_start: true,
                total: Some(Some(45)),
                max_items: Some(10),
                ..Mock::default()
            },
            ReadLimits {
                page_bytes: 100_000,
                text_bytes: 100_000,
                ..small.clone()
            },
            "did not return all comments",
        ),
        (
            "fewer than the reported total",
            Mock {
                comments: thread(30),
                total: Some(Some(31)),
                ..Mock::default()
            },
            ReadLimits {
                page_bytes: 100_000,
                text_bytes: 100_000,
                ..small.clone()
            },
            "did not return all comments",
        ),
        (
            "error halfway",
            Mock {
                comments: thread(30),
                max_items: Some(10),
                fail_from: Some(2),
                ..Mock::default()
            },
            ReadLimits {
                page_bytes: 100_000,
                text_bytes: 100_000,
                ..small.clone()
            },
            "HTTP 500",
        ),
    ];
    for (name, mock, limits, expected) in cases {
        let (base, _) = serve_mock(mock).await;
        let err = copy(&pool, &fx, &base, &limits).await.unwrap_err();
        let message = fixed_text(err);
        assert!(message.contains(expected), "{name}: {message}");
        if name != "error halfway" {
            assert!(message.contains("none of"), "{name}: {message}");
        }
        assert_eq!(rows(&pool, &fx).await, before, "{name}");
    }
    cleanup(&pool, &[fx]).await;
}

// ---- Archived targets and permissions ----

async fn archive(pool: &PgPool, fx: &Fixture, what: &str) {
    let sql = match what {
        "project" => {
            "UPDATE projects SET archived_at = now()
             WHERE id = (SELECT project_id FROM issues WHERE id = $1)"
        }
        _ => "UPDATE issues SET archived_at = now() WHERE id = $1",
    };
    sqlx::query(sql)
        .bind(fx.issue_id)
        .execute(pool)
        .await
        .unwrap();
}

#[tokio::test]
async fn the_route_refuses_an_archived_project_or_issue() {
    for what in ["project", "issue"] {
        let pool = test_pool().await;
        let fx = fixture(&pool, "Owner").await;
        approve_sites(&pool, &fx, &[SITE]).await;
        mark_imported(
            &pool,
            &fx,
            Some("KEY-1"),
            Some(&format!("jira:{SITE}:10001")),
        )
        .await;
        archive(&pool, &fx, what).await;
        let app = test_router(pool.clone());
        json_request(
            &app,
            &fx.token,
            Method::POST,
            &format!("/api/v1/workspaces/{}/sync/jira/comments", fx.workspace_id),
            request(fx.issue_id),
            StatusCode::NOT_FOUND,
        )
        .await;
        cleanup(&pool, &[fx]).await;
    }
}

#[tokio::test]
async fn a_target_archived_between_the_read_and_the_write_is_refused() {
    for what in ["project", "issue"] {
        let pool = test_pool().await;
        let fx = fixture(&pool, "Owner").await;
        run(&pool, &fx, &[], &[public("1", "One")]).await;
        let before = rows(&pool, &fx).await;
        // The fake Jira archives the target while it answers.
        let sql = match what {
            "project" => {
                "UPDATE projects SET archived_at = now()
                 WHERE id = (SELECT project_id FROM issues WHERE id = $1)"
            }
            _ => "UPDATE issues SET archived_at = now() WHERE id = $1",
        };
        let (base, _) = serve_mock(Mock {
            comments: vec![jira_comment(5, "new")],
            archive: Some((pool.clone(), sql, fx.issue_id)),
            ..Mock::default()
        })
        .await;
        let err = copy(&pool, &fx, &base, &ReadLimits::default())
            .await
            .unwrap_err();
        assert!(
            matches!(err, kanbrix_api::common::error::AppError::NotFound(_)),
            "{what}: {err:?}"
        );
        assert_eq!(rows(&pool, &fx).await, before, "{what}");
        cleanup(&pool, &[fx]).await;
    }
}

#[tokio::test]
async fn an_admin_whose_workspace_denies_manage_integrations_gets_403() {
    let pool = test_pool().await;
    let admin = fixture(&pool, "Admin").await;
    sqlx::query(
        "INSERT INTO configuration_revisions(workspace_id, revision, configuration)
         VALUES ($1, 1, '{\"restrictions\": {\"Admin\": [\"manage_integrations\"]}}')",
    )
    .bind(admin.workspace_id)
    .execute(&pool)
    .await
    .unwrap();
    let app = test_router(pool.clone());
    let body = json_request(
        &app,
        &admin.token,
        Method::POST,
        &format!(
            "/api/v1/workspaces/{}/sync/jira/comments",
            admin.workspace_id
        ),
        request(admin.issue_id),
        StatusCode::FORBIDDEN,
    )
    .await;
    assert!(
        body.to_string()
            .contains("Your organization restricts this action"),
        "{body}"
    );
    cleanup(&pool, &[admin]).await;
}

/// The import locks the project and then updates issues. A comment copy locks in
/// that order too, so the two never wait for each other in a circle.
#[tokio::test]
async fn a_copy_and_a_project_then_issue_transaction_both_finish() {
    let pool = test_pool().await;
    let fx = fixture(&pool, "Owner").await;
    let project: Uuid = sqlx::query_scalar("SELECT project_id FROM issues WHERE id = $1")
        .bind(fx.issue_id)
        .fetch_one(&pool)
        .await
        .unwrap();
    let (base, _) = serve_mock(Mock {
        comments: vec![jira_comment(1, "text")],
        ..Mock::default()
    })
    .await;
    let mut holder = pool.begin().await.unwrap();
    let pid: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
        .fetch_one(&mut *holder)
        .await
        .unwrap();
    sqlx::query("SELECT id FROM projects WHERE id = $1 FOR UPDATE")
        .bind(project)
        .fetch_one(&mut *holder)
        .await
        .unwrap();
    let limits = ReadLimits::default();
    let copying = copy(&pool, &fx, &base, &limits);
    let importing = async {
        // The copy is waiting for the project; now the holder touches the issue.
        wait_until_blocked_by(&pool, pid, 1).await;
        sqlx::query("UPDATE issues SET title = 'Renamed' WHERE id = $1")
            .bind(fx.issue_id)
            .execute(&mut *holder)
            .await
            .unwrap();
        holder.commit().await.unwrap();
    };
    let (copied, ()) = tokio::join!(copying, importing);
    assert_eq!(copied.unwrap().imported, 1);
    cleanup(&pool, &[fx]).await;
}

fn comment_page(total: Option<usize>, ids: std::ops::Range<usize>) -> Value {
    let mut page = json!({"comments": ids.map(|n| jira_comment(n, "text")).collect::<Vec<_>>()});
    if let Some(total) = total {
        page["total"] = json!(total);
    }
    page
}

/// A later page that drops or lowers the total must not turn a partial read
/// into a complete one that deletes the comments it did not return.
#[tokio::test]
async fn a_later_page_cannot_lower_the_requirement_and_delete_what_was_not_read() {
    let pool = test_pool().await;
    let fx = fixture(&pool, "Owner").await;
    let ids = [10_000, 10_001, 10_002];
    for id in ids {
        run(&pool, &fx, &[], &[public(&id.to_string(), "kept")]).await;
    }
    add_native(&pool, &fx).await;
    let before = rows(&pool, &fx).await;
    let limits = ReadLimits {
        page_size: 2,
        ..ReadLimits::default()
    };
    for second in [
        comment_page(None, 0..0),
        comment_page(Some(2), 0..0),
        comment_page(Some(2), 0..2),
    ] {
        let (base, _) = serve_mock(Mock {
            pages: vec![comment_page(Some(3), 0..2), second],
            ..Mock::default()
        })
        .await;
        let err = copy(&pool, &fx, &base, &limits).await.unwrap_err();
        assert!(
            fixed_text(err).contains("did not return all comments"),
            "the read is incomplete"
        );
        assert_eq!(rows(&pool, &fx).await, before);
    }
    cleanup(&pool, &[fx]).await;
}

/// A comment that Jira now returns without any content loses its earlier copy.
#[tokio::test]
async fn a_comment_edited_to_empty_in_jira_loses_its_copy_and_counts_as_empty() {
    let pool = test_pool().await;
    let fx = fixture(&pool, "Owner").await;
    let app = test_router(pool.clone());
    let who = reader(&pool, &fx).await;
    add_native(&pool, &fx).await;
    let members = [Member {
        user_id: fx.user_id,
        name: "Endpoint Test User".into(),
        email: format!("{}@endpoint-test.invalid", fx.user_id),
    }];
    let matched = || Some(person("a", "Endpoint Test User", None));
    let stored = run(
        &pool,
        &fx,
        &members,
        &[
            comment("1", matched(), Some("<p>Confidential draft</p>")),
            public("2", "Two"),
        ],
    )
    .await;
    assert_eq!(stored, counts(2, 0, 0));
    assert_eq!(visible_bodies(&app, &who, &fx).await.len(), 3);

    // Comment 1 is now empty (and so is a new, never copied comment 3).
    let result = run(
        &pool,
        &fx,
        &members,
        &[
            comment("1", matched(), None),
            public("2", "Two"),
            comment("3", matched(), None),
        ],
    )
    .await;
    assert_eq!(result, full_counts(0, 1, 0, 2, 0));
    let seen = visible_bodies(&app, &who, &fx).await;
    assert!(
        seen.iter().all(|body| !body.contains("Confidential")),
        "{seen:?}"
    );
    assert_eq!(seen.len(), 2, "{seen:?}");
    assert!(seen.iter().any(|body| body.contains("Native")));
    assert_eq!(
        external_ids(&pool, &fx).await,
        [Some("2".to_string()), None]
    );
    cleanup(&pool, &[fx]).await;
    drop_reader(&pool, &who).await;
}

// ---- Files embedded in restricted comments ----

fn with_media(mut comment: JiraComment, names: &[&str]) -> JiraComment {
    comment.media = names.iter().map(|name| name.to_string()).collect();
    comment
}

fn with_media_restricted(id: &str, names: &[&str]) -> JiraComment {
    with_media(restricted_comment(id, None), names)
}

#[tokio::test]
async fn files_named_only_in_restricted_comments_are_reported_apart_from_shared_ones() {
    let pool = test_pool().await;
    let fx = fixture(&pool, "Owner").await;
    sqlx::query("UPDATE issues SET description = $2 WHERE id = $1")
        .bind(fx.issue_id)
        .bind(format!(
            "<p>{}</p>",
            kanbrix_api::domain::workspaces::jira_adf::attachment_placeholder("in-description.png")
        ))
        .execute(&pool)
        .await
        .unwrap();
    let result = run(
        &pool,
        &fx,
        &[],
        &[
            with_media(public("1", "Shown"), &["in-public.png"]),
            with_media_restricted("2", &["plan.pdf", "in-public.png", "in-description.png"]),
            with_media_restricted("3", &["plan.pdf", "other.png"]),
        ],
    )
    .await;
    assert_eq!(result.restricted_files, ["other.png", "plan.pdf"]);
    assert_eq!(
        result.restricted_files_also_public,
        ["in-description.png", "in-public.png"]
    );
    cleanup(&pool, &[fx]).await;
}

#[tokio::test]
async fn a_comment_both_public_and_restricted_names_its_files_as_restricted() {
    let pool = test_pool().await;
    let fx = fixture(&pool, "Owner").await;
    let result = run(
        &pool,
        &fx,
        &[],
        &[
            with_media(public("1", "Shown"), &["x.png"]),
            with_media_restricted("1", &["y.png"]),
        ],
    )
    .await;
    assert_eq!(result.restricted_files, ["y.png"]);
    assert!(result.restricted_files_also_public.is_empty());
    cleanup(&pool, &[fx]).await;
}

#[tokio::test]
async fn embedded_file_names_come_from_the_adf_of_restricted_and_public_comments() {
    let pool = test_pool().await;
    let fx = fixture(&pool, "Owner").await;
    let media = |name: &str| {
        json!({"type": "mediaSingle", "content": [
            {"type": "media", "attrs": {"type": "file", "id": "m", "alt": name}}
        ]})
    };
    let mut secret = jira_comment(1, "secret");
    secret["visibility"] = json!({"type": "role", "value": "Developers"});
    secret["body"] =
        json!({"type": "doc", "version": 1, "content": [media("plan.pdf"), media("both.png")]});
    let mut open = jira_comment(2, "open");
    open["body"] = json!({"type": "doc", "version": 1, "content": [media("both.png")]});
    let (base, _) = serve_mock(Mock {
        comments: vec![secret, open],
        ..Mock::default()
    })
    .await;
    let result = copy(&pool, &fx, &base, &ReadLimits::default())
        .await
        .unwrap();
    assert_eq!(result.restricted_files, ["plan.pdf"]);
    assert_eq!(result.restricted_files_also_public, ["both.png"]);
    cleanup(&pool, &[fx]).await;
}

// ---- Names of restricted files ----

fn file_node(attrs: serde_json::Value) -> serde_json::Value {
    json!({"type": "mediaSingle", "content": [{"type": "media", "attrs": attrs}]})
}

fn named_file(name: &str) -> serde_json::Value {
    file_node(json!({"type": "file", "id": "f", "alt": name}))
}

fn with_body(mut comment: serde_json::Value, nodes: Vec<serde_json::Value>) -> serde_json::Value {
    comment["body"] = json!({"type": "doc", "version": 1, "content": nodes});
    comment
}

fn restricted_json(mut comment: serde_json::Value) -> serde_json::Value {
    comment["visibility"] = json!({"type": "role", "value": "Developers"});
    comment
}

#[tokio::test]
async fn every_occurrence_of_a_restricted_id_contributes_its_file_names() {
    let pool = test_pool().await;
    let fx = fixture(&pool, "Owner").await;
    // Folding a list that already holds the comment twice, restricted both times.
    let result = run(
        &pool,
        &fx,
        &[],
        &[
            with_media_restricted("1", &["a.pdf"]),
            with_media_restricted("1", &["b.pdf"]),
            with_media(public("1", "shown"), &["c.pdf"]),
        ],
    )
    .await;
    assert_eq!(result.restricted_files, ["a.pdf", "b.pdf"]);
    cleanup(&pool, &[fx]).await;

    // The same read, page by page: the id is restricted once with A, later with B.
    let fx = fixture(&pool, "Owner").await;
    let limits = ReadLimits {
        page_size: 1,
        ..ReadLimits::default()
    };
    let first = restricted_json(with_body(jira_comment(1, "x"), vec![named_file("a.pdf")]));
    let again = restricted_json(with_body(jira_comment(1, "x"), vec![named_file("b.pdf")]));
    let (base, _) = serve_mock(Mock {
        pages: vec![
            json!({"total": 2, "comments": [first]}),
            json!({"total": 2, "comments": [again, jira_comment(2, "other")]}),
        ],
        ..Mock::default()
    })
    .await;
    let result = copy(&pool, &fx, &base, &limits).await.unwrap();
    assert_eq!(result.restricted_files, ["a.pdf", "b.pdf"]);
    cleanup(&pool, &[fx]).await;
}

#[tokio::test]
async fn an_external_image_is_no_evidence_that_a_file_is_public() {
    let pool = test_pool().await;
    let fx = fixture(&pool, "Owner").await;
    let external = file_node(
        json!({"type": "external", "url": "https://example.test/x.png", "alt": "plan.pdf"}),
    );
    let secret = restricted_json(with_body(
        jira_comment(1, "x"),
        vec![named_file("plan.pdf")],
    ));
    let open = with_body(jira_comment(2, "x"), vec![external]);
    let (base, _) = serve_mock(Mock {
        comments: vec![secret, open],
        ..Mock::default()
    })
    .await;
    let result = copy(&pool, &fx, &base, &ReadLimits::default())
        .await
        .unwrap();
    assert_eq!(result.restricted_files, ["plan.pdf"]);
    assert!(result.restricted_files_also_public.is_empty());
    cleanup(&pool, &[fx]).await;
}

#[tokio::test]
async fn a_restricted_file_without_a_name_is_reported_with_the_names_used_publicly() {
    let pool = test_pool().await;
    let fx = fixture(&pool, "Owner").await;
    sqlx::query("UPDATE issues SET description = $2 WHERE id = $1")
        .bind(fx.issue_id)
        .bind(format!(
            "<p>{}</p>",
            kanbrix_api::domain::workspaces::jira_adf::attachment_placeholder("in-description.png")
        ))
        .execute(&pool)
        .await
        .unwrap();
    let nameless = restricted_json(with_body(
        jira_comment(1, "x"),
        vec![file_node(json!({"type": "file", "id": "no-name"}))],
    ));
    let open = with_body(jira_comment(2, "x"), vec![named_file("in-public.png")]);
    let (base, _) = serve_mock(Mock {
        comments: vec![nameless, open],
        ..Mock::default()
    })
    .await;
    let result = copy(&pool, &fx, &base, &ReadLimits::default())
        .await
        .unwrap();
    assert!(result.restricted_unnamed);
    assert!(result.restricted_files.is_empty());
    assert_eq!(result.public_files, ["in-description.png", "in-public.png"]);

    // An external image without a name is no file; a nameless file in a public
    // comment is not a restricted one. Neither raises the flag.
    let external = restricted_json(with_body(
        jira_comment(1, "x"),
        vec![file_node(
            json!({"type": "external", "url": "https://example.test/x.png"}),
        )],
    ));
    let public_nameless = with_body(
        jira_comment(2, "x"),
        vec![file_node(json!({"type": "file", "id": "no-name"}))],
    );
    let (base, _) = serve_mock(Mock {
        comments: vec![external, public_nameless],
        ..Mock::default()
    })
    .await;
    let result = copy(&pool, &fx, &base, &ReadLimits::default())
        .await
        .unwrap();
    assert!(!result.restricted_unnamed);
    assert!(result.public_files.is_empty());
    cleanup(&pool, &[fx]).await;
}

#[tokio::test]
async fn the_names_used_publicly_are_reported_whenever_a_restricted_comment_embeds_a_file() {
    let pool = test_pool().await;
    let fx = fixture(&pool, "Owner").await;
    let secret = restricted_json(with_body(
        jira_comment(1, "x"),
        vec![named_file("Quarterly numbers")],
    ));
    let open = with_body(jira_comment(2, "x"), vec![named_file("in-public.png")]);
    let (base, _) = serve_mock(Mock {
        comments: vec![secret, open],
        ..Mock::default()
    })
    .await;
    let result = copy(&pool, &fx, &base, &ReadLimits::default())
        .await
        .unwrap();
    assert!(!result.restricted_unnamed);
    assert_eq!(result.restricted_files, ["Quarterly numbers"]);
    assert_eq!(result.public_files, ["in-public.png"]);

    // Without a file in a restricted comment there is nothing to tell apart.
    let plain = restricted_json(with_body(jira_comment(1, "x"), vec![]));
    let open = with_body(jira_comment(2, "x"), vec![named_file("in-public.png")]);
    let (base, _) = serve_mock(Mock {
        comments: vec![plain, open],
        ..Mock::default()
    })
    .await;
    let result = copy(&pool, &fx, &base, &ReadLimits::default())
        .await
        .unwrap();
    assert!(result.public_files.is_empty());
    cleanup(&pool, &[fx]).await;
}

/// Every kind of link an earlier run made is recognised by the attachment it
/// points to, whatever the visible name or alt says.
#[tokio::test]
async fn links_made_earlier_are_recognised_by_attachment_id_for_images_files_and_videos() {
    let pool = test_pool().await;
    let fx = fixture(&pool, "Owner").await;
    let mut ids = Vec::new();
    for name in ["shot.png", "spec.pdf", "clip.mp4", "other-issue.png"] {
        let id = Uuid::new_v4();
        sqlx::query(
            "INSERT INTO attachments(id,issue_id,uploader_id,storage_key,filename,content_type,size,external_id)
             VALUES($1,$2,$3,$4,$5,'application/octet-stream',1,$6)",
        )
        .bind(id)
        .bind(fx.issue_id)
        .bind(fx.user_id)
        .bind(id.to_string())
        .bind(name)
        .bind(format!("ext-{name}"))
        .execute(&pool)
        .await
        .unwrap();
        ids.push(id);
    }
    let url = |id: Uuid| {
        format!(
            "/api/v1/issues/{}/attachments/{id}?inline=true",
            fx.issue_id
        )
    };
    let elsewhere = format!(
        "/api/v1/issues/{}/attachments/{}?inline=true",
        Uuid::new_v4(),
        ids[3]
    );
    sqlx::query("UPDATE issues SET description = $2 WHERE id = $1")
        .bind(fx.issue_id)
        .bind(format!(
            "<p><img src=\"{}\" alt=\"a different alt\"></p>\
             <p><a href=\"{}\">a different label</a></p>\
             <p><video controls src=\"{}\"></video></p>\
             <p><video controls src=\"{elsewhere}\"></video></p>\
             <p><img src=\"https://example.test/x.png\" alt=\"external.png\"></p>",
            url(ids[0]),
            url(ids[1]),
            url(ids[2]),
        ))
        .execute(&pool)
        .await
        .unwrap();
    let result = run(
        &pool,
        &fx,
        &[],
        &[with_media_restricted(
            "1",
            &[
                "shot.png",
                "spec.pdf",
                "clip.mp4",
                "other-issue.png",
                "plan.pdf",
                "external.png",
            ],
        )],
    )
    .await;
    assert_eq!(
        result.restricted_files,
        ["external.png", "other-issue.png", "plan.pdf"]
    );
    assert_eq!(
        result.restricted_files_also_public,
        ["clip.mp4", "shot.png", "spec.pdf"]
    );
    cleanup(&pool, &[fx]).await;
}
