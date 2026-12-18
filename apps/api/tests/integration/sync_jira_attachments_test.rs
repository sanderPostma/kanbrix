use super::support::{
    approve_sites, cleanup, fixture, json_request, mark_imported, test_pool, test_router, Fixture,
    ScratchStorage,
};
use axum::http::{Method, StatusCode};
use kanbrix_api::common::error::AppError;
use kanbrix_api::domain::workspaces::jira_adf::attachment_placeholder;
use kanbrix_api::domain::workspaces::jira_attachments::{
    copy_attachments_of_issue as copy_job, CopyJob, ImportAttachmentsResponse, SourceAttachment,
};
use kanbrix_api::domain::workspaces::jira_content::JiraFetchError;
use serde_json::json;
use sqlx::PgPool;
use uuid::Uuid;

fn source(id: &str, filename: &str, size: i64) -> SourceAttachment {
    SourceAttachment {
        id: id.into(),
        filename: filename.into(),
        size,
        mime_type: None,
    }
}

async fn description(pool: &PgPool, fx: &Fixture) -> String {
    sqlx::query_scalar("SELECT description FROM issues WHERE id=$1")
        .bind(fx.issue_id)
        .fetch_one(pool)
        .await
        .unwrap()
}

/// Copies `attachments` of the fixture's issue as the route does once Jira has
/// listed the issue's files: `all` is that list (the requested files when empty).
async fn copy_attachments_of_issue<F, Fut>(
    pool: &PgPool,
    issue_id: Uuid,
    importer: Uuid,
    attachments: &[SourceAttachment],
    all: &[SourceAttachment],
    max_bytes: usize,
    download: F,
) -> Result<ImportAttachmentsResponse, AppError>
where
    F: FnMut(String) -> Fut,
    Fut: std::future::Future<Output = Download>,
{
    let workspace_id: Uuid = sqlx::query_scalar(
        "SELECT p.workspace_id FROM issues i JOIN projects p ON p.id = i.project_id WHERE i.id = $1",
    )
    .bind(issue_id)
    .fetch_one(pool)
    .await
    .unwrap();
    let requested: Vec<String> = attachments.iter().map(|file| file.id.clone()).collect();
    copy_job(
        pool,
        &CopyJob {
            workspace_id,
            issue_id,
            importer,
            listed: if all.is_empty() { attachments } else { all },
            requested: &requested,
            max_bytes,
        },
        download,
    )
    .await
}

type Download = Result<(bytes::Bytes, Option<String>), JiraFetchError>;

fn ok_file(content: &'static [u8], content_type: Option<&str>) -> Download {
    Ok((
        bytes::Bytes::from_static(content),
        content_type.map(str::to_owned),
    ))
}

#[tokio::test]
async fn attachments_are_stored_once() {
    let _storage = ScratchStorage::new().await;
    let pool = test_pool().await;
    let fx = fixture(&pool, "Owner").await;
    let special = "Q&A <1>.png";
    let attachments = vec![
        source("10", "a.png", 3),
        source("11", "spec.pdf", 3),
        source("12", special, 3),
        source("13", "c.png", 3),
    ];
    let download = |id: String| async move {
        match id.as_str() {
            "10" => ok_file(b"PNG", Some("image/png")),
            "11" => ok_file(b"PDF", None),
            _ => ok_file(b"PNG", Some("image/png; charset=binary")),
        }
    };
    let first = copy_attachments_of_issue(
        &pool,
        fx.issue_id,
        fx.user_id,
        &attachments,
        &[],
        1024,
        download,
    )
    .await
    .unwrap();
    assert_eq!(
        (first.imported, first.skipped, first.failed.len()),
        (4, 0, 0)
    );

    let stored: Vec<(Uuid, String, String, i64)> = sqlx::query_as(
        "SELECT id, filename, content_type, size FROM attachments
         WHERE issue_id=$1 AND external_id IS NOT NULL ORDER BY external_id",
    )
    .bind(fx.issue_id)
    .fetch_all(&pool)
    .await
    .unwrap();
    assert_eq!(stored.len(), 4);
    assert_eq!(stored[0].1, "a.png");
    assert_eq!(stored[0].2, "image/png");
    assert_eq!(stored[1].2, "application/pdf");
    assert_eq!(stored[2].2, "image/png");
    assert_eq!(stored[0].3, 3);

    // A second run copies nothing and changes nothing.
    let never = |_: String| async { panic!("already copied files must not be downloaded") };
    let second = copy_attachments_of_issue(
        &pool,
        fx.issue_id,
        fx.user_id,
        &attachments,
        &[],
        1024,
        never,
    )
    .await
    .unwrap();
    assert_eq!(
        (second.imported, second.skipped, second.failed.len()),
        (0, 4, 0)
    );
    let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM attachments WHERE issue_id=$1")
        .bind(fx.issue_id)
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(count, 4);

    cleanup(&pool, &[fx]).await;
}

