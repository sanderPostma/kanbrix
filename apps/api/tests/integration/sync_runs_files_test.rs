//! Import runs: the files of the issues are copied by background jobs.
//!
//! Jira is a loopback mock. Where the order of two things matters, the test holds a download in
//! the mock (`MockJira::hold_uri`) or a lock in the database and waits until PostgreSQL reports
//! the other session as blocked, instead of sleeping. The few waits that are left are polls for a
//! state that a background job reaches by itself. Every test that can store a file holds a scratch
//! storage directory of its own (`ScratchStorage`) for its whole length.

use super::support::{
    cleanup, fixture,
    mock_jira::{issue_id, Held, MockFile, MockJira, Settings, EMAIL, TOKEN},
    wait_until_blocked_by, ScratchStorage,
};
use super::sync_runs_comments_test::{
    after_the_issues, assert_no_login_in_any_table, poll, quick, run_json, settle_with,
    source_that_panics_after_a_failed_read, spawn_step, step_with,
};
use super::sync_runs_issues_test::{
    blocked_while_pending, cancel_in_background, pool_of, Holder, World,
};
use super::sync_runs_step_test::{limits, state_of};
use kanbrix_api::common::error::AppError;
use kanbrix_api::domain::workspaces::import_runs::store::FileGuard;
use kanbrix_api::domain::workspaces::import_runs::{run_step, store, StepLimits, StepResult};
use kanbrix_api::domain::workspaces::jira_attachments::{
    copy_attachments_from_jira, copy_attachments_of_issue, AttachmentTarget, CommentFiles, CopyJob,
    RequestedFile, SourceAttachment,
};
use kanbrix_api::domain::workspaces::jira_content::{
    copy_comments, JiraAuth, JiraFetchError, ReadLimits,
};
use kanbrix_api::domain::workspaces::jira_source::{DownloadClient, JiraApi, JiraSource};
use serde_json::Value;
use sqlx::PgPool;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::{
    atomic::{AtomicUsize, Ordering},
    Arc,
};
use std::time::Duration;
use tokio::task::JoinSet;
use uuid::Uuid;

const DOWNLOAD: &str = "GET /rest/api/3/attachment/content/{id}";
const COMMENTS: &str = "GET /rest/api/3/issue/{key}/comment";

const REMOVED: &str = "The issue was removed or archived in Kanbrix after it was imported";
const THREAD_FAILED: &str =
    "The comments of this issue could not be read, so its files were not copied";
const LEFT_OUT: &str = "Embedded in a restricted comment, so it was not copied";
const MEGABYTE: i64 = 1024 * 1024;

// ---- helpers ---------------------------------------------------------------

/// The size of the content the mock serves for file `id` unless the test gave it other bytes.
fn size_of(id: u64) -> i64 {
    format!("content of file {id}").len() as i64
}

fn png(id: u64, name: &str) -> MockFile {
    MockFile::new(id, name).typed("image/png", "image/png")
}

/// The usual limits with the time of a step stretched: a unit that the database keeps waiting for
/// minutes (a machine that is shared with other work) is not cut off in the middle, which would
/// leave claims behind that these tests look at.
fn patient() -> StepLimits {
    StepLimits {
        work: Duration::from_secs(300),
        total: Duration::from_secs(600),
        ..quick()
    }
}

/// The issues that the test gave no files have none, instead of the files the mock gives by rule.
pub(super) fn quiet(count: u64, s: &mut Settings) {
    for n in 1..=count {
        s.files.entry(n).or_default();
    }
}

/// A world whose run is started with files, after the mock was set up.
async fn files_world(count: u64, setup: impl FnOnce(&mut Settings)) -> World {
    let world = World::ready_with(count, |mock| {
        mock.set(|s| {
            setup(s);
            quiet(count, s);
        })
    })
    .await;
    world.start(true).await;
    world
}

/// A step that starts no job: the files that need no download are settled, and nothing else
/// happens to the files.
fn without_jobs() -> StepLimits {
    StepLimits {
        file_jobs_per_run: 0,
        ..patient()
    }
}

fn hold_file(mock: &MockJira, id: u64) -> Held {
    let marker = format!("/attachment/content/{id}?");
    mock.hold_uri(DOWNLOAD, move |_, uri| uri.contains(&marker))
}

/// How many times the content of file `id` was asked for.
fn downloads_of(mock: &MockJira, id: u64) -> usize {
    let suffix = format!("/attachment/content/{id}");
    mock.requests()
        .iter()
        .filter(|seen| seen.route == DOWNLOAD && seen.path.ends_with(&suffix))
        .count()
}

#[derive(Debug, Clone, PartialEq)]
struct FileRow {
    id: String,
    position: i32,
    name: String,
    state: String,
    reason: Option<String>,
    attempts: i16,
    claimed: bool,
}

type FileColumns = (
    String,
    i32,
    String,
    String,
    Option<String>,
    i16,
    Option<Uuid>,
);

async fn files_of_issue(world: &World, n: u64) -> Vec<FileRow> {
    let rows: Vec<FileColumns> =
        sqlx::query_as(
            "SELECT f.source_file_id, f.position, f.filename, f.state, f.reason, f.attempts, f.claim
             FROM import_run_files f JOIN import_run_issues i ON i.run_id = f.run_id AND i.seq = f.seq
             WHERE f.run_id = $1 AND i.source_issue_id = $2 ORDER BY f.position",
        )
        .bind(world.run)
        .bind(issue_id(n))
        .fetch_all(&world.pool)
        .await
        .unwrap();
    rows.into_iter()
        .map(
            |(id, position, name, state, reason, attempts, claim)| FileRow {
                id,
                position,
                name,
                state,
                reason,
                attempts,
                claimed: claim.is_some(),
            },
        )
        .collect()
}

async fn file(world: &World, n: u64, id: u64) -> FileRow {
    files_of_issue(world, n)
        .await
        .into_iter()
        .find(|row| row.id == id.to_string())
        .unwrap_or_else(|| panic!("file {id} of issue {n} has no row"))
}

async fn issue_of(world: &World, n: u64) -> Uuid {
    sqlx::query_scalar(
        "SELECT issue_id FROM import_run_issues WHERE run_id = $1 AND source_issue_id = $2",
    )
    .bind(world.run)
    .bind(issue_id(n))
    .fetch_one(&world.pool)
    .await
    .unwrap()
}

/// What an attachment of the issue is: external id, name, type, size, and whether the importer
/// of the run is the uploader.
type Attachments = Vec<(String, String, String, i64, bool)>;

async fn attachments_on(pool: &PgPool, issue: Uuid, importer: Uuid) -> Attachments {
    sqlx::query_as(
        "SELECT external_id, filename, content_type, size, uploader_id = $2
         FROM attachments WHERE issue_id = $1 AND external_id IS NOT NULL ORDER BY external_id",
    )
    .bind(issue)
    .bind(importer)
    .fetch_all(pool)
    .await
    .unwrap()
}

async fn attachment_count(pool: &PgPool, issue: Uuid) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM attachments WHERE issue_id = $1")
        .bind(issue)
        .fetch_one(pool)
        .await
        .unwrap()
}

/// The bytes of the stored copy of file `external`.
async fn bytes_of(pool: &PgPool, issue: Uuid, external: &str) -> Vec<u8> {
    let key: String = sqlx::query_scalar(
        "SELECT storage_key FROM attachments WHERE issue_id = $1 AND external_id = $2",
    )
    .bind(issue)
    .bind(external)
    .fetch_one(pool)
    .await
    .unwrap();
    let root = std::env::var("STORAGE_LOCAL_PATH").unwrap();
    std::fs::read(std::path::Path::new(&root).join(key)).unwrap()
}

/// The description and the comments of the issue, with the id of every stored copy in a link
/// replaced by the id Jira gave the file, so that two copies of the same import can be compared.
pub(super) async fn texts_of(pool: &PgPool, issue: Uuid) -> Vec<String> {
    let copies: Vec<(Uuid, String)> = sqlx::query_as(
        "SELECT id, external_id FROM attachments WHERE issue_id = $1 AND external_id IS NOT NULL",
    )
    .bind(issue)
    .fetch_all(pool)
    .await
    .unwrap();
    let description: Option<String> =
        sqlx::query_scalar("SELECT description FROM issues WHERE id = $1")
            .bind(issue)
            .fetch_one(pool)
            .await
            .unwrap();
    let comments: Vec<String> = sqlx::query_scalar(
        "SELECT body FROM comments WHERE issue_id = $1 AND external_id IS NOT NULL
         ORDER BY external_id",
    )
    .bind(issue)
    .fetch_all(pool)
    .await
    .unwrap();
    let mut texts: Vec<String> = description.into_iter().chain(comments).collect();
    for text in &mut texts {
        *text = text.replace(&issue.to_string(), "ISSUE");
        for (id, external) in &copies {
            *text = text.replace(&id.to_string(), &format!("FILE-{external}"));
        }
    }
    texts
}

/// Steps until none has anything left to do; the answers' `units` are added up.
async fn settle_counting(world: &World, limits: &StepLimits) -> (StepResult, u32) {
    let mut units = 0;
    for _ in 0..400 {
        match step_with(world, limits).await {
            Ok(result) if result.units == 0 && result.wait_seconds == 0 => return (result, units),
            Ok(result) => {
                units += result.units;
                if result.wait_seconds > 0 {
                    tokio::time::sleep(Duration::from_millis(20)).await;
                }
            }
            Err(AppError::SourceUnavailable) => {}
            Err(other) => panic!("{other:?}"),
        }
    }
    panic!("the run never settled");
}

fn counts_of(json: &Value) -> (i64, i64, i64, i64) {
    let files = &json["files"];
    let n = |name: &str| files[name].as_i64().unwrap();
    (n("pending"), n("copied"), n("failed"), n("left_out"))
}

async fn expire_file_claims(pool: &PgPool, run: Uuid) {
    sqlx::query(
        "UPDATE import_run_files SET claimed_until = now() - interval '1 second'
         WHERE run_id = $1 AND claim IS NOT NULL",
    )
    .bind(run)
    .execute(pool)
    .await
    .unwrap();
}

async fn claimed_files(pool: &PgPool, run: Uuid) -> i64 {
    sqlx::query_scalar(
        "SELECT count(*) FROM import_run_files WHERE run_id = $1 AND claim IS NOT NULL",
    )
    .bind(run)
    .fetch_one(pool)
    .await
    .unwrap()
}

/// A download client with short limits, for the tests of what a slow or lost Jira does.
fn impatient(world: &World, limit: Duration) -> JiraSource {
    let client = reqwest::Client::builder().timeout(limit).build().unwrap();
    world.source().with_downloads(DownloadClient::ready(client))
}

