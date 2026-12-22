use super::support::{
    approve_sites, cleanup, fixture, json_request, mark_imported, test_pool, test_router,
    wait_until_blocked_by, Fixture, ScratchStorage,
};
use axum::http::{Method, StatusCode};
use kanbrix_api::common::error::AppError;
use kanbrix_api::common::storage;
use kanbrix_api::domain::workspaces::jira_adf::attachment_placeholder;
use kanbrix_api::domain::workspaces::jira_attachments::{
    copy_attachments_of_issue as copy_job, CommentFiles, CopyJob, ImportAttachmentsResponse,
    SourceAttachment,
};
use kanbrix_api::domain::workspaces::jira_content::{
    copy_comments, CommentCounts, JiraFetchError, ReadLimits,
};
use serde_json::json;
use sqlx::PgPool;
use tower::ServiceExt;
use uuid::Uuid;

fn source(id: &str, filename: &str, size: i64) -> SourceAttachment {
    SourceAttachment {
        id: id.into(),
        filename: filename.into(),
        size,
        mime_type: None,
    }
}

async fn insert_comment(pool: &PgPool, fx: &Fixture, external_id: Option<&str>, body: &str) {
    sqlx::query("INSERT INTO comments(issue_id, author_id, body, external_id) VALUES($1,$2,$3,$4)")
        .bind(fx.issue_id)
        .bind(fx.user_id)
        .bind(body)
        .bind(external_id)
        .execute(pool)
        .await
        .unwrap();
}