#[tokio::test]
async fn oversized_and_missing_files_fail_individually() {
    let _storage = ScratchStorage::new().await;
    let pool = test_pool().await;
    let fx = fixture(&pool, "Owner").await;
    let attachments = vec![
        source("1", "big.zip", 5000),
        source("2", "gone.png", 3),
        source("3", "grew.bin", 3),
        source("4", "fine.txt", 4),
    ];
    let result = copy_attachments_of_issue(
        &pool,
        fx.issue_id,
        fx.user_id,
        &attachments,
        &[],
        1024,
        |id: String| async move {
            match id.as_str() {
                "1" => panic!("oversized files must not be downloaded"),
                "2" => Err(JiraFetchError::Http(404, "not found".into())),
                "3" => Err(JiraFetchError::Http(413, "too large".into())),
                _ => ok_file(b"text", Some("text/plain")),
            }
        },
    )
    .await
    .unwrap();
    assert_eq!((result.imported, result.skipped), (1, 0));
    let failed: Vec<(&str, &str)> = result
        .failed
        .iter()
        .map(|f| (f.filename.as_str(), f.reason.as_str()))
        .collect();
    assert_eq!(failed.len(), 3);
    assert_eq!(failed[0].0, "big.zip");
    assert!(failed[0].1.contains("larger"), "{}", failed[0].1);
    assert_eq!(failed[1].0, "gone.png");
    assert!(failed[1].1.contains("404"), "{}", failed[1].1);
    assert_eq!(failed[2].0, "grew.bin");
    assert!(failed[2].1.contains("larger"), "{}", failed[2].1);
    let names: Vec<String> =
        sqlx::query_scalar("SELECT filename FROM attachments WHERE issue_id=$1")
            .bind(fx.issue_id)
            .fetch_all(&pool)
            .await
            .unwrap();
    assert_eq!(names, vec!["fine.txt".to_string()]);
    cleanup(&pool, &[fx]).await;
}

#[tokio::test]
async fn rate_limit_aborts_and_retry_skips_copied_files() {
    let _storage = ScratchStorage::new().await;
    let pool = test_pool().await;
    let fx = fixture(&pool, "Owner").await;
    let attachments = vec![source("1", "a.txt", 1), source("2", "b.txt", 1)];
    let err = copy_attachments_of_issue(
        &pool,
        fx.issue_id,
        fx.user_id,
        &attachments,
        &[],
        1024,
        |id: String| async move {
            if id == "1" {
                ok_file(b"a", Some("text/plain"))
            } else {
                Err(JiraFetchError::RateLimited {
                    retry_after_secs: Some(5),
                })
            }
        },
    )
    .await
    .unwrap_err();
    assert!(matches!(
        err,
        AppError::RateLimited {
            retry_after_secs: Some(5)
        }
    ));
    let retry = copy_attachments_of_issue(
        &pool,
        fx.issue_id,
        fx.user_id,
        &attachments,
        &[],
        1024,
        |id: String| async move {
            assert_eq!(id, "2", "the copied file must not be downloaded again");
            ok_file(b"b", Some("text/plain"))
        },
    )
    .await
    .unwrap();
    assert_eq!((retry.imported, retry.skipped), (1, 1));
    cleanup(&pool, &[fx]).await;
}

fn attachment_request(issue_id: Uuid) -> serde_json::Value {
    json!({
        "base_url": "https://example.atlassian.net",
        "email": "jane@example.test",
        "token": "fixture",
        "issue_id": issue_id,
        "attachments": [{"id": "1", "filename": "a.png", "size": 3, "mime_type": "image/png"}],
    })
}