/// Waits until every one of these downloads has been asked for. If one never is, the failure says
/// what the files, the mock and the database were doing.
async fn arrived(world: &World, holds: &[Held]) {
    for _ in 0..6000 {
        if holds.iter().all(Held::has_arrived) {
            return;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let files: Vec<(i32, String, bool, i16, Option<String>, bool)> = sqlx::query_as(
        "SELECT seq, state, checked, attempts, left(claim::text, 8), claimed_until > now()
         FROM import_run_files WHERE run_id = $1 ORDER BY seq",
    )
    .bind(world.run)
    .fetch_all(&world.pool)
    .await
    .unwrap();
    let sessions: Vec<(String, Option<String>, Option<String>, String)> = sqlx::query_as(
        "SELECT state, wait_event_type, wait_event, left(query, 90) FROM pg_stat_activity
         WHERE datname = current_database() AND state <> 'idle' AND pid <> pg_backend_pid()",
    )
    .fetch_all(&world.pool)
    .await
    .unwrap();
    panic!(
        "a download was never asked for: arrived {:?}; files (seq, state, checked, attempts, claim, claim live) {files:?}; downloads {}; busy sessions {sessions:?}",
        holds.iter().map(Held::has_arrived).collect::<Vec<_>>(),
        world.mock.route_count(DOWNLOAD)
    );
}

/// Steps with this source until the run is over, however long a slow machine takes for it.
async fn finish_with(world: &World, source: &JiraSource, limits: &StepLimits) {
    for _ in 0..2000 {
        if step_as(world, source, limits).await.unwrap().status == "finished" {
            return;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("the run never finished");
}

async fn step_as(
    world: &World,
    source: &JiraSource,
    limits: &StepLimits,
) -> Result<StepResult, AppError> {
    run_step(&world.state, world.run, world.fx.user_id, source, limits).await
}

// ---- copying and linking ----------------------------------------------------------------------

#[tokio::test]
async fn files_are_copied_and_linked() {
    let storage = ScratchStorage::new().await;
    let world = files_world(8, |s| {
        s.files.insert(
            3,
            vec![
                png(301, "a.png"),
                MockFile::new(302, "b.pdf").typed("application/pdf", "application/pdf"),
            ],
        );
        s.description_media.insert(3, vec!["a.png".into()]);
        s.comment_media.insert((3, 1), vec!["b.pdf".into()]);
    })
    .await;
    let result = world.settle().await;
    assert_eq!(result.status, "finished");
    let issue = issue_of(&world, 3).await;
    assert_eq!(
        attachments_on(&world.pool, issue, world.fx.user_id).await,
        [
            (
                "301".into(),
                "a.png".into(),
                "image/png".into(),
                size_of(301),
                true
            ),
            (
                "302".into(),
                "b.pdf".into(),
                "application/pdf".into(),
                size_of(302),
                true
            ),
        ]
    );
    assert_eq!(
        bytes_of(&world.pool, issue, "301").await,
        b"content of file 301"
    );
    assert_eq!(storage.file_count(), 2);
    let texts = texts_of(&world.pool, issue).await;
    assert!(
        texts[0].contains(
            r#"<img src="/api/v1/issues/ISSUE/attachments/FILE-301?inline=true" alt="a.png">"#
        ),
        "{}",
        texts[0]
    );
    assert!(
        texts[1].contains(
            r#"<a href="/api/v1/issues/ISSUE/attachments/FILE-302?inline=true">b.pdf</a>"#
        ),
        "{}",
        texts[1]
    );
    for id in [301, 302] {
        let row = file(&world, 3, id).await;
        assert_eq!(
            (row.state.as_str(), row.attempts, row.claimed),
            ("done", 0, false)
        );
        assert_eq!(downloads_of(&world.mock, id), 1);
    }
    assert_eq!(counts_of(&run_json(&world).await), (0, 2, 0, 0));
    assert_eq!(claimed_files(&world.pool, world.run).await, 0);
    world.finish().await;
}

/// Steps as `user` until the run is over.
async fn settle_as(world: &World, user: Uuid) {
    let source = world.source();
    for _ in 0..2000 {
        let result = run_step(&world.state, world.run, user, &source, &limits())
            .await
            .unwrap();
        if result.status == "finished" {
            return;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("the run never finished");
}

#[tokio::test]
async fn the_importer_is_who_started_the_run_and_else_who_asks_for_the_step() {
    let _storage = ScratchStorage::new().await;
    let world = files_world(8, |s| {
        s.files.insert(3, vec![png(301, "a.png")]);
    })
    .await;
    let other = fixture(&world.pool, "Other").await;
    // Somebody else asks for every step, and the user who started the run is the uploader.
    settle_as(&world, other.user_id).await;
    let issue = issue_of(&world, 3).await;
    let stored = attachments_on(&world.pool, issue, world.fx.user_id).await;
    assert_eq!(stored.len(), 1);
    assert!(
        stored.iter().all(|file| file.4),
        "uploaded by who started the run"
    );

    // Without a starter the one who asks is the uploader.
    let orphan = files_world(8, |s| {
        s.files.insert(3, vec![png(301, "a.png")]);
    })
    .await;
    sqlx::query("UPDATE import_runs SET started_by = NULL WHERE id = $1")
        .bind(orphan.run)
        .execute(&orphan.pool)
        .await
        .unwrap();
    let asker = fixture(&orphan.pool, "Asker").await;
    settle_as(&orphan, asker.user_id).await;
    let issue = issue_of(&orphan, 3).await;
    let stored = attachments_on(&orphan.pool, issue, asker.user_id).await;
    assert_eq!(stored.len(), 1);
    assert!(stored.iter().all(|file| file.4), "uploaded by the caller");
    let (orphan_pool, world_pool) = (orphan.pool.clone(), world.pool.clone());
    orphan.finish().await;
    world.finish().await;
    cleanup(&orphan_pool, &[asker]).await;
    cleanup(&world_pool, &[other]).await;
}

#[tokio::test]
async fn files_wait_for_the_issues_the_sprints_and_the_threads() {
    let _storage = ScratchStorage::new().await;
    let world = World::ready_with(25, |mock| {
        mock.set(|s| {
            s.files.insert(3, vec![png(301, "a.png")]);
            s.comment_totals.insert(21, 25);
            quiet(25, s);
        })
    })
    .await;
    world.start(true).await;
    // The thread of issue 21 is read first, and its first page is held.
    let held = world
        .mock
        .hold_uri(COMMENTS, |_, uri| uri.contains("/issue/100021/comment"));
    let lane = spawn_step(&world, patient());
    held.arrived().await;
    let other = step_with(&world, &patient()).await.unwrap();
    assert_eq!(
        other.wait_reason,
        Some("busy"),
        "the file waits for the thread"
    );
    assert_eq!(downloads_of(&world.mock, 301), 0);
    assert_eq!(file(&world, 3, 301).await.state, "pending");
    held.release();
    lane.await.unwrap().unwrap();
    assert_eq!(world.settle().await.status, "finished");
    assert_eq!(downloads_of(&world.mock, 301), 1);
    assert_eq!(file(&world, 3, 301).await.state, "done");
    world.finish().await;
}

#[tokio::test]
async fn same_named_files_keep_their_place_in_a_run() {
    let _storage = ScratchStorage::new().await;
    let world = files_world(8, |s| {
        s.files.insert(
            3,
            vec![
                png(301, "image.png"),
                png(302, "image.png"),
                png(303, "image.png"),
            ],
        );
        s.description_media.insert(3, vec!["image.png".into()]);
        s.comment_media.insert((3, 1), vec!["image.png".into()]);
        s.comment_media.insert((3, 2), vec!["image.png".into()]);
    })
    .await;
    world.settle().await;
    let texts = texts_of(&world.pool, issue_of(&world, 3).await).await;
    let link = |id: u64| {
        format!(
            r#"<img src="/api/v1/issues/ISSUE/attachments/FILE-{id}?inline=true" alt="image.png">"#
        )
    };
    assert!(texts[0].contains(&link(301)), "{}", texts[0]);
    assert!(texts[1].contains(&link(302)), "{}", texts[1]);
    assert!(texts[2].contains(&link(303)), "{}", texts[2]);
    world.finish().await;
}

fn orders() -> Vec<[usize; 3]> {
    vec![
        [0, 1, 2],
        [0, 2, 1],
        [1, 0, 2],
        [1, 2, 0],
        [2, 0, 1],
        [2, 1, 0],
    ]
}

#[tokio::test]
async fn links_do_not_depend_on_the_order_in_which_three_same_named_files_arrive() {
    let _storage = ScratchStorage::new().await;
    let mut results: Vec<(Vec<usize>, Vec<String>)> = Vec::new();
    for order in orders() {
        let world = files_world(8, |s| {
            s.files.insert(
                3,
                vec![
                    png(301, "image.png"),
                    png(302, "image.png"),
                    png(303, "image.png"),
                ],
            );
            s.description_media.insert(3, vec!["image.png".into()]);
            s.comment_media.insert((3, 1), vec!["image.png".into()]);
            s.comment_media.insert((3, 2), vec!["image.png".into()]);
        })
        .await;
        // The files that need no download are settled first; then every download is held.
        step_with(&world, &without_jobs()).await.unwrap();
        let holds: Vec<Held> = (301..=303).map(|id| hold_file(&world.mock, id)).collect();
        let lanes: Vec<_> = (0..3).map(|_| spawn_step(&world, patient())).collect();
        arrived(&world, &holds).await;
        // They arrive in this order: each is released when the one before it is stored and linked.
        for &which in &order {
            holds[which].release();
            let id = 301 + which as u64;
            poll("the file to be copied", || async {
                file(&world, 3, id).await.state == "done"
            })
            .await;
        }
        for lane in lanes {
            lane.await.unwrap().unwrap();
        }
        assert_eq!(world.settle().await.status, "finished");
        let texts = texts_of(&world.pool, issue_of(&world, 3).await).await;
        results.push((order.to_vec(), texts));
        world.finish().await;
    }
    let (_, first) = &results[0];
    for (order, texts) in &results {
        assert_eq!(texts, first, "arrival order {order:?}");
    }
    let link = |id: u64| {
        format!(
            r#"<img src="/api/v1/issues/ISSUE/attachments/FILE-{id}?inline=true" alt="image.png">"#
        )
    };
    for (position, id) in [(0, 301), (1, 302), (2, 303)] {
        assert!(first[position].contains(&link(id)), "{}", first[position]);
    }
}

#[tokio::test]
async fn a_reimport_with_every_file_there_makes_no_download_and_links_what_is_not_linked() {
    let _storage = ScratchStorage::new().await;
    let mut world = files_world(8, |s| {
        s.files
            .insert(3, vec![png(301, "a.png"), png(302, "b.png")]);
        s.description_media
            .insert(3, vec!["a.png".into(), "b.png".into()]);
    })
    .await;
    world.settle().await;
    let issue = issue_of(&world, 3).await;
    let first = texts_of(&world.pool, issue).await;
    assert!(first[0].contains("FILE-301") && first[0].contains("FILE-302"));
    assert_eq!(world.mock.route_count(DOWNLOAD), 2);
    // Reading the project again writes the text of Jira over the links.
    world.read(JiraApi::Cloud).await;
    world.start(true).await;
    let (result, units) = settle_counting(&world, &patient()).await;
    assert_eq!(result.status, "finished");
    assert_eq!(
        world.mock.route_count(DOWNLOAD),
        2,
        "no download for files that are there"
    );
    assert!(units <= 12, "no unit per file: {units}");
    assert_eq!(texts_of(&world.pool, issue).await, first, "linked again");
    assert_eq!(
        attachment_count(&world.pool, issue).await,
        2,
        "nothing twice"
    );
    // They count as copied.
    let json = run_json(&world).await;
    assert_eq!(counts_of(&json), (0, 2, 0, 0));
    world.finish().await;
}

#[tokio::test]
async fn a_reimport_downloads_only_the_files_that_are_not_there_yet() {
    let _storage = ScratchStorage::new().await;
    let mut world = files_world(8, |s| {
        s.files.insert(3, vec![png(301, "a.png")]);
    })
    .await;
    world.settle().await;
    world.mock.set(|s| {
        s.files
            .insert(3, vec![png(301, "a.png"), png(302, "b.png")]);
        s.description_media
            .insert(3, vec!["a.png".into(), "b.png".into()]);
    });
    world.read(JiraApi::Cloud).await;
    world.start(true).await;
    world.settle().await;
    assert_eq!(downloads_of(&world.mock, 301), 1);
    assert_eq!(downloads_of(&world.mock, 302), 1);
    let issue = issue_of(&world, 3).await;
    let texts = texts_of(&world.pool, issue).await;
    assert!(
        texts[0].contains("FILE-301") && texts[0].contains("FILE-302"),
        "{}",
        texts[0]
    );
    assert_eq!(counts_of(&run_json(&world).await), (0, 2, 0, 0));
    world.finish().await;
}

#[tokio::test]
async fn files_that_need_no_download_are_settled_in_batches_without_a_job() {
    let _storage = ScratchStorage::new().await;
    let world = World::ready_with(12, |mock| {
        mock.set(|s| {
            for n in 1..=12 {
                s.files.insert(
                    n,
                    vec![png(n * 100 + 1, "a.png"), png(n * 100 + 2, "b.png")],
                );
            }
        })
    })
    .await;
    // Every issue has its files already, from an earlier import.
    for n in 1..=12u64 {
        let issue = world
            .existing(n as i32, Some(&format!("KEY-{n}")), "Backlog")
            .await;
        for id in [n * 100 + 1, n * 100 + 2] {
            insert_stored_copy(&world, issue, id).await;
        }
    }
    world.start(true).await;
    let batched = StepLimits {
        file_batch: 5,
        ..patient()
    };
    let (result, units) = settle_counting(&world, &batched).await;
    assert_eq!(result.status, "finished");
    assert_eq!(world.mock.route_count(DOWNLOAD), 0, "nothing is downloaded");
    assert_eq!(claimed_files(&world.pool, world.run).await, 0);
    // 12 issues, then 24 files in batches of 5: far fewer units than files.
    assert!(units <= 12 + 5 + 3, "units: {units}");
    assert_eq!(counts_of(&run_json(&world).await), (0, 24, 0, 0));
    world.finish().await;
}

#[tokio::test]
async fn the_download_client_is_made_once_and_only_when_a_download_is_needed() {
    let _storage = ScratchStorage::new().await;
    let made = Arc::new(AtomicUsize::new(0));
    let counted = |made: &Arc<AtomicUsize>| {
        let made = made.clone();
        DownloadClient::lazy(move || {
            made.fetch_add(1, Ordering::SeqCst);
            async { Ok(reqwest::Client::new()) }
        })
    };
    // A run without files never asks for it.
    let plain = World::started(5, false).await;
    let source = plain.source().with_downloads(counted(&made));
    finish_with(&plain, &source, &patient()).await;
    assert_eq!(plain.run_status().await, "finished");
    assert_eq!(made.load(Ordering::SeqCst), 0);
    // Nor does a run whose files are all there already.
    let there = World::ready_with(8, |mock| {
        mock.set(|s| {
            s.files.insert(3, vec![png(301, "a.png")]);
            quiet(8, s);
        })
    })
    .await;
    let issue = there.existing(3, Some("KEY-3"), "Backlog").await;
    insert_stored_copy(&there, issue, 301).await;
    there.start(true).await;
    let source = there.source().with_downloads(counted(&made));
    finish_with(&there, &source, &patient()).await;
    assert_eq!(there.run_status().await, "finished");
    assert_eq!(made.load(Ordering::SeqCst), 0);
    // Three downloads share one client.
    let world = files_world(8, |s| {
        s.files
            .insert(3, vec![png(301, "a.png"), png(302, "b.png")]);
        s.files.insert(4, vec![png(401, "c.png")]);
    })
    .await;
    let source = world.source().with_downloads(counted(&made));
    finish_with(&world, &source, &patient()).await;
    assert_eq!(world.run_status().await, "finished");
    assert_eq!(made.load(Ordering::SeqCst), 1);
    assert_eq!(world.mock.route_count(DOWNLOAD), 3);
    plain.finish().await;
    there.finish().await;
    world.finish().await;
}

/// A copy of file `id` that an earlier import stored on the issue.
async fn insert_stored_copy(world: &World, issue: Uuid, id: u64) {
    sqlx::query(
        "INSERT INTO attachments (issue_id, uploader_id, storage_key, filename, content_type, size,
                                  external_id)
         VALUES ($1, $2, $3, 'x.png', 'image/png', 1, $4)",
    )
    .bind(issue)
    .bind(world.fx.user_id)
    .bind(Uuid::new_v4().to_string())
    .bind(id.to_string())
    .execute(&world.pool)
    .await
    .unwrap();
}

// ---- what is decided without a download ------------------------------------------------------

#[tokio::test]
async fn a_file_used_only_in_restricted_comments_is_left_out_and_asks_nothing_of_jira() {
    let _storage = ScratchStorage::new().await;
    let world = files_world(14, |s| {
        s.files
            .insert(13, vec![png(1301, "secret.png"), png(1302, "plain.png")]);
        s.description_media.insert(13, vec!["plain.png".into()]);
        // The second comment of issue 13 is restricted in Jira.
        s.comment_media.insert((13, 2), vec!["secret.png".into()]);
    })
    .await;
    let result = world.settle().await;
    assert_eq!(
        result.status, "finished",
        "a file that is left out does not keep the run open"
    );
    let secret = file(&world, 13, 1301).await;
    assert_eq!(
        (
            secret.state.as_str(),
            secret.reason.as_deref(),
            secret.attempts
        ),
        ("left_out", Some(LEFT_OUT), 0)
    );
    assert_eq!(file(&world, 13, 1302).await.state, "done");
    assert_eq!(downloads_of(&world.mock, 1301), 0);
    let issue = issue_of(&world, 13).await;
    assert_eq!(
        attachments_on(&world.pool, issue, world.fx.user_id)
            .await
            .len(),
        1
    );
    assert_eq!(counts_of(&run_json(&world).await), (0, 1, 0, 1));
    world.finish().await;
}

#[tokio::test]
async fn a_file_whose_issue_could_not_read_its_comments_fails_with_a_sentence() {
    let _storage = ScratchStorage::new().await;
    let world = World::ready_with(25, |mock| {
        mock.set(|s| {
            s.comment_totals.insert(21, 25);
            s.comment_failures.insert(21);
            s.files.insert(21, vec![png(2101, "a.png")]);
            s.files.insert(3, vec![png(301, "b.png")]);
            quiet(25, s);
        })
    })
    .await;
    world.start(true).await;
    let result = settle_with(&world, &patient()).await;
    assert_eq!(result.status, "finished");
    let failed = file(&world, 21, 2101).await;
    assert_eq!(
        (failed.state.as_str(), failed.reason.as_deref()),
        ("failed", Some(THREAD_FAILED))
    );
    assert_eq!(downloads_of(&world.mock, 2101), 0);
    assert_eq!(file(&world, 3, 301).await.state, "done");
    world.finish().await;
}

#[tokio::test]
async fn a_file_over_the_limit_or_with_an_invalid_id_fails_without_a_request() {
    let _storage = ScratchStorage::new().await;
    let world = files_world(8, |s| {
        s.files.insert(
            3,
            vec![
                png(301, "big.png").listed_as(200 * MEGABYTE),
                MockFile::new("30 2", "odd.png"),
                png(303, "fine.png"),
            ],
        );
    })
    .await;
    world.settle().await;
    let rows = files_of_issue(&world, 3).await;
    let by_id = |id: &str| rows.iter().find(|row| row.id == id).unwrap();
    // An id that cannot be asked for counts as none.
    let odd = by_id("missing:1");
    assert_eq!(
        (by_id("301").state.as_str(), by_id("301").reason.as_deref()),
        ("failed", Some("File is larger than 100 MiB"))
    );
    assert_eq!(
        (odd.name.as_str(), odd.state.as_str(), odd.reason.as_deref()),
        ("odd.png", "failed", Some("Jira gave no id for this file"))
    );
    assert_eq!(by_id("303").state, "done");
    assert_eq!(downloads_of(&world.mock, 301), 0);
    assert_eq!(world.mock.route_count(DOWNLOAD), 1);
    assert_eq!(world.run_status().await, "finished");
    world.finish().await;
}

/// What Jira's lists and restricted comments can get wrong: issue 3 lists an entry without an id,
/// one without an id and a name, an id twice with the same data and an id twice with other data;
/// issue 5 has files that arrive short and one that arrives longer than listed; in issue 13 a
/// restricted comment names its file by text that matches no file, next to a public file, and in
/// issue 26 the same with nothing public.
fn incomplete_or_restricted_by_text(s: &mut Settings) {
    s.files.insert(
        3,
        vec![
            png(301, "ok.png"),
            MockFile::new("", "no-id.png"),
            MockFile::new("", ""),
            png(302, "b.png"),
            png(302, "b-renamed.png"),
            png(301, "ok.png"),
        ],
    );
    s.files.insert(
        5,
        vec![
            png(501, "short.png").listed_as(100_000),
            png(502, "exact.png"),
            png(503, "longer.png").listed_as(3),
        ],
    );
    s.files
        .insert(13, vec![png(1301, "private.png"), png(1302, "plain.png")]);
    s.description_media.insert(13, vec!["plain.png".into()]);
    s.comment_media
        .insert((13, 2), vec!["Quarterly numbers".into()]);
    s.comment_totals.insert(26, 3);
    s.files.insert(26, vec![png(2601, "lone.png")]);
    s.comment_media
        .insert((26, 2), vec!["Quarterly numbers".into()]);
}

#[tokio::test]
async fn a_file_listed_without_an_id_fails_at_the_first_look_with_its_name() {
    let _storage = ScratchStorage::new().await;
    let world = files_world(8, incomplete_or_restricted_by_text).await;
    // No job starts: what needs no download is settled by the first look.
    for _ in 0..20 {
        step_with(&world, &without_jobs()).await.unwrap();
        let looked = files_of_issue(&world, 3).await;
        if looked.iter().any(|row| row.state == "failed") {
            break;
        }
    }
    assert_eq!(
        world.run_status().await,
        "importing",
        "the real files wait for a job"
    );
    let rows = files_of_issue(&world, 3).await;
    let seen: Vec<(&str, &str, &str, Option<&str>, i16)> = rows
        .iter()
        .map(|row| {
            (
                row.id.as_str(),
                row.name.as_str(),
                row.state.as_str(),
                row.reason.as_deref(),
                row.attempts,
            )
        })
        .collect();
    assert_eq!(
        seen,
        [
            ("301", "ok.png", "pending", None, 0),
            (
                "missing:1",
                "no-id.png",
                "failed",
                Some("Jira gave no id for this file"),
                0
            ),
            (
                "missing:2",
                "a file without a name",
                "failed",
                Some("Jira gave no id for this file"),
                0
            ),
            (
                "conflict:3",
                "b.png",
                "failed",
                Some("Jira listed this file twice with different data"),
                0
            ),
            (
                "conflict:4",
                "b-renamed.png",
                "failed",
                Some("Jira listed this file twice with different data"),
                0
            ),
        ],
        "the repeat with equal data is one file"
    );
    assert_eq!(world.mock.route_count(DOWNLOAD), 0);
    // The jobs do the rest, and the report counts every entry.
    world.settle().await;
    assert_eq!(world.run_status().await, "finished");
    // Four entries of issue 3 and the short file of issue 5 are failed, and none of those entries
    // was asked for.
    assert_eq!(counts_of(&run_json(&world).await).2, 5);
    assert_eq!(downloads_of(&world.mock, 301), 1);
    assert_eq!(downloads_of(&world.mock, 302), 0);
    assert_eq!(world.mock.route_count(DOWNLOAD), 4);
    world.finish().await;
}

#[tokio::test]
async fn a_download_with_fewer_bytes_than_listed_fails_at_once_and_stores_nothing() {
    let storage = ScratchStorage::new().await;
    let world = files_world(8, incomplete_or_restricted_by_text).await;
    world.settle().await;
    assert_eq!(world.run_status().await, "finished");
    let short = file(&world, 5, 501).await;
    assert_eq!(
        (
            short.state.as_str(),
            short.reason.as_deref(),
            short.attempts
        ),
        ("failed", Some("Jira delivered only part of this file"), 0)
    );
    assert_eq!(
        downloads_of(&world.mock, 501),
        1,
        "it is not asked for again"
    );
    // More bytes than listed, and exactly the listed size, are fine.
    assert_eq!(file(&world, 5, 502).await.state, "done");
    assert_eq!(file(&world, 5, 503).await.state, "done");
    let issue = issue_of(&world, 5).await;
    assert_eq!(attachment_count(&world.pool, issue).await, 2);
    let stored: Vec<String> = sqlx::query_scalar(
        "SELECT external_id FROM attachments WHERE issue_id = $1 ORDER BY external_id",
    )
    .bind(issue)
    .fetch_all(&world.pool)
    .await
    .unwrap();
    assert_eq!(stored, ["502", "503"]);
    // One file of issue 3 and two of issue 5: the short one left nothing in the storage.
    assert_eq!(storage.file_count(), 3);
    world.finish().await;
}

#[tokio::test]
async fn a_restricted_comment_that_names_its_file_by_text_matching_no_file_leaves_files_out() {
    let _storage = ScratchStorage::new().await;
    let world = files_world(27, incomplete_or_restricted_by_text).await;
    world.settle().await;
    assert_eq!(world.run_status().await, "finished");
    // Nobody knows which file "Quarterly numbers" is: only the file the description shows is copied.
    let private = file(&world, 13, 1301).await;
    assert_eq!(
        (private.state.as_str(), private.reason.as_deref()),
        ("left_out", Some(LEFT_OUT))
    );
    assert_eq!(file(&world, 13, 1302).await.state, "done");
    let lone = file(&world, 26, 2601).await;
    assert_eq!(lone.state, "left_out");
    assert_eq!(downloads_of(&world.mock, 1301), 0);
    assert_eq!(downloads_of(&world.mock, 2601), 0);
    assert_eq!(downloads_of(&world.mock, 1302), 1);
    world.finish().await;
}

#[tokio::test]
async fn a_run_gives_the_result_of_the_page_for_entries_without_ids_short_files_and_names_that_match_nothing(
) {
    let _storage = ScratchStorage::new().await;
    let (run_world, page, all, reports) =
        the_run_and_the_page_agree(27, incomplete_or_restricted_by_text, &[3, 5, 13, 26]).await;
    let reasons: BTreeSet<&str> = all.iter().filter_map(|row| row.reason.as_deref()).collect();
    assert!(reasons.contains("Jira gave no id for this file"));
    assert!(reasons.contains("Jira listed this file twice with different data"));
    assert!(reasons.contains("Jira delivered only part of this file"));
    assert_eq!(reports[&26].1, ["lone.png"]);
    run_world.finish().await;
    page.finish().await;
}

#[tokio::test]
async fn files_of_an_issue_removed_or_archived_in_kanbrix_fail_without_a_request() {
    let _storage = ScratchStorage::new().await;
    let world = World::ready_with(25, |mock| {
        mock.set(|s| {
            s.comment_totals.insert(21, 25);
            for n in [3, 4, 5] {
                s.files.insert(n, vec![png(n * 100 + 1, "a.png")]);
            }
            quiet(25, s);
        })
    })
    .await;
    world.start(true).await;
    // The thread of issue 21 holds the files back while the issues are changed.
    let held = world
        .mock
        .hold_uri(COMMENTS, |_, uri| uri.contains("/issue/100021/comment"));
    let lane = spawn_step(&world, patient());
    held.arrived().await;
    sqlx::query("DELETE FROM issues WHERE id = $1")
        .bind(issue_of(&world, 3).await)
        .execute(&world.pool)
        .await
        .unwrap();
    sqlx::query("UPDATE issues SET archived_at = now() WHERE id = $1")
        .bind(issue_of(&world, 4).await)
        .execute(&world.pool)
        .await
        .unwrap();
    held.release();
    lane.await.unwrap().unwrap();
    assert_eq!(world.settle().await.status, "finished");
    for (n, id) in [(3, 301), (4, 401)] {
        let row = file(&world, n, id).await;
        assert_eq!(
            (row.state.as_str(), row.reason.as_deref()),
            ("failed", Some(REMOVED)),
            "issue {n}"
        );
        assert_eq!(downloads_of(&world.mock, id), 0);
    }
    assert_eq!(file(&world, 5, 501).await.state, "done");
    world.finish().await;
}

#[tokio::test]
async fn an_archived_destination_ends_the_step_with_a_conflict_and_fails_no_file() {
    let _storage = ScratchStorage::new().await;
    let world = files_world(8, |s| {
        s.files.insert(3, vec![png(301, "a.png")]);
    })
    .await;
    // The issues are in, and the destination is archived before the files.
    let held = world.mock.hold_uri(DOWNLOAD, |_, _| true);
    let lane = spawn_step(&world, patient());
    held.arrived().await;
    sqlx::query("UPDATE projects SET archived_at = now() WHERE id = $1")
        .bind(world.dest.id)
        .execute(&world.pool)
        .await
        .unwrap();
    held.release();
    let ended = lane.await.unwrap();
    assert!(
        matches!(
            ended,
            Err(AppError::CodedConflict("IMPORT_PROJECT_ARCHIVED", _))
        ),
        "{ended:?}"
    );
    let row = file(&world, 3, 301).await;
    assert_eq!(
        (row.state.as_str(), row.attempts, row.claimed),
        ("pending", 0, false)
    );
    let issue = issue_of(&world, 3).await;
    assert_eq!(attachment_count(&world.pool, issue).await, 0);
    sqlx::query("UPDATE projects SET archived_at = NULL WHERE id = $1")
        .bind(world.dest.id)
        .execute(&world.pool)
        .await
        .unwrap();
    assert_eq!(world.settle().await.status, "finished");
    assert_eq!(file(&world, 3, 301).await.state, "done");
    world.finish().await;
}

// ---- what Jira answers --------------------------------------------------------------------------

#[tokio::test]
async fn a_file_gone_from_jira_fails_with_the_words_of_the_page() {
    let _storage = ScratchStorage::new().await;
    let world = files_world(8, |s| {
        s.files
            .insert(3, vec![png(301, "a.png"), png(302, "b.png")]);
        s.file_status.insert(301, (404, None));
    })
    .await;
    assert_eq!(world.settle().await.status, "finished");
    let row = file(&world, 3, 301).await;
    assert_eq!(
        (row.state.as_str(), row.reason.as_deref(), row.attempts),
        ("failed", Some("Not found in Jira (HTTP 404)"), 0)
    );
    assert_eq!(downloads_of(&world.mock, 301), 1, "asked once");
    assert_eq!(file(&world, 3, 302).await.state, "done");
    assert_eq!(counts_of(&run_json(&world).await), (0, 1, 1, 0));
    world.finish().await;
}

#[tokio::test]
async fn a_refusal_of_one_file_with_a_working_login_fails_that_file_at_once() {
    let _storage = ScratchStorage::new().await;
    let world = files_world(8, |s| {
        s.files
            .insert(3, vec![png(301, "a.png"), png(302, "b.png")]);
        s.file_status.insert(301, (403, None));
    })
    .await;
    assert_eq!(world.settle().await.status, "finished");
    let row = file(&world, 3, 301).await;
    assert_eq!(
        (row.state.as_str(), row.reason.as_deref(), row.attempts),
        ("failed", Some("Jira refused the download (HTTP 403)"), 0)
    );
    assert_eq!(downloads_of(&world.mock, 301), 1);
    assert_eq!(file(&world, 3, 302).await.state, "done");
    // Nothing of Jira's own text.
    assert!(!row.reason.unwrap().contains("LEAK"));
    world.finish().await;
}

#[tokio::test]
async fn a_login_refused_in_the_middle_charges_nobody_and_a_new_login_goes_on() {
    let _storage = ScratchStorage::new().await;
    let world = files_world(8, |s| {
        s.files.insert(3, vec![png(301, "a.png")]);
        s.files.insert(4, vec![png(401, "b.png")]);
    })
    .await;
    step_with(&world, &without_jobs()).await.unwrap();
    // Everything Jira is asked from now on is refused, the probe included.
    let asked = world.mock.total_requests();
    world.mock.set(|s| s.unauthorized_after = Some(asked));
    let refused = step_with(&world, &patient()).await;
    assert!(
        matches!(refused, Err(AppError::SourceCredentials)),
        "{refused:?}"
    );
    for (n, id) in [(3, 301), (4, 401)] {
        let row = file(&world, n, id).await;
        assert_eq!(
            (row.state.as_str(), row.attempts, row.claimed),
            ("pending", 0, false)
        );
    }
    world.mock.set(|s| s.unauthorized_after = None);
    assert_eq!(world.settle().await.status, "finished");
    assert_eq!(counts_of(&run_json(&world).await), (0, 2, 0, 0));
    world.finish().await;
}

#[tokio::test]
async fn a_rate_limit_gives_the_file_back_and_charges_nobody() {
    let _storage = ScratchStorage::new().await;
    let world = files_world(8, |s| {
        s.files.insert(3, vec![png(301, "a.png")]);
        s.file_status.insert(301, (429, Some(7)));
    })
    .await;
    let result = step_with(&world, &patient()).await.unwrap();
    assert_eq!(result.wait_reason, Some("rate_limited"));
    assert_eq!(result.wait_seconds, 7);
    let row = file(&world, 3, 301).await;
    assert_eq!(
        (row.state.as_str(), row.attempts, row.claimed),
        ("pending", 0, false)
    );
    world.mock.set(|s| {
        s.file_status.remove(&301);
    });
    assert_eq!(world.settle().await.status, "finished");
    assert_eq!(file(&world, 3, 301).await.state, "done");
    world.finish().await;
}

#[tokio::test]
async fn trouble_of_jira_is_charged_to_a_file_and_the_third_attempt_fails_it() {
    let _storage = ScratchStorage::new().await;
    let world = files_world(8, |s| {
        s.files
            .insert(3, vec![png(301, "a.png"), png(302, "b.png")]);
        s.file_status.insert(301, (503, None));
    })
    .await;
    assert_eq!(settle_with(&world, &patient()).await.status, "finished");
    let row = file(&world, 3, 301).await;
    assert_eq!(
        (row.state.as_str(), row.reason.as_deref(), row.attempts),
        ("failed", Some("Jira refused the download (HTTP 503)"), 3)
    );
    assert_eq!(downloads_of(&world.mock, 301), 3);
    assert_eq!(file(&world, 3, 302).await.state, "done");
    world.finish().await;
}

#[tokio::test]
async fn a_file_that_fails_while_jira_is_down_charges_nobody() {
    let _storage = ScratchStorage::new().await;
    let world = files_world(8, |s| {
        s.files.insert(3, vec![png(301, "a.png")]);
    })
    .await;
    step_with(&world, &without_jobs()).await.unwrap();
    // Everything fails, the probe too: the file is not to blame.
    world.mock.set(|s| s.outage = true);
    let failed = step_with(&world, &patient()).await;
    assert!(
        matches!(failed, Err(AppError::SourceUnavailable)),
        "{failed:?}"
    );
    let row = file(&world, 3, 301).await;
    assert_eq!(
        (row.state.as_str(), row.attempts, row.claimed),
        ("pending", 0, false)
    );
    world.mock.set(|s| s.outage = false);
    assert_eq!(world.settle().await.status, "finished");
    assert_eq!(file(&world, 3, 301).await.state, "done");
    world.finish().await;
}

#[tokio::test]
async fn a_download_that_stops_answering_fails_with_the_timeout_text_after_three_attempts() {
    let _storage = ScratchStorage::new().await;
    let world = files_world(8, |s| {
        s.files.insert(3, vec![png(301, "a.png")]);
    })
    .await;
    step_with(&world, &without_jobs()).await.unwrap();
    // Three downloads are never answered, as far as the client is concerned.
    let holds: Vec<Held> = (0..3).map(|_| hold_file(&world.mock, 301)).collect();
    let source = impatient(&world, Duration::from_millis(300));
    finish_with(&world, &source, &patient()).await;
    let row = file(&world, 3, 301).await;
    assert_eq!(
        (row.state.as_str(), row.reason.as_deref(), row.attempts),
        ("failed", Some("Download from Jira timed out"), 3)
    );
    assert_eq!(downloads_of(&world.mock, 301), 3);
    holds.iter().for_each(Held::release);
    world.finish().await;
}

#[tokio::test]
async fn a_download_that_cannot_reach_jira_fails_with_the_network_text_after_three_attempts() {
    let _storage = ScratchStorage::new().await;
    let world = files_world(8, |s| {
        s.files.insert(3, vec![png(301, "a.png")]);
    })
    .await;
    step_with(&world, &without_jobs()).await.unwrap();
    // Only the download client goes through a proxy that is not there: the probe still works.
    let client = reqwest::Client::builder()
        .proxy(reqwest::Proxy::all("http://127.0.0.1:1").unwrap())
        .build()
        .unwrap();
    let source = world.source().with_downloads(DownloadClient::ready(client));
    finish_with(&world, &source, &patient()).await;
    let row = file(&world, 3, 301).await;
    assert_eq!(
        (row.state.as_str(), row.reason.as_deref(), row.attempts),
        ("failed", Some("Could not reach Jira"), 3)
    );
    assert_eq!(downloads_of(&world.mock, 301), 0);
    world.finish().await;
}

// ---- storing -----------------------------------------------------------------------------------

#[tokio::test]
async fn a_file_that_cannot_be_stored_fails_the_third_time_with_a_sentence() {
    let storage = ScratchStorage::new().await;
    let world = files_world(8, |s| {
        s.files.insert(3, vec![png(301, "a.png")]);
    })
    .await;
    // The place of the storage is a plain file, so nothing can be put in it.
    let root = std::path::PathBuf::from(std::env::var("STORAGE_LOCAL_PATH").unwrap());
    std::fs::write(&root, b"not a directory").unwrap();
    assert_eq!(settle_with(&world, &patient()).await.status, "finished");
    let row = file(&world, 3, 301).await;
    assert_eq!(
        (row.state.as_str(), row.reason.as_deref(), row.attempts),
        ("failed", Some("Could not store the file"), 3)
    );
    assert_eq!(downloads_of(&world.mock, 301), 3);
    assert_eq!(
        attachment_count(&world.pool, issue_of(&world, 3).await).await,
        0
    );
    let _ = std::fs::remove_file(&root);
    assert_eq!(storage.file_count(), 0);
    world.finish().await;
}

#[tokio::test]
async fn a_deadlock_while_a_file_is_linked_charges_nobody_and_the_next_try_finds_it_stored() {
    let _storage = ScratchStorage::new().await;
    let world = files_world(8, |s| {
        s.files.insert(3, vec![png(301, "a.png")]);
        s.description_media.insert(3, vec!["a.png".into()]);
    })
    .await;
    step_with(&world, &without_jobs()).await.unwrap();
    let issue = issue_of(&world, 3).await;
    // A second session holds a comment of the issue and then wants the issue: a cycle with the
    // link, which holds the issue and wants the comment.
    let mut other = world.pool.begin().await.unwrap();
    let pid: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
        .fetch_one(&mut *other)
        .await
        .unwrap();
    sqlx::query(
        "SELECT id FROM comments WHERE issue_id = $1 AND external_id IS NOT NULL FOR UPDATE",
    )
    .bind(issue)
    .fetch_all(&mut *other)
    .await
    .unwrap();
    let lane = spawn_step(&world, patient());
    wait_until_blocked_by(&world.pool, pid, 1).await;
    let wants = sqlx::query("SELECT id FROM issues WHERE id = $1 FOR UPDATE")
        .bind(issue)
        .fetch_one(&mut *other);
    tokio::time::timeout(Duration::from_secs(60), wants)
        .await
        .expect("the deadlock was never resolved")
        .expect("the link must be the one that is aborted");
    other.rollback().await.unwrap();
    lane.await.unwrap().unwrap();
    assert_eq!(world.settle().await.status, "finished");
    let row = file(&world, 3, 301).await;
    assert_eq!((row.state.as_str(), row.attempts), ("done", 0));
    assert_eq!(attachment_count(&world.pool, issue).await, 1, "stored once");
    assert_eq!(
        downloads_of(&world.mock, 301),
        1,
        "found on the issue, not asked for again"
    );
    let texts = texts_of(&world.pool, issue).await;
    assert!(texts[0].contains("FILE-301"), "{}", texts[0]);
    world.finish().await;
}

// ---- jobs ---------------------------------------------------------------------------------------

#[tokio::test]
async fn a_slow_file_finishes_after_the_step_returns() {
    let _storage = ScratchStorage::new().await;
    let world = files_world(8, |s| {
        s.files.insert(3, vec![png(301, "a.png")]);
    })
    .await;
    let held = hold_file(&world.mock, 301);
    let short = StepLimits {
        total: Duration::from_secs(3),
        ..patient()
    };
    let result = step_with(&world, &short).await.unwrap();
    assert_eq!(result.wait_reason, Some("busy"));
    assert_eq!(result.wait_seconds, 1);
    assert_eq!(result.status, "importing");
    let row = file(&world, 3, 301).await;
    assert_eq!(
        (row.state.as_str(), row.claimed),
        ("pending", true),
        "the job holds it"
    );
    assert_eq!(
        attachment_count(&world.pool, issue_of(&world, 3).await).await,
        0
    );
    held.release();
    poll("the run to finish", || async {
        world.run_status().await == "finished"
    })
    .await;
    assert_eq!(file(&world, 3, 301).await.state, "done");
    assert_eq!(
        downloads_of(&world.mock, 301),
        1,
        "read once, by the job the first step started"
    );
    world.finish().await;
}

#[tokio::test]
async fn a_run_finishes_when_the_last_job_ends_after_its_step_returned() {
    let _storage = ScratchStorage::new().await;
    let world = files_world(8, |s| {
        s.files.insert(3, vec![png(301, "a.png")]);
        s.files.insert(4, vec![png(401, "b.png")]);
    })
    .await;
    let (first, second) = (hold_file(&world.mock, 301), hold_file(&world.mock, 401));
    let short = StepLimits {
        total: Duration::from_secs(3),
        ..patient()
    };
    assert_eq!(
        step_with(&world, &short).await.unwrap().wait_reason,
        Some("busy")
    );
    assert_eq!(
        step_with(&world, &short).await.unwrap().wait_reason,
        Some("busy")
    );
    assert_eq!(claimed_files(&world.pool, world.run).await, 2);
    first.release();
    second.release();
    // No step is asked for again: the jobs settle the files and close the run.
    poll("the run to finish", || async {
        world.run_status().await == "finished"
    })
    .await;
    assert_eq!(counts_of(&run_json(&world).await), (0, 2, 0, 0));
    assert_eq!(claimed_files(&world.pool, world.run).await, 0);
    world.finish().await;
}

#[tokio::test]
async fn at_most_four_files_at_once_with_eight_lanes() {
    let _storage = ScratchStorage::new().await;
    let world = files_world(10, |s| {
        for n in 1..=8 {
            s.files.insert(n, vec![png(n * 100 + 1, "a.png")]);
        }
    })
    .await;
    step_with(&world, &without_jobs()).await.unwrap();
    let holds: Vec<Held> = (0..8).map(|_| world.mock.hold(DOWNLOAD)).collect();
    let mut lanes: JoinSet<Result<StepResult, AppError>> = JoinSet::new();
    for _ in 0..8 {
        let (state, source, user, run) = (
            world.state.clone(),
            world.source(),
            world.fx.user_id,
            world.run,
        );
        let limits = patient();
        lanes.spawn(async move { run_step(&state, run, user, &source, &limits).await });
    }
    // Four lanes find the places taken and answer busy at once.
    for _ in 0..4 {
        let result = tokio::time::timeout(Duration::from_secs(60), lanes.join_next())
            .await
            .expect("fewer than four lanes were told to wait")
            .unwrap()
            .unwrap()
            .unwrap();
        assert_eq!((result.units, result.wait_reason), (0, Some("busy")));
    }
    arrived(&world, &holds[..4]).await;
    assert!(holds[4..].iter().all(|hold| !hold.has_arrived()));
    assert_eq!(claimed_files(&world.pool, world.run).await, 4);
    for hold in &holds {
        hold.release();
    }
    while let Some(result) = lanes.join_next().await {
        result.unwrap().unwrap();
    }
    assert_eq!(world.settle().await.status, "finished");
    for n in 1..=8 {
        assert_eq!(
            downloads_of(&world.mock, n * 100 + 1),
            1,
            "file of issue {n}"
        );
    }
    world.finish().await;
}

#[tokio::test]
async fn a_crashed_download_is_tried_again_once_the_claim_runs_out() {
    let _storage = ScratchStorage::new().await;
    let world = files_world(8, |s| {
        s.files.insert(3, vec![png(301, "a.png")]);
    })
    .await;
    step_with(&world, &without_jobs()).await.unwrap();
    let held = hold_file(&world.mock, 301);
    let doomed = Doomed::start(&world);
    held.arrived().await;
    assert_eq!(claimed_files(&world.pool, world.run).await, 1);
    doomed.crash().await;
    held.release();
    // The claim is still there: nobody downloads the file yet.
    let busy = step_with(&world, &patient()).await.unwrap();
    assert_eq!(busy.wait_reason, Some("busy"));
    assert_eq!(
        attachment_count(&world.pool, issue_of(&world, 3).await).await,
        0
    );
    expire_file_claims(&world.pool, world.run).await;
    assert_eq!(world.settle().await.status, "finished");
    let row = file(&world, 3, 301).await;
    assert_eq!(
        (row.state.as_str(), row.attempts),
        ("done", 0),
        "a crash charges nobody"
    );
    assert_eq!(
        attachment_count(&world.pool, issue_of(&world, 3).await).await,
        1
    );
    world.finish().await;
}

/// A step in a runtime of its own that a test can drop while it works: what a crash does to
/// the tasks.
struct Doomed {
    crash: std::sync::mpsc::Sender<()>,
    thread: std::thread::JoinHandle<()>,
}

impl Doomed {
    fn start(world: &World) -> Doomed {
        let (crash, crashed) = std::sync::mpsc::channel::<()>();
        let (base, run, user) = (world.mock.base().to_string(), world.run, world.fx.user_id);
        let thread = std::thread::spawn(move || {
            let runtime = tokio::runtime::Builder::new_multi_thread()
                .worker_threads(2)
                .enable_all()
                .build()
                .unwrap();
            let pool = runtime.block_on(pool_of(4));
            let state = state_of(&pool);
            let source = JiraSource::new(
                reqwest::Client::new(),
                &base,
                JiraApi::Cloud,
                Some(EMAIL.to_string()),
                TOKEN.to_string(),
            );
            runtime.spawn(async move {
                let _ = run_step(&state, run, user, &source, &patient()).await;
            });
            crashed.recv().unwrap();
            // Everything that runs in it stops where it is, whatever it is waiting for.
            runtime.shutdown_background();
        });
        Doomed { crash, thread }
    }

    async fn crash(self) {
        self.crash.send(()).unwrap();
        tokio::task::spawn_blocking(move || self.thread.join().unwrap())
            .await
            .unwrap();
    }
}

#[tokio::test]
async fn a_file_stored_before_a_crash_is_not_stored_again() {
    let _storage = ScratchStorage::new().await;
    let world = files_world(8, |s| {
        s.files.insert(3, vec![png(301, "a.png")]);
        s.description_media.insert(3, vec!["a.png".into()]);
    })
    .await;
    step_with(&world, &without_jobs()).await.unwrap();
    let issue = issue_of(&world, 3).await;
    // The job stores the file and then waits for the lock on a comment while it links: that is
    // where the crash comes, after the store and before the row is done.
    let mut holder = Holder::new(&world.pool).await;
    sqlx::query(
        "SELECT id FROM comments WHERE issue_id = $1 AND external_id IS NOT NULL FOR UPDATE",
    )
    .bind(issue)
    .fetch_all(&mut *holder.tx)
    .await
    .unwrap();
    let doomed = Doomed::start(&world);
    wait_until_blocked_by(&world.pool, holder.pid, 1).await;
    assert_eq!(
        attachment_count(&world.pool, issue).await,
        1,
        "the file is stored while the link waits"
    );
    assert_eq!(file(&world, 3, 301).await.state, "pending");
    doomed.crash().await;
    holder.release().await;
    expire_file_claims(&world.pool, world.run).await;
    assert_eq!(world.settle().await.status, "finished");
    assert_eq!(
        attachment_count(&world.pool, issue).await,
        1,
        "not stored twice"
    );
    assert_eq!(downloads_of(&world.mock, 301), 1, "not downloaded twice");
    assert_eq!(file(&world, 3, 301).await.state, "done");
    let texts = texts_of(&world.pool, issue).await;
    assert!(
        texts[0].contains("FILE-301"),
        "linked by the next try: {}",
        texts[0]
    );
    world.finish().await;
}

#[tokio::test]
async fn cancel_while_a_download_is_held_stores_nothing() {
    let _storage = ScratchStorage::new().await;
    for renewal in [Duration::from_millis(50), Duration::from_secs(20)] {
        let world = files_world(8, |s| {
            s.files.insert(3, vec![png(301, "a.png")]);
        })
        .await;
        step_with(&world, &without_jobs()).await.unwrap();
        let held = hold_file(&world.mock, 301);
        let lane = spawn_step(
            &world,
            StepLimits {
                job_renewal: renewal,
                ..patient()
            },
        );
        held.arrived().await;
        store::cancel_run(&world.pool, world.fx.workspace_id, world.run)
            .await
            .unwrap();
        if renewal < Duration::from_secs(1) {
            // The job notices at its next renewal, with the download still held.
            let result = tokio::time::timeout(Duration::from_secs(60), lane)
                .await
                .expect("the job did not stop")
                .unwrap()
                .unwrap();
            assert_eq!(result.status, "cancelled");
            held.release();
        } else {
            // No renewal comes: the check before the store finds the run cancelled.
            held.release();
            let result = lane.await.unwrap().unwrap();
            assert_eq!(result.status, "cancelled");
        }
        assert_eq!(world.run_status().await, "cancelled");
        let row = file(&world, 3, 301).await;
        assert_eq!(
            (row.state.as_str(), row.claimed),
            ("pending", false),
            "{renewal:?}"
        );
        assert_eq!(
            attachment_count(&world.pool, issue_of(&world, 3).await).await,
            0,
            "{renewal:?}"
        );
        assert_eq!(claimed_files(&world.pool, world.run).await, 0);
        world.finish().await;
    }
}

#[tokio::test]
async fn a_job_that_lost_its_claim_stores_nothing() {
    let _storage = ScratchStorage::new().await;
    let world = files_world(8, |s| {
        s.files.insert(3, vec![png(301, "a.png")]);
    })
    .await;
    step_with(&world, &without_jobs()).await.unwrap();
    let held = hold_file(&world.mock, 301);
    let lane = spawn_step(&world, patient());
    held.arrived().await;
    // Somebody else holds the file now.
    let other: Uuid = sqlx::query_scalar(
        "UPDATE import_run_files SET claim = gen_random_uuid(), claimed_until = now() + interval '1 hour'
         WHERE run_id = $1 RETURNING claim",
    )
    .bind(world.run)
    .fetch_one(&world.pool)
    .await
    .unwrap();
    held.release();
    let result = lane.await.unwrap().unwrap();
    assert_eq!(result.status, "importing");
    assert_eq!(
        attachment_count(&world.pool, issue_of(&world, 3).await).await,
        0
    );
    let still: Uuid = sqlx::query_scalar("SELECT claim FROM import_run_files WHERE run_id = $1")
        .bind(world.run)
        .fetch_one(&world.pool)
        .await
        .unwrap();
    assert_eq!(still, other, "the new holder was not disturbed");
    assert_eq!(file(&world, 3, 301).await.attempts, 0);
    world.finish().await;
}

#[tokio::test]
async fn a_file_is_not_stored_when_the_run_is_no_longer_importing() {
    let _storage = ScratchStorage::new().await;
    let world = files_world(8, |s| {
        s.files.insert(3, vec![png(301, "a.png")]);
    })
    .await;
    step_with(&world, &without_jobs()).await.unwrap();
    let held = hold_file(&world.mock, 301);
    let lane = spawn_step(&world, patient());
    held.arrived().await;
    // The claim is intact, so only the status of the run can stop the store.
    sqlx::query("UPDATE import_runs SET status = 'cancelled' WHERE id = $1")
        .bind(world.run)
        .execute(&world.pool)
        .await
        .unwrap();
    held.release();
    lane.await.unwrap().unwrap();
    assert_eq!(
        attachment_count(&world.pool, issue_of(&world, 3).await).await,
        0
    );
    let row = file(&world, 3, 301).await;
    assert_eq!(
        (row.state.as_str(), row.claimed),
        ("pending", true),
        "the claim was never touched"
    );
    world.finish().await;
}

#[tokio::test]
async fn a_job_notices_within_one_renewal_that_its_claim_is_gone() {
    let _storage = ScratchStorage::new().await;
    let world = files_world(8, |s| {
        s.files.insert(3, vec![png(301, "a.png")]);
    })
    .await;
    step_with(&world, &without_jobs()).await.unwrap();
    let held = hold_file(&world.mock, 301);
    let lane = spawn_step(
        &world,
        StepLimits {
            job_renewal: Duration::from_millis(50),
            ..patient()
        },
    );
    held.arrived().await;
    sqlx::query("UPDATE import_run_files SET claim = gen_random_uuid() WHERE run_id = $1")
        .bind(world.run)
        .execute(&world.pool)
        .await
        .unwrap();
    // With the download still held, the job gives up on its own.
    tokio::time::timeout(Duration::from_secs(60), lane)
        .await
        .expect("the job did not stop")
        .unwrap()
        .unwrap();
    held.release();
    assert_eq!(
        attachment_count(&world.pool, issue_of(&world, 3).await).await,
        0
    );
    world.finish().await;
}

#[tokio::test]
async fn a_claim_that_is_renewed_keeps_a_slow_download_alive_past_the_claim_time() {
    let _storage = ScratchStorage::new().await;
    let world = files_world(8, |s| {
        s.files.insert(3, vec![png(301, "a.png")]);
    })
    .await;
    step_with(&world, &without_jobs()).await.unwrap();
    let held = hold_file(&world.mock, 301);
    let slow = StepLimits {
        claim: Duration::from_millis(400),
        job_renewal: Duration::from_millis(50),
        ..patient()
    };
    let lane = spawn_step(&world, slow.clone());
    held.arrived().await;
    // Longer than the claim lasts without renewals: another lane still finds the file held.
    tokio::time::sleep(Duration::from_millis(900)).await;
    let other = step_with(&world, &slow).await.unwrap();
    assert_eq!(other.wait_reason, Some("busy"));
    held.release();
    lane.await.unwrap().unwrap();
    assert_eq!(downloads_of(&world.mock, 301), 1);
    assert_eq!(file(&world, 3, 301).await.state, "done");
    world.finish().await;
}

// ---- other rules --------------------------------------------------------------------------------

#[tokio::test]
async fn no_table_contains_the_login_while_a_download_runs_or_after() {
    let _storage = ScratchStorage::new().await;
    let world = files_world(8, |s| {
        s.files.insert(3, vec![png(301, "a.png")]);
    })
    .await;
    step_with(&world, &without_jobs()).await.unwrap();
    let held = hold_file(&world.mock, 301);
    let lane = spawn_step(&world, patient());
    held.arrived().await;
    assert_no_login_in_any_table(&world.pool).await;
    held.release();
    lane.await.unwrap().unwrap();
    world.settle().await;
    assert_no_login_in_any_table(&world.pool).await;
    world.finish().await;
}

#[tokio::test]
async fn the_run_reports_pending_copied_failed_and_left_out_files_while_and_after_they_are_copied()
{
    let _storage = ScratchStorage::new().await;
    let world = files_world(14, |s| {
        s.files
            .insert(13, vec![png(1301, "secret.png"), png(1302, "plain.png")]);
        s.comment_media.insert((13, 2), vec!["secret.png".into()]);
        s.files
            .insert(3, vec![png(301, "a.png"), png(302, "b.png")]);
        s.file_status.insert(302, (404, None));
    })
    .await;
    assert_eq!(
        counts_of(&run_json(&world).await),
        (0, 0, 0, 0),
        "no file row yet"
    );
    // The first unit imports the issues; hold the download of the first file to look in between.
    let held = hold_file(&world.mock, 301);
    let lane = spawn_step(&world, patient());
    held.arrived().await;
    // The file of issue 13 that is not left out is copied first; the held one and the one after it
    // are open.
    assert_eq!(
        counts_of(&run_json(&world).await),
        (2, 1, 0, 1),
        "while one is held"
    );
    held.release();
    lane.await.unwrap().unwrap();
    world.settle().await;
    assert_eq!(counts_of(&run_json(&world).await), (0, 2, 1, 1));
    world.finish().await;
}

// ---- the same as the page -----------------------------------------------------------------------

/// The mock of the comparison: files of every kind the page has met.
pub(super) fn every_kind_of_file(s: &mut Settings) {
    let renamed = "shot (6f1c9a5e-2b1d-4e7a-9a3c-0d5f8e2b7c41).png";
    // Shared by name: three files, three places in the text.
    s.comment_totals.insert(1, 3);
    s.files.insert(
        1,
        vec![
            png(101, "image.png"),
            png(102, "image.png"),
            png(103, "image.png"),
        ],
    );
    s.description_media.insert(1, vec!["image.png".into()]);
    s.comment_media.insert((1, 1), vec!["image.png".into()]);
    s.comment_media.insert((1, 2), vec!["image.png".into()]);
    // Renamed by Jira: the text keeps the new name, and the old one for the first.
    s.files
        .insert(2, vec![png(201, "shot.png"), png(202, renamed)]);
    s.description_media.insert(2, vec!["shot.png".into()]);
    s.comment_media.insert((2, 1), vec![renamed.into()]);
    // SVG and video.
    s.comment_totals.insert(4, 4);
    s.files.insert(
        4,
        vec![
            MockFile::new(401, "logo.svg").typed("image/svg+xml", "image/svg+xml"),
            MockFile::new(402, "clip.mp4").typed("video/mp4", "video/mp4"),
        ],
    );
    s.description_media.insert(4, vec!["logo.svg".into()]);
    s.comment_media.insert((4, 1), vec!["clip.mp4".into()]);
    // Failures the page reports the same way.
    s.files.insert(
        5,
        vec![
            png(501, "gone.png"),
            png(502, "big.png").listed_as(200 * MEGABYTE),
            MockFile::new("50 3", "odd.png"),
            png(504, "ok.png"),
        ],
    );
    s.file_status.insert(501, (404, None));
    // Only in a restricted comment (the even comments of issue 13 are restricted).
    s.comment_totals.insert(13, 3);
    s.files
        .insert(13, vec![png(1301, "secret.png"), png(1302, "plain.png")]);
    s.description_media.insert(13, vec!["plain.png".into()]);
    s.comment_media.insert((13, 2), vec!["secret.png".into()]);
    // In both a restricted and a public comment: one file with the name, and two.
    s.comment_totals.insert(26, 3);
    s.files.insert(
        26,
        vec![
            png(2601, "both.png"),
            png(2602, "dup.png"),
            png(2603, "dup.png"),
        ],
    );
    s.description_media
        .insert(26, vec!["both.png".into(), "dup.png".into()]);
    s.comment_media
        .insert((26, 2), vec!["both.png".into(), "dup.png".into()]);
    // A restricted comment that embeds a file without a name.
    s.comment_totals.insert(39, 4);
    s.files
        .insert(39, vec![png(3901, "named.png"), png(3902, "other.png")]);
    s.description_media.insert(39, vec!["named.png".into()]);
    s.comment_media.insert((39, 2), vec!["".into()]);
}

pub(super) const ISSUES_OF_EVERY_KIND: [u64; 7] = [1, 2, 4, 5, 13, 26, 39];

/// What the page reports for an issue: the failures as (name, reason), and the names left out.
type Report = (Vec<(String, String)>, Vec<String>);

/// Imports `issues` with their files as a run, and the same issues the way the page does, and
/// checks that both give the same attachments, texts, failed files and left out files. Returns the
/// two worlds (the caller finishes them), the file rows of the run and what the page reported. The
/// caller holds a `ScratchStorage`.
async fn the_run_and_the_page_agree(
    count: u64,
    setup: fn(&mut Settings),
    issues: &[u64],
) -> (World, World, Vec<FileRow>, BTreeMap<u64, Report>) {
    // The run.
    let run_world = files_world(count, setup).await;
    run_world.settle().await;
    assert_eq!(run_world.run_status().await, "finished");

    // The same issues, imported with their comments but without files, and then handled the way
    // the page does: the comments request, and one files request for each file, in Jira's order.
    let page = World::ready_with(count, |mock| mock.set(setup)).await;
    page.start(false).await;
    page.settle().await;
    let client = reqwest::Client::new();
    let auth = JiraAuth {
        email: Some(EMAIL),
        token: TOKEN,
    };
    let mut reports: BTreeMap<u64, Report> = BTreeMap::new();
    for &n in issues {
        let issue = issue_of(&page, n).await;
        let key = format!("KEY-{n}");
        let counts = copy_comments(
            &page.pool,
            page.fx.workspace_id,
            page.fx.user_id,
            issue,
            &key,
            &client,
            page.mock.base(),
            &auth,
            &ReadLimits::default(),
        )
        .await
        .unwrap();
        let comment_files = CommentFiles {
            restricted: counts.restricted_files.clone(),
            also_public: counts.restricted_files_also_public.clone(),
            restricted_unnamed: counts.restricted_unnamed,
            public: counts.public_files.clone(),
        };
        let listed: Vec<(String, String)> = files_of_issue(&run_world, n)
            .await
            .into_iter()
            .map(|row| (row.id, row.name))
            .collect();
        let (mut failed, mut left_out) = (Vec::new(), Vec::new());
        for (id, _) in &listed {
            let answer = copy_attachments_from_jira(
                &page.pool,
                &AttachmentTarget {
                    workspace_id: page.fx.workspace_id,
                    issue_id: issue,
                    importer: page.fx.user_id,
                    issue_key: &key,
                },
                &[RequestedFile { id: id.clone() }],
                &comment_files,
                &client,
                page.mock.base(),
                &auth,
                100 * 1024 * 1024,
            )
            .await;
            match answer {
                Ok(answer) => {
                    failed.extend(answer.failed.into_iter().map(|f| (f.filename, f.reason)));
                    left_out.extend(answer.left_out);
                }
                Err(other) => panic!("{other:?}"),
            }
        }
        failed.sort();
        left_out.sort();
        reports.insert(n, (failed, left_out));
    }

    for &n in issues {
        let run_issue = issue_of(&run_world, n).await;
        let page_issue = issue_of(&page, n).await;
        assert_eq!(
            attachments_on(&run_world.pool, run_issue, run_world.fx.user_id).await,
            attachments_on(&page.pool, page_issue, page.fx.user_id).await,
            "attachments of issue {n}"
        );
        assert_eq!(
            texts_of(&run_world.pool, run_issue).await,
            texts_of(&page.pool, page_issue).await,
            "description and comments of issue {n}"
        );
        let rows = files_of_issue(&run_world, n).await;
        let mut failed: Vec<(String, String)> = rows
            .iter()
            .filter(|row| row.state == "failed")
            .map(|row| (row.name.clone(), row.reason.clone().unwrap()))
            .collect();
        failed.sort();
        let mut left_out: Vec<String> = rows
            .iter()
            .filter(|row| row.state == "left_out")
            .map(|row| row.name.clone())
            .collect();
        left_out.sort();
        let (page_failed, page_left_out) = &reports[&n];
        assert_eq!(&failed, page_failed, "failed files of issue {n}");
        assert_eq!(&left_out, page_left_out, "left out files of issue {n}");
        assert!(rows.iter().all(|row| row.state != "pending"));
    }
    let mut all = Vec::new();
    for &n in issues {
        all.extend(files_of_issue(&run_world, n).await);
    }
    (run_world, page, all, reports)
}

#[tokio::test]
async fn a_run_gives_the_result_of_the_page_for_files() {
    let _storage = ScratchStorage::new().await;
    let (run_world, page, all, reports) =
        the_run_and_the_page_agree(40, every_kind_of_file, &ISSUES_OF_EVERY_KIND).await;
    // The comparison is worth something: every kind of outcome happened.
    let states: BTreeSet<&str> = all.iter().map(|row| row.state.as_str()).collect();
    assert_eq!(states, BTreeSet::from(["done", "failed", "left_out"]));
    assert!(reports.values().any(|(failed, _)| !failed.is_empty()));
    assert!(reports.values().any(|(_, left)| !left.is_empty()));
    run_world.finish().await;
    page.finish().await;
}

#[tokio::test]
async fn the_link_reads_the_files_that_are_stored_after_it_has_the_issue() {
    let _storage = ScratchStorage::new().await;
    let world = World::started(8, false).await;
    world.settle().await;
    // The issue and its text, as the run wrote them, then the files of the issue.
    let issue = issue_of(&world, 3).await;
    sqlx::query("UPDATE issues SET description = $2 WHERE id = $1")
        .bind(issue)
        .bind("<em>[Attachment in Jira: a.png]</em> <em>[Attachment in Jira: b.png]</em>")
        .execute(&world.pool)
        .await
        .unwrap();
    let insert = |external: &'static str| {
        let (pool, user) = (world.pool.clone(), world.fx.user_id);
        async move {
            sqlx::query(
                "INSERT INTO attachments (issue_id, uploader_id, storage_key, filename, content_type,
                                          size, external_id)
                 VALUES ($1, $2, $3, $4, 'image/png', 1, $5)",
            )
            .bind(issue)
            .bind(user)
            .bind(Uuid::new_v4().to_string())
            .bind(format!("{external}.png"))
            .bind(external)
            .execute(&pool)
            .await
            .unwrap();
        }
    };
    insert("1").await;
    // A second copy of the link holds the issue while the first one starts.
    let mut holder = Holder::new(&world.pool).await;
    sqlx::query("SELECT id FROM issues WHERE id = $1 FOR NO KEY UPDATE")
        .bind(issue)
        .fetch_one(&mut *holder.tx)
        .await
        .unwrap();
    let list = vec![
        SourceAttachment {
            id: "1".into(),
            filename: "a.png".into(),
            size: 1,
            mime_type: None,
        },
        SourceAttachment {
            id: "2".into(),
            filename: "b.png".into(),
            size: 1,
            mime_type: None,
        },
    ];
    let link = tokio::spawn({
        let (pool, ws, user, list) = (
            world.pool.clone(),
            world.fx.workspace_id,
            world.fx.user_id,
            list.clone(),
        );
        async move {
            // Nothing is asked for: the call only links what is stored.
            copy_attachments_of_issue(
                &pool,
                &CopyJob {
                    workspace_id: ws,
                    issue_id: issue,
                    importer: user,
                    listed: &list,
                    requested: &[],
                    comment_files: &CommentFiles::default(),
                    max_bytes: 1024,
                },
                |_id: String| async { Err(JiraFetchError::Timeout) },
            )
            .await
        }
    });
    wait_until_blocked_by(&world.pool, holder.pid, 1).await;
    // While it waits, the second file is stored by somebody else.
    sqlx::query(
        "INSERT INTO attachments (issue_id, uploader_id, storage_key, filename, content_type, size,
                                  external_id)
         VALUES ($1, $2, $3, 'b.png', 'image/png', 1, '2')",
    )
    .bind(issue)
    .bind(world.fx.user_id)
    .bind(Uuid::new_v4().to_string())
    .execute(&mut *holder.tx)
    .await
    .unwrap();
    holder.tx.commit().await.unwrap();
    link.await.unwrap().unwrap();
    let texts = texts_of(&world.pool, issue).await;
    assert!(
        texts[0].contains("FILE-1") && texts[0].contains("FILE-2"),
        "{}",
        texts[0]
    );
    world.finish().await;
}

// ---- a stop is final: nothing of a file appears after cancel has answered ---------------------------

#[tokio::test]
async fn a_cancel_answers_after_the_file_that_is_being_written_and_nothing_appears_after_it() {
    let _storage = ScratchStorage::new().await;
    let world = files_world(8, |s| {
        s.files.insert(3, vec![png(301, "a.png")]);
    })
    .await;
    step_with(&world, &without_jobs()).await.unwrap();
    let issue = issue_of(&world, 3).await;
    // Somebody edits the issue: the job that stores the file waits for the issue.
    let mut holder = Holder::new(&world.pool).await;
    sqlx::query("SELECT id FROM issues WHERE id = $1 FOR UPDATE")
        .bind(issue)
        .fetch_one(&mut *holder.tx)
        .await
        .unwrap();
    let lane = spawn_step(&world, patient());
    wait_until_blocked_by(&world.pool, holder.pid, 1).await;
    assert_eq!(attachment_count(&world.pool, issue).await, 0);
    let cancel = cancel_in_background(&world);
    blocked_while_pending(
        &world.pool,
        holder.pid,
        2,
        &cancel,
        "cancel answered while a file was being written",
    )
    .await;
    holder.release().await;
    cancel.await.unwrap().unwrap();
    let at_cancel = (
        attachment_count(&world.pool, issue).await,
        file(&world, 3, 301).await.state,
    );
    lane.await.unwrap().unwrap();
    assert_eq!(world.run_status().await, "cancelled");
    assert_eq!(
        (
            attachment_count(&world.pool, issue).await,
            file(&world, 3, 301).await.state
        ),
        at_cancel,
        "nothing appears in Kanbrix after cancel has answered"
    );
    // The store was under way and is whole; the link and the mark that would follow it are not
    // written, because the run was stopped between the two. A retry finds the file on the issue.
    assert_eq!(at_cancel.0, 1, "the write that was under way is whole");
    world.finish().await;
}

#[tokio::test]
async fn a_cancel_answers_after_the_relinking_of_files_the_issue_has_and_nothing_changes_after_it()
{
    let _storage = ScratchStorage::new().await;
    let world = files_world(8, |s| {
        s.files.insert(3, vec![png(301, "a.png")]);
        s.description_media.insert(3, vec!["a.png".into()]);
    })
    .await;
    // The issue has the file from an earlier import; the first look links it again.
    step_with(&world, &without_jobs()).await.unwrap();
    let issue = issue_of(&world, 3).await;
    insert_stored_copy(&world, issue, 301).await;
    sqlx::query("UPDATE import_run_files SET checked = false WHERE run_id = $1")
        .bind(world.run)
        .execute(&world.pool)
        .await
        .unwrap();
    let before = texts_of(&world.pool, issue).await;
    let mut holder = Holder::new(&world.pool).await;
    sqlx::query("SELECT id FROM issues WHERE id = $1 FOR UPDATE")
        .bind(issue)
        .fetch_one(&mut *holder.tx)
        .await
        .unwrap();
    let lane = spawn_step(&world, without_jobs());
    wait_until_blocked_by(&world.pool, holder.pid, 1).await;
    let cancel = cancel_in_background(&world);
    blocked_while_pending(
        &world.pool,
        holder.pid,
        2,
        &cancel,
        "cancel answered while the files of an issue were being linked",
    )
    .await;
    holder.release().await;
    cancel.await.unwrap().unwrap();
    let at_cancel = texts_of(&world.pool, issue).await;
    lane.await.unwrap().unwrap();
    assert_eq!(
        texts_of(&world.pool, issue).await,
        at_cancel,
        "no link appears after cancel has answered"
    );
    assert_ne!(at_cancel, before, "the link that was under way is whole");
    world.finish().await;
}

#[tokio::test]
async fn the_guard_of_a_file_write_refuses_a_stopped_run_and_a_claim_that_is_not_the_writers() {
    let _storage = ScratchStorage::new().await;
    let world = files_world(8, |s| {
        s.files.insert(3, vec![png(301, "a.png")]);
    })
    .await;
    step_with(&world, &without_jobs()).await.unwrap();
    let seq: i32 = sqlx::query_scalar(
        "SELECT seq FROM import_run_issues WHERE run_id = $1 AND source_issue_id = $2",
    )
    .bind(world.run)
    .bind(issue_id(3))
    .fetch_one(&world.pool)
    .await
    .unwrap();
    let claim = Uuid::new_v4();
    let give_claim = |claim: Uuid| {
        sqlx::query(
            "UPDATE import_run_files SET claim = $2, claimed_until = now() + interval '90 seconds'
             WHERE run_id = $1 AND seq = $3",
        )
        .bind(world.run)
        .bind(claim)
        .bind(seq)
        .execute(&world.pool)
    };
    give_claim(claim).await.unwrap();
    let guard = |claim: Uuid, seq: i32| FileGuard {
        run_id: world.run,
        claim,
        seq,
    };
    let stopped = |result: Result<_, AppError>| matches!(result, Err(AppError::ImportStopped));
    assert!(guard(claim, seq).begin(&world.pool).await.is_ok());
    // A claim another lane took the file with, and the file of another issue.
    assert!(stopped(guard(Uuid::new_v4(), seq).begin(&world.pool).await));
    assert!(stopped(guard(claim, seq + 1).begin(&world.pool).await));
    // A run that was stopped, whoever holds the file.
    store::cancel_run(&world.pool, world.fx.workspace_id, world.run)
        .await
        .unwrap();
    give_claim(claim).await.unwrap();
    assert!(stopped(guard(claim, seq).begin(&world.pool).await));
    world.finish().await;
}

#[tokio::test]
async fn a_download_that_fails_is_charged_once_in_a_while_though_the_probe_reads_an_issue() {
    let _storage = ScratchStorage::new().await;
    // The issues can be read: that says nothing of the download of a file.
    let world = files_world(8, |s| {
        s.files.insert(3, vec![png(301, "a.png")]);
        s.file_status.insert(301, (500, None));
    })
    .await;
    let spaced = StepLimits {
        attempt_spacing: Duration::from_secs(60),
        ..patient()
    };
    for _ in 0..4 {
        let _ = step_with(&world, &spaced).await;
    }
    let row = file(&world, 3, 301).await;
    assert_eq!(
        (row.state.as_str(), row.attempts, row.claimed),
        ("pending", 1, false),
        "once in 60 seconds, not once per try"
    );
    world.finish().await;
}

// ---- one value the database cannot take does not block the batch ------------------------------

/// An id of a file that no index can hold: longer than a page of the index allows, and with
/// nothing in it that compresses.
fn unstorable_id() -> String {
    const LETTERS: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut seed: u64 = 0x2545_f491_4f6c_dd1d;
    (0..4000)
        .map(|_| {
            seed = seed
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            char::from(LETTERS[(seed >> 33) as usize % LETTERS.len()])
        })
        .collect()
}

#[tokio::test]
async fn a_value_the_last_statements_of_a_batch_refuse_halves_the_batch_and_fails_only_its_issue() {
    let world = World::ready_with(12, |mock| {
        mock.set(|s| {
            for n in 1..=12 {
                s.files.insert(n, vec![]);
            }
            s.files
                .insert(5, vec![MockFile::new(unstorable_id(), "big.png")]);
        })
    })
    .await;
    world.start(true).await;
    world.set_batch_size(12).await;
    // No step answers with an error: the batch is halved until the issue is alone.
    world.settle().await;
    let rows = world.rows().await;
    assert_eq!(rows[&5].state, "failed");
    assert_eq!(
        rows[&5].reason.as_deref(),
        Some("Kanbrix cannot store a value of this issue")
    );
    assert_eq!(world.states().await.get("created"), Some(&11));
    assert_eq!(world.issue_count().await, 11, "nothing of issue 5 was kept");
    assert_eq!(
        super::sync_runs_step_test::claimed_rows(&world.pool, world.run).await,
        0
    );
    world.finish().await;
}

// ---- a file that Jira cannot deliver rests, the others go on --------------------------------------

/// The limits of a real step: the attempt spacing is a minute.
fn real_spacing() -> StepLimits {
    StepLimits {
        attempt_spacing: Duration::from_secs(60),
        ..patient()
    }
}

/// Lets the rest of every file that was charged be over, without waiting for the clock.
async fn let_the_files_rest_end(pool: &PgPool, run: Uuid) {
    sqlx::query(
        "UPDATE import_run_files SET attempted_at = now() - interval '61 seconds'
         WHERE run_id = $1 AND attempted_at IS NOT NULL",
    )
    .bind(run)
    .execute(pool)
    .await
    .unwrap();
}

async fn done_files(world: &World) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM import_run_files WHERE run_id = $1 AND state = 'done'")
        .bind(world.run)
        .fetch_one(&world.pool)
        .await
        .unwrap()
}

/// Eight issues with one file each; the file of the newest one (the first of the run) is the one
/// Jira answers 500 for. File of issue `n` has id `n01`.
async fn a_bad_file_at_the_head(bad: &[u64]) -> World {
    files_world(8, |s| {
        for n in 1..=8u64 {
            s.files
                .insert(n, vec![png(n * 100 + 1, &format!("f{n}.png"))]);
        }
        for n in bad {
            s.file_status.insert(n * 100 + 1, (500, None));
        }
    })
    .await
}

#[tokio::test]
async fn a_file_that_fails_rests_for_the_spacing_while_the_others_are_copied_and_then_fails_with_its_reason(
) {
    let _storage = ScratchStorage::new().await;
    let world = a_bad_file_at_the_head(&[8]).await;
    let spaced = real_spacing();
    for _ in 0..6 {
        let result = step_with(&world, &spaced).await;
        assert!(result.is_ok(), "no step ends with an error: {result:?}");
        if done_files(&world).await == 7 {
            break;
        }
    }
    assert_eq!(done_files(&world).await, 7, "every good file is copied");
    let bad = file(&world, 8, 801).await;
    assert_eq!(
        (bad.state.as_str(), bad.attempts, bad.claimed),
        ("pending", 1, false)
    );
    // Only the file that rests is left: the step says so, and asks Jira nothing.
    let asked = world.mock.total_requests();
    let result = step_with(&world, &spaced).await.unwrap();
    assert_eq!(
        (result.wait_reason, result.units),
        (Some("busy"), 0),
        "{result:?}"
    );
    assert_eq!(world.mock.total_requests(), asked);
    assert_eq!(
        file(&world, 8, 801).await.attempts,
        1,
        "not charged within the spacing"
    );
    // When the rest is over it is tried again, and the third charge fails it with its reason.
    for attempts in [2, 3] {
        let_the_files_rest_end(&world.pool, world.run).await;
        let result = step_with(&world, &spaced).await;
        assert!(result.is_ok(), "{result:?}");
        assert_eq!(file(&world, 8, 801).await.attempts, attempts);
    }
    let bad = file(&world, 8, 801).await;
    assert_eq!(bad.state, "failed");
    assert_eq!(
        bad.reason.as_deref(),
        Some("Jira refused the download (HTTP 500)")
    );
    assert_eq!(world.settle().await.status, "finished");
    world.finish().await;
}

#[tokio::test]
async fn a_step_that_copied_files_does_not_end_with_an_error_because_the_next_three_failed() {
    let _storage = ScratchStorage::new().await;
    // The file of the newest issue is good, the next three are not.
    let world = a_bad_file_at_the_head(&[7, 6, 5]).await;
    let result = step_with(&world, &real_spacing()).await;
    assert!(result.is_ok(), "{result:?}");
    assert!(done_files(&world).await >= 1);
    world.finish().await;
}

#[tokio::test]
async fn when_jira_cannot_deliver_any_file_three_failures_end_the_step_and_no_file_is_charged_twice(
) {
    let _storage = ScratchStorage::new().await;
    let world = a_bad_file_at_the_head(&[1, 2, 3, 4, 5, 6, 7, 8]).await;
    let spaced = real_spacing();
    let result = step_with(&world, &spaced).await;
    assert!(
        matches!(result, Err(AppError::SourceUnavailable)),
        "an outage of the endpoint ends the step: {result:?}"
    );
    let attempts: Vec<i16> =
        sqlx::query_scalar("SELECT attempts FROM import_run_files WHERE run_id = $1 ORDER BY seq")
            .bind(world.run)
            .fetch_all(&world.pool)
            .await
            .unwrap();
    assert_eq!(
        attempts.iter().filter(|n| **n == 1).count(),
        3,
        "{attempts:?}"
    );
    assert!(attempts.iter().all(|n| *n <= 1), "{attempts:?}");
    world.finish().await;
}

// ---- the plan of the look for files nobody has looked at ----------------------------------------

/// Runs `sql` with `EXPLAIN (ANALYZE, FORMAT JSON)` in a transaction that is rolled back, and
/// answers the plan.
pub(super) async fn analyzed(pool: &PgPool, sql: String) -> Value {
    let mut tx = pool.begin().await.unwrap();
    // Which index serves the statement is what is looked at: with a small table and the statistics
    // of the moment (other tests write rows too) the planner may prefer to read the table.
    sqlx::query("SET LOCAL enable_seqscan = off")
        .execute(&mut *tx)
        .await
        .unwrap();
    sqlx::query("SET LOCAL enable_bitmapscan = off")
        .execute(&mut *tx)
        .await
        .unwrap();
    let plan: Value = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
        "EXPLAIN (ANALYZE, FORMAT JSON) {sql}"
    )))
    .fetch_one(&mut *tx)
    .await
    .unwrap();
    tx.rollback().await.unwrap();
    plan
}