async fn comment_body(pool: &PgPool, fx: &Fixture, external_id: Option<&str>) -> String {
    sqlx::query_scalar(
        "SELECT body FROM comments WHERE issue_id=$1 AND external_id IS NOT DISTINCT FROM $2",
    )
    .bind(fx.issue_id)
    .bind(external_id)
    .fetch_one(pool)
    .await
    .unwrap()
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
            comment_files: &CommentFiles::default(),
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
async fn attachments_are_stored_once_and_linked() {
    let _storage = ScratchStorage::new().await;
    let pool = test_pool().await;
    let fx = fixture(&pool, "Owner").await;
    let special = "Q&A <1>.png";
    let placeholder = |name: &str| format!("<p>{}</p>", attachment_placeholder(name));
    sqlx::query("UPDATE issues SET description=$2 WHERE id=$1")
        .bind(fx.issue_id)
        .bind(format!(
            "{}{}{}{}",
            placeholder("a.png"),
            placeholder("spec.pdf"),
            placeholder(special),
            placeholder("unknown.png")
        ))
        .execute(&pool)
        .await
        .unwrap();
    insert_comment(&pool, &fx, Some("1"), &placeholder("a.png")).await;
    insert_comment(&pool, &fx, None, &placeholder("a.png")).await;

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

    let url = |i: usize| {
        format!(
            "/api/v1/issues/{}/attachments/{}?inline=true",
            fx.issue_id, stored[i].0
        )
    };
    let expected_description = format!(
        "<p><img src=\"{}\" alt=\"a.png\"></p>\
         <p><a href=\"{}\">spec.pdf</a></p>\
         <p><img src=\"{}\" alt=\"Q&amp;A &lt;1&gt;.png\"></p>{}",
        url(0),
        url(1),
        url(2),
        placeholder("unknown.png")
    );
    assert_eq!(description(&pool, &fx).await, expected_description);
    assert_eq!(
        comment_body(&pool, &fx, Some("1")).await,
        format!("<p><img src=\"{}\" alt=\"a.png\"></p>", url(0))
    );
    // Comments written in Kanbrix are not touched.
    assert_eq!(comment_body(&pool, &fx, None).await, placeholder("a.png"));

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
    assert_eq!(description(&pool, &fx).await, expected_description);
    let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM attachments WHERE issue_id=$1")
        .bind(fx.issue_id)
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(count, 4);

    // A placeholder left over from an earlier run is linked on a re-run.
    insert_comment(&pool, &fx, Some("2"), &placeholder("c.png")).await;
    let third = copy_attachments_of_issue(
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
    assert_eq!(third.skipped, 4);
    assert_eq!(
        comment_body(&pool, &fx, Some("2")).await,
        format!("<p><img src=\"{}\" alt=\"c.png\"></p>", url(3))
    );
    cleanup(&pool, &[fx]).await;
}

#[tokio::test]
async fn duplicate_filenames_are_linked_in_order() {
    let _storage = ScratchStorage::new().await;
    let pool = test_pool().await;
    let fx = fixture(&pool, "Owner").await;
    let ph = attachment_placeholder("shot.png");
    sqlx::query("UPDATE issues SET description=$2 WHERE id=$1")
        .bind(fx.issue_id)
        .bind(format!("<p>{ph}</p><p>{ph}</p>"))
        .execute(&pool)
        .await
        .unwrap();
    let attachments = vec![source("1", "shot.png", 1), source("2", "shot.png", 1)];
    let result = copy_attachments_of_issue(
        &pool,
        fx.issue_id,
        fx.user_id,
        &attachments,
        &[],
        1024,
        |_: String| async { ok_file(b"x", Some("image/png")) },
    )
    .await
    .unwrap();
    assert_eq!(result.imported, 2);
    let ids: Vec<Uuid> =
        sqlx::query_scalar("SELECT id FROM attachments WHERE issue_id=$1 ORDER BY external_id")
            .bind(fx.issue_id)
            .fetch_all(&pool)
            .await
            .unwrap();
    let img = |id: Uuid| {
        format!(
            "<p><img src=\"/api/v1/issues/{}/attachments/{id}?inline=true\" alt=\"shot.png\"></p>",
            fx.issue_id
        )
    };
    assert_eq!(
        description(&pool, &fx).await,
        format!("{}{}", img(ids[0]), img(ids[1]))
    );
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
        "comment_files": {},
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

async fn attachment_ids(pool: &PgPool, fx: &Fixture) -> Vec<Uuid> {
    sqlx::query_scalar("SELECT id FROM attachments WHERE issue_id=$1 ORDER BY external_id")
        .bind(fx.issue_id)
        .fetch_all(pool)
        .await
        .unwrap()
}

fn img(fx: &Fixture, id: Uuid) -> String {
    format!(
        "<img src=\"/api/v1/issues/{}/attachments/{id}?inline=true\" alt=\"shot.png\">",
        fx.issue_id
    )
}

#[tokio::test]
async fn duplicate_filenames_are_shared_out_across_description_and_comments() {
    let _storage = ScratchStorage::new().await;
    let pool = test_pool().await;
    let fx = fixture(&pool, "Owner").await;
    let ph = format!("<p>{}</p>", attachment_placeholder("shot.png"));
    sqlx::query("UPDATE issues SET description=$2 WHERE id=$1")
        .bind(fx.issue_id)
        .bind(&ph)
        .execute(&pool)
        .await
        .unwrap();
    insert_comment(&pool, &fx, Some("1"), &ph).await;
    let attachments = vec![source("1", "shot.png", 1), source("2", "shot.png", 1)];
    let result = copy_attachments_of_issue(
        &pool,
        fx.issue_id,
        fx.user_id,
        &attachments,
        &[],
        1024,
        |_: String| async { ok_file(b"x", Some("image/png")) },
    )
    .await
    .unwrap();
    assert_eq!(result.imported, 2);
    let ids = attachment_ids(&pool, &fx).await;
    assert_eq!(
        description(&pool, &fx).await,
        format!("<p>{}</p>", img(&fx, ids[0]))
    );
    assert_eq!(
        comment_body(&pool, &fx, Some("1")).await,
        format!("<p>{}</p>", img(&fx, ids[1]))
    );
    cleanup(&pool, &[fx]).await;
}

#[tokio::test]
async fn rerun_after_a_partial_failure_does_not_link_a_file_twice() {
    let _storage = ScratchStorage::new().await;
    let pool = test_pool().await;
    let fx = fixture(&pool, "Owner").await;
    let ph = format!("<p>{}</p>", attachment_placeholder("shot.png"));
    sqlx::query("UPDATE issues SET description=$2 WHERE id=$1")
        .bind(fx.issue_id)
        .bind(format!("{ph}{ph}"))
        .execute(&pool)
        .await
        .unwrap();
    let attachments = vec![source("1", "shot.png", 1), source("2", "shot.png", 1)];
    let first = copy_attachments_of_issue(
        &pool,
        fx.issue_id,
        fx.user_id,
        &attachments,
        &[],
        1024,
        |id: String| async move {
            if id == "1" {
                Err(JiraFetchError::Http(404, "gone".into()))
            } else {
                ok_file(b"x", Some("image/png"))
            }
        },
    )
    .await
    .unwrap();
    assert_eq!((first.imported, first.failed.len()), (1, 1));
    let second = copy_attachments_of_issue(
        &pool,
        fx.issue_id,
        fx.user_id,
        &attachments,
        &[],
        1024,
        |_: String| async { ok_file(b"x", Some("image/png")) },
    )
    .await
    .unwrap();
    assert_eq!((second.imported, second.skipped), (1, 1));
    let ids = attachment_ids(&pool, &fx).await;
    let text = description(&pool, &fx).await;
    // Each file is linked exactly once and no placeholder is left.
    for id in &ids {
        assert_eq!(text.matches(&img(&fx, *id)).count(), 1, "{text}");
    }
    assert!(!text.contains("Attachment in Jira"), "{text}");
    cleanup(&pool, &[fx]).await;
}

#[tokio::test]
async fn same_named_files_copied_one_per_call_each_get_their_own_placeholder() {
    let _storage = ScratchStorage::new().await;
    let pool = test_pool().await;
    let fx = fixture(&pool, "Owner").await;
    let ph = format!("<p>{}</p>", attachment_placeholder("shot.png"));
    sqlx::query("UPDATE issues SET description=$2 WHERE id=$1")
        .bind(fx.issue_id)
        .bind(&ph)
        .execute(&pool)
        .await
        .unwrap();
    insert_comment(&pool, &fx, Some("1"), &ph).await;
    let all = vec![source("1", "shot.png", 1), source("2", "shot.png", 1)];
    for file in &all {
        let result = copy_attachments_of_issue(
            &pool,
            fx.issue_id,
            fx.user_id,
            std::slice::from_ref(file),
            &all,
            1024,
            |_: String| async { ok_file(b"x", Some("image/png")) },
        )
        .await
        .unwrap();
        assert_eq!(result.imported, 1);
    }
    let ids = attachment_ids(&pool, &fx).await;
    assert_eq!(
        description(&pool, &fx).await,
        format!("<p>{}</p>", img(&fx, ids[0]))
    );
    assert_eq!(
        comment_body(&pool, &fx, Some("1")).await,
        format!("<p>{}</p>", img(&fx, ids[1]))
    );
    cleanup(&pool, &[fx]).await;
}

/// Copies `files` for the fixture's issue; those named in `missing` are gone from Jira.
async fn copy_listed(pool: &PgPool, fx: &Fixture, files: &[SourceAttachment], missing: &[&str]) {
    let missing: Vec<String> = missing.iter().map(|id| id.to_string()).collect();
    copy_attachments_of_issue(
        pool,
        fx.issue_id,
        fx.user_id,
        files,
        &[],
        1024,
        move |id: String| {
            let gone = missing.contains(&id);
            async move {
                if gone {
                    Err(JiraFetchError::Http(404, String::new()))
                } else {
                    ok_file(b"x", Some("image/png"))
                }
            }
        },
    )
    .await
    .unwrap();
}

/// A description and one imported comment, each with one `shot.png` placeholder.
async fn set_bodies(pool: &PgPool, fx: &Fixture, comment_exists: bool) -> String {
    let ph = format!("<p>{}</p>", attachment_placeholder("shot.png"));
    sqlx::query("UPDATE issues SET description=$2 WHERE id=$1")
        .bind(fx.issue_id)
        .bind(&ph)
        .execute(pool)
        .await
        .unwrap();
    if comment_exists {
        sqlx::query("UPDATE comments SET body=$2 WHERE issue_id=$1 AND external_id='1'")
            .bind(fx.issue_id)
            .bind(&ph)
            .execute(pool)
            .await
            .unwrap();
    } else {
        insert_comment(pool, fx, Some("1"), &ph).await;
    }
    ph
}

async fn stored_id(pool: &PgPool, fx: &Fixture, external_id: &str) -> Uuid {
    sqlx::query_scalar("SELECT id FROM attachments WHERE issue_id=$1 AND external_id=$2")
        .bind(fx.issue_id)
        .bind(external_id)
        .fetch_one(pool)
        .await
        .unwrap()
}

#[tokio::test]
async fn a_failed_same_named_file_keeps_its_placeholder_until_a_later_run() {
    let _storage = ScratchStorage::new().await;
    let pool = test_pool().await;
    let fx = fixture(&pool, "Owner").await;
    let ph = set_bodies(&pool, &fx, false).await;
    let files = vec![source("1", "shot.png", 1), source("2", "shot.png", 1)];

    // The first file fails: the second belongs to the second placeholder, and
    // the first placeholder stays as text.
    copy_listed(&pool, &fx, &files, &["1"]).await;
    let second = stored_id(&pool, &fx, "2").await;
    assert_eq!(description(&pool, &fx).await, ph);
    assert_eq!(
        comment_body(&pool, &fx, Some("1")).await,
        format!("<p>{}</p>", img(&fx, second))
    );

    // A later run stores the first file, which fills the first placeholder; the
    // second file's link counts as its used slot and is not touched.
    copy_listed(&pool, &fx, &files, &[]).await;
    let first = stored_id(&pool, &fx, "1").await;
    assert_eq!(
        description(&pool, &fx).await,
        format!("<p>{}</p>", img(&fx, first))
    );
    assert_eq!(
        comment_body(&pool, &fx, Some("1")).await,
        format!("<p>{}</p>", img(&fx, second))
    );
    cleanup(&pool, &[fx]).await;
}

#[tokio::test]
async fn same_named_files_keep_their_place_after_the_bodies_are_imported_again() {
    let _storage = ScratchStorage::new().await;
    let pool = test_pool().await;
    let fx = fixture(&pool, "Owner").await;
    let ph = set_bodies(&pool, &fx, false).await;
    let files = vec![source("1", "shot.png", 1), source("2", "shot.png", 1)];
    copy_listed(&pool, &fx, &files, &["1"]).await;
    let second = stored_id(&pool, &fx, "2").await;

    // Importing again resets both bodies to their placeholders. With the first
    // file still missing, only the second placeholder may be filled.
    set_bodies(&pool, &fx, true).await;
    copy_listed(&pool, &fx, &files, &["1"]).await;
    assert_eq!(description(&pool, &fx).await, ph);
    assert_eq!(
        comment_body(&pool, &fx, Some("1")).await,
        format!("<p>{}</p>", img(&fx, second))
    );

    // Once the first file is stored, a run after another re-import places both.
    copy_listed(&pool, &fx, &files, &[]).await;
    let first = stored_id(&pool, &fx, "1").await;
    set_bodies(&pool, &fx, true).await;
    copy_listed(&pool, &fx, &files, &[]).await;
    assert_eq!(
        description(&pool, &fx).await,
        format!("<p>{}</p>", img(&fx, first))
    );
    assert_eq!(
        comment_body(&pool, &fx, Some("1")).await,
        format!("<p>{}</p>", img(&fx, second))
    );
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
async fn a_path_in_the_jira_filename_is_not_stored_but_still_matches_the_placeholder() {
    let _storage = ScratchStorage::new().await;
    let pool = test_pool().await;
    let fx = fixture(&pool, "Owner").await;
    let name = "docs/images/shot.png";
    sqlx::query("UPDATE issues SET description=$2 WHERE id=$1")
        .bind(fx.issue_id)
        .bind(format!("<p>{}</p>", attachment_placeholder(name)))
        .execute(&pool)
        .await
        .unwrap();
    let files = vec![source("1", name, 1)];
    copy_listed(&pool, &fx, &files, &[]).await;
    let stored: String = sqlx::query_scalar("SELECT filename FROM attachments WHERE issue_id=$1")
        .bind(fx.issue_id)
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(stored, "shot.png");
    let id = stored_id(&pool, &fx, "1").await;
    assert_eq!(
        description(&pool, &fx).await,
        format!(
            "<p><img src=\"/api/v1/issues/{}/attachments/{id}?inline=true\" alt=\"{name}\"></p>",
            fx.issue_id
        )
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
    /// The comments of the issue, for tests that read them first.
    comments: Vec<serde_json::Value>,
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
            comments: Vec::new(),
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

async fn jira_comments(State(jira): State<Arc<Jira>>) -> axum::response::Response {
    Json(json!({
        "startAt": 0,
        "maxResults": jira.comments.len(),
        "total": jira.comments.len(),
        "comments": jira.comments,
    }))
    .into_response()
}

async fn serve_jira(jira: Jira) -> (String, Arc<Jira>) {
    let jira = Arc::new(jira);
    let app = Router::new()
        .route("/rest/api/3/issue/{key}", get(jira_issue))
        .route("/rest/api/3/issue/{key}/comment", get(jira_comments))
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
    comment_files: &CommentFiles,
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
        comment_files,
        &reqwest::Client::new(),
        base,
        &AUTH,
        1024,
    )
    .await
}

fn nothing() -> CommentFiles {
    CommentFiles::default()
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
    let result = from_jira(&pool, &fx, &base, &["3", "7", "1"], &nothing())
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
    let err = from_jira(&pool, &fx, &base, &["1"], &nothing())
        .await
        .unwrap_err();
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
    let err = from_jira(&pool, &fx, &base, &["1"], &nothing())
        .await
        .unwrap_err();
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
    let err = from_jira(&pool, &fx, &base, &["1"], &nothing())
        .await
        .unwrap_err();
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
    let err = from_jira(&pool, &fx, &base, &["1", "2"], &nothing())
        .await
        .unwrap_err();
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
    // Nothing was said about restricted comments: not the same as "none".
    assert!(request.comment_files.is_none());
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
        let err = from_jira(&pool, &fx, &base, &["1"], &nothing())
            .await
            .unwrap_err();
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

// ---- Files of restricted comments ----

fn names(names: &[&str]) -> Vec<String> {
    names.iter().map(|name| name.to_string()).collect()
}

#[tokio::test]
async fn files_named_in_restricted_comments_are_left_out_and_reported() {
    let storage = ScratchStorage::new().await;
    let pool = test_pool().await;
    let fx = fixture(&pool, "Owner").await;
    let (base, jira) = serve_jira(Jira::new(
        "KEY-1",
        &[
            ("1", "plan.pdf"),   // only in a restricted comment: left out
            ("2", "both.png"),   // also public, unique name: copied
            ("3", "shared.png"), // also public, but two files share it: both left out
            ("4", "shared.png"),
            ("5", "unrelated.png"), // not mentioned: copied
        ],
    ))
    .await;
    let comment_files = CommentFiles {
        restricted: names(&["plan.pdf"]),
        also_public: names(&["both.png", "shared.png"]),
        ..CommentFiles::default()
    };
    let result = from_jira(
        &pool,
        &fx,
        &base,
        &["1", "2", "3", "4", "5"],
        &comment_files,
    )
    .await
    .unwrap();
    assert_eq!(result.imported, 2);
    assert!(result.failed.is_empty(), "{:?}", result.failed);
    assert_eq!(result.left_out, ["plan.pdf", "shared.png", "shared.png"]);
    assert_eq!(*jira.downloads.lock().unwrap(), ["2", "5"]);
    assert_eq!(storage.file_count(), 2);
    cleanup(&pool, &[fx]).await;
}

#[tokio::test]
async fn the_file_request_leaves_out_a_renamed_file_and_skips_one_copied_earlier() {
    let _storage = ScratchStorage::new().await;
    let pool = test_pool().await;
    let fx = fixture(&pool, "Owner").await;
    let renamed = "plan (6d48d3a4-96aa-455b-a9e4-7a4fa2f8326c).pdf";
    let (base, jira) = serve_jira(Jira::new("KEY-1", &[("1", renamed), ("2", "old.pdf")])).await;
    // File 2 was copied by an earlier run, before its name appeared in a restricted comment.
    from_jira(&pool, &fx, &base, &["2"], &nothing())
        .await
        .unwrap();
    let comment_files = CommentFiles {
        restricted: names(&["plan.pdf", "old.pdf"]),
        also_public: vec![],
        ..CommentFiles::default()
    };
    let result = from_jira(&pool, &fx, &base, &["1", "2"], &comment_files)
        .await
        .unwrap();
    assert_eq!((result.imported, result.skipped), (0, 1));
    assert_eq!(result.left_out, [renamed]);
    assert_eq!(
        *jira.downloads.lock().unwrap(),
        ["2"],
        "only the first run downloaded"
    );
    let kept: i64 = sqlx::query_scalar("SELECT count(*) FROM attachments WHERE issue_id=$1")
        .bind(fx.issue_id)
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(kept, 1);
    cleanup(&pool, &[fx]).await;
}

// ---- SVG and mixed names ----

#[tokio::test]
async fn an_svg_is_linked_not_embedded_as_an_image() {
    let _storage = ScratchStorage::new().await;
    let pool = test_pool().await;
    let fx = fixture(&pool, "Owner").await;
    sqlx::query("UPDATE issues SET description=$2 WHERE id=$1")
        .bind(fx.issue_id)
        .bind(format!("<p>{}</p>", attachment_placeholder("diagram.svg")))
        .execute(&pool)
        .await
        .unwrap();
    let mut jira = Jira::new("KEY-1", &[("1", "diagram.svg")]);
    jira.content_type = "image/svg+xml";
    let (base, _) = serve_jira(jira).await;
    from_jira(&pool, &fx, &base, &["1"], &nothing())
        .await
        .unwrap();
    let id = stored_id(&pool, &fx, "1").await;
    assert_eq!(
        description(&pool, &fx).await,
        format!(
            "<p><a href=\"/api/v1/issues/{}/attachments/{id}?inline=true\">diagram.svg</a></p>",
            fx.issue_id
        )
    );
    cleanup(&pool, &[fx]).await;
}

#[tokio::test]
async fn exact_name_and_original_name_placeholders_end_up_the_same_in_both_completion_orders() {
    const RENAMED: &str = "shot (6d48d3a4-96aa-455b-a9e4-7a4fa2f8326c).png";
    let original = format!("<p>{}</p>", attachment_placeholder("shot.png"));
    let exact = format!("<p>{}</p>", attachment_placeholder(RENAMED));
    // Either placeholder may come first in the text.
    for exact_first in [true, false] {
        let mut finals = Vec::new();
        for a_first in [true, false] {
            let _storage = ScratchStorage::new().await;
            let pool = test_pool().await;
            let fx = fixture(&pool, "Owner").await;
            let body = if exact_first {
                format!("{exact}{original}")
            } else {
                format!("{original}{exact}")
            };
            sqlx::query("UPDATE issues SET description=$2 WHERE id=$1")
                .bind(fx.issue_id)
                .bind(&body)
                .execute(&pool)
                .await
                .unwrap();
            let files = vec![source("1", "shot.png", 1), source("2", RENAMED, 1)];
            let (first, second) = if a_first { ("1", "2") } else { ("2", "1") };
            // The first file succeeds while the other one fails, then the other follows.
            copy_listed(&pool, &fx, &files, &[second]).await;
            copy_listed(&pool, &fx, &files, &[]).await;
            let _ = first;
            let a = stored_id(&pool, &fx, "1").await;
            let b = stored_id(&pool, &fx, "2").await;
            let link = |id: Uuid, name: &str| {
                format!(
                    "<p><img src=\"/api/v1/issues/{}/attachments/{id}?inline=true\" alt=\"{name}\"></p>",
                    fx.issue_id
                )
            };
            let expected = if exact_first {
                format!("{}{}", link(b, RENAMED), link(a, "shot.png"))
            } else {
                format!("{}{}", link(a, "shot.png"), link(b, RENAMED))
            };
            assert_eq!(
                description(&pool, &fx).await,
                expected,
                "exact_first={exact_first} a_first={a_first}"
            );
            finals.push(
                expected
                    .replace(&fx.issue_id.to_string(), "ISSUE")
                    .replace(&a.to_string(), "A")
                    .replace(&b.to_string(), "B"),
            );
            cleanup(&pool, &[fx]).await;
        }
        assert_eq!(finals[0], finals[1]);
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

const OUT_OF_DATE: &str = "This page is out of date. Reload it and run the import again.";

/// A request that does not say which files belong to restricted comments comes
/// from a page that predates that rule; the server cannot tell, so it copies
/// nothing and asks Jira nothing. `{}` is a valid answer: no restricted files.
#[tokio::test]
async fn a_request_without_comment_files_is_refused_before_jira_is_asked() {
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
    let post = |body: serde_json::Value, expected: StatusCode| {
        let (pool, fx) = (pool.clone(), &fx);
        async move {
            json_request(
                &test_router(pool),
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
    };
    let mut without = attachment_request(fx.issue_id);
    without["base_url"] = json!(SITE);
    without.as_object_mut().unwrap().remove("comment_files");
    without["all_attachments"] = json!([]);
    let body = post(without.clone(), StatusCode::BAD_REQUEST).await;
    assert!(body.to_string().contains(OUT_OF_DATE), "{body}");
    // The same request with an empty answer goes on to the next check.
    for present in [json!({}), json!({"restricted": [], "also_public": []})] {
        let mut with = without.clone();
        with["comment_files"] = present;
        let body = post(with, StatusCode::FORBIDDEN).await;
        assert!(body.to_string().contains("public addresses"), "{body}");
    }
    cleanup(&pool, &[fx]).await;
}

/// Two copies for one issue both reach the relink while a third transaction
/// holds the issue, so both are granted their locks together afterwards. Neither
/// may wait for the other in a circle.
#[tokio::test]
async fn two_copies_for_one_issue_reach_the_relink_together_and_both_succeed() {
    let _storage = ScratchStorage::new().await;
    let pool = test_pool().await;
    let fx = fixture(&pool, "Owner").await;
    let ph = format!("<p>{}</p>", attachment_placeholder("a.png"));
    sqlx::query("UPDATE issues SET description=$2 WHERE id=$1")
        .bind(fx.issue_id)
        .bind(&ph)
        .execute(&pool)
        .await
        .unwrap();
    let files = vec![source("1", "a.png", 1)];
    copy_attachments_of_issue(
        &pool,
        fx.issue_id,
        fx.user_id,
        &files,
        &[],
        1024,
        |_: String| async { ok_file(b"x", Some("image/png")) },
    )
    .await
    .unwrap();

    let mut holder = pool.begin().await.unwrap();
    let pid: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
        .fetch_one(&mut *holder)
        .await
        .unwrap();
    sqlx::query("SELECT id FROM issues WHERE id = $1 FOR NO KEY UPDATE")
        .bind(fx.issue_id)
        .fetch_one(&mut *holder)
        .await
        .unwrap();
    // The file is on the issue already: nothing is downloaded, both go to the relink.
    let copy = || {
        copy_attachments_of_issue(
            &pool,
            fx.issue_id,
            fx.user_id,
            &files,
            &[],
            1024,
            |_: String| async { panic!("an already copied file must not be downloaded") },
        )
    };
    let release = async {
        wait_until_blocked_by(&pool, pid, 2).await;
        holder.commit().await.unwrap();
    };
    let (first, second, ()) = tokio::join!(copy(), copy(), release);
    assert_eq!(first.unwrap().skipped, 1);
    assert_eq!(second.unwrap().skipped, 1);
    cleanup(&pool, &[fx]).await;
}

// ---- Restricted files without a name, and repeated names ----

#[tokio::test]
async fn with_a_nameless_restricted_file_only_uniquely_named_public_files_are_copied() {
    let storage = ScratchStorage::new().await;
    let pool = test_pool().await;
    let fx = fixture(&pool, "Owner").await;
    let (base, jira) = serve_jira(Jira::new(
        "KEY-1",
        &[
            ("1", "public.png"),  // used publicly, unique: copied
            ("2", "private.png"), // not used publicly: left out
            ("3", "twice.png"),   // used publicly but two files share it: both left out
            ("4", "twice.png"),
            ("5", "restricted.png"), // named in a restricted comment: left out whatever
            ("6", "earlier.png"),    // copied in an earlier run: stays
        ],
    ))
    .await;
    from_jira(&pool, &fx, &base, &["6"], &nothing())
        .await
        .unwrap();
    let comment_files = CommentFiles {
        restricted: names(&["restricted.png"]),
        restricted_unnamed: true,
        public: names(&["public.png", "twice.png", "restricted.png"]),
        ..CommentFiles::default()
    };
    let result = from_jira(
        &pool,
        &fx,
        &base,
        &["1", "2", "3", "4", "5", "6"],
        &comment_files,
    )
    .await
    .unwrap();
    assert_eq!((result.imported, result.skipped), (1, 1));
    assert_eq!(
        result.left_out,
        ["private.png", "twice.png", "twice.png", "restricted.png"]
    );
    assert_eq!(*jira.downloads.lock().unwrap(), ["6", "1"]);
    assert_eq!(storage.file_count(), 2);
    cleanup(&pool, &[fx]).await;
}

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

/// The relink needs no stronger lock than the one `lock_active_issue` took: a
/// session that holds a key share on the issue, as an insert of a comment or
/// attachment does, must not hold it up.
#[tokio::test]
async fn relinking_does_not_wait_for_a_key_share_on_the_issue() {
    let _storage = ScratchStorage::new().await;
    let pool = test_pool().await;
    let fx = fixture(&pool, "Owner").await;
    let files = vec![source("1", "a.png", 1)];
    copy_attachments_of_issue(
        &pool,
        fx.issue_id,
        fx.user_id,
        &files,
        &[],
        1024,
        |_: String| async { ok_file(b"x", Some("image/png")) },
    )
    .await
    .unwrap();
    let mut holder = pool.begin().await.unwrap();
    sqlx::query("SELECT id FROM issues WHERE id = $1 FOR KEY SHARE")
        .bind(fx.issue_id)
        .fetch_one(&mut *holder)
        .await
        .unwrap();
    // A wait for the holder would last until the bound; no sleeping is involved.
    let copied = tokio::time::timeout(
        std::time::Duration::from_secs(20),
        copy_attachments_of_issue(
            &pool,
            fx.issue_id,
            fx.user_id,
            &files,
            &[],
            1024,
            |_: String| async { panic!("an already copied file must not be downloaded") },
        ),
    )
    .await
    .expect("the relink waited for a key share on the issue")
    .unwrap();
    assert_eq!(copied.skipped, 1);
    holder.commit().await.unwrap();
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
    let result = from_jira(
        &pool,
        &fx,
        &base,
        &["1", "missing:1", "missing:2"],
        &nothing(),
    )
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
        let result = from_jira(&pool, &fx, &base, &requested, &nothing())
            .await
            .unwrap();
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
    let result = from_jira(&pool, &fx, &base, &requested, &nothing())
        .await
        .unwrap();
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
    let result = from_jira(&pool, &fx, &base, &["1"], &nothing())
        .await
        .unwrap();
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
    let result = from_jira(&pool, &fx, &base, &["1", "2", "3", "4", "5"], &nothing())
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

// ---- A restricted comment that names a file by text that matches no file ----

fn media_comment(n: u32, restricted: bool, alt: &str) -> serde_json::Value {
    let mut comment = json!({
        "id": format!("{}", 10_000 + n),
        "author": {"accountId": "acc-1", "displayName": "Jane Doe"},
        "body": {"type": "doc", "version": 1, "content": [{
            "type": "mediaSingle",
            "content": [{"type": "media", "attrs": {"type": "file", "id": "f", "alt": alt}}]
        }]},
        "created": format!("2024-03-05T10:00:{n:02}.000+0000"),
        "updated": format!("2024-03-05T10:00:{n:02}.000+0000"),
    });
    if restricted {
        comment["visibility"] = json!({"type": "role", "value": "Developers"});
    }
    comment
}

/// The comments request of the page, on its own: what runs when "Import
/// attachments" is unticked.
async fn read_comments(pool: &PgPool, fx: &Fixture, base: &str) -> Result<CommentCounts, AppError> {
    copy_comments(
        pool,
        fx.workspace_id,
        fx.user_id,
        fx.issue_id,
        "KEY-1",
        &reqwest::Client::new(),
        base,
        &AUTH,
        &ReadLimits::default(),
    )
    .await
}

/// What the import page does for one issue: read the comments, hand what they
/// said about files on to the file request, then ask for every listed file.
async fn comments_then_files(
    pool: &PgPool,
    fx: &Fixture,
    base: &str,
    requested: &[&str],
) -> (CommentCounts, ImportAttachmentsResponse) {
    let counts = read_comments(pool, fx, base).await.unwrap();
    let comment_files = CommentFiles {
        restricted: counts.restricted_files.clone(),
        also_public: counts.restricted_files_also_public.clone(),
        restricted_unnamed: counts.restricted_unnamed,
        public: counts.public_files.clone(),
    };
    let result = from_jira(pool, fx, base, requested, &comment_files)
        .await
        .unwrap();
    (counts, result)
}

async fn copy_like_the_page(
    pool: &PgPool,
    fx: &Fixture,
    base: &str,
    requested: &[&str],
) -> ImportAttachmentsResponse {
    comments_then_files(pool, fx, base, requested).await.1
}

#[tokio::test]
async fn a_restricted_comment_whose_alt_text_matches_no_file_keeps_the_file_out() {
    let storage = ScratchStorage::new().await;
    let pool = test_pool().await;
    let fx = fixture(&pool, "Owner").await;
    let mut jira = Jira::new("KEY-1", &[("1", "private.png")]);
    jira.comments = vec![media_comment(1, true, "Quarterly numbers")];
    let (base, jira) = serve_jira(jira).await;
    let result = copy_like_the_page(&pool, &fx, &base, &["1"]).await;
    assert_eq!(result.imported, 0);
    assert_eq!(result.left_out, ["private.png"]);
    assert!(jira.downloads.lock().unwrap().is_empty());
    assert_eq!(storage.file_count(), 0);
    cleanup(&pool, &[fx]).await;
}

#[tokio::test]
async fn a_file_a_public_comment_embeds_is_still_copied_next_to_a_restricted_comment_with_an_unmatched_alt(
) {
    let storage = ScratchStorage::new().await;
    let pool = test_pool().await;
    let fx = fixture(&pool, "Owner").await;
    let mut jira = Jira::new(
        "KEY-1",
        &[
            ("1", "private.png"),
            ("2", "public.png"),
            ("3", "unmentioned.png"),
        ],
    );
    jira.comments = vec![
        media_comment(1, true, "Quarterly numbers"),
        media_comment(2, false, "public.png"),
        // A public node whose alt matches no file makes no file public.
        media_comment(3, false, "no such file.png"),
    ];
    let (base, jira) = serve_jira(jira).await;
    let result = copy_like_the_page(&pool, &fx, &base, &["1", "2", "3"]).await;
    assert_eq!(result.imported, 1);
    assert_eq!(result.left_out, ["private.png", "unmentioned.png"]);
    assert_eq!(*jira.downloads.lock().unwrap(), ["2"]);
    assert_eq!(storage.file_count(), 1);
    cleanup(&pool, &[fx]).await;
}

#[tokio::test]
async fn a_restricted_comment_that_names_its_file_still_leaves_out_only_that_file() {
    let storage = ScratchStorage::new().await;
    let pool = test_pool().await;
    let fx = fixture(&pool, "Owner").await;
    let mut jira = Jira::new("KEY-1", &[("1", "private.png"), ("2", "other.png")]);
    jira.comments = vec![media_comment(1, true, "private.png")];
    let (base, jira) = serve_jira(jira).await;
    let result = copy_like_the_page(&pool, &fx, &base, &["1", "2"]).await;
    assert_eq!(
        (result.imported, result.left_out),
        (1, vec!["private.png".to_string()])
    );
    assert_eq!(*jira.downloads.lock().unwrap(), ["2"]);
    assert_eq!(storage.file_count(), 1);
    cleanup(&pool, &[fx]).await;
}

#[tokio::test]
async fn a_restricted_file_listed_under_two_names_is_not_copied_and_names_no_other_file() {
    let storage = ScratchStorage::new().await;
    let pool = test_pool().await;
    for pair in [["other.png", "private.png"], ["private.png", "other.png"]] {
        let fx = fixture(&pool, "Owner").await;
        let mut jira = Jira::raw(
            "KEY-1",
            vec![
                listed("1", pair[0], 1),
                listed("1", pair[1], 1),
                listed("2", "public.png", 1),
                listed("3", "unknown.png", 1),
            ],
        );
        jira.comments = vec![
            media_comment(1, true, "private.png"),
            media_comment(2, false, "public.png"),
        ];
        let (base, jira) = serve_jira(jira).await;
        let requested = ["1", "conflict:0", "conflict:1", "2", "3"];
        let result = copy_like_the_page(&pool, &fx, &base, &requested).await;
        assert_eq!(*jira.downloads.lock().unwrap(), ["2"], "{pair:?}");
        assert_eq!(result.left_out, ["unknown.png"], "{pair:?}");
        cleanup(&pool, &[fx]).await;
    }
    assert_eq!(storage.file_count(), 2);
}

// ---- Copies of files that became restricted ----

/// A fake Jira for one run of the page over the issue.
async fn issue_jira(
    files: &[(&str, &str)],
    comments: Vec<serde_json::Value>,
) -> (String, Arc<Jira>) {
    let mut jira = Jira::new("KEY-1", files);
    jira.comments = comments;
    serve_jira(jira).await
}

/// An earlier run of the page that copies every one of `files`.
async fn first_run(
    pool: &PgPool,
    fx: &Fixture,
    files: &[(&str, &str)],
    comments: Vec<serde_json::Value>,
) {
    let (base, _) = issue_jira(files, comments).await;
    let requested: Vec<&str> = files.iter().map(|(id, _)| *id).collect();
    let (_, result) = comments_then_files(pool, fx, &base, &requested).await;
    assert_eq!(result.imported, files.len(), "{:?}", result.left_out);
}

/// The attachments of the issue as the list route shows them: (filename, id).
async fn listed_files(pool: &PgPool, fx: &Fixture) -> Vec<(String, String)> {
    let body = json_request(
        &test_router(pool.clone()),
        &fx.token,
        Method::GET,
        &format!("/api/v1/issues/{}/attachments", fx.issue_id),
        serde_json::Value::Null,
        StatusCode::OK,
    )
    .await;
    let mut files: Vec<(String, String)> = body
        .as_array()
        .unwrap()
        .iter()
        .map(|file| {
            (
                file["filename"].as_str().unwrap().to_owned(),
                file["id"].as_str().unwrap().to_owned(),
            )
        })
        .collect();
    files.sort();
    files
}

async fn file_names_of(pool: &PgPool, fx: &Fixture) -> Vec<String> {
    listed_files(pool, fx)
        .await
        .into_iter()
        .map(|(name, _)| name)
        .collect()
}

/// The status of the download URL of an attachment, with `query` appended.
async fn download_status(pool: &PgPool, fx: &Fixture, id: &str, query: &str) -> StatusCode {
    let request = axum::http::Request::builder()
        .uri(format!(
            "/api/v1/issues/{}/attachments/{id}{query}",
            fx.issue_id
        ))
        .header("authorization", format!("Bearer {}", fx.token))
        .body(axum::body::Body::empty())
        .unwrap();
    test_router(pool.clone())
        .oneshot(request)
        .await
        .unwrap()
        .status()
}

/// A file uploaded in Kanbrix: a row without a Jira id and its stored object.
async fn local_upload(pool: &PgPool, fx: &Fixture, filename: &str) -> String {
    let id = Uuid::new_v4();
    storage::from_env()
        .unwrap()
        .put(&id.to_string(), bytes::Bytes::from_static(b"mine"))
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO attachments(id,issue_id,uploader_id,storage_key,filename,content_type,size)
         VALUES($1,$2,$3,$4,$5,'image/png',4)",
    )
    .bind(id)
    .bind(fx.issue_id)
    .bind(fx.user_id)
    .bind(id.to_string())
    .bind(filename)
    .execute(pool)
    .await
    .unwrap();
    id.to_string()
}

/// A comment that embeds a file without a name.
fn nameless_comment(n: u32, restricted: bool) -> serde_json::Value {
    let mut comment = media_comment(n, restricted, "");
    comment["body"]["content"][0]["content"][0]["attrs"]
        .as_object_mut()
        .unwrap()
        .remove("alt");
    comment
}

const PLAN: &[(&str, &str)] = &[("1", "plan.png")];

#[tokio::test]
async fn a_file_of_a_comment_that_became_restricted_is_revoked() {
    let storage = ScratchStorage::new().await;
    let pool = test_pool().await;
    let fx = fixture(&pool, "Owner").await;
    first_run(&pool, &fx, PLAN, vec![media_comment(1, false, "plan.png")]).await;
    let files = listed_files(&pool, &fx).await;
    assert_eq!(files.len(), 1);
    assert_eq!(files[0].0, "plan.png");
    let id = files[0].1.clone();
    for query in ["", "?inline=true"] {
        assert_eq!(
            download_status(&pool, &fx, &id, query).await,
            StatusCode::OK
        );
    }
    // Another issue of the project with a copy of the same Jira id and name.
    let other = Fixture {
        issue_id: second_issue(&pool, &fx).await,
        token: fx.token.clone(),
        ..fx
    };
    let others = imported_copy(&pool, &other, "1", "plan.png").await;
    assert_eq!(storage.file_count(), 2);

    let (base, jira) = issue_jira(PLAN, vec![media_comment(1, true, "plan.png")]).await;
    let (counts, result) = comments_then_files(&pool, &fx, &base, &["1"]).await;

    assert!(listed_files(&pool, &fx).await.is_empty());
    for query in ["", "?inline=true"] {
        assert_eq!(
            download_status(&pool, &fx, &id, query).await,
            StatusCode::NOT_FOUND,
            "{query:?}"
        );
    }
    assert_eq!(
        listed_files(&pool, &other).await,
        [("plan.png".to_string(), others.clone())]
    );
    assert_eq!(
        download_status(&pool, &other, &others, "").await,
        StatusCode::OK
    );
    assert_eq!(storage.file_count(), 1);
    assert_eq!(
        serde_json::to_value(&counts).unwrap()["removed_files"],
        json!(["plan.png"])
    );
    assert_eq!((result.imported, result.skipped), (0, 0));
    assert_eq!(result.left_out, ["plan.png"]);
    assert!(jira.downloads.lock().unwrap().is_empty());
    cleanup(&pool, &[fx]).await;
}

#[tokio::test]
async fn files_are_revoked_when_only_the_comments_are_copied() {
    let storage = ScratchStorage::new().await;
    let pool = test_pool().await;
    let fx = fixture(&pool, "Owner").await;
    first_run(&pool, &fx, PLAN, vec![media_comment(1, false, "plan.png")]).await;
    let id = listed_files(&pool, &fx).await[0].1.clone();

    let (base, _) = issue_jira(PLAN, vec![media_comment(1, true, "plan.png")]).await;
    let counts = read_comments(&pool, &fx, &base).await.unwrap();

    assert_eq!(counts.removed_files, ["plan.png"]);
    assert!(listed_files(&pool, &fx).await.is_empty());
    assert_eq!(
        download_status(&pool, &fx, &id, "").await,
        StatusCode::NOT_FOUND
    );
    assert_eq!(storage.file_count(), 0);
    cleanup(&pool, &[fx]).await;
}

#[tokio::test]
async fn a_local_upload_with_the_name_of_a_revoked_file_stays() {
    let storage = ScratchStorage::new().await;
    let pool = test_pool().await;
    let fx = fixture(&pool, "Owner").await;
    first_run(&pool, &fx, PLAN, vec![media_comment(1, false, "plan.png")]).await;
    let upload = local_upload(&pool, &fx, "plan.png").await;

    let (base, _) = issue_jira(PLAN, vec![media_comment(1, true, "plan.png")]).await;
    let counts = read_comments(&pool, &fx, &base).await.unwrap();

    assert_eq!(counts.removed_files, ["plan.png"]);
    assert_eq!(
        listed_files(&pool, &fx).await,
        [("plan.png".to_string(), upload.clone())]
    );
    assert_eq!(
        download_status(&pool, &fx, &upload, "").await,
        StatusCode::OK
    );
    assert_eq!(storage.file_count(), 1);
    cleanup(&pool, &[fx]).await;
}

#[tokio::test]
async fn files_that_public_text_or_the_description_use_as_well_stay() {
    let storage = ScratchStorage::new().await;
    let pool = test_pool().await;
    let fx = fixture(&pool, "Owner").await;
    let files = [("1", "both.png"), ("2", "described.png"), ("3", "gone.png")];
    first_run(
        &pool,
        &fx,
        &files,
        vec![
            media_comment(1, false, "both.png"),
            media_comment(2, false, "both.png"),
            media_comment(3, false, "described.png"),
            media_comment(4, false, "gone.png"),
        ],
    )
    .await;
    let before = listed_files(&pool, &fx).await;
    sqlx::query("UPDATE issues SET description=$2 WHERE id=$1")
        .bind(fx.issue_id)
        .bind(attachment_placeholder("described.png"))
        .execute(&pool)
        .await
        .unwrap();

    let (base, _) = issue_jira(
        &files,
        vec![
            media_comment(1, true, "both.png"),
            media_comment(2, false, "both.png"),
            media_comment(3, true, "described.png"),
            media_comment(4, true, "gone.png"),
        ],
    )
    .await;
    let counts = read_comments(&pool, &fx, &base).await.unwrap();

    assert_eq!(counts.removed_files, ["gone.png"]);
    let after = listed_files(&pool, &fx).await;
    assert_eq!(after, [before[0].clone(), before[1].clone()]);
    for (name, id) in &after {
        assert_eq!(
            download_status(&pool, &fx, id, "").await,
            StatusCode::OK,
            "{name}"
        );
    }
    assert_eq!(storage.file_count(), 2);
    cleanup(&pool, &[fx]).await;
}

#[tokio::test]
async fn copies_sharing_a_public_and_restricted_name_are_all_revoked() {
    let storage = ScratchStorage::new().await;
    let pool = test_pool().await;
    let fx = fixture(&pool, "Owner").await;
    let files = [("1", "shot.png"), ("2", "shot.png")];
    first_run(
        &pool,
        &fx,
        &files,
        vec![media_comment(1, false, "shot.png")],
    )
    .await;

    let (base, _) = issue_jira(
        &files,
        vec![
            media_comment(1, false, "shot.png"),
            media_comment(2, true, "shot.png"),
        ],
    )
    .await;
    let counts = read_comments(&pool, &fx, &base).await.unwrap();

    assert_eq!(counts.removed_files, ["shot.png", "shot.png"]);
    assert!(listed_files(&pool, &fx).await.is_empty());
    assert_eq!(storage.file_count(), 0);
    cleanup(&pool, &[fx]).await;
}

#[tokio::test]
async fn a_nameless_restricted_file_revokes_copies_not_used_publicly() {
    let storage = ScratchStorage::new().await;
    let pool = test_pool().await;
    let fx = fixture(&pool, "Owner").await;
    let files = [("1", "used.png"), ("2", "other.png")];
    first_run(
        &pool,
        &fx,
        &files,
        vec![media_comment(1, false, "used.png")],
    )
    .await;

    let (base, _) = issue_jira(
        &files,
        vec![
            media_comment(1, false, "used.png"),
            nameless_comment(2, true),
        ],
    )
    .await;
    let counts = read_comments(&pool, &fx, &base).await.unwrap();

    assert_eq!(counts.removed_files, ["other.png"]);
    assert_eq!(file_names_of(&pool, &fx).await, ["used.png"]);
    assert_eq!(storage.file_count(), 1);
    cleanup(&pool, &[fx]).await;
}

#[tokio::test]
async fn a_restricted_name_of_a_file_never_copied_revokes_no_other_file() {
    let storage = ScratchStorage::new().await;
    let pool = test_pool().await;
    let fx = fixture(&pool, "Owner").await;
    let files = [("1", "secret.png"), ("2", "other.png")];
    let comments = vec![media_comment(1, true, "secret.png")];
    let (base, _) = issue_jira(&files, comments.clone()).await;
    let (_, first) = comments_then_files(&pool, &fx, &base, &["1", "2"]).await;
    assert_eq!(first.left_out, ["secret.png"]);

    let (base, jira) = issue_jira(&files, comments).await;
    let counts = read_comments(&pool, &fx, &base).await.unwrap();

    assert!(counts.removed_files.is_empty());
    assert_eq!(file_names_of(&pool, &fx).await, ["other.png"]);
    assert_eq!(storage.file_count(), 1);
    // Only Jira's list can say that "secret.png" is one of the issue's files.
    assert_eq!(jira.list_hits.load(Ordering::SeqCst), 1);
    cleanup(&pool, &[fx]).await;
}

#[tokio::test]
async fn copies_jira_no_longer_lists_are_revoked_by_their_stored_name() {
    let storage = ScratchStorage::new().await;
    let pool = test_pool().await;
    let fx = fixture(&pool, "Owner").await;
    let files = [("1", "z.png"), ("2", "a.png")];
    first_run(&pool, &fx, &files, Vec::new()).await;

    let (base, _) = issue_jira(
        &[],
        vec![
            media_comment(1, true, "z.png"),
            media_comment(2, true, "a.png"),
        ],
    )
    .await;
    let counts = read_comments(&pool, &fx, &base).await.unwrap();

    assert_eq!(counts.removed_files, ["a.png", "z.png"], "sorted");
    assert!(listed_files(&pool, &fx).await.is_empty());
    assert_eq!(storage.file_count(), 0);
    cleanup(&pool, &[fx]).await;
}

#[tokio::test]
async fn a_copy_whose_id_jira_now_lists_twice_is_revoked_by_its_stored_name() {
    let storage = ScratchStorage::new().await;
    let pool = test_pool().await;
    let fx = fixture(&pool, "Owner").await;
    first_run(&pool, &fx, PLAN, Vec::new()).await;

    let (base, _) = issue_jira(
        &[("1", "other.png"), ("1", "else.png")],
        vec![media_comment(1, true, "plan.png")],
    )
    .await;
    let counts = read_comments(&pool, &fx, &base).await.unwrap();

    assert_eq!(counts.removed_files, ["plan.png"]);
    assert_eq!(storage.file_count(), 0);
    cleanup(&pool, &[fx]).await;
}

#[tokio::test]
async fn when_the_list_cannot_be_read_nothing_is_written_or_deleted() {
    let storage = ScratchStorage::new().await;
    let pool = test_pool().await;
    for status in [500, 429] {
        let fx = fixture(&pool, "Owner").await;
        first_run(&pool, &fx, PLAN, vec![media_comment(1, false, "plan.png")]).await;
        let files = listed_files(&pool, &fx).await;
        let body = comment_body(&pool, &fx, Some("10001")).await;

        let mut jira = Jira::new("KEY-1", PLAN);
        jira.comments = vec![
            media_comment(1, true, "plan.png"),
            media_comment(2, false, "new.png"),
        ];
        jira.list_status = Some(status);
        let (base, _) = serve_jira(jira).await;
        let error = read_comments(&pool, &fx, &base).await.unwrap_err();

        match status {
            429 => assert!(
                matches!(
                    error,
                    AppError::RateLimited {
                        retry_after_secs: Some(7)
                    }
                ),
                "{error:?}"
            ),
            _ => assert!(
                matches!(&error, AppError::BadRequest(text) if text.contains("HTTP 500")),
                "{error:?}"
            ),
        }
        assert_eq!(listed_files(&pool, &fx).await, files);
        assert_eq!(comment_body(&pool, &fx, Some("10001")).await, body);
        let comments: i64 = sqlx::query_scalar("SELECT count(*) FROM comments WHERE issue_id=$1")
            .bind(fx.issue_id)
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(comments, 1);
        assert_eq!(storage.file_count(), 1);
        sqlx::query("DELETE FROM attachments WHERE issue_id=$1")
            .bind(fx.issue_id)
            .execute(&pool)
            .await
            .unwrap();
        std::fs::remove_dir_all(&storage.root).unwrap();
        cleanup(&pool, &[fx]).await;
    }
}

#[tokio::test]
async fn jiras_list_is_only_read_when_a_copy_could_be_restricted() {
    let _storage = ScratchStorage::new().await;
    let pool = test_pool().await;
    // Imported files, but no restricted comment embeds one.
    let fx = fixture(&pool, "Owner").await;
    first_run(&pool, &fx, PLAN, Vec::new()).await;
    let mut restricted_text = media_comment(2, true, "plan.png");
    restricted_text["body"]["content"] = json!([]);
    let (base, jira) = issue_jira(
        PLAN,
        vec![media_comment(1, false, "plan.png"), restricted_text],
    )
    .await;
    let counts = read_comments(&pool, &fx, &base).await.unwrap();
    assert!(counts.removed_files.is_empty());
    assert_eq!(jira.list_hits.load(Ordering::SeqCst), 0);
    cleanup(&pool, &[fx]).await;

    // A restricted comment embeds a file, but the issue has no imported one.
    let fx = fixture(&pool, "Owner").await;
    local_upload(&pool, &fx, "plan.png").await;
    let (base, jira) = issue_jira(PLAN, vec![media_comment(1, true, "plan.png")]).await;
    let counts = read_comments(&pool, &fx, &base).await.unwrap();
    assert!(counts.removed_files.is_empty());
    assert_eq!(jira.list_hits.load(Ordering::SeqCst), 0);
    assert_eq!(file_names_of(&pool, &fx).await, ["plan.png"]);
    cleanup(&pool, &[fx]).await;
}

#[tokio::test]
async fn files_copied_while_the_comments_are_written_are_revoked_without_the_list() {
    let storage = ScratchStorage::new().await;
    let pool = test_pool().await;
    let fx = fixture(&pool, "Owner").await;
    let (base, jira) = issue_jira(
        PLAN,
        vec![
            media_comment(1, true, "plan.png"),
            media_comment(2, false, "plan.png"),
        ],
    )
    .await;
    // Another copy holds the issue: this run finds no imported file, then waits.
    let mut other = pool.begin().await.unwrap();
    let holder: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
        .fetch_one(&mut *other)
        .await
        .unwrap();
    sqlx::query("SELECT id FROM issues WHERE id=$1 FOR NO KEY UPDATE")
        .bind(fx.issue_id)
        .execute(&mut *other)
        .await
        .unwrap();
    let store = storage::from_env().unwrap();
    let run = read_comments(&pool, &fx, &base);
    let insert = async {
        wait_until_blocked_by(&pool, holder, 1).await;
        let id = Uuid::new_v4();
        store
            .put(&id.to_string(), bytes::Bytes::from_static(b"DATA"))
            .await
            .unwrap();
        sqlx::query(
            "INSERT INTO attachments(id,issue_id,uploader_id,storage_key,filename,content_type,size,external_id)
             VALUES($1,$2,$3,$4,'plan.png','image/png',4,'1')",
        )
        .bind(id)
        .bind(fx.issue_id)
        .bind(fx.user_id)
        .bind(id.to_string())
        .execute(&mut *other)
        .await
        .unwrap();
        other.commit().await.unwrap();
    };
    let (counts, ()) = tokio::join!(run, insert);

    // Without the list nobody knows whether the public name is this file's alone.
    assert_eq!(counts.unwrap().removed_files, ["plan.png"]);
    assert_eq!(jira.list_hits.load(Ordering::SeqCst), 0);
    assert!(listed_files(&pool, &fx).await.is_empty());
    assert_eq!(storage.file_count(), 0);
    cleanup(&pool, &[fx]).await;
}

#[tokio::test]
async fn a_stored_object_that_cannot_be_deleted_does_not_fail_the_request() {
    let storage = ScratchStorage::new().await;
    let pool = test_pool().await;
    let fx = fixture(&pool, "Owner").await;
    first_run(&pool, &fx, PLAN, Vec::new()).await;
    let id = listed_files(&pool, &fx).await[0].1.clone();
    // A directory in the object's place makes the storage delete fail.
    let object = storage.root.join(&id);
    std::fs::remove_file(&object).unwrap();
    std::fs::create_dir(&object).unwrap();

    let (base, _) = issue_jira(PLAN, vec![media_comment(1, true, "plan.png")]).await;
    let counts = read_comments(&pool, &fx, &base).await.unwrap();

    assert_eq!(counts.removed_files, ["plan.png"]);
    assert!(listed_files(&pool, &fx).await.is_empty());
    assert!(object.is_dir());
    cleanup(&pool, &[fx]).await;
}

/// Another issue in the project of the fixture's issue.
async fn second_issue(pool: &PgPool, fx: &Fixture) -> Uuid {
    sqlx::query_scalar(
        "INSERT INTO issues(project_id,issue_number,title,status_id,reporter_id)
         SELECT project_id, 2, 'Second issue', status_id, reporter_id FROM issues WHERE id=$1
         RETURNING id",
    )
    .bind(fx.issue_id)
    .fetch_one(pool)
    .await
    .unwrap()
}

/// A file as an earlier run copied it: its row and its stored object.
async fn imported_copy(pool: &PgPool, fx: &Fixture, external_id: &str, filename: &str) -> String {
    let id = local_upload(pool, fx, filename).await;
    sqlx::query("UPDATE attachments SET external_id=$2 WHERE id=$1")
        .bind(Uuid::parse_str(&id).unwrap())
        .bind(external_id)
        .execute(pool)
        .await
        .unwrap();
    id
}

/// Comments that show "shot.png" both publicly and in a restricted comment.
fn shot_public_and_restricted() -> Vec<serde_json::Value> {
    vec![
        media_comment(1, false, "shot.png"),
        media_comment(2, true, "shot.png"),
    ]
}

const SHOTS: &[(&str, &str)] = &[("1", "shot.png"), ("2", "shot.png")];

#[tokio::test]
async fn copies_jira_no_longer_lists_count_as_sharing_their_name() {
    let storage = ScratchStorage::new().await;
    let pool = test_pool().await;
    let fx = fixture(&pool, "Owner").await;
    first_run(&pool, &fx, SHOTS, vec![media_comment(1, false, "shot.png")]).await;

    let (base, _) = issue_jira(&[], shot_public_and_restricted()).await;
    let counts = read_comments(&pool, &fx, &base).await.unwrap();

    assert_eq!(counts.removed_files, ["shot.png", "shot.png"]);
    assert!(listed_files(&pool, &fx).await.is_empty());
    assert_eq!(storage.file_count(), 0);
    cleanup(&pool, &[fx]).await;
}

#[tokio::test]
async fn an_unlisted_copy_shares_its_name_with_a_listed_one() {
    let storage = ScratchStorage::new().await;
    let pool = test_pool().await;
    let fx = fixture(&pool, "Owner").await;
    first_run(&pool, &fx, SHOTS, vec![media_comment(1, false, "shot.png")]).await;

    let (base, _) = issue_jira(&SHOTS[1..], shot_public_and_restricted()).await;
    let counts = read_comments(&pool, &fx, &base).await.unwrap();

    assert_eq!(counts.removed_files, ["shot.png", "shot.png"]);
    assert!(listed_files(&pool, &fx).await.is_empty());
    assert_eq!(storage.file_count(), 0);
    cleanup(&pool, &[fx]).await;
}

#[tokio::test]
async fn a_listed_file_that_shares_its_name_with_an_unlisted_copy_is_not_copied() {
    let storage = ScratchStorage::new().await;
    let pool = test_pool().await;
    let fx = fixture(&pool, "Owner").await;
    imported_copy(&pool, &fx, "1", "shot.png").await;
    let (base, jira) = issue_jira(&SHOTS[1..], Vec::new()).await;
    let comment_files = CommentFiles {
        also_public: names(&["shot.png"]),
        public: names(&["shot.png"]),
        ..CommentFiles::default()
    };

    let result = from_jira(&pool, &fx, &base, &["2"], &comment_files)
        .await
        .unwrap();

    assert_eq!(result.left_out, ["shot.png"]);
    assert!(jira.downloads.lock().unwrap().is_empty());
    assert_eq!(storage.file_count(), 1);
    cleanup(&pool, &[fx]).await;
}

#[tokio::test]
async fn an_unlisted_copy_does_not_make_a_restricted_name_known() {
    let _storage = ScratchStorage::new().await;
    let pool = test_pool().await;
    let fx = fixture(&pool, "Owner").await;
    imported_copy(&pool, &fx, "1", "old.png").await;
    imported_copy(&pool, &fx, "2", "other.png").await;

    // "old.png" is not on Jira's list, so any listed file might be the one meant.
    let (base, _) = issue_jira(
        &[("2", "other.png")],
        vec![media_comment(1, true, "old.png")],
    )
    .await;
    let counts = read_comments(&pool, &fx, &base).await.unwrap();

    assert_eq!(counts.removed_files, ["old.png", "other.png"]);
    cleanup(&pool, &[fx]).await;
}

#[tokio::test]
async fn stored_objects_are_deleted_although_the_request_is_dropped() {
    let storage = ScratchStorage::new().await;
    let pool = test_pool().await;
    let fx = fixture(&pool, "Owner").await;
    const COPIES: usize = 20;
    for n in 0..COPIES {
        imported_copy(&pool, &fx, &n.to_string(), "plan.png").await;
    }
    let (base, _) = issue_jira(&[], vec![media_comment(1, true, "plan.png")]).await;

    // Drop the request, as a client that disconnects does, once the deleting began.
    let mut request = Box::pin(read_comments(&pool, &fx, &base));
    while storage.file_count() == COPIES {
        assert!(futures_util::poll!(request.as_mut()).is_pending());
        tokio::time::sleep(std::time::Duration::from_millis(1)).await;
    }
    drop(request);

    for _ in 0..500 {
        if storage.file_count() == 0 {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    assert_eq!(storage.file_count(), 0);
    cleanup(&pool, &[fx]).await;
}
