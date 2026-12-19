//! Import runs: retrying what failed in a finished run.
//!
//! Jira is a loopback mock. What fails is made to fail by the mock, and healed by changing the
//! mock again, so that the retry has something to retry. Requests are counted from the moment
//! of the retry on. Every test that can store a file holds a scratch storage directory of its
//! own.

use super::support::{
    cleanup, fixture, json_request,
    mock_jira::{issue_id, LabelRule, Seen, Settings, SPRINT_FIELD},
    test_pool, test_router, ScratchStorage,
};
use super::sync_runs_comments_test::{quick, settle_with};
use super::sync_runs_files_test::{quiet, texts_of};
use super::sync_runs_issues_test::{app_of, World, BULK};
use super::sync_runs_sprint_import_test::{configure, placement, quarters, rule, sprints_of, Spr};
use super::sync_runs_start_test::destination_keyed;
use super::sync_runs_step_test::{add_run, drive, run_path, runs_path};
use axum::{
    body::{to_bytes, Body},
    http::{header, Method, Request, StatusCode},
};
use kanbrix_api::domain::workspaces::jira_source::JiraApi;
use serde_json::{json, Value};
use sqlx::PgPool;
use std::collections::BTreeMap;
use std::sync::Arc;
use tower::ServiceExt;
use uuid::Uuid;

const SEARCH: &str = "POST /rest/api/3/search/jql";
const COMMENTS: &str = "GET /rest/api/3/issue/{key}/comment";
const DOWNLOAD: &str = "GET /rest/api/3/attachment/content/{id}";

// ---- helpers ---------------------------------------------------------------

/// What the retry answers, whatever it is.
async fn post_retry(world: &World) -> (StatusCode, Value) {
    let response = app_of(world)
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri(format!("{}/retry", run_path(&world.fx, world.run)))
                .header(header::AUTHORIZATION, format!("Bearer {}", world.fx.token))
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from("{}"))
                .unwrap(),
        )
        .await
        .unwrap();
    let status = response.status();
    let body = to_bytes(response.into_body(), 64 * 1024).await.unwrap();
    (status, serde_json::from_slice(&body).unwrap_or(Value::Null))
}

async fn retry(world: &World) -> Value {
    let (status, body) = post_retry(world).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    body
}

/// After a retry: what went back to the scan is read again, then the import is started with the
/// same destination and worked until nothing is left.
async fn carry_on(world: &World, attachments: bool) {
    if world.run_status().await == "scanning" {
        drive(&world.state, world.run, &world.source(), "ready").await;
    }
    assert_eq!(world.run_status().await, "ready");
    world.start(attachments).await;
    settle_with(world, &quick()).await;
}

async fn settled(world: &World, attachments: bool) {
    world.start(attachments).await;
    settle_with(world, &quick()).await;
    assert_eq!(world.run_status().await, "finished");
}

/// The requests the mock got after the first `mark`.
fn since(world: &World, mark: usize) -> Vec<Seen> {
    world.mock.requests()[mark..].to_vec()
}

fn on(route: &'static str) -> impl Fn(&&Seen) -> bool {
    move |seen| seen.route == route
}

/// The Jira ids of every bulk fetch, sorted.
fn fetched(requests: &[Seen]) -> Vec<String> {
    let mut ids: Vec<String> = requests
        .iter()
        .filter(on(BULK))
        .flat_map(|seen| {
            let body: Value = serde_json::from_str(&seen.body).unwrap();
            body["issueIdsOrKeys"]
                .as_array()
                .unwrap()
                .iter()
                .map(|id| id.as_str().unwrap().to_string())
                .collect::<Vec<_>>()
        })
        .collect();
    ids.sort();
    ids
}

/// The issues whose comments were asked for by their own request, sorted.
fn threads_read(requests: &[Seen]) -> Vec<String> {
    let mut ids: Vec<String> = requests
        .iter()
        .filter(on(COMMENTS))
        .map(|seen| seen.path.split('/').rev().nth(1).unwrap().to_string())
        .collect();
    ids.sort();
    ids.dedup();
    ids
}

fn downloads(requests: &[Seen]) -> Vec<String> {
    let mut ids: Vec<String> = requests
        .iter()
        .filter(on(DOWNLOAD))
        .map(|seen| seen.path.rsplit('/').next().unwrap().to_string())
        .collect();
    ids.sort();
    ids
}

/// A project in which something fails in every phase: issue 14 cannot be read by the scan, issue
/// 9 has a label the database refuses, the long thread of issue 21 cannot be read, and the first
/// of the two files of issue 6 is gone.
fn everything_fails(s: &mut Settings) {
    quiet(40, s);
    s.files.remove(&6);
    s.fail_ids.insert(14);
    let rule: LabelRule = Arc::new(|n| {
        if n == 9 {
            vec!["fine".into(), "x".repeat(65)]
        } else {
            vec![]
        }
    });
    s.labels = Some(rule);
    s.comment_failures.insert(21);
    s.files.insert(
        6,
        vec![
            super::support::mock_jira::MockFile::new(601, "image.png")
                .typed("image/png", "image/png"),
            super::support::mock_jira::MockFile::new(602, "other.png")
                .typed("image/png", "image/png"),
        ],
    );
    s.file_status.insert(601, (404, None));
}

/// What was wrong is right again.
fn healed(s: &mut Settings) {
    s.fail_ids.clear();
    s.labels = None;
    s.comment_failures.clear();
    s.file_status.clear();
}

/// The number of every issue of the destination by its Jira key, or its title when it has none,
/// and the counter of the project.
async fn numbers(world: &World) -> (BTreeMap<String, i32>, i32) {
    let rows: Vec<(String, i32)> = sqlx::query_as(
        "SELECT COALESCE(external_id, title), issue_number FROM issues WHERE project_id = $1",
    )
    .bind(world.dest.id)
    .fetch_all(&world.pool)
    .await
    .unwrap();
    (rows.into_iter().collect(), world.counter().await)
}

async fn run_row(world: &World) -> (String, bool) {
    sqlx::query_as("SELECT status, finished_at IS NULL FROM import_runs WHERE id = $1")
        .bind(world.run)
        .fetch_one(&world.pool)
        .await
        .unwrap()
}

async fn issue_row(
    world: &World,
    n: u64,
) -> (
    String,
    Option<String>,
    i16,
    bool,
    Option<i32>,
    Option<String>,
) {
    sqlx::query_as(
        "SELECT state, reason, attempts, alone, planned_number, external_id FROM import_run_issues
         WHERE run_id = $1 AND source_issue_id = $2",
    )
    .bind(world.run)
    .bind(issue_id(n))
    .fetch_one(&world.pool)
    .await
    .unwrap()
}

async fn thread_state(world: &World, n: u64) -> (String, Option<String>) {
    sqlx::query_as(
        "SELECT comments_state, comments_error FROM import_run_issues
         WHERE run_id = $1 AND source_issue_id = $2",
    )
    .bind(world.run)
    .bind(issue_id(n))
    .fetch_one(&world.pool)
    .await
    .unwrap()
}

async fn file_states(world: &World, n: u64) -> Vec<(String, String, bool, i16)> {
    sqlx::query_as(
        "SELECT f.source_file_id, f.state, f.checked, f.attempts
         FROM import_run_files f JOIN import_run_issues i ON i.run_id = f.run_id AND i.seq = f.seq
         WHERE f.run_id = $1 AND i.source_issue_id = $2 ORDER BY f.position",
    )
    .bind(world.run)
    .bind(issue_id(n))
    .fetch_all(&world.pool)
    .await
    .unwrap()
}