/// Every node of a plan, the plan itself first.
pub(super) fn nodes(plan: &Value) -> Vec<&Value> {
    fn walk<'a>(node: &'a Value, into: &mut Vec<&'a Value>) {
        into.push(node);
        for child in node["Plans"].as_array().into_iter().flatten() {
            walk(child, into);
        }
    }
    let mut all = Vec::new();
    walk(&plan[0]["Plan"], &mut all);
    all
}

#[tokio::test]
async fn the_look_for_files_nobody_has_looked_at_does_not_scan_the_queue_that_was_looked_at() {
    let pool = super::support::test_pool().await;
    let fx = fixture(&pool, "Owner").await;
    let run = super::sync_runs_step_test::add_run(&pool, fx.workspace_id, "importing").await;
    // 4000 issues with one file each, all of them looked at and waiting for a download.
    sqlx::query(
        "INSERT INTO import_run_issues (run_id, seq, source_issue_id, state)
         SELECT $1, g, (200000 + g)::text, 'created' FROM generate_series(1, 4000) g",
    )
    .bind(run)
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO import_run_files (run_id, seq, source_file_id, position, filename, size,
                                       state, checked)
         SELECT $1, g, g::text, 0, 'f.png', 1, 'pending', true FROM generate_series(1, 4000) g",
    )
    .bind(run)
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query("ANALYZE import_run_files")
        .execute(&pool)
        .await
        .unwrap();
    // The statement of `claim_unchecked`, which finds nothing here.
    let plan = analyzed(
        &pool,
        format!(
            "SELECT run_id, seq, source_file_id FROM import_run_files
             WHERE run_id = '{run}' AND state = 'pending' AND NOT checked
               AND (claimed_until IS NULL OR claimed_until < now())
             ORDER BY seq, position LIMIT 200 FOR UPDATE SKIP LOCKED"
        ),
    )
    .await;
    let examined: i64 = nodes(&plan)
        .iter()
        .map(|node| node["Rows Removed by Filter"].as_i64().unwrap_or(0))
        .sum();
    assert_eq!(examined, 0, "the empty look went through the queue: {plan}");
    assert!(
        nodes(&plan)
            .iter()
            .any(|node| node["Index Name"] == "import_run_files_unchecked"),
        "{plan}"
    );
    sqlx::query("DELETE FROM import_runs WHERE id = $1")
        .bind(run)
        .execute(&pool)
        .await
        .unwrap();
    cleanup(&pool, &[fx]).await;
}