#[tokio::test]
async fn attachment_route_rejects_issue_from_another_workspace() {
    let pool = test_pool().await;
    let owner = fixture(&pool, "Owner").await;
    let other = fixture(&pool, "Owner").await;
    let app = test_router(pool.clone());
    json_request(
        &app,
        &owner.token,
        Method::POST,
        &format!(
            "/api/v1/workspaces/{}/sync/jira/attachments",
            owner.workspace_id
        ),
        attachment_request(other.issue_id),
        StatusCode::NOT_FOUND,
    )
    .await;
    cleanup(&pool, &[owner, other]).await;
}

#[tokio::test]
async fn attachment_route_requires_manage_integrations() {
    let pool = test_pool().await;
    let member = fixture(&pool, "Member").await;
    let app = test_router(pool.clone());
    json_request(
        &app,
        &member.token,
        Method::POST,
        &format!(
            "/api/v1/workspaces/{}/sync/jira/attachments",
            member.workspace_id
        ),
        attachment_request(member.issue_id),
        StatusCode::FORBIDDEN,
    )
    .await;
    cleanup(&pool, &[member]).await;
}

// Loopback literals: never resolved and never reachable, so a route test that
// gets past the checks it exercises stops at the public-address check instead of
// contacting a Jira site.
const SITE: &str = "https://127.0.0.1:9";
const OTHER_SITE: &str = "https://127.0.0.2:9";

async fn post_attachments(pool: &PgPool, fx: &Fixture, expected: StatusCode) -> serde_json::Value {
    let mut body = attachment_request(fx.issue_id);
    body["base_url"] = json!(SITE);
    json_request(
        &test_router(pool.clone()),
        &fx.token,
        Method::POST,
        &format!(
            "/api/v1/workspaces/{}/sync/jira/attachments",
            fx.workspace_id
        ),
        body,
        expected,
    )
    .await
}

async fn copy_attachments_is_refused(pool: &PgPool, fx: &Fixture) {
    let body = post_attachments(pool, fx, StatusCode::BAD_REQUEST).await;
    assert!(
        body.to_string()
            .contains("This issue was not imported from that Jira issue"),
        "unexpected body: {body}"
    );
}

#[tokio::test]
async fn attachment_route_rejects_a_manually_created_issue() {
    let pool = test_pool().await;
    let fx = fixture(&pool, "Owner").await;
    approve_sites(&pool, &fx, &[SITE]).await;
    copy_attachments_is_refused(&pool, &fx).await;
    mark_imported(&pool, &fx, Some("KEY-1"), None).await;
    copy_attachments_is_refused(&pool, &fx).await;
    cleanup(&pool, &[fx]).await;
}

#[tokio::test]
async fn attachment_route_rejects_an_issue_imported_from_another_approved_site() {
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
    copy_attachments_is_refused(&pool, &fx).await;
    cleanup(&pool, &[fx]).await;
}

#[tokio::test]
async fn attachment_route_accepts_an_issue_imported_from_that_site_under_any_key() {
    let pool = test_pool().await;
    let fx = fixture(&pool, "Owner").await;
    approve_sites(&pool, &fx, &[SITE]).await;
    mark_imported(
        &pool,
        &fx,
        Some("KEY-7"),
        Some(&format!("jira:{SITE}:10001")),
    )
    .await;
    // Past the binding check, the loopback site is refused before any request.
    let body = post_attachments(&pool, &fx, StatusCode::FORBIDDEN).await;
    assert!(body.to_string().contains("public addresses"), "{body}");
    cleanup(&pool, &[fx]).await;
}