async fn report(world: &World, section: &str) -> Vec<Value> {
    let mut rows = Vec::new();
    let mut after: Option<String> = None;
    loop {
        let query = match &after {
            None => format!("section={section}"),
            Some(cursor) => format!("section={section}&after={cursor}"),
        };
        let page = json_request(
            &app_of(world),
            &world.fx.token,
            Method::GET,
            &format!("{}/report?{query}", run_path(&world.fx, world.run)),
            json!({}),
            StatusCode::OK,
        )
        .await;
        rows.extend(page["rows"].as_array().unwrap().iter().cloned());
        match page["next"].as_str() {
            Some(next) => after = Some(next.to_string()),
            None => return rows,
        }
    }
}

// ---- what is retried ---------------------------------------------------------

#[tokio::test]
async fn retry_imports_only_failed_issues() {
    let _storage = ScratchStorage::new().await;
    let world = World::ready_with(40, |mock| mock.set(everything_fails)).await;
    // The scan could not read issue 14.
    assert_eq!(issue_row(&world, 14).await.0, "failed");
    settled(&world, true).await;
    let states = world.states().await;
    assert_eq!(
        (states.get("created"), states.get("failed")),
        (Some(&38), Some(&2))
    );
    assert_eq!(world.rows().await[&9].state, "failed");
    assert_eq!(thread_state(&world, 21).await.0, "failed");
    assert_eq!(file_states(&world, 6).await[0].1, "failed");
    let imported: BTreeMap<u64, Option<Uuid>> = world
        .rows()
        .await
        .into_iter()
        .filter(|(_, row)| row.state == "created")
        .map(|(n, row)| (n, row.issue_id))
        .collect();

    // What was wrong is right again, and the run is retried.
    world.mock.set(healed);
    let mark = world.mock.requests().len();
    let answer = retry(&world).await;
    assert_eq!(answer["status"], "scanning");
    assert_eq!(answer["finished_at"], Value::Null, "the run is open again");
    carry_on(&world, true).await;
    assert_eq!(world.run_status().await, "finished");

    // Every issue is imported, the ones that were are the same issues, nothing is made twice.
    let states = world.states().await;
    assert_eq!(states.get("created"), Some(&40), "{states:?}");
    for (n, issue) in &imported {
        assert_eq!(&world.rows().await[n].issue_id, issue, "issue {n}");
    }
    assert_eq!(world.issue_count().await, 40);
    assert_eq!(thread_state(&world, 21).await.0, "done");
    assert!(file_states(&world, 6)
        .await
        .iter()
        .all(|file| file.1 == "done"));

    // And Jira was asked for the failed ones only: issue 14 for the scan and for the import,
    // issue 9 for the import; the thread of issue 21 and of issue 6 (whose file is copied again,
    // so that its comments are read first); the file that failed.
    let requests = since(&world, mark);
    assert_eq!(fetched(&requests), {
        let mut ids = vec![issue_id(14), issue_id(14), issue_id(9)];
        ids.sort();
        ids
    });
    assert_eq!(requests.iter().filter(on(SEARCH)).count(), 0, "no listing");
    assert_eq!(threads_read(&requests), {
        let mut ids = vec![issue_id(21), issue_id(6)];
        ids.sort();
        ids
    });
    assert_eq!(downloads(&requests), ["601"]);
    assert!(report(&world, "content_failures").await.is_empty());
    world.finish().await;
}

#[tokio::test]
async fn an_issue_that_failed_before_it_had_a_key_is_scanned_again() {
    let world = World::ready_with(20, |mock| {
        mock.set(|s| {
            s.fail_ids.insert(14);
        })
    })
    .await;
    let (state, reason, attempts, _, _, key) = issue_row(&world, 14).await;
    assert_eq!((state.as_str(), attempts, key), ("failed", 3, None));
    assert!(reason.is_some());
    settled(&world, false).await;
    world.mock.set(healed);

    retry(&world).await;
    // Back where the scan finds it: no key, no reason, no attempt, no number.
    let (state, reason, attempts, alone, planned, key) = issue_row(&world, 14).await;
    assert_eq!(
        (state.as_str(), reason, attempts, alone, planned, key),
        ("listed", None, 0, false, None, None)
    );
    let (status, no_finish) = run_row(&world).await;
    assert_eq!((status.as_str(), no_finish), ("scanning", true));
    // The import cannot start before the scan has read it.
    let refused = start_status(&world).await;
    assert_eq!(refused, StatusCode::CONFLICT);

    carry_on(&world, false).await;
    assert_eq!(world.run_status().await, "finished");
    let row = &world.rows().await[&14];
    assert_eq!((row.state.as_str(), row.reason.clone()), ("created", None));
    assert_eq!(world.issue_count().await, 20);
    world.finish().await;
}