// ---- a job that panics ------------------------------------------------------------------------

#[tokio::test]
async fn a_file_job_that_panics_when_no_step_waits_is_charged_and_the_third_time_ends_the_run() {
    let _storage = ScratchStorage::new().await;
    let world = files_world(8, |s| {
        s.files.insert(3, vec![png(301, "a.png")]);
        s.file_status.insert(301, (503, None));
    })
    .await;
    let source = source_that_panics_after_a_failed_read(&world);
    let short = StepLimits {
        total: Duration::from_secs(2),
        ..patient()
    };
    for attempt in 1..=3 {
        let held = hold_file(&world.mock, 301);
        let result = step_as(&world, &source, &short).await.unwrap();
        assert_eq!(result.wait_reason, Some("busy"), "no step waits any more");
        held.release();
        poll("the job to be settled", || async {
            !file(&world, 3, 301).await.claimed
        })
        .await;
        assert_eq!(file(&world, 3, 301).await.attempts, attempt, "charged");
    }
    let row = file(&world, 3, 301).await;
    assert_eq!(row.state, "failed");
    assert_eq!(
        row.reason.as_deref(),
        Some("Copying the file stopped unexpectedly")
    );
    poll("the run to finish", || async {
        world.run_status().await == "finished"
    })
    .await;
    world.finish().await;
}