#[tokio::test]
async fn a_requested_file_that_is_not_on_the_issues_list_is_refused() {
    let _storage = ScratchStorage::new().await;
    let pool = test_pool().await;
    let fx = fixture(&pool, "Owner").await;
    let listed = vec![source("1", "shot.png", 1)];
    let requested = vec![
        source("9", "shot.png", 1),
        source("1", "other-name.png", 99),
    ];
    let result = copy_attachments_of_issue(
        &pool,
        fx.issue_id,
        fx.user_id,
        &requested,
        &listed,
        1024,
        |id: String| async move {
            assert_eq!(
                id, "1",
                "a file that is not on the list is never downloaded"
            );
            ok_file(b"x", Some("image/png"))
        },
    )
    .await
    .unwrap();
    assert_eq!(result.imported, 1);
    assert_eq!(result.failed.len(), 1);
    assert_eq!(result.failed[0].filename, "9");
    assert_eq!(
        result.failed[0].reason,
        "Not attached to this issue in Jira"
    );
    // Name, size and type come from the list, not from the request.
    let stored: Vec<(String, i64, String)> =
        sqlx::query_as("SELECT filename, size, content_type FROM attachments WHERE issue_id=$1")
            .bind(fx.issue_id)
            .fetch_all(&pool)
            .await
            .unwrap();
    assert_eq!(
        stored,
        [("shot.png".to_string(), 1, "image/png".to_string())]
    );
    cleanup(&pool, &[fx]).await;
}

#[tokio::test]
async fn an_invalid_attachment_id_gets_its_own_message_and_is_never_requested() {
    let _storage = ScratchStorage::new().await;
    let pool = test_pool().await;
    let fx = fixture(&pool, "Owner").await;
    let files = vec![
        source("../etc/passwd", "bad.png", 1),
        source("2", "ok.png", 1),
    ];
    let result = copy_attachments_of_issue(
        &pool,
        fx.issue_id,
        fx.user_id,
        &files,
        &[],
        1024,
        |id: String| async move {
            assert_ne!(id, "../etc/passwd", "an invalid id must not be requested");
            ok_file(b"x", Some("image/png"))
        },
    )
    .await
    .unwrap();
    assert_eq!(result.imported, 1);
    assert_eq!(result.failed.len(), 1);
    assert_eq!(result.failed[0].filename, "bad.png");
    assert_eq!(
        result.failed[0].reason,
        "Jira gave an invalid attachment id"
    );
    cleanup(&pool, &[fx]).await;
}

// ---- Archived targets and files that belong to the issue ----

use axum::{
    extract::{Path as AxPath, Query, State},
    response::IntoResponse,
    routing::get,
    Json, Router,
};
use kanbrix_api::domain::workspaces::jira_attachments::{
    copy_attachments_from_jira, AttachmentTarget, RequestedFile,
};
use kanbrix_api::domain::workspaces::jira_content::JiraAuth;
use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

const AUTH: JiraAuth = JiraAuth {
    email: None,
    token: "fixture",
};