/// What a start with the destination of the world answers.
async fn start_status(world: &World) -> StatusCode {
    let request = world.dest.request();
    let response = app_of(world)
        .oneshot(
            Request::builder()
                .method(Method::POST)
                .uri(format!("{}/start", run_path(&world.fx, world.run)))
                .header(header::AUTHORIZATION, format!("Bearer {}", world.fx.token))
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({
                        "target_project_id": request.target_project_id,
                        "status_mapping": {
                            "workflow_revision": request.status_mapping.workflow_revision,
                            "status_ids": request.status_mapping.status_ids,
                        },
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    response.status()
}

#[tokio::test]
async fn retry_of_only_threads_reads_only_those_threads() {
    let world = World::ready_with(30, |mock| {
        mock.set(|s| {
            s.comment_failures.insert(21);
            s.comment_failures.insert(26);
        })
    })
    .await;
    // Issue 26 has a thread of its own, and the other issues have none.
    world.mock.set(|s| {
        s.comment_totals.insert(26, 25);
    });
    settled(&world, false).await;
    assert_eq!(thread_state(&world, 21).await.0, "failed");
    assert_eq!(thread_state(&world, 26).await.0, "failed");
    assert_eq!(world.states().await.get("created"), Some(&30));
    world.mock.set(healed);

    let mark = world.mock.requests().len();
    let answer = retry(&world).await;
    // Nothing goes back to the scan: the run is ready, with its destination.
    assert_eq!(answer["status"], "ready");
    assert!(answer["destination"]["project_id"].is_string());
    assert_eq!(run_row(&world).await, ("ready".to_string(), true));
    let (state, error) = thread_state(&world, 21).await;
    assert_eq!((state.as_str(), error), ("pending", None));
    // The start has no issue to plan and goes on with the threads.
    carry_on(&world, false).await;
    assert_eq!(world.run_status().await, "finished");
    let requests = since(&world, mark);
    assert_eq!(fetched(&requests), Vec::<String>::new());
    assert_eq!(requests.iter().filter(on(SEARCH)).count(), 0);
    let mut both = vec![issue_id(21), issue_id(26)];
    both.sort();
    assert_eq!(threads_read(&requests), both);
    assert_eq!(thread_state(&world, 21).await.0, "done");
    assert_eq!(thread_state(&world, 26).await.0, "done");
    world.finish().await;
}

#[tokio::test]
async fn retry_of_only_files_reads_the_thread_of_the_issue_first_and_copies_the_files_that_failed()
{
    let _storage = ScratchStorage::new().await;
    let world = World::ready_with(30, |mock| {
        mock.set(|s| {
            quiet(30, s);
            s.files.insert(
                6,
                vec![
                    super::support::mock_jira::MockFile::new(601, "gone.png")
                        .typed("image/png", "image/png"),
                    super::support::mock_jira::MockFile::new(602, "fine.png")
                        .typed("image/png", "image/png"),
                ],
            );
            s.file_status.insert(601, (404, None));
        })
    })
    .await;
    settled(&world, true).await;
    let files = file_states(&world, 6).await;
    assert_eq!(
        files.iter().map(|f| f.1.as_str()).collect::<Vec<_>>(),
        ["failed", "done"]
    );
    assert_eq!(world.states().await.get("created"), Some(&30));
    world.mock.set(healed);

    let mark = world.mock.requests().len();
    let answer = retry(&world).await;
    assert_eq!(answer["status"], "ready");
    // The failed file is open again, not checked, with no attempt; the one that was copied stays.
    let files = file_states(&world, 6).await;
    assert_eq!(files[0], ("601".to_string(), "pending".into(), false, 0));
    assert_eq!(files[1].1, "done");
    // Its thread is read again first, though the issue's comments were complete.
    assert_eq!(thread_state(&world, 6).await.0, "pending");
    carry_on(&world, true).await;
    assert_eq!(world.run_status().await, "finished");
    let requests = since(&world, mark);
    assert_eq!(fetched(&requests), Vec::<String>::new());
    assert_eq!(threads_read(&requests), [issue_id(6)]);
    assert_eq!(downloads(&requests), ["601"]);
    assert!(file_states(&world, 6).await.iter().all(|f| f.1 == "done"));
    assert_eq!(thread_state(&world, 6).await.0, "done");
    world.finish().await;
}

async fn comment_counts(world: &World, n: u64) -> (i32, i32, i32) {
    sqlx::query_as(
        "SELECT restricted_comments, removed_comments, empty_comments FROM import_run_issues
         WHERE run_id = $1 AND source_issue_id = $2",
    )
    .bind(world.run)
    .bind(issue_id(n))
    .fetch_one(&world.pool)
    .await
    .unwrap()
}

#[tokio::test]
async fn a_retry_of_a_file_leaves_the_comments_of_its_thread_and_their_counts_alone() {
    let _storage = ScratchStorage::new().await;
    let world = World::ready_with(30, |mock| {
        mock.set(|s| {
            quiet(30, s);
            s.files.insert(
                3,
                vec![
                    super::support::mock_jira::MockFile::new(301, "gone.png")
                        .typed("image/png", "image/png"),
                    super::support::mock_jira::MockFile::new(302, "fine.png")
                        .typed("image/png", "image/png"),
                ],
            );
            s.file_status.insert(301, (404, None));
            // The first comment of issue 3 shows the file that is copied.
            s.comment_media.insert((3, 1), vec!["fine.png".into()]);
        })
    })
    .await;
    // An earlier import left a copy of a comment that Jira no longer has: the first pass removes it.
    let existing = world.existing(3, Some("KEY-3"), "Doing").await;
    sqlx::query(
        "INSERT INTO comments (issue_id, author_id, body, external_id)
         VALUES ($1, $2, 'stale', 'stale-1')",
    )
    .bind(existing)
    .bind(world.fx.user_id)
    .execute(&world.pool)
    .await
    .unwrap();
    settled(&world, true).await;
    let texts = texts_of(&world.pool, existing).await;
    assert!(
        texts.iter().any(|text| text.contains("FILE-302")),
        "the first pass linked the copy: {texts:?}"
    );
    let counts = comment_counts(&world, 3).await;
    assert_eq!(counts.1, 1, "the stale copy was removed");
    let files = file_states(&world, 3).await;
    assert_eq!(
        files.iter().map(|f| f.1.as_str()).collect::<Vec<_>>(),
        ["failed", "done"]
    );

    // The retry gives the failed file back, and Jira still does not have it.
    retry(&world).await;
    assert_eq!(thread_state(&world, 3).await.0, "pending");
    carry_on(&world, true).await;
    assert_eq!(world.run_status().await, "finished");
    assert_eq!(
        texts_of(&world.pool, existing).await,
        texts,
        "the working link of the other file is still there"
    );
    assert_eq!(comment_counts(&world, 3).await, counts, "no count changed");
    let files = file_states(&world, 3).await;
    assert_eq!(
        files.iter().map(|f| f.1.as_str()).collect::<Vec<_>>(),
        ["failed", "done"]
    );
    assert_eq!(thread_state(&world, 3).await.0, "done");
    world.finish().await;
}

const FILES_OFF: &str = "Files were turned off when the import was started again";

#[tokio::test]
async fn a_start_without_files_after_a_retry_settles_the_open_files_and_a_later_retry_brings_them_back(
) {
    let _storage = ScratchStorage::new().await;
    let world = World::ready_with(30, |mock| {
        mock.set(|s| {
            quiet(30, s);
            // Issue 6: only a file fails. Issue 21: its thread fails, and so does a file.
            s.files.insert(
                6,
                vec![
                    super::support::mock_jira::MockFile::new(601, "gone.png")
                        .typed("image/png", "image/png"),
                    super::support::mock_jira::MockFile::new(602, "fine.png")
                        .typed("image/png", "image/png"),
                ],
            );
            s.files.insert(
                21,
                vec![super::support::mock_jira::MockFile::new(2101, "lost.png")
                    .typed("image/png", "image/png")],
            );
            s.file_status.insert(601, (404, None));
            s.file_status.insert(2101, (404, None));
            s.comment_failures.insert(21);
        })
    })
    .await;
    settled(&world, true).await;
    assert_eq!(thread_state(&world, 6).await.0, "done");
    assert_eq!(thread_state(&world, 21).await.0, "failed");
    world.mock.set(healed);

    retry(&world).await;
    // Both threads are read again before the files are looked at.
    assert_eq!(thread_state(&world, 6).await.0, "pending");
    assert_eq!(thread_state(&world, 21).await.0, "pending");

    // Started again without files.
    let mark = world.mock.requests().len();
    carry_on(&world, false).await;
    assert_eq!(world.run_status().await, "finished");
    let requests = since(&world, mark);
    // Nothing is copied. The thread of issue 6 was only read again for its file, so it is not
    // read; the thread of issue 21 failed itself and still is.
    assert_eq!(downloads(&requests), Vec::<String>::new());
    assert_eq!(threads_read(&requests), [issue_id(21)]);
    assert_eq!(thread_state(&world, 6).await, ("done".to_string(), None));
    assert_eq!(thread_state(&world, 21).await, ("done".to_string(), None));
    // The open files are settled as failed, with the reason. The one that was copied stays.
    let files = file_states(&world, 6).await;
    assert_eq!(files[0].1, "failed");
    assert_eq!(files[1].1, "done");
    assert_eq!(file_states(&world, 21).await[0].1, "failed");
    let reasons: Vec<Option<String>> = sqlx::query_scalar(
        "SELECT reason FROM import_run_files WHERE run_id = $1 AND state = 'failed' ORDER BY seq",
    )
    .bind(world.run)
    .fetch_all(&world.pool)
    .await
    .unwrap();
    assert_eq!(
        reasons,
        [Some(FILES_OFF.to_string()), Some(FILES_OFF.to_string())]
    );
    let failures = report(&world, "content_failures").await;
    let errors: Vec<&str> = failures
        .iter()
        .map(|row| row["error"].as_str().unwrap())
        .collect();
    assert_eq!(
        errors,
        [
            // The listing starts with the highest number.
            format!("lost.png: {FILES_OFF}"),
            format!("gone.png: {FILES_OFF}")
        ]
    );

    // A retry with files on brings them back, with the threads they need.
    retry(&world).await;
    assert_eq!(file_states(&world, 6).await[0].1, "pending");
    assert_eq!(thread_state(&world, 6).await.0, "pending");
    let mark = world.mock.requests().len();
    carry_on(&world, true).await;
    assert_eq!(world.run_status().await, "finished");
    let requests = since(&world, mark);
    assert_eq!(downloads(&requests), ["2101", "601"]);
    let mut both = vec![issue_id(21), issue_id(6)];
    both.sort();
    assert_eq!(threads_read(&requests), both);
    assert!(file_states(&world, 6).await.iter().all(|f| f.1 == "done"));
    assert!(file_states(&world, 21).await.iter().all(|f| f.1 == "done"));
    assert!(report(&world, "content_failures").await.is_empty());
    world.finish().await;
}

#[tokio::test]
async fn retry_of_only_sprints_decides_the_sprints_again_and_reads_no_issue() {
    let world = World::ready_with(18, |mock| {
        mock.set(|s| s.sprint_field = Some(SPRINT_FIELD.into()))
    })
    .await;
    // One sprint that cannot be stored.
    sqlx::query(
        "UPDATE import_run_sprints SET name = '   ' WHERE run_id = $1 AND external_id = '2'",
    )
    .bind(world.run)
    .execute(&world.pool)
    .await
    .unwrap();
    settled(&world, false).await;
    let (state, _): (String, Option<String>) =
        sqlx::query_as("SELECT sprints_state, sprints_reason FROM import_runs WHERE id = $1")
            .bind(world.run)
            .fetch_one(&world.pool)
            .await
            .unwrap();
    assert_eq!(state, "failed");
    assert_eq!(world.states().await.get("created"), Some(&18));

    sqlx::query(
        "UPDATE import_run_sprints SET name = 'Sprint 2' WHERE run_id = $1 AND external_id = '2'",
    )
    .bind(world.run)
    .execute(&world.pool)
    .await
    .unwrap();
    let mark = world.mock.requests().len();
    let answer = retry(&world).await;
    assert_eq!(answer["status"], "ready");
    carry_on(&world, false).await;
    assert_eq!(world.run_status().await, "finished");
    let (state, imported): (String, i32) =
        sqlx::query_as("SELECT sprints_state, sprints_imported FROM import_runs WHERE id = $1")
            .bind(world.run)
            .fetch_one(&world.pool)
            .await
            .unwrap();
    assert_eq!(state, "done");
    assert!(imported > 0);
    let sprints: i64 = sqlx::query_scalar("SELECT count(*) FROM sprints WHERE project_id = $1")
        .bind(world.dest.id)
        .fetch_one(&world.pool)
        .await
        .unwrap();
    assert_eq!(sprints, i64::from(imported));
    assert_eq!(world.states().await.get("created"), Some(&18));
    assert!(since(&world, mark).is_empty(), "no request to Jira");
    world.finish().await;
}

#[tokio::test]
async fn retry_after_retry_retries_only_what_still_fails() {
    let _storage = ScratchStorage::new().await;
    let world = World::ready_with(40, |mock| mock.set(everything_fails)).await;
    settled(&world, true).await;
    // First round: the scan can read issue 14 and the thread is fine, issue 9 and the file still
    // fail.
    world.mock.set(|s| {
        s.fail_ids.clear();
        s.comment_failures.clear();
    });
    retry(&world).await;
    carry_on(&world, true).await;
    assert_eq!(world.run_status().await, "finished");
    let states = world.states().await;
    assert_eq!(
        (states.get("created"), states.get("failed")),
        (Some(&39), Some(&1))
    );
    assert_eq!(world.rows().await[&9].state, "failed");
    assert_eq!(file_states(&world, 6).await[0].1, "failed");
    assert_eq!(thread_state(&world, 21).await.0, "done");
    // The failure of the second round is the one of the first: the same words.
    let first = world.rows().await[&9].reason.clone();

    // Second round: only issue 9 and the file go back.
    let mark = world.mock.requests().len();
    retry(&world).await;
    assert_eq!(world.rows().await[&9].state, "pending");
    carry_on(&world, true).await;
    assert_eq!(world.run_status().await, "finished");
    assert_eq!(world.rows().await[&9].state, "failed");
    assert_eq!(world.rows().await[&9].reason, first);
    let requests = since(&world, mark);
    assert_eq!(fetched(&requests), [issue_id(9)]);
    assert_eq!(downloads(&requests), ["601"]);

    // Third round: everything is right, and one more retry finishes it.
    world.mock.set(healed);
    retry(&world).await;
    carry_on(&world, true).await;
    assert_eq!(world.states().await.get("created"), Some(&40));
    assert!(file_states(&world, 6).await.iter().all(|f| f.1 == "done"));
    // Nothing failed any more: nothing to retry.
    let (status, body) = post_retry(&world).await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert!(
        body["error"]["message"]
            .as_str()
            .unwrap()
            .contains("Nothing to retry"),
        "{body}"
    );
    assert_eq!(world.run_status().await, "finished");
    world.finish().await;
}

// ---- when a retry is refused -----------------------------------------------------------

#[tokio::test]
async fn a_retry_is_refused_unless_the_run_has_finished_with_something_that_failed() {
    let pool = test_pool().await;
    let app = test_router(pool.clone());
    let fx = fixture(&pool, "Owner").await;
    let mut messages = BTreeMap::new();
    for status in [
        "uploading",
        "listing",
        "scanning",
        "ready",
        "importing",
        "cancelled",
    ] {
        let run = add_run(&pool, fx.workspace_id, status).await;
        // Something failed in each of them, which does not matter before the run has finished.
        sqlx::query(
            "INSERT INTO import_run_issues (run_id, seq, source_issue_id, state, reason)
             VALUES ($1, 1, '1', 'failed', 'x')",
        )
        .bind(run)
        .execute(&pool)
        .await
        .unwrap();
        let answer = json_request(
            &app,
            &fx.token,
            Method::POST,
            &format!("{}/retry", run_path(&fx, run)),
            json!({}),
            StatusCode::CONFLICT,
        )
        .await;
        let message = answer["error"]["message"].as_str().unwrap().to_string();
        let left: String = sqlx::query_scalar("SELECT status FROM import_runs WHERE id = $1")
            .bind(run)
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(left, status, "a refused retry changes nothing");
        messages.insert(status, message);
    }
    // A message for each status, and they say different things.
    let distinct: std::collections::BTreeSet<&String> = messages.values().collect();
    assert_eq!(distinct.len(), 6, "{messages:#?}");
    // A finished run with nothing that failed.
    let run = add_run(&pool, fx.workspace_id, "finished").await;
    sqlx::query("UPDATE import_runs SET finished_at = now() WHERE id = $1")
        .bind(run)
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO import_run_issues (run_id, seq, source_issue_id, state) VALUES
             ($1, 1, '1', 'created'), ($1, 2, '2', 'skipped'), ($1, 3, '3', 'updated')",
    )
    .bind(run)
    .execute(&pool)
    .await
    .unwrap();
    let answer = json_request(
        &app,
        &fx.token,
        Method::POST,
        &format!("{}/retry", run_path(&fx, run)),
        json!({}),
        StatusCode::CONFLICT,
    )
    .await;
    assert_eq!(answer["error"]["message"], "Nothing to retry");
    cleanup(&pool, &[fx]).await;
}

#[tokio::test]
async fn two_retries_at_once_let_one_win_and_the_other_get_the_conflict_of_the_status() {
    let world = World::ready_with(30, |mock| {
        mock.set(|s| {
            s.fail_ids.insert(14);
        })
    })
    .await;
    settled(&world, false).await;
    world.mock.set(healed);
    let (first, second) = tokio::join!(post_retry(&world), post_retry(&world));
    let mut statuses = [first.0, second.0];
    statuses.sort();
    assert_eq!(statuses, [StatusCode::OK, StatusCode::CONFLICT]);
    let loser = if first.0 == StatusCode::CONFLICT {
        &first
    } else {
        &second
    };
    assert!(
        loser.1["error"]["message"]
            .as_str()
            .unwrap()
            .contains("still reading its issues"),
        "{}",
        loser.1
    );
    // What the winner did was done once.
    let (status, no_finish) = run_row(&world).await;
    assert_eq!((status.as_str(), no_finish), ("scanning", true));
    assert_eq!(issue_row(&world, 14).await.0, "listed");
    world.finish().await;
}

// ---- what the retry starts again with --------------------------------------------------------

#[tokio::test]
async fn the_start_after_a_retry_needs_the_destination_of_the_run_and_may_leave_the_files_out() {
    let _storage = ScratchStorage::new().await;
    let world = World::ready_with(40, |mock| mock.set(everything_fails)).await;
    settled(&world, true).await;
    world.mock.set(healed);
    retry(&world).await;
    if world.run_status().await == "scanning" {
        drive(&world.state, world.run, &world.source(), "ready").await;
    }
    // Another project of the workspace is refused, with the key of the one the run imports into.
    let other = destination_keyed(&world.pool, &world.fx, "OTHER").await;
    let answer = json_request(
        &app_of(&world),
        &world.fx.token,
        Method::POST,
        &format!("{}/start", run_path(&world.fx, world.run)),
        json!({
            "target_project_id": other.id,
            "status_mapping": {
                "workflow_revision": other.request().status_mapping.workflow_revision,
                "status_ids": other.request().status_mapping.status_ids,
            },
        }),
        StatusCode::CONFLICT,
    )
    .await;
    let message = answer["error"]["message"].as_str().unwrap();
    assert!(message.contains("KEY"), "{message}");
    assert_eq!(world.run_status().await, "ready");
    // The numbers and the sprints were decided by the first start: no other choice is taken.
    for (keep_source_ids, import_sprints) in [(false, true), (true, false)] {
        let request = world.dest.request();
        let answer = json_request(
            &app_of(&world),
            &world.fx.token,
            Method::POST,
            &format!("{}/start", run_path(&world.fx, world.run)),
            json!({
                "target_project_id": request.target_project_id,
                "status_mapping": {
                    "workflow_revision": request.status_mapping.workflow_revision,
                    "status_ids": request.status_mapping.status_ids,
                },
                "keep_source_ids": keep_source_ids,
                "import_sprints": import_sprints,
            }),
            StatusCode::CONFLICT,
        )
        .await;
        assert_eq!(answer["error"]["code"], "IMPORT_OPTIONS_FIXED", "{answer}");
        assert_eq!(world.run_status().await, "ready");
    }
    // The same project without the files: the issues and the files are not asked for again.
    let mut request = world.dest.request();
    request.keep_source_ids = true;
    request.import_attachments = false;
    let answer = json_request(
        &app_of(&world),
        &world.fx.token,
        Method::POST,
        &format!("{}/start", run_path(&world.fx, world.run)),
        json!({
            "target_project_id": request.target_project_id,
            "status_mapping": {
                "workflow_revision": request.status_mapping.workflow_revision,
                "status_ids": request.status_mapping.status_ids,
            },
            "keep_source_ids": true,
            "import_attachments": false,
            "import_sprints": true,
        }),
        StatusCode::OK,
    )
    .await;
    assert_eq!(answer["options"]["import_attachments"], false);
    assert_eq!(answer["destination"]["project_key"], "KEY");
    settle_with(&world, &quick()).await;
    assert_eq!(world.run_status().await, "finished");
    world.finish().await;
}

/// A plain issue of the destination that is in the way of a Jira number.
async fn in_the_way(world: &World) -> Vec<Uuid> {
    let mut ids = Vec::new();
    for number in [5, 9, 14] {
        ids.push(world.existing(number, None, "Backlog").await);
    }
    ids
}

#[tokio::test]
async fn the_numbers_and_the_counter_after_a_retry_are_those_of_a_run_in_which_nothing_failed() {
    // The run in which nothing fails.
    let clean = World::ready_with(40, |mock| {
        mock.set(|s| {
            quiet(40, s);
        })
    })
    .await;
    in_the_way(&clean).await;
    settled(&clean, false).await;

    // The run in which two issues fail, and are retried.
    let failing = World::ready_with(40, |mock| {
        mock.set(|s| {
            quiet(40, s);
            s.fail_ids.insert(14);
            let rule: LabelRule = Arc::new(|n| if n == 9 { vec!["x".repeat(65)] } else { vec![] });
            s.labels = Some(rule);
        })
    })
    .await;
    in_the_way(&failing).await;
    settled(&failing, false).await;
    assert_eq!(failing.states().await.get("failed"), Some(&2));
    failing.mock.set(healed);
    retry(&failing).await;
    carry_on(&failing, false).await;
    assert_eq!(failing.run_status().await, "finished");

    let (clean_numbers, clean_counter) = numbers(&clean).await;
    let (numbers_after, counter_after) = numbers(&failing).await;
    // The plain issues are named by their titles, which are numbered by their first number.
    assert_eq!(numbers_after, clean_numbers);
    assert_eq!(counter_after, clean_counter);
    let moves = |rows: Vec<Value>| -> Vec<(i64, i64, String)> {
        let mut moves: Vec<(i64, i64, String)> = rows
            .iter()
            .map(|row| {
                (
                    row["from"].as_i64().unwrap(),
                    row["to"].as_i64().unwrap(),
                    row["reason"].as_str().unwrap().to_string(),
                )
            })
            .collect();
        moves.sort();
        moves
    };
    let (clean_moves, retried_moves) = (
        moves(report(&clean, "renumbered").await),
        moves(report(&failing, "renumbered").await),
    );
    assert_eq!(clean_moves.len(), 3, "{clean_moves:?}");
    assert_eq!(retried_moves, clean_moves);
    clean.finish().await;
    failing.finish().await;
}

#[tokio::test]
async fn a_new_move_of_an_issue_that_was_moved_before_keeps_the_first_number_it_left() {
    let world = World::ready_with(30, |mock| {
        mock.set(|s| {
            let rule: LabelRule = Arc::new(|n| if n == 9 { vec!["x".repeat(65)] } else { vec![] });
            s.labels = Some(rule);
        })
    })
    .await;
    let plain = world.existing(5, None, "Backlog").await;
    settled(&world, false).await;
    let moves = report(&world, "renumbered").await;
    assert_eq!(moves.len(), 1, "{moves:?}");
    assert_eq!(moves[0]["from"], 5);
    let first_to = moves[0]["to"].as_i64().unwrap();
    assert_eq!(world.rows().await[&9].state, "failed");

    // The plain issue is now at the number that issue 9 needs, so that it must move again.
    sqlx::query("UPDATE issues SET issue_number = 9 WHERE id = $1")
        .bind(plain)
        .execute(&world.pool)
        .await
        .unwrap();
    // The number it was moved to is taken meanwhile, so that it cannot go back there.
    world.existing(first_to as i32, None, "Backlog").await;
    world.mock.set(healed);
    retry(&world).await;
    carry_on(&world, false).await;
    assert_eq!(world.run_status().await, "finished");
    let moves = report(&world, "renumbered").await;
    assert_eq!(moves.len(), 1, "one row for one issue: {moves:?}");
    assert_eq!(moves[0]["issue_id"], json!(plain));
    assert_eq!(moves[0]["from"], 5, "the first number it left");
    let now: i32 = sqlx::query_scalar("SELECT issue_number FROM issues WHERE id = $1")
        .bind(plain)
        .fetch_one(&world.pool)
        .await
        .unwrap();
    assert_eq!(moves[0]["to"], now);
    assert_ne!(i64::from(now), first_to);
    assert_eq!(world.rows().await[&9].state, "created");
    world.finish().await;
}

#[tokio::test]
async fn a_retried_run_is_an_open_run_again_and_is_cleaned_up_like_any_other() {
    let world = World::ready_with(20, |mock| {
        mock.set(|s| {
            s.fail_ids.insert(14);
        })
    })
    .await;
    settled(&world, false).await;
    world.mock.set(healed);
    // It finished long ago; a retry makes it a run that is not finished.
    sqlx::query("UPDATE import_runs SET finished_at = now() - interval '40 days' WHERE id = $1")
        .bind(world.run)
        .execute(&world.pool)
        .await
        .unwrap();
    retry(&world).await;
    let open = json_request(
        &app_of(&world),
        &world.fx.token,
        Method::GET,
        &format!("{}?open=true", runs_path(&world.fx)),
        json!({}),
        StatusCode::OK,
    )
    .await;
    assert_eq!(open["runs"][0]["id"], json!(world.run));
    assert_eq!(run_row(&world).await, ("scanning".to_string(), true));
    // A new run in the workspace removes the runs that ended long ago, and not this one.
    add_old_run_cleanup(&world).await;
    let still: i64 = sqlx::query_scalar("SELECT count(*) FROM import_runs WHERE id = $1")
        .bind(world.run)
        .fetch_one(&world.pool)
        .await
        .unwrap();
    assert_eq!(still, 1);
    // Once it has finished again, the thirty days count from then.
    carry_on(&world, false).await;
    assert_eq!(world.run_status().await, "finished");
    add_old_run_cleanup(&world).await;
    let still: i64 = sqlx::query_scalar("SELECT count(*) FROM import_runs WHERE id = $1")
        .bind(world.run)
        .fetch_one(&world.pool)
        .await
        .unwrap();
    assert_eq!(still, 1);
    sqlx::query("UPDATE import_runs SET finished_at = now() - interval '31 days' WHERE id = $1")
        .bind(world.run)
        .execute(&world.pool)
        .await
        .unwrap();
    add_old_run_cleanup(&world).await;
    let gone: i64 = sqlx::query_scalar("SELECT count(*) FROM import_runs WHERE id = $1")
        .bind(world.run)
        .fetch_one(&world.pool)
        .await
        .unwrap();
    assert_eq!(gone, 0);
    world.finish().await;
}

/// Creates a run of the workspace, which removes the runs that ended more than 30 days ago.
async fn add_old_run_cleanup(world: &World) {
    let pool: &PgPool = &world.pool;
    kanbrix_api::domain::workspaces::import_runs::store::insert_run(
        pool,
        world.fx.workspace_id,
        world.fx.user_id,
        &kanbrix_api::domain::workspaces::import_runs::store::NewRun {
            provider: "jira".into(),
            source_id: "jira:https://example.atlassian.net:10001".into(),
            base_url: "https://example.atlassian.net".into(),
            api_version: 3,
            source_project_id: Some("10001".into()),
            source_project_key: "OTH".into(),
            source_project_name: "Other".into(),
            estimated_total: None,
            sprint_field: None,
            sprint_field_known: true,
        },
    )
    .await
    .unwrap();
}

// ---- the sprints of a run that is retried ---------------------------------------------------

async fn retry_run_by_route(world: &World) {
    json_request(
        &app_of(world),
        &world.fx.token,
        Method::POST,
        &format!("{}/retry", run_path(&world.fx, world.run)),
        json!({}),
        StatusCode::OK,
    )
    .await;
}

async fn names_of_sprints(pool: &PgPool, project: Uuid) -> Vec<(String, String, String)> {
    sqlx::query_as(
        "SELECT external_id, name, status FROM sprints
         WHERE project_id = $1 AND external_id IS NOT NULL ORDER BY external_id",
    )
    .bind(project)
    .fetch_all(pool)
    .await
    .unwrap()
}

#[tokio::test]
async fn a_retry_that_gives_no_issue_back_leaves_the_sprints_as_they_are() {
    let _storage = ScratchStorage::new().await;
    let mut world = World::bare(12, |mock| {
        configure(mock, true, quarters());
        mock.set(|s| {
            super::sync_runs_files_test::quiet(12, s);
            s.files.insert(
                3,
                vec![super::support::mock_jira::MockFile::new(301, "gone.png")
                    .typed("image/png", "image/png")],
            );
            s.file_status.insert(301, (404, None));
        });
    })
    .await;
    world.read(JiraApi::Cloud).await;
    world.start(true).await;
    world.settle().await;
    assert_eq!(world.run_status().await, "finished");
    let (state, _, imported, _) = sprints_of(&world.pool, world.run).await;
    assert_eq!((state.as_str(), imported), ("done", 4));
    // People work with the sprints in Kanbrix.
    sqlx::query(
        "UPDATE sprints SET name = name || ' (renamed here)', goal = 'Ours' WHERE project_id = $1",
    )
    .bind(world.dest.id)
    .execute(&world.pool)
    .await
    .unwrap();
    sqlx::query(
        "UPDATE sprints SET status = 'completed' WHERE project_id = $1 AND external_id = '1'",
    )
    .bind(world.dest.id)
    .execute(&world.pool)
    .await
    .unwrap();
    let before = (
        names_of_sprints(&world.pool, world.dest.id).await,
        placement(&world.pool, world.dest.id).await,
    );

    // Only a file failed. The retry brings it back, and the start has no issue to import.
    world.mock.set(|s| s.file_status.clear());
    retry_run_by_route(&world).await;
    world.start(true).await;
    world.settle().await;
    assert_eq!(world.run_status().await, "finished");
    assert_eq!(
        (
            names_of_sprints(&world.pool, world.dest.id).await,
            placement(&world.pool, world.dest.id).await
        ),
        before,
        "the sprints keep what people made of them"
    );
    let (state, _, imported, attempts) = sprints_of(&world.pool, world.run).await;
    assert_eq!((state.as_str(), imported, attempts), ("done", 4, 0));
    world.finish().await;
}

#[tokio::test]
async fn a_retry_that_gives_issues_back_places_only_those_in_the_sprints_that_exist() {
    let mut world = World::bare(12, |mock| {
        configure(
            mock,
            true,
            rule(|n| {
                if n == 9 {
                    Spr::In(vec![(3, "future")])
                } else {
                    Spr::In(vec![(1, "active")])
                }
            }),
        );
        // Issue 9 has a label that the database refuses: it fails.
        let labels: super::support::mock_jira::LabelRule =
            Arc::new(|n| if n == 9 { vec!["x".repeat(65)] } else { vec![] });
        mock.set(|s| s.labels = Some(labels));
    })
    .await;
    world.read(JiraApi::Cloud).await;
    world.start(false).await;
    world.settle().await;
    assert_eq!(world.run_status().await, "finished");
    assert_eq!(world.states().await.get("failed"), Some(&1));
    // Kanbrix has changed the sprints meanwhile: the first one is renamed and completed, the
    // third one is gone.
    sqlx::query(
        "UPDATE sprints SET name = 'Renamed here', goal = 'Ours', status = 'completed'
         WHERE project_id = $1 AND external_id = '1'",
    )
    .bind(world.dest.id)
    .execute(&world.pool)
    .await
    .unwrap();
    sqlx::query("DELETE FROM sprints WHERE project_id = $1 AND external_id = '3'")
        .bind(world.dest.id)
        .execute(&world.pool)
        .await
        .unwrap();
    let others = placement(&world.pool, world.dest.id).await;

    world.mock.set(|s| s.labels = None);
    retry_run_by_route(&world).await;
    world.start(false).await;
    world.settle().await;
    assert_eq!(world.run_status().await, "finished");
    assert_eq!(
        names_of_sprints(&world.pool, world.dest.id).await,
        [
            (
                "1".to_string(),
                "Renamed here".to_string(),
                "completed".to_string()
            ),
            (
                "3".to_string(),
                "Sprint 3".to_string(),
                "planned".to_string()
            ),
        ],
        "the sprint that exists keeps its name and status, the missing one is made"
    );
    let now = placement(&world.pool, world.dest.id).await;
    let nine = now.iter().find(|row| row.0 == "KEY-9").unwrap();
    assert_eq!(
        nine.1.as_deref(),
        Some("3"),
        "the issue that came back is placed"
    );
    let rest: Vec<_> = now.iter().filter(|row| row.0 != "KEY-9").cloned().collect();
    assert_eq!(rest, others, "no other issue was touched");
    let goal: Option<String> =
        sqlx::query_scalar("SELECT goal FROM sprints WHERE project_id = $1 AND external_id = '1'")
            .bind(world.dest.id)
            .fetch_one(&world.pool)
            .await
            .unwrap();
    assert_eq!(goal.as_deref(), Some("Ours"));
    world.finish().await;
}

// ---- an issue that comes back into a completed sprint ----------------------------------------------

/// Every issue is in sprint 1, which Jira has in this state. Issue 9 fails the first time (a label
/// the database refuses); `done` is whether Jira has it in the status Done. After the retry the
/// sprint unit places it. `completed_here`: Kanbrix completed the sprint meanwhile.
async fn a_recovered_issue_in_a_sprint_that_exists(
    jira_state: &'static str,
    done: bool,
    completed_here: bool,
) -> (
    Vec<(String, Option<String>, Option<String>)>,
    Vec<(String, String, String)>,
    String,
) {
    let mut world = World::bare(12, |mock| {
        configure(mock, true, rule(move |_| Spr::In(vec![(1, jira_state)])));
        let labels: super::support::mock_jira::LabelRule =
            Arc::new(|n| if n == 9 { vec!["x".repeat(65)] } else { vec![] });
        mock.set(move |s| {
            s.labels = Some(labels);
            if done {
                s.status_names.insert(9, "Done".into());
            }
        });
    })
    .await;
    world.read(JiraApi::Cloud).await;
    world.start(false).await;
    world.settle().await;
    assert_eq!(world.states().await.get("failed"), Some(&1));
    if completed_here {
        sqlx::query(
            "UPDATE sprints SET status = 'completed' WHERE project_id = $1 AND external_id = '1'",
        )
        .bind(world.dest.id)
        .execute(&world.pool)
        .await
        .unwrap();
    }
    let others: Vec<_> = placement(&world.pool, world.dest.id).await;
    let row = |pool: PgPool, project: Uuid| async move {
        sqlx::query_as::<
            _,
            (
                String,
                Option<String>,
                Option<chrono::DateTime<chrono::Utc>>,
                Option<chrono::DateTime<chrono::Utc>>,
                chrono::DateTime<chrono::Utc>,
                String,
            ),
        >(
            "SELECT name, goal, start_date, end_date, created_at, status FROM sprints
             WHERE project_id = $1 ORDER BY id",
        )
        .bind(project)
        .fetch_all(&pool)
        .await
        .unwrap()
    };
    let sprint_rows = row(world.pool.clone(), world.dest.id).await;
    world.mock.set(|s| s.labels = None);
    retry_run_by_route(&world).await;
    world.start(false).await;
    world.settle().await;
    assert_eq!(world.run_status().await, "finished");
    assert_eq!(
        row(world.pool.clone(), world.dest.id).await,
        sprint_rows,
        "name, goal, dates, creation and status are as they were"
    );
    let now = placement(&world.pool, world.dest.id).await;
    let rest: Vec<_> = now.iter().filter(|row| row.0 != "KEY-9").cloned().collect();
    let before: Vec<_> = others
        .iter()
        .filter(|row| row.0 != "KEY-9")
        .cloned()
        .collect();
    assert_eq!(rest, before, "no other issue moved");
    let state = sprints_of(&world.pool, world.run).await.0;
    let sprints = names_of_sprints(&world.pool, world.dest.id).await;
    world.finish().await;
    (
        now.into_iter().filter(|row| row.0 == "KEY-9").collect(),
        sprints,
        state,
    )
}

#[tokio::test]
async fn a_finished_issue_that_comes_back_is_placed_in_its_completed_sprint() {
    for (jira, here) in [("closed", false), ("active", true)] {
        let (nine, sprints, state) =
            a_recovered_issue_in_a_sprint_that_exists(jira, true, here).await;
        assert_eq!(state, "done", "{jira}");
        assert_eq!(
            nine,
            [(
                "KEY-9".to_string(),
                Some("1".to_string()),
                Some("completed".to_string())
            )],
            "{jira}"
        );
        assert_eq!(
            sprints,
            [(
                "1".to_string(),
                "Sprint 1".to_string(),
                "completed".to_string()
            )],
            "the sprint is as it was: {jira}"
        );
    }
}

#[tokio::test]
async fn an_issue_that_is_not_finished_and_whose_only_sprint_is_completed_goes_to_no_sprint() {
    let (nine, sprints, state) =
        a_recovered_issue_in_a_sprint_that_exists("closed", false, false).await;
    assert_eq!(state, "done");
    assert_eq!(nine, [("KEY-9".to_string(), None, None)]);
    assert_eq!(sprints.len(), 1);
}

// ---- what a second retry must not undo --------------------------------------------------------

/// A thread is read again for a file, and that read fails. The next retry reads it again, and
/// again only for the file: the comments and their links stay as the first pass wrote them.
async fn a_second_retry_after_a_failed_read_for_a_file(files_at_the_second: bool) {
    let _storage = ScratchStorage::new().await;
    let world = World::ready_with(8, |mock| {
        mock.set(|s| {
            quiet(8, s);
            s.files.insert(
                3,
                vec![
                    super::support::mock_jira::MockFile::new(301, "gone.png")
                        .typed("image/png", "image/png"),
                    super::support::mock_jira::MockFile::new(302, "fine.png")
                        .typed("image/png", "image/png"),
                ],
            );
            s.file_status.insert(301, (404, None));
            s.comment_media.insert((3, 1), vec!["fine.png".into()]);
        })
    })
    .await;
    let existing = world.existing(3, Some("KEY-3"), "Doing").await;
    sqlx::query(
        "INSERT INTO comments (issue_id, author_id, body, external_id)
         VALUES ($1, $2, 'stale', 'stale-1')",
    )
    .bind(existing)
    .bind(world.fx.user_id)
    .execute(&world.pool)
    .await
    .unwrap();
    settled(&world, true).await;
    let texts = texts_of(&world.pool, existing).await;
    assert!(texts.iter().any(|text| text.contains("FILE-302")));
    let counts = comment_counts(&world, 3).await;
    assert_eq!(counts.1, 1, "the stale copy was removed");

    world.mock.set(|s| {
        s.comment_failures.insert(3);
    });
    retry(&world).await;
    carry_on(&world, true).await;
    assert_eq!(world.run_status().await, "finished");
    assert_eq!(thread_state(&world, 3).await.0, "failed");

    world.mock.set(|s| s.comment_failures.clear());
    retry(&world).await;
    carry_on(&world, files_at_the_second).await;
    assert_eq!(world.run_status().await, "finished");
    assert_eq!(thread_state(&world, 3).await, ("done".to_string(), None));
    assert_eq!(texts_of(&world.pool, existing).await, texts);
    assert_eq!(comment_counts(&world, 3).await, counts, "no count changed");
    world.finish().await;
}

#[tokio::test]
async fn a_thread_read_for_a_file_that_fails_is_read_only_for_the_file_by_the_next_retry() {
    a_second_retry_after_a_failed_read_for_a_file(true).await;
}

#[tokio::test]
async fn a_thread_read_for_a_file_that_fails_is_left_alone_by_a_next_start_without_files() {
    a_second_retry_after_a_failed_read_for_a_file(false).await;
}

/// Puts an issue on a number, as people cannot but an earlier import may have.
async fn put_on(world: &World, key: &str, number: i32) {
    sqlx::query("UPDATE issues SET issue_number = $3 WHERE project_id = $1 AND external_id = $2")
        .bind(world.dest.id)
        .bind(key)
        .bind(number)
        .execute(&world.pool)
        .await
        .unwrap();
    sqlx::query("UPDATE projects SET issue_counter = GREATEST(issue_counter, $2) WHERE id = $1")
        .bind(world.dest.id)
        .bind(number)
        .execute(&world.pool)
        .await
        .unwrap();
}

#[tokio::test]
async fn a_start_without_issues_to_import_numbers_and_moves_nothing() {
    let _storage = ScratchStorage::new().await;
    let world = World::ready_with(6, |mock| {
        mock.set(|s| {
            quiet(6, s);
            s.files.insert(
                3,
                vec![super::support::mock_jira::MockFile::new(301, "gone.png")
                    .typed("image/png", "image/png")],
            );
            s.file_status.insert(301, (404, None));
        })
    })
    .await;
    settled(&world, true).await;
    put_on(&world, "KEY-2", 50).await;
    world.existing(2, None, "Backlog").await;
    let before = numbers(&world).await;
    retry(&world).await;
    carry_on(&world, true).await;
    assert_eq!(world.run_status().await, "finished");
    assert_eq!(numbers(&world).await, before);
    assert_eq!(report(&world, "renumbered").await, Vec::<Value>::new());
    world.finish().await;
}

/// Twelve issues of which issue 9 fails the first time.
async fn nine_fails_first() -> World {
    let world = World::ready_with(12, |mock| {
        mock.set(|s| {
            quiet(12, s);
            let rule: LabelRule = Arc::new(|n| if n == 9 { vec!["x".repeat(65)] } else { vec![] });
            s.labels = Some(rule);
        })
    })
    .await;
    settled(&world, false).await;
    assert_eq!(world.states().await.get("failed"), Some(&1));
    world.mock.set(healed);
    world
}

#[tokio::test]
async fn only_the_issues_that_come_back_claim_a_number() {
    let world = nine_fails_first().await;
    put_on(&world, "KEY-2", 50).await;
    // An issue of an earlier import of the same project, which this run knows nothing of, and one
    // made here that is in the way.
    world.existing(60, Some("KEY-77"), "Backlog").await;
    world.existing(9, None, "Backlog").await;
    retry(&world).await;
    carry_on(&world, false).await;
    assert_eq!(world.run_status().await, "finished");
    let (numbers, counter) = numbers(&world).await;
    assert_eq!(
        numbers["KEY-9"], 9,
        "the issue that came back has its number"
    );
    assert_eq!(
        numbers["KEY-2"], 50,
        "an issue of the run that was imported stays"
    );
    assert_eq!(numbers["KEY-77"], 60, "nobody claims its number");
    assert_eq!(numbers["Existing 9"], 61, "this one was in the way");
    assert_eq!(counter, 61);
    let moves = report(&world, "renumbered").await;
    assert_eq!(moves.len(), 1, "{moves:?}");
    world.finish().await;
}

#[tokio::test]
async fn an_issue_that_comes_back_does_not_push_away_another_issue_of_the_run() {
    let world = nine_fails_first().await;
    put_on(&world, "KEY-2", 9).await;
    retry(&world).await;
    carry_on(&world, false).await;
    assert_eq!(world.run_status().await, "finished");
    let (numbers, counter) = numbers(&world).await;
    assert_eq!(numbers["KEY-2"], 9);
    assert_eq!(
        (numbers["KEY-9"], counter),
        (13, 13),
        "the next free number"
    );
    assert_eq!(report(&world, "renumbered").await, Vec::<Value>::new());
    world.finish().await;
}

#[tokio::test]
async fn a_retry_places_no_issue_that_the_first_start_left_without_a_sprint() {
    let mut world = World::bare(12, |mock| {
        configure(mock, true, rule(|_| Spr::In(vec![(1, "active")])));
        let labels: LabelRule = Arc::new(|n| if n == 9 { vec!["x".repeat(65)] } else { vec![] });
        mock.set(|s| s.labels = Some(labels));
    })
    .await;
    world.read(JiraApi::Cloud).await;
    // The project had its sprints off, so the first start left them all out.
    let switch = |on: bool| {
        sqlx::query("UPDATE projects SET sprint_enabled = $2 WHERE id = $1")
            .bind(world.dest.id)
            .bind(on)
            .execute(&world.pool)
    };
    switch(false).await.unwrap();
    world.start(false).await;
    world.settle().await;
    assert_eq!(sprints_of(&world.pool, world.run).await.0, "skipped");
    // People turn them on and plan the issues in a sprint of their own.
    switch(true).await.unwrap();
    sqlx::query(
        "WITH own AS (INSERT INTO sprints (project_id, name, status)
                      VALUES ($1, 'Ours', 'active') RETURNING id)
         UPDATE issues SET sprint_id = own.id FROM own WHERE project_id = $1",
    )
    .bind(world.dest.id)
    .execute(&world.pool)
    .await
    .unwrap();
    world.mock.set(|s| s.labels = None);
    retry_run_by_route(&world).await;
    world.start(false).await;
    world.settle().await;
    assert_eq!(world.run_status().await, "finished");
    let names: Vec<(String, Option<String>)> = sqlx::query_as(
        "SELECT i.external_id, s.name FROM issues i LEFT JOIN sprints s ON s.id = i.sprint_id
         WHERE i.project_id = $1",
    )
    .bind(world.dest.id)
    .fetch_all(&world.pool)
    .await
    .unwrap();
    assert_eq!(names.len(), 12);
    for (key, sprint) in names {
        let expected = if key == "KEY-9" { "Sprint 1" } else { "Ours" };
        assert_eq!(sprint.as_deref(), Some(expected), "{key}");
    }
    world.finish().await;
}