// ---- entries whose ids are not usable --------------------------------------------------------

#[tokio::test]
async fn every_entry_of_the_list_has_a_row_whatever_jira_gave_as_its_id() {
    let _storage = ScratchStorage::new().await;
    let names = ["ok.png", "nul.png", "generated.png", "empty.png"];
    let world = files_world(4, |s| {
        s.files.insert(
            3,
            ["301", "30\u{0}1", "missing:3", ""]
                .into_iter()
                .zip(names)
                .map(|(id, name)| MockFile::new(id, name).typed("image/png", "image/png"))
                .collect(),
        );
    })
    .await;
    settle_with(&world, &patient()).await;
    let rows: Vec<(String, String, String, Option<String>)> = sqlx::query_as(
        "SELECT f.source_file_id, f.filename, f.state, f.reason FROM import_run_files f
         JOIN import_run_issues i ON i.run_id = f.run_id AND i.seq = f.seq
         WHERE f.run_id = $1 AND i.source_issue_id = $2 ORDER BY f.position",
    )
    .bind(world.run)
    .bind(issue_id(3))
    .fetch_all(&world.pool)
    .await
    .unwrap();
    let no_id = || Some("Jira gave no id for this file".to_string());
    assert_eq!(
        rows,
        [
            ("301".into(), names[0].into(), "done".into(), None),
            (
                "missing:1".into(),
                names[1].into(),
                "failed".into(),
                no_id()
            ),
            (
                "missing:2".into(),
                names[2].into(),
                "failed".into(),
                no_id()
            ),
            (
                "missing:3".into(),
                names[3].into(),
                "failed".into(),
                no_id()
            ),
        ]
    );
    world.finish().await;
}