/// A fake Jira with one issue: its attachment list and the file contents.
struct Jira {
    key: String,
    list: Vec<serde_json::Value>,
    /// Answer the issue request with this status.
    list_status: Option<u16>,
    /// Answer every download with this status.
    content_status: Option<u16>,
    content_type: &'static str,
    /// Run this statement (bound to the Kanbrix issue id) on the first download.
    on_download: Option<(PgPool, &'static str, Uuid)>,
    on_list: Option<(PgPool, &'static str, Uuid)>,
    list_hits: AtomicUsize,
    downloads: std::sync::Mutex<Vec<String>>,
}

impl Jira {
    fn new(key: &str, files: &[(&str, &str)]) -> Self {
        Jira {
            key: key.to_string(),
            list: files
                .iter()
                .map(|(id, name)| {
                    json!({"id": id, "filename": name, "size": 1, "mimeType": "image/png"})
                })
                .collect(),
            list_status: None,
            content_status: None,
            content_type: "image/png",
            on_download: None,
            on_list: None,
            list_hits: AtomicUsize::new(0),
            downloads: Default::default(),
        }
    }
}

impl Jira {
    /// A Jira whose list is given as it arrives, entries without an id included.
    fn raw(key: &str, list: Vec<serde_json::Value>) -> Self {
        Jira {
            list,
            ..Jira::new(key, &[])
        }
    }
}

async fn jira_issue(
    State(jira): State<Arc<Jira>>,
    AxPath(key): AxPath<String>,
    Query(params): Query<HashMap<String, String>>,
) -> axum::response::Response {
    jira.list_hits.fetch_add(1, Ordering::SeqCst);
    assert_eq!(params["fields"], "attachment");
    if let Some((pool, sql, issue)) = &jira.on_list {
        sqlx::query(*sql).bind(issue).execute(pool).await.unwrap();
    }
    match jira.list_status {
        Some(429) => {
            return (
                axum::http::StatusCode::TOO_MANY_REQUESTS,
                [("retry-after", "7")],
            )
                .into_response()
        }
        Some(status) => {
            return axum::http::StatusCode::from_u16(status)
                .unwrap()
                .into_response()
        }
        None => {}
    }
    let _ = key;
    Json(json!({"key": jira.key, "fields": {"attachment": jira.list}})).into_response()
}

async fn jira_content(
    State(jira): State<Arc<Jira>>,
    AxPath(id): AxPath<String>,
) -> axum::response::Response {
    jira.downloads.lock().unwrap().push(id);
    if let Some((pool, sql, issue)) = &jira.on_download {
        sqlx::query(*sql).bind(issue).execute(pool).await.unwrap();
    }
    if let Some(status) = jira.content_status {
        return match status {
            429 => (
                axum::http::StatusCode::TOO_MANY_REQUESTS,
                [("retry-after", "5")],
            )
                .into_response(),
            other => axum::http::StatusCode::from_u16(other)
                .unwrap()
                .into_response(),
        };
    }
    ([("content-type", jira.content_type)], "DATA").into_response()
}

async fn serve_jira(jira: Jira) -> (String, Arc<Jira>) {
    let jira = Arc::new(jira);
    let app = Router::new()
        .route("/rest/api/3/issue/{key}", get(jira_issue))
        .route("/rest/api/3/attachment/content/{id}", get(jira_content))
        .with_state(jira.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (base, jira)
}

fn ids(ids: &[&str]) -> Vec<RequestedFile> {
    ids.iter()
        .map(|id| serde_json::from_value(json!({"id": id})).unwrap())
        .collect()
}

async fn from_jira(
    pool: &PgPool,
    fx: &Fixture,
    base: &str,
    requested: &[&str],
) -> Result<ImportAttachmentsResponse, AppError> {
    copy_attachments_from_jira(
        pool,
        &AttachmentTarget {
            workspace_id: fx.workspace_id,
            issue_id: fx.issue_id,
            importer: fx.user_id,
            issue_key: "KEY-1",
        },
        &ids(requested),
        &reqwest::Client::new(),
        base,
        &AUTH,
        1024,
    )
    .await
}

#[tokio::test]
async fn only_files_on_the_issues_list_are_copied_with_name_size_and_type_from_that_list() {
    let storage = ScratchStorage::new().await;
    let pool = test_pool().await;
    let fx = fixture(&pool, "Owner").await;
    let (base, jira) = serve_jira(Jira::new(
        "KEY-1",
        &[("1", "first.png"), ("2", "second.png"), ("3", "third.png")],
    ))
    .await;
    // File 7 belongs to another issue; 3 is asked for before 1.
    let result = from_jira(&pool, &fx, &base, &["3", "7", "1"])
        .await
        .unwrap();
    assert_eq!(result.imported, 2);
    assert_eq!(result.failed.len(), 1);
    assert_eq!(result.failed[0].filename, "7");
    assert_eq!(
        result.failed[0].reason,
        "Not attached to this issue in Jira"
    );
    // One list request for the call, and nothing downloaded that is not listed.
    assert_eq!(jira.list_hits.load(Ordering::SeqCst), 1);
    assert_eq!(*jira.downloads.lock().unwrap(), ["1", "3"], "list order");
    let stored: Vec<(String, String)> = sqlx::query_as(
        "SELECT filename, external_id FROM attachments WHERE issue_id=$1 ORDER BY created_at, id",
    )
    .bind(fx.issue_id)
    .fetch_all(&pool)
    .await
    .unwrap();
    assert_eq!(
        stored,
        [
            ("first.png".to_string(), "1".to_string()),
            ("third.png".to_string(), "3".to_string())
        ]
    );
    assert_eq!(storage.file_count(), 2);
    cleanup(&pool, &[fx]).await;
}

#[tokio::test]
async fn an_issue_that_moved_in_jira_is_refused_and_nothing_is_stored() {
    let storage = ScratchStorage::new().await;
    let pool = test_pool().await;
    let fx = fixture(&pool, "Owner").await;
    let (base, jira) = serve_jira(Jira::new("OTHER-9", &[("1", "a.png")])).await;
    let err = from_jira(&pool, &fx, &base, &["1"]).await.unwrap_err();
    let AppError::BadRequest(message) = err else {
        panic!("expected a bad request, got {err:?}");
    };
    assert!(message.contains("moved"), "{message}");
    assert!(jira.downloads.lock().unwrap().is_empty());
    assert_eq!(storage.file_count(), 0);
    cleanup(&pool, &[fx]).await;
}

#[tokio::test]
async fn a_rate_limited_list_request_is_a_429_with_the_retry_after() {
    let _storage = ScratchStorage::new().await;
    let pool = test_pool().await;
    let fx = fixture(&pool, "Owner").await;
    let mut jira = Jira::new("KEY-1", &[("1", "a.png")]);
    jira.list_status = Some(429);
    let (base, _) = serve_jira(jira).await;
    let err = from_jira(&pool, &fx, &base, &["1"]).await.unwrap_err();
    assert!(
        matches!(
            err,
            AppError::RateLimited {
                retry_after_secs: Some(7)
            }
        ),
        "{err:?}"
    );
    // A failing list request is an error, not an empty list.
    let mut jira = Jira::new("KEY-1", &[("1", "a.png")]);
    jira.list_status = Some(404);
    let (base, _) = serve_jira(jira).await;
    let err = from_jira(&pool, &fx, &base, &["1"]).await.unwrap_err();
    assert!(matches!(err, AppError::BadRequest(_)), "{err:?}");
    cleanup(&pool, &[fx]).await;
}

#[tokio::test]
async fn a_rate_limited_download_aborts_the_call() {
    let _storage = ScratchStorage::new().await;
    let pool = test_pool().await;
    let fx = fixture(&pool, "Owner").await;
    let mut jira = Jira::new("KEY-1", &[("1", "a.png"), ("2", "b.png")]);
    jira.content_status = Some(429);
    let (base, jira) = serve_jira(jira).await;
    let err = from_jira(&pool, &fx, &base, &["1", "2"]).await.unwrap_err();
    assert!(
        matches!(
            err,
            AppError::RateLimited {
                retry_after_secs: Some(5)
            }
        ),
        "{err:?}"
    );
    assert_eq!(jira.downloads.lock().unwrap().len(), 1);
    cleanup(&pool, &[fx]).await;
}

#[test]
fn an_older_request_with_all_attachments_and_file_details_is_still_understood() {
    let request: kanbrix_api::domain::workspaces::jira_attachments::ImportJiraAttachmentsRequest =
        serde_json::from_value(json!({
            "base_url": "https://example.atlassian.net",
            "token": "fixture",
            "issue_id": Uuid::new_v4(),
            "attachments": [{"id": "1", "filename": "a.png", "size": 3, "mime_type": "image/png"}],
            "all_attachments": [{"id": "1", "filename": "a.png", "size": 3}],
        }))
        .unwrap();
    assert_eq!(request.attachments.len(), 1);
    assert_eq!(request.attachments[0].id, "1");
}

async fn archive_sql(what: &str) -> &'static str {
    match what {
        "project" => {
            "UPDATE projects SET archived_at = now()
             WHERE id = (SELECT project_id FROM issues WHERE id = $1)"
        }
        _ => "UPDATE issues SET archived_at = now() WHERE id = $1",
    }
}

#[tokio::test]
async fn the_attachment_route_refuses_an_archived_project_or_issue() {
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
        sqlx::query(archive_sql(what).await)
            .bind(fx.issue_id)
            .execute(&pool)
            .await
            .unwrap();
        post_attachments(&pool, &fx, StatusCode::NOT_FOUND).await;
        cleanup(&pool, &[fx]).await;
    }
}

#[tokio::test]
async fn a_target_archived_after_the_check_is_refused_and_the_stored_file_is_removed() {
    for (what, when) in [
        ("project", "download"),
        ("issue", "download"),
        ("project", "list"),
        ("issue", "list"),
    ] {
        let storage = ScratchStorage::new().await;
        let pool = test_pool().await;
        let fx = fixture(&pool, "Owner").await;
        let ph = format!("<p>{}</p>", attachment_placeholder("a.png"));
        sqlx::query("UPDATE issues SET description=$2 WHERE id=$1")
            .bind(fx.issue_id)
            .bind(&ph)
            .execute(&pool)
            .await
            .unwrap();
        let mut jira = Jira::new("KEY-1", &[("1", "a.png")]);
        let hook = Some((pool.clone(), archive_sql(what).await, fx.issue_id));
        if when == "download" {
            jira.on_download = hook;
        } else {
            jira.on_list = hook;
        }
        let (base, _) = serve_jira(jira).await;
        let err = from_jira(&pool, &fx, &base, &["1"]).await.unwrap_err();
        assert!(
            matches!(err, AppError::NotFound(_)),
            "{what}/{when}: {err:?}"
        );
        let rows: i64 = sqlx::query_scalar("SELECT count(*) FROM attachments WHERE issue_id=$1")
            .bind(fx.issue_id)
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(rows, 0, "{what}/{when}");
        assert_eq!(
            storage.file_count(),
            0,
            "{what}/{when}: stored file removed"
        );
        assert_eq!(description(&pool, &fx).await, ph, "{what}/{when}");
        cleanup(&pool, &[fx]).await;
        drop(storage);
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
    let body = post_attachments(&pool, &admin, StatusCode::FORBIDDEN).await;
    assert!(
        body.to_string()
            .contains("Your organization restricts this action"),
        "{body}"
    );
    cleanup(&pool, &[admin]).await;
}

// ---- Restricted files without a name, and repeated names ----

#[tokio::test]
async fn an_issue_without_a_jira_key_is_refused_before_anything_leaves_the_server() {
    let pool = test_pool().await;
    let fx = fixture(&pool, "Owner").await;
    approve_sites(&pool, &fx, &[SITE]).await;
    // Imported from the site, but the key is missing.
    mark_imported(&pool, &fx, None, Some(&format!("jira:{SITE}:10001"))).await;
    copy_attachments_is_refused(&pool, &fx).await;
    sqlx::query("UPDATE issues SET external_id = '  ' WHERE id = $1")
        .bind(fx.issue_id)
        .execute(&pool)
        .await
        .unwrap();
    copy_attachments_is_refused(&pool, &fx).await;
    cleanup(&pool, &[fx]).await;
}

// ---- Files without an id, repeated ids and short files ----

fn listed(id: &str, name: &str, size: i64) -> serde_json::Value {
    json!({"id": id, "filename": name, "size": size, "mimeType": "image/png"})
}

fn failure_texts(result: &ImportAttachmentsResponse) -> Vec<(String, String)> {
    result
        .failed
        .iter()
        .map(|f| (f.filename.clone(), f.reason.clone()))
        .collect()
}

#[tokio::test]
async fn an_entry_without_an_id_is_reported_as_failed_with_its_name() {
    let storage = ScratchStorage::new().await;
    let pool = test_pool().await;
    let fx = fixture(&pool, "Owner").await;
    let (base, jira) = serve_jira(Jira::raw(
        "KEY-1",
        vec![
            listed("1", "ok.png", 1),
            json!({"filename": "no-id.png", "size": 1}),
            json!({"size": 1}),
        ],
    ))
    .await;
    // The preview gives the entries without an id the ids "missing:<position>".
    let result = from_jira(&pool, &fx, &base, &["1", "missing:1", "missing:2"])
        .await
        .unwrap();
    assert_eq!(result.imported, 1);
    assert_eq!(
        failure_texts(&result),
        [
            (
                "no-id.png".to_string(),
                "Jira gave no id for this file".to_string()
            ),
            (
                "a file without a name".to_string(),
                "Jira gave no id for this file".to_string()
            ),
        ]
    );
    assert_eq!(*jira.downloads.lock().unwrap(), ["1"], "nothing to ask for");
    assert_eq!(storage.file_count(), 1);
    cleanup(&pool, &[fx]).await;
}

#[tokio::test]
async fn an_id_listed_with_different_data_is_never_downloaded_whatever_the_order() {
    let storage = ScratchStorage::new().await;
    let pool = test_pool().await;
    for pair in [["b.png", "c.png"], ["c.png", "b.png"]] {
        let fx = fixture(&pool, "Owner").await;
        let (base, jira) = serve_jira(Jira::raw(
            "KEY-1",
            vec![
                listed("1", "a.png", 1),
                listed("1", "a.png", 1),
                listed("2", pair[0], 1),
                listed("2", pair[1], 1),
            ],
        ))
        .await;
        let requested = ["1", "conflict:2", "conflict:3"];
        let result = from_jira(&pool, &fx, &base, &requested).await.unwrap();
        assert_eq!(result.imported, 1);
        let text = "Jira listed this file twice with different data".to_string();
        assert_eq!(
            failure_texts(&result),
            pair.map(|name| (name.to_string(), text.clone()))
        );
        assert_eq!(*jira.downloads.lock().unwrap(), ["1"]);
        cleanup(&pool, &[fx]).await;
    }
    assert_eq!(storage.file_count(), 2);
}

#[tokio::test]
async fn an_entry_with_an_unusable_id_is_reported_like_one_without_an_id() {
    let storage = ScratchStorage::new().await;
    let pool = test_pool().await;
    let fx = fixture(&pool, "Owner").await;
    let (base, jira) = serve_jira(Jira::raw(
        "KEY-1",
        vec![
            listed("301", "ok.png", 1),
            listed("30\u{0}1", "nul.png", 1),
            listed("missing:3", "generated.png", 1),
            listed("", "empty.png", 1),
        ],
    ))
    .await;
    let requested = ["301", "missing:1", "missing:2", "missing:3"];
    let result = from_jira(&pool, &fx, &base, &requested).await.unwrap();
    assert_eq!(result.imported, 1);
    let text = "Jira gave no id for this file".to_string();
    assert_eq!(
        failure_texts(&result),
        ["nul.png", "generated.png", "empty.png"].map(|name| (name.to_string(), text.clone()))
    );
    assert_eq!(*jira.downloads.lock().unwrap(), ["301"]);
    assert_eq!(storage.file_count(), 1);
    cleanup(&pool, &[fx]).await;
}

#[tokio::test]
async fn a_download_answered_with_partial_content_fails_though_no_size_is_listed() {
    let storage = ScratchStorage::new().await;
    let pool = test_pool().await;
    let fx = fixture(&pool, "Owner").await;
    let mut jira = Jira::raw("KEY-1", vec![listed("1", "part.png", 0)]);
    jira.content_status = Some(206);
    let (base, _) = serve_jira(jira).await;
    let result = from_jira(&pool, &fx, &base, &["1"]).await.unwrap();
    assert_eq!(result.imported, 0);
    assert_eq!(
        failure_texts(&result),
        [(
            "part.png".to_string(),
            "Jira delivered only part of this file".to_string()
        )]
    );
    assert_eq!(storage.file_count(), 0);
    cleanup(&pool, &[fx]).await;
}

#[tokio::test]
async fn a_download_shorter_than_the_listed_size_fails_and_stores_nothing() {
    let storage = ScratchStorage::new().await;
    let pool = test_pool().await;
    let fx = fixture(&pool, "Owner").await;
    // Every download is the four bytes "DATA".
    let (base, _) = serve_jira(Jira::raw(
        "KEY-1",
        vec![
            listed("1", "short.png", 1024),
            listed("2", "exact.png", 4),
            listed("3", "longer.png", 2),
            listed("4", "unknown-size.png", 0),
            listed("5", "one-short.png", 5),
        ],
    ))
    .await;
    let result = from_jira(&pool, &fx, &base, &["1", "2", "3", "4", "5"])
        .await
        .unwrap();
    assert_eq!(result.imported, 3);
    assert_eq!(
        failure_texts(&result),
        [
            (
                "short.png".to_string(),
                "Jira delivered only part of this file".to_string()
            ),
            (
                "one-short.png".to_string(),
                "Jira delivered only part of this file".to_string()
            ),
        ]
    );
    let stored: Vec<String> = sqlx::query_scalar(
        "SELECT external_id FROM attachments WHERE issue_id = $1 ORDER BY external_id",
    )
    .bind(fx.issue_id)
    .fetch_all(&pool)
    .await
    .unwrap();
    assert_eq!(stored, ["2", "3", "4"]);
    assert_eq!(storage.file_count(), 3);
    cleanup(&pool, &[fx]).await;
}