#[tokio::test]
async fn an_id_listed_with_different_data_is_not_downloaded_by_a_run_whatever_the_order() {
    let _storage = ScratchStorage::new().await;
    for pair in [["other.png", "private.png"], ["private.png", "other.png"]] {
        let world = files_world(14, |s| {
            s.files.insert(
                13,
                vec![
                    png(1301, pair[0]),
                    png(1301, pair[1]),
                    png(1302, "public.png"),
                    png(1303, "unknown.png"),
                ],
            );
            // The second comment of issue 13 is restricted.
            s.comment_media.insert((13, 1), vec!["public.png".into()]);
            s.comment_media.insert((13, 2), vec!["private.png".into()]);
        })
        .await;
        settle_with(&world, &patient()).await;
        let states: Vec<(String, String)> = files_of_issue(&world, 13)
            .await
            .into_iter()
            .map(|row| (row.id, row.state))
            .collect();
        assert_eq!(
            states,
            [
                ("conflict:0".into(), "failed".into()),
                ("conflict:1".into(), "failed".into()),
                ("1302".into(), "done".into()),
                ("1303".into(), "left_out".into())
            ],
            "{pair:?}"
        );
        assert_eq!(downloads_of(&world.mock, 1301), 0, "{pair:?}");
        world.finish().await;
    }
}

#[tokio::test]
async fn a_download_answered_with_partial_content_fails_the_file_at_once() {
    let _storage = ScratchStorage::new().await;
    let world = files_world(4, |s| {
        s.files.insert(3, vec![png(301, "a.png").listed_as(0)]);
        s.file_status.insert(301, (206, None));
    })
    .await;
    settle_with(&world, &patient()).await;
    let row = file(&world, 3, 301).await;
    assert_eq!(row.state, "failed");
    assert_eq!(
        row.reason.as_deref(),
        Some("Jira delivered only part of this file")
    );
    assert_eq!(downloads_of(&world.mock, 301), 1);
    world.finish().await;
}

// ---- an issue that moves in Jira before its files are copied ----------------------------------

const MOVED_NOW: &str = "The issue is in another Jira project now";

#[tokio::test]
async fn the_files_of_an_issue_whose_thread_found_it_moved_fail_with_that_reason() {
    let _storage = ScratchStorage::new().await;
    let world = files_world(26, |s| {
        s.comment_totals.insert(26, 25);
        s.files.insert(26, vec![png(2601, "a.png")]);
    })
    .await;
    after_the_issues(&world).await;
    world.mock.set(|s| {
        s.moved.insert(26);
    });
    settle_with(&world, &patient()).await;
    let row = file(&world, 26, 2601).await;
    assert_eq!(row.state, "failed");
    assert_eq!(row.reason.as_deref(), Some(MOVED_NOW));
    assert_eq!(downloads_of(&world.mock, 2601), 0);
    world.finish().await;
}

#[tokio::test]
async fn a_file_of_an_issue_that_moved_after_its_comments_were_read_is_not_downloaded() {
    let _storage = ScratchStorage::new().await;
    let world = files_world(8, |s| {
        s.files.insert(3, vec![png(301, "a.png")]);
        s.files.insert(4, vec![png(401, "b.png")]);
    })
    .await;
    for _ in 0..20 {
        step_with(&world, &without_jobs()).await.unwrap();
    }
    world.mock.set(|s| {
        s.moved.insert(3);
    });
    settle_with(&world, &patient()).await;
    let row = file(&world, 3, 301).await;
    assert_eq!(
        (row.state.as_str(), row.reason.as_deref()),
        ("failed", Some(MOVED_NOW))
    );
    assert_eq!(downloads_of(&world.mock, 301), 0);
    assert_eq!(file(&world, 4, 401).await.state, "done", "the others go on");
    world.finish().await;
}

// ---- two Jira accounts ------------------------------------------------------------------------

/// An account without the role: it sees no restricted comment.
const OUTSIDER: &str = "john@example.test";

/// The source of the account with this email.
fn source_of(world: &World, email: &str) -> JiraSource {
    let mut source = world.source();
    source.email = Some(email.to_string());
    source
}

/// Issue 13 has three comments, which come with it, and issue 26 has 45, of which either account
/// sees 20 or more, so that they are read on their own. In both the second comment is restricted and embeds `private.png`, which only the role may
/// download; `plain.png` is embedded nowhere.
async fn world_of_two_accounts() -> World {
    files_world(26, |s| {
        s.outsider = Some(OUTSIDER.into());
        s.comment_totals.extend([(13, 3), (26, 45)]);
        for n in [13, 26] {
            s.files.insert(
                n,
                vec![
                    png(n * 100 + 1, "private.png"),
                    png(n * 100 + 2, "plain.png"),
                ],
            );
            s.comment_media.insert((n, 2), vec!["private.png".into()]);
            s.role_files.insert(n * 100 + 1);
        }
    })
    .await
}

/// Steps as this account with these limits until nothing is left that they allow.
async fn work_as(world: &World, email: &str, limits: &StepLimits) {
    let source = source_of(world, email);
    let mut idle = 0;
    for _ in 0..400 {
        let result = step_as(world, &source, limits).await.unwrap();
        idle = if result.units == 0 { idle + 1 } else { 0 };
        if idle == 3 || (result.units == 0 && result.wait_seconds == 0) {
            return;
        }
    }
    panic!("the work never ended");
}

/// The account that imports the issues, the one that reads the threads and the one that copies
/// the files. The state of the private and the plain file of each issue, and the number of
/// requests for comments while the files were copied.
async fn files_after(
    issues: &str,
    threads: &str,
    files: &str,
) -> (Vec<(String, String)>, usize, World) {
    let world = world_of_two_accounts().await;
    let no_thread = StepLimits {
        jobs_per_run: 0,
        ..without_jobs()
    };
    work_as(&world, issues, &no_thread).await;
    work_as(&world, threads, &without_jobs()).await;
    let read = world.mock.route_count(COMMENTS);
    work_as(&world, files, &patient()).await;
    assert_eq!(world.run_status().await, "finished");
    let mut states = Vec::new();
    for n in [13, 26] {
        let rows = files_of_issue(&world, n).await;
        states.push((rows[0].state.clone(), rows[1].state.clone()));
    }
    let read = world.mock.route_count(COMMENTS) - read;
    (states, read, world)
}

fn left_out_and_copied() -> (String, String) {
    ("left_out".to_string(), "done".to_string())
}

#[tokio::test]
async fn a_file_is_left_out_though_the_account_that_read_the_comments_did_not_see_why() {
    let _storage = ScratchStorage::new().await;
    // The thread is read by the account without the role.
    let (states, read, world) = files_after(EMAIL, OUTSIDER, EMAIL).await;
    assert_eq!(states, [left_out_and_copied(), left_out_and_copied()]);
    assert_eq!(downloads_of(&world.mock, 2601), 0);
    assert_eq!(read, 2, "the thread of issue 26, once for each file");
    world.finish().await;
    // So are the comments that came with the issue.
    let (states, _, world) = files_after(OUTSIDER, EMAIL, EMAIL).await;
    assert_eq!(states, [left_out_and_copied(), left_out_and_copied()]);
    assert_eq!(downloads_of(&world.mock, 1301), 0);
    world.finish().await;
}

#[tokio::test]
async fn what_the_account_that_read_the_comments_saw_counts_for_an_account_that_does_not_see_it() {
    let _storage = ScratchStorage::new().await;
    let (states, _, world) = files_after(OUTSIDER, EMAIL, OUTSIDER).await;
    // Issue 13 was read and is copied by the account without the role: Jira refuses it the file.
    assert_eq!(states[0], ("failed".to_string(), "done".to_string()));
    assert_eq!(states[1], left_out_and_copied());
    world.finish().await;
}

#[tokio::test]
async fn two_accounts_at_the_same_time_never_copy_the_private_file() {
    let _storage = ScratchStorage::new().await;
    for threads in [EMAIL, OUTSIDER] {
        let world = world_of_two_accounts().await;
        let no_thread = StepLimits {
            jobs_per_run: 0,
            ..without_jobs()
        };
        work_as(&world, OUTSIDER, &no_thread).await;
        work_as(&world, threads, &without_jobs()).await;
        let slow = patient();
        tokio::join!(
            work_as(&world, EMAIL, &slow),
            work_as(&world, OUTSIDER, &slow)
        );
        settle_with(&world, &patient()).await;
        for n in [13, 26] {
            let rows = files_of_issue(&world, n).await;
            assert!(
                matches!(rows[0].state.as_str(), "left_out" | "failed"),
                "issue {n}: {}",
                rows[0].state
            );
            assert_eq!(rows[1].state, "done", "issue {n}");
        }
        world.finish().await;
    }
}

#[tokio::test]
async fn the_same_account_with_another_token_reads_no_comments_again() {
    let _storage = ScratchStorage::new().await;
    let (states, read, world) = files_after(EMAIL, EMAIL, &EMAIL.to_uppercase()).await;
    assert_eq!(states, [left_out_and_copied(), left_out_and_copied()]);
    assert_eq!(read, 0);
    world.finish().await;
}

#[tokio::test]
async fn a_file_waits_when_the_comments_cannot_be_read_by_the_account_that_copies_it() {
    let _storage = ScratchStorage::new().await;
    let world = world_of_two_accounts().await;
    let no_thread = StepLimits {
        jobs_per_run: 0,
        ..without_jobs()
    };
    work_as(&world, EMAIL, &no_thread).await;
    work_as(&world, OUTSIDER, &without_jobs()).await;
    world.mock.set(|s| {
        s.comment_failures.insert(26);
    });
    settle_with(&world, &patient()).await;
    for row in files_of_issue(&world, 26).await {
        assert_eq!(
            (row.state.as_str(), row.attempts, row.reason.as_deref()),
            ("failed", 3, Some(THREAD_FAILED)),
            "{}",
            row.name
        );
    }
    assert_eq!(downloads_of(&world.mock, 2602), 0);
    world.finish().await;
}

#[tokio::test]
async fn the_rows_know_which_account_read_the_comments_only_while_the_run_is_open() {
    let _storage = ScratchStorage::new().await;
    let world = world_of_two_accounts().await;
    let no_thread = StepLimits {
        jobs_per_run: 0,
        ..without_jobs()
    };
    work_as(&world, EMAIL, &no_thread).await;
    work_as(&world, OUTSIDER, &without_jobs()).await;
    let readers = || async {
        let mut readers: Vec<Option<String>> = Vec::new();
        for n in [13, 26] {
            readers.push(
                sqlx::query_scalar(
                    "SELECT comments_reader FROM import_run_issues
                     WHERE run_id = $1 AND source_issue_id = $2",
                )
                .bind(world.run)
                .bind(issue_id(n))
                .fetch_one(&world.pool)
                .await
                .unwrap(),
            );
        }
        readers
    };
    let reader_of = |email: &str| source_of(&world, email).reader(world.run);
    assert_eq!(readers().await, [reader_of(EMAIL), reader_of(OUTSIDER)]);
    assert_no_login_in_any_table(&world.pool).await;
    settle_with(&world, &patient()).await;
    assert_eq!(world.run_status().await, "finished");
    assert_eq!(readers().await, [None, None]);
    world.finish().await;
}
