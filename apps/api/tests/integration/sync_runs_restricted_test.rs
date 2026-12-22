//! Import runs: copied files that are restricted now are removed when a thread is written.
//!
//! Jira is a loopback mock. A comment is restricted by making it an internal note. Issue 3 holds
//! the files; comment 1 of it is the one that changes. Every test holds a scratch storage
//! directory of its own.

use super::support::{
    json_request,
    mock_jira::{comment_id, MockFile, Settings},
    ScratchStorage,
};
use super::sync_runs_comments_test::{
    after_the_issues, quick, run_json, settle_with, spawn_step, step_with,
};
use super::sync_runs_files_test::quiet;
use super::sync_runs_issues_test::{app_of, World};
use super::sync_runs_step_test::run_path;
use axum::{
    body::Body,
    http::{header, Method, Request, StatusCode},
};
use kanbrix_api::common::error::AppError;
use kanbrix_api::common::storage;
use kanbrix_api::domain::workspaces::import_runs::{run_step, StepLimits, StepResult};
use kanbrix_api::domain::workspaces::jira_source::{JiraApi, JiraSource};
use serde_json::{json, Value};
use tower::ServiceExt;
use uuid::Uuid;

const COUNT: u64 = 4;
const PLACE: &str = "GET /rest/api/3/issue/{key}";
const DOWNLOAD: &str = "GET /rest/api/3/attachment/content/{id}";
/// Comments of issue 3: up to 19 come with the issue, 25 are read by a background job.
const IN_THE_BATCH: u64 = 3;
const IN_A_JOB: u64 = 25;

// ---- helpers ---------------------------------------------------------------

fn png(id: u64, name: &str) -> MockFile {
    MockFile::new(id, name).typed("image/png", "image/png")
}

fn embeds(s: &mut Settings, comment: u64, name: &str) {
    s.comment_media.insert((3, comment), vec![name.into()]);
}

fn restrict(s: &mut Settings) {
    s.internal_notes.insert((3, 1));
}

/// Issue 3 has `plan.png` (301), which comment 1 shows, and `notes.png` (302), which its
/// description shows.
fn plan(s: &mut Settings, comments: u64) {
    s.comment_totals.insert(3, comments);
    s.files
        .insert(3, vec![png(301, "plan.png"), png(302, "notes.png")]);
    s.description_media.insert(3, vec!["notes.png".into()]);
    embeds(s, 1, "plan.png");
}

/// A finished run with files.
async fn imported(setup: impl FnOnce(&mut Settings)) -> World {
    let world = World::ready_with(COUNT, |mock| {
        mock.set(|s| {
            setup(s);
            quiet(COUNT, s);
        })
    })
    .await;
    world.start(true).await;
    finish(&world).await;
    world
}

async fn finish(world: &World) {
    settle_with(world, &quick()).await;
    assert_eq!(world.run_status().await, "finished");
}

/// Changes Jira and starts another run of the same project into the same destination.
async fn start_again(world: &mut World, change: impl FnOnce(&mut Settings), attachments: bool) {
    world.mock.set(change);
    world.read(JiraApi::Cloud).await;
    world.start(attachments).await;
}

async fn issue_three(world: &World) -> Uuid {
    sqlx::query_scalar("SELECT id FROM issues WHERE project_id = $1 AND external_id = 'KEY-3'")
        .bind(world.dest.id)
        .fetch_one(&world.pool)
        .await
        .unwrap()
}

/// The issue's files as (Jira id, or "local"; attachment id; storage key).
async fn files_on(world: &World) -> Vec<(String, Uuid, String)> {
    sqlx::query_as(
        "SELECT COALESCE(external_id, 'local'), id, storage_key FROM attachments
         WHERE issue_id = $1 ORDER BY 1",
    )
    .bind(issue_three(world).await)
    .fetch_all(&world.pool)
    .await
    .unwrap()
}

async fn jira_ids(world: &World) -> Vec<String> {
    files_on(world).await.into_iter().map(|f| f.0).collect()
}

async fn copy_of(world: &World, external: &str) -> (Uuid, String) {
    files_on(world)
        .await
        .into_iter()
        .find(|f| f.0 == external)
        .map(|f| (f.1, f.2))
        .unwrap_or_else(|| panic!("no copy of {external}"))
}

fn object(storage: &ScratchStorage, key: &str) -> std::path::PathBuf {
    storage.root.join(key)
}

async fn url_status(world: &World, id: Uuid, query: &str) -> StatusCode {
    let issue = issue_three(world).await;
    let request = Request::builder()
        .uri(format!("/api/v1/issues/{issue}/attachments/{id}{query}"))
        .header(header::AUTHORIZATION, format!("Bearer {}", world.fx.token))
        .body(Body::empty())
        .unwrap();
    app_of(world).oneshot(request).await.unwrap().status()
}

async fn removed_count(world: &World) -> Value {
    run_json(world).await["files"]["removed"].clone()
}

async fn files_of_run(world: &World) -> Value {
    run_json(world).await["files"].clone()
}

/// The `files` of a run in which `removed` copies were removed and as many left out, next to one
/// that stayed.
fn one_left_one_removed(removed: u64) -> Value {
    json!({"pending": 0, "copied": 1, "failed": 0, "failed_issues": 0,
           "left_out": removed, "removed": removed})
}

async fn removed_rows(world: &World) -> Value {
    json_request(
        &app_of(world),
        &world.fx.token,
        Method::GET,
        &format!(
            "{}/report?section=removed_files",
            run_path(&world.fx, world.run)
        ),
        json!({}),
        StatusCode::OK,
    )
    .await["rows"]
        .clone()
}

/// What the report says when `plan.png` of issue 3 was removed.
fn plan_removed() -> Value {
    json!([{"issue_key": "KEY-3", "files": ["plan.png"]}])
}

async fn comment_one(world: &World) -> Option<String> {
    sqlx::query_scalar("SELECT body FROM comments WHERE issue_id = $1 AND external_id = $2")
        .bind(issue_three(world).await)
        .bind(comment_id(3, 1))
        .fetch_optional(&world.pool)
        .await
        .unwrap()
}

/// (state of the row, state of its thread) for issue 3.
async fn row_states(world: &World) -> (String, String) {
    sqlx::query_as(
        "SELECT state, comments_state FROM import_run_issues
         WHERE run_id = $1 AND external_id = 'KEY-3'",
    )
    .bind(world.run)
    .fetch_one(&world.pool)
    .await
    .unwrap()
}

fn downloads_of(world: &World, id: u64) -> usize {
    let suffix = format!("/attachment/content/{id}");
    world
        .mock
        .requests()
        .iter()
        .filter(|seen| seen.route == DOWNLOAD && seen.path.ends_with(&suffix))
        .count()
}

/// Requests for the list of an issue's files.
fn lists(world: &World) -> usize {
    world
        .mock
        .requests()
        .iter()
        .filter(|seen| seen.route == PLACE && seen.query == "fields=attachment")
        .count()
}

async fn local_upload(world: &World) {
    let key = Uuid::new_v4().to_string();
    storage::from_env()
        .unwrap()
        .put(&key, bytes::Bytes::from_static(b"mine"))
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO attachments (issue_id, uploader_id, storage_key, filename, content_type, size)
         VALUES ($1, $2, $3, 'plan.png', 'image/png', 4)",
    )
    .bind(issue_three(world).await)
    .bind(world.fx.user_id)
    .bind(&key)
    .execute(&world.pool)
    .await
    .unwrap();
}

/// A trigger that refuses a statement, for the rows that `condition` names.
async fn refuse(world: &World, when: &str, table: &str, condition: String) -> String {
    let name = format!("refuse_{}", Uuid::new_v4().simple());
    sqlx::raw_sql(sqlx::AssertSqlSafe(format!(
        "CREATE FUNCTION {name}() RETURNS trigger LANGUAGE plpgsql AS
         $$ BEGIN RAISE EXCEPTION 'no' USING ERRCODE = 'check_violation'; END $$;
         CREATE TRIGGER {name} {when} ON {table} FOR EACH ROW WHEN ({condition})
         EXECUTE FUNCTION {name}();"
    )))
    .execute(&world.pool)
    .await
    .unwrap();
    name
}

async fn allow(world: &World, name: String) {
    sqlx::raw_sql(sqlx::AssertSqlSafe(format!(
        "DROP FUNCTION {name}() CASCADE"
    )))
    .execute(&world.pool)
    .await
    .unwrap();
}

// ---- the two passes ------------------------------------------------------------------------

/// A first run copies the file; comment 1 becomes restricted; a second run removes the copy.
async fn two_passes(comments: u64, attachments: bool) {
    let storage = ScratchStorage::new().await;
    let mut world = imported(|s| plan(s, comments)).await;
    assert_eq!(jira_ids(&world).await, ["301", "302"]);
    assert_eq!(removed_count(&world).await, json!(0));
    assert_eq!(removed_rows(&world).await, json!([]));
    assert_eq!(lists(&world), 0);
    local_upload(&world).await;
    let (id, key) = copy_of(&world, "301").await;
    for query in ["", "?inline=true"] {
        assert_eq!(url_status(&world, id, query).await, StatusCode::OK);
    }

    start_again(&mut world, restrict, attachments).await;
    finish(&world).await;

    assert_eq!(jira_ids(&world).await, ["302", "local"]);
    for query in ["", "?inline=true"] {
        assert_eq!(url_status(&world, id, query).await, StatusCode::NOT_FOUND);
    }
    assert!(!object(&storage, &key).exists());
    assert_eq!(storage.file_count(), 2);
    assert_eq!(comment_one(&world).await, None);
    assert_eq!(removed_count(&world).await, json!(1));
    assert_eq!(removed_rows(&world).await, plan_removed());
    let left_out = if attachments { 1 } else { 0 };
    assert_eq!(run_json(&world).await["files"]["left_out"], json!(left_out));
    assert_eq!(downloads_of(&world, 301), 1);
    // The list comes with the issue in the batch; a job asks for it once.
    assert_eq!(lists(&world), usize::from(comments == IN_A_JOB));

    // One run after the other: nothing is left to remove.
    start_again(&mut world, |_| {}, attachments).await;
    finish(&world).await;
    assert_eq!(removed_count(&world).await, json!(0));
    assert_eq!(removed_rows(&world).await, json!([]));
    assert_eq!(jira_ids(&world).await, ["302", "local"]);
    world.finish().await;
}

#[tokio::test]
async fn a_file_that_became_restricted_is_removed_by_the_batch() {
    two_passes(IN_THE_BATCH, true).await;
}

#[tokio::test]
async fn a_file_that_became_restricted_is_removed_by_the_thread_job() {
    two_passes(IN_A_JOB, true).await;
}

#[tokio::test]
async fn the_batch_removes_it_also_without_importing_attachments() {
    two_passes(IN_THE_BATCH, false).await;
}

#[tokio::test]
async fn the_thread_job_removes_it_also_without_importing_attachments() {
    two_passes(IN_A_JOB, false).await;
}

#[tokio::test]
async fn a_file_that_a_public_comment_shows_as_well_stays() {
    let _storage = ScratchStorage::new().await;
    let mut world = imported(|s| {
        plan(s, IN_THE_BATCH);
        embeds(s, 2, "plan.png");
    })
    .await;
    start_again(&mut world, restrict, true).await;
    finish(&world).await;
    assert_eq!(jira_ids(&world).await, ["301", "302"]);
    assert_eq!(removed_count(&world).await, json!(0));
    world.finish().await;
}

#[tokio::test]
async fn a_comment_that_is_public_again_brings_the_file_back() {
    let _storage = ScratchStorage::new().await;
    let mut world = imported(|s| plan(s, IN_THE_BATCH)).await;
    start_again(&mut world, restrict, true).await;
    finish(&world).await;
    assert_eq!(jira_ids(&world).await, ["302"]);

    start_again(&mut world, |s| s.internal_notes.clear(), true).await;
    finish(&world).await;
    assert_eq!(jira_ids(&world).await, ["301", "302"]);
    let (id, _) = copy_of(&world, "301").await;
    assert_eq!(url_status(&world, id, "").await, StatusCode::OK);
    assert_eq!(removed_count(&world).await, json!(0));
    world.finish().await;
}

/// The list the job reads has a second file of the name, which the run's own list, read with the
/// issues, does not have. What was removed is not copied again from that list.
#[tokio::test]
async fn the_file_phase_of_the_same_run_leaves_a_removed_file_out() {
    let _storage = ScratchStorage::new().await;
    let mut world = imported(|s| {
        plan(s, IN_A_JOB);
        embeds(s, 2, "plan.png");
    })
    .await;
    start_again(&mut world, restrict, true).await;
    after_the_issues(&world).await;
    world.mock.set(|s| {
        s.files.insert(
            3,
            vec![
                png(301, "plan.png"),
                png(302, "notes.png"),
                png(303, "plan.png"),
            ],
        );
    });
    finish(&world).await;
    assert_eq!(jira_ids(&world).await, ["302"]);
    assert_eq!(downloads_of(&world, 301), 1);
    assert_eq!(run_json(&world).await["files"]["left_out"], json!(1));
    assert_eq!(removed_count(&world).await, json!(1));
    world.finish().await;
}

/// Server and Data Center runs copy no comments, so they learn nothing about restrictions.
#[tokio::test]
async fn a_server_run_removes_no_file() {
    let _storage = ScratchStorage::new().await;
    let mut world = World::bare(COUNT, |mock| {
        mock.set(|s| {
            s.cloud = false;
            plan(s, IN_THE_BATCH);
            quiet(COUNT, s);
        })
    })
    .await;
    world.read(JiraApi::Server).await;
    world.start(false).await;
    finish(&world).await;
    sqlx::query(
        "INSERT INTO attachments
             (issue_id, uploader_id, storage_key, filename, content_type, size, external_id)
         VALUES ($1, $2, $3, 'plan.png', 'image/png', 1, '301')",
    )
    .bind(issue_three(&world).await)
    .bind(world.fx.user_id)
    .bind(Uuid::new_v4().to_string())
    .execute(&world.pool)
    .await
    .unwrap();
    world.mock.set(restrict);
    world.read(JiraApi::Server).await;
    world.start(false).await;
    finish(&world).await;
    assert_eq!(jira_ids(&world).await, ["301"]);
    assert_eq!(removed_count(&world).await, json!(0));
    world.finish().await;
}

async fn comment_body(world: &World, comment: u64) -> Option<String> {
    sqlx::query_scalar("SELECT body FROM comments WHERE issue_id = $1 AND external_id = $2")
        .bind(issue_three(world).await)
        .bind(comment_id(3, comment))
        .fetch_optional(&world.pool)
        .await
        .unwrap()
}

async fn section_rows(world: &World, section: &str) -> Value {
    json_request(
        &app_of(world),
        &world.fx.token,
        Method::GET,
        &format!(
            "{}/report?section={section}",
            run_path(&world.fx, world.run)
        ),
        json!({}),
        StatusCode::OK,
    )
    .await["rows"]
        .clone()
}

/// A thread that is read again only for a failed file withdraws what is restricted now, and
/// writes nothing else: a public comment that changed or that Jira no longer returns stays.
#[tokio::test]
async fn the_pass_for_a_failed_file_withdraws_what_is_restricted_now() {
    let storage = ScratchStorage::new().await;
    let world = imported(|s| {
        plan(s, IN_THE_BATCH);
        s.file_status.insert(302, (404, None));
    })
    .await;
    let second = comment_body(&world, 2).await;
    let third = comment_body(&world, 3).await;
    let (id, key) = copy_of(&world, "301").await;
    world.mock.set(|s| {
        restrict(s);
        s.file_status.clear();
        s.comment_texts.insert((3, 2), "edited meanwhile".into());
        s.comment_totals.insert(3, 2);
    });
    retry(&world).await;
    finish(&world).await;
    assert_eq!(jira_ids(&world).await, ["302"]);
    assert_eq!(url_status(&world, id, "").await, StatusCode::NOT_FOUND);
    assert!(!object(&storage, &key).exists());
    assert_eq!(comment_one(&world).await, None);
    assert_eq!(comment_body(&world, 2).await, second);
    assert_eq!(comment_body(&world, 3).await, third);
    let json = run_json(&world).await;
    assert_eq!(json["comments"]["restricted"], json!(1));
    assert_eq!(json["comments"]["removed"], json!(0));
    assert_eq!(json["files"], one_left_one_removed(1));
    assert_eq!(removed_rows(&world).await, plan_removed());
    assert_eq!(
        section_rows(&world, "restricted_comments").await,
        json!([{"issue_key": "KEY-3", "count": 1}])
    );
    world.finish().await;
}

/// Steps with no download job until only the files that need one are left.
async fn until_the_downloads(world: &World) {
    let none = StepLimits {
        file_jobs_per_run: 0,
        ..quick()
    };
    for _ in 0..200 {
        if step_with(world, &none).await.unwrap().wait_reason == Some("busy") {
            return;
        }
    }
    panic!("no file waits for a download");
}

/// Another account reads the comments before a download and finds one restricted.
#[tokio::test]
async fn a_reading_before_a_download_withdraws_what_is_restricted_now() {
    let storage = ScratchStorage::new().await;
    let mut world = imported(|s| plan(s, IN_THE_BATCH)).await;
    let second = comment_body(&world, 2).await;
    let (id, key) = copy_of(&world, "301").await;
    start_again(
        &mut world,
        |s| {
            s.files.insert(
                3,
                vec![
                    png(301, "plan.png"),
                    png(302, "notes.png"),
                    png(304, "extra.png"),
                ],
            );
        },
        true,
    )
    .await;
    until_the_downloads(&world).await;
    world.mock.set(|s| {
        restrict(s);
        s.comment_texts.insert((3, 2), "edited meanwhile".into());
    });
    let mut other = world.source();
    other.email = Some("other@example.test".into());
    for _ in 0..200 {
        run_step(&world.state, world.run, world.fx.user_id, &other, &quick())
            .await
            .unwrap();
        if world.run_status().await == "finished" {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    }
    assert_eq!(world.run_status().await, "finished");
    assert_eq!(jira_ids(&world).await, ["302", "304"]);
    assert_eq!(url_status(&world, id, "").await, StatusCode::NOT_FOUND);
    assert!(!object(&storage, &key).exists());
    assert_eq!(comment_one(&world).await, None);
    assert_eq!(comment_body(&world, 2).await, second);
    let json = run_json(&world).await;
    assert_eq!(json["comments"]["restricted"], json!(1));
    assert_eq!(
        json["files"],
        json!({"pending": 0, "copied": 2, "failed": 0, "failed_issues": 0,
               "left_out": 1, "removed": 1})
    );
    assert_eq!(removed_rows(&world).await, plan_removed());
    world.finish().await;
}

/// Retries what failed and starts the run again.
async fn retry(world: &World) {
    json_request(
        &app_of(world),
        &world.fx.token,
        Method::POST,
        &format!("{}/retry", run_path(&world.fx, world.run)),
        json!({}),
        StatusCode::OK,
    )
    .await;
    world.start(true).await;
}

// ---- what goes wrong -------------------------------------------------------------------------

/// The copy is there and its comment unchanged.
async fn nothing_was_removed(world: &World, storage: &ScratchStorage) {
    let (id, key) = copy_of(world, "301").await;
    assert_eq!(url_status(world, id, "").await, StatusCode::OK);
    assert!(object(storage, &key).exists());
    assert!(comment_one(world).await.is_some());
}

#[tokio::test]
async fn a_thread_whose_file_list_cannot_be_read_writes_nothing_and_a_retry_removes_the_file() {
    let storage = ScratchStorage::new().await;
    let mut world = imported(|s| plan(s, IN_A_JOB)).await;
    start_again(
        &mut world,
        |s| {
            restrict(s);
            s.list_status = Some(503);
        },
        true,
    )
    .await;
    finish(&world).await;
    assert_eq!(row_states(&world).await.1, "failed");
    assert_eq!(lists(&world), 3, "the third attempt fails the thread");
    nothing_was_removed(&world, &storage).await;
    assert_eq!(removed_count(&world).await, json!(0));

    world.mock.set(|s| s.list_status = None);
    retry(&world).await;
    finish(&world).await;
    assert_eq!(jira_ids(&world).await, ["302"]);
    assert_eq!(files_of_run(&world).await, one_left_one_removed(1));
    assert_eq!(removed_rows(&world).await, plan_removed());
    world.finish().await;
}

/// Both files were counted as copied before the retry removed them.
#[tokio::test]
async fn two_files_of_one_name_removed_by_a_retry_are_no_longer_copied() {
    let _storage = ScratchStorage::new().await;
    let mut world = imported(|s| {
        plan(s, IN_A_JOB);
        s.files.insert(
            3,
            vec![
                png(301, "plan.png"),
                png(302, "notes.png"),
                png(303, "plan.png"),
            ],
        );
    })
    .await;
    assert_eq!(jira_ids(&world).await, ["301", "302", "303"]);
    start_again(
        &mut world,
        |s| {
            restrict(s);
            s.list_status = Some(503);
        },
        true,
    )
    .await;
    finish(&world).await;
    world.mock.set(|s| s.list_status = None);
    retry(&world).await;
    finish(&world).await;
    assert_eq!(jira_ids(&world).await, ["302"]);
    assert_eq!(files_of_run(&world).await, one_left_one_removed(2));
    world.finish().await;
}

/// The issue got another key in its project after it was imported.
#[tokio::test]
async fn a_key_that_changed_in_the_project_does_not_stop_the_removal() {
    let _storage = ScratchStorage::new().await;
    let mut world = imported(|s| plan(s, IN_A_JOB)).await;
    start_again(&mut world, restrict, true).await;
    after_the_issues(&world).await;
    world.mock.set(|s| {
        s.renamed.insert(3);
    });
    finish(&world).await;
    assert_eq!(row_states(&world).await.1, "done");
    assert_eq!(jira_ids(&world).await, ["302"]);
    assert_eq!(comment_one(&world).await, None);
    world.finish().await;
}

/// Without Jira's list no name is known to belong to one file only.
#[tokio::test]
async fn an_issue_that_comes_without_the_attachment_field_loses_every_copy() {
    let _storage = ScratchStorage::new().await;
    let mut world = imported(|s| plan(s, IN_THE_BATCH)).await;
    start_again(
        &mut world,
        |s| {
            restrict(s);
            s.omit_attachments = true;
        },
        true,
    )
    .await;
    finish(&world).await;
    assert_eq!(jira_ids(&world).await, Vec::<String>::new());
    assert_eq!(removed_count(&world).await, json!(2));
    world.finish().await;
}

/// A second file of the name appears after the issues were read: the list the job reads has it,
/// and the file that was not copied yet is judged by that list.
#[tokio::test]
async fn a_file_not_copied_yet_is_judged_by_the_list_the_job_read() {
    let _storage = ScratchStorage::new().await;
    let mut world = imported(|s| {
        plan(s, IN_A_JOB);
        s.files.insert(3, vec![png(302, "notes.png")]);
        embeds(s, 2, "plan.png");
    })
    .await;
    start_again(
        &mut world,
        |s| {
            restrict(s);
            s.files
                .insert(3, vec![png(301, "plan.png"), png(302, "notes.png")]);
        },
        true,
    )
    .await;
    after_the_issues(&world).await;
    world.mock.set(|s| {
        s.files.insert(
            3,
            vec![
                png(301, "plan.png"),
                png(302, "notes.png"),
                png(303, "plan.png"),
            ],
        );
    });
    finish(&world).await;
    assert_eq!(jira_ids(&world).await, ["302"]);
    assert_eq!(downloads_of(&world, 301), 0);
    assert_eq!(run_json(&world).await["files"]["left_out"], json!(1));
    world.finish().await;
}

/// The commit of the removal fails: rows, objects and comments stay.
async fn a_failed_commit_keeps_everything(comments: u64) {
    let storage = ScratchStorage::new().await;
    let mut world = imported(|s| plan(s, comments)).await;
    let issue = issue_three(&world).await;
    let name = format!("refuse_{}", Uuid::new_v4().simple());
    sqlx::raw_sql(sqlx::AssertSqlSafe(format!(
        "CREATE FUNCTION {name}() RETURNS trigger LANGUAGE plpgsql AS
         $$ BEGIN RAISE EXCEPTION 'no' USING ERRCODE = 'check_violation'; END $$;
         CREATE CONSTRAINT TRIGGER {name} AFTER DELETE ON attachments
         DEFERRABLE INITIALLY DEFERRED FOR EACH ROW WHEN (OLD.issue_id = '{issue}')
         EXECUTE FUNCTION {name}();"
    )))
    .execute(&world.pool)
    .await
    .unwrap();
    start_again(&mut world, restrict, true).await;
    // The batch ends the step with an error; the thread job fails its thread.
    for _ in 0..50 {
        let stepped = step_with(&world, &quick()).await;
        if stepped.is_err() || world.run_status().await == "finished" {
            break;
        }
    }
    nothing_was_removed(&world, &storage).await;
    assert_eq!(removed_count(&world).await, json!(0));
    assert_eq!(jira_ids(&world).await, ["301", "302"]);
    allow(&world, name).await;
    world.finish().await;
}

#[tokio::test]
async fn a_batch_whose_commit_fails_keeps_the_file_and_the_comment() {
    a_failed_commit_keeps_everything(IN_THE_BATCH).await;
}

#[tokio::test]
async fn a_thread_job_whose_commit_fails_keeps_the_file_and_the_comment() {
    a_failed_commit_keeps_everything(IN_A_JOB).await;
}

#[tokio::test]
async fn a_rate_limited_file_list_is_waited_for_and_charges_nobody() {
    let storage = ScratchStorage::new().await;
    let mut world = imported(|s| plan(s, IN_A_JOB)).await;
    start_again(
        &mut world,
        |s| {
            restrict(s);
            s.list_status = Some(429);
        },
        true,
    )
    .await;
    after_the_issues(&world).await;
    let result = step_with(&world, &quick()).await.unwrap();
    assert_eq!(
        (result.wait_seconds, result.wait_reason),
        (3, Some("rate_limited"))
    );
    let attempts: i16 = sqlx::query_scalar(
        "SELECT attempts FROM import_run_issues WHERE run_id = $1 AND external_id = 'KEY-3'",
    )
    .bind(world.run)
    .fetch_one(&world.pool)
    .await
    .unwrap();
    assert_eq!(attempts, 0);
    nothing_was_removed(&world, &storage).await;
    world.mock.set(|s| s.list_status = None);
    finish(&world).await;
    assert_eq!(jira_ids(&world).await, ["302"]);
    world.finish().await;
}

#[tokio::test]
async fn a_run_stopped_while_the_file_list_is_read_removes_nothing() {
    let storage = ScratchStorage::new().await;
    let mut world = imported(|s| plan(s, IN_A_JOB)).await;
    start_again(&mut world, restrict, true).await;
    after_the_issues(&world).await;
    let held = world
        .mock
        .hold_uri(PLACE, |_, uri| uri.contains("fields=attachment"));
    let step = spawn_step(&world, quick());
    held.arrived().await;
    // No lock on the issue is held while Jira is asked.
    let mut tx = world.pool.begin().await.unwrap();
    sqlx::query("SELECT id FROM issues WHERE id = $1 FOR UPDATE NOWAIT")
        .bind(issue_three(&world).await)
        .execute(&mut *tx)
        .await
        .unwrap();
    tx.rollback().await.unwrap();
    json_request(
        &app_of(&world),
        &world.fx.token,
        Method::POST,
        &format!("{}/cancel", run_path(&world.fx, world.run)),
        json!({}),
        StatusCode::OK,
    )
    .await;
    held.release();
    step.await.unwrap().unwrap();
    assert_eq!(world.run_status().await, "cancelled");
    nothing_was_removed(&world, &storage).await;
    assert_eq!(removed_count(&world).await, json!(0));
    world.finish().await;
}

/// The database refuses the removal itself: the savepoint of the thread is rolled back.
async fn a_refused_removal_keeps_the_file(comments: u64) {
    let storage = ScratchStorage::new().await;
    let mut world = imported(|s| plan(s, comments)).await;
    let issue = issue_three(&world).await;
    let trigger = refuse(
        &world,
        "AFTER DELETE",
        "attachments",
        format!("OLD.issue_id = '{issue}'"),
    )
    .await;
    start_again(&mut world, restrict, true).await;
    finish(&world).await;
    allow(&world, trigger).await;
    assert_eq!(
        row_states(&world).await,
        ("updated".into(), "failed".into())
    );
    nothing_was_removed(&world, &storage).await;
    assert_eq!(removed_count(&world).await, json!(0));
    world.finish().await;
}

#[tokio::test]
async fn a_savepoint_that_is_rolled_back_keeps_the_file() {
    a_refused_removal_keeps_the_file(IN_THE_BATCH).await;
}

#[tokio::test]
async fn a_thread_write_that_is_rolled_back_keeps_the_file() {
    a_refused_removal_keeps_the_file(IN_A_JOB).await;
}

/// The batch is refused after the removal, when it records the names.
#[tokio::test]
async fn a_batch_that_is_rolled_back_after_the_removal_keeps_the_file() {
    let storage = ScratchStorage::new().await;
    let mut world = imported(|s| plan(s, IN_THE_BATCH)).await;
    start_again(&mut world, restrict, true).await;
    let trigger = refuse(
        &world,
        "BEFORE UPDATE",
        "import_run_issues",
        format!(
            "NEW.run_id = '{}' AND NEW.removed_files <> '{{}}'",
            world.run
        ),
    )
    .await;
    finish(&world).await;
    allow(&world, trigger).await;
    assert_eq!(row_states(&world).await.0, "failed");
    nothing_was_removed(&world, &storage).await;
    assert_eq!(removed_count(&world).await, json!(0));
    world.finish().await;
}

/// The step that is cut off while the objects are deleted leaves none behind.
#[tokio::test]
async fn stored_objects_are_deleted_although_the_step_is_dropped() {
    const COPIES: usize = 20;
    let storage = ScratchStorage::new().await;
    let mut world = World::bare(COUNT, |mock| {
        mock.set(|s| {
            s.comment_totals.insert(3, IN_THE_BATCH);
            quiet(COUNT, s);
        })
    })
    .await;
    world.read(JiraApi::Cloud).await;
    world.start(false).await;
    finish(&world).await;
    let issue = issue_three(&world).await;
    for n in 0..COPIES {
        let key = Uuid::new_v4().to_string();
        storage::from_env()
            .unwrap()
            .put(&key, bytes::Bytes::from_static(b"copy"))
            .await
            .unwrap();
        sqlx::query(
            "INSERT INTO attachments
                 (issue_id, uploader_id, storage_key, filename, content_type, size, external_id)
             VALUES ($1, $2, $3, 'plan.png', 'image/png', 4, $4)",
        )
        .bind(issue)
        .bind(world.fx.user_id)
        .bind(&key)
        .bind(n.to_string())
        .execute(&world.pool)
        .await
        .unwrap();
    }
    start_again(
        &mut world,
        |s| {
            embeds(s, 1, "plan.png");
            restrict(s);
        },
        false,
    )
    .await;
    {
        let limits = quick();
        let mut step = Box::pin(step_with(&world, &limits));
        while storage.file_count() == COPIES {
            assert!(futures_util::poll!(step.as_mut()).is_pending());
            tokio::time::sleep(std::time::Duration::from_millis(1)).await;
        }
    }
    for _ in 0..500 {
        if storage.file_count() == 0 {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    assert_eq!(storage.file_count(), 0);
    assert_eq!(files_on(&world).await, []);
    world.finish().await;
}

#[tokio::test]
async fn an_object_that_cannot_be_deleted_does_not_keep_the_file_reachable() {
    let storage = ScratchStorage::new().await;
    let mut world = imported(|s| plan(s, IN_THE_BATCH)).await;
    let (id, key) = copy_of(&world, "301").await;
    // A directory that is not empty, where the object was, cannot be removed as a file.
    let path = object(&storage, &key);
    std::fs::remove_file(&path).unwrap();
    std::fs::create_dir(&path).unwrap();
    std::fs::write(path.join("in-the-way"), b"x").unwrap();
    start_again(&mut world, restrict, true).await;
    finish(&world).await;
    assert!(path.exists());
    assert_eq!(url_status(&world, id, "").await, StatusCode::NOT_FOUND);
    assert_eq!(removed_count(&world).await, json!(1));
    world.finish().await;
}

// ---- two lists, and copies that change meanwhile ----------------------------------------------

const COMMENTS: &str = "GET /rest/api/3/issue/{key}/comment";

/// A login of another account than the one that started the run and read the comments.
fn another_account(world: &World) -> JiraSource {
    let mut other = world.source();
    other.email = Some("other@example.test".into());
    other
}

fn spawn_as(
    world: &World,
    source: JiraSource,
) -> tokio::task::JoinHandle<Result<StepResult, AppError>> {
    let (state, user, run) = (world.state.clone(), world.fx.user_id, world.run);
    tokio::spawn(async move { run_step(&state, run, user, &source, &quick()).await })
}

async fn finish_as(world: &World, source: &JiraSource) {
    for _ in 0..400 {
        run_step(&world.state, world.run, world.fx.user_id, source, &quick())
            .await
            .unwrap();
        if world.run_status().await == "finished" {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    }
    panic!("the run never finished");
}

async fn file_states(world: &World) -> Vec<(String, String)> {
    sqlx::query_as(
        "SELECT source_file_id, state FROM import_run_files WHERE run_id = $1 ORDER BY 1",
    )
    .bind(world.run)
    .fetch_all(&world.pool)
    .await
    .unwrap()
}

/// A run whose files wait for their downloads.
async fn started(setup: impl FnOnce(&mut Settings)) -> World {
    let world = World::ready_with(COUNT, |mock| {
        mock.set(|s| {
            setup(s);
            quiet(COUNT, s);
        })
    })
    .await;
    world.start(true).await;
    until_the_downloads(&world).await;
    world
}

/// One job reads the comments while others of the same issue store files.
#[tokio::test]
async fn a_copy_that_appears_during_the_reading_is_judged_by_the_runs_list() {
    let _storage = ScratchStorage::new().await;
    let world = started(|s| {
        plan(s, IN_THE_BATCH);
        s.files.insert(
            3,
            vec![
                png(302, "notes.png"),
                png(304, "extra.png"),
                png(301, "plan.png"),
            ],
        );
    })
    .await;
    world.mock.set(restrict);
    let held = world.mock.hold(COMMENTS);
    let other = another_account(&world);
    let lane = spawn_as(&world, other.clone());
    held.arrived().await;
    for _ in 0..200 {
        run_step(&world.state, world.run, world.fx.user_id, &other, &quick())
            .await
            .unwrap();
        if jira_ids(&world).await == ["304"] {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    }
    assert_eq!(jira_ids(&world).await, ["304"]);
    held.release();
    lane.await.unwrap().unwrap();
    finish_as(&world, &other).await;
    assert_eq!(jira_ids(&world).await, ["302", "304"]);
    assert_eq!(removed_count(&world).await, json!(0));
    world.finish().await;
}

/// The run's list has two files of the name; the fresh one, only one of them.
#[tokio::test]
async fn a_file_waiting_is_left_out_when_the_runs_list_says_so() {
    let _storage = ScratchStorage::new().await;
    let mut world = imported(|s| {
        plan(s, IN_THE_BATCH);
        s.files.insert(3, vec![png(302, "notes.png")]);
        embeds(s, 2, "plan.png");
    })
    .await;
    start_again(
        &mut world,
        |s| {
            s.files.insert(
                3,
                vec![
                    png(301, "plan.png"),
                    png(302, "notes.png"),
                    png(303, "plan.png"),
                ],
            );
        },
        true,
    )
    .await;
    until_the_downloads(&world).await;
    world.mock.set(delete_the_second_and_restrict);
    finish_as(&world, &another_account(&world)).await;
    assert_eq!(jira_ids(&world).await, ["302"]);
    assert_eq!(downloads_of(&world, 301), 0);
    world.finish().await;
}

/// A first run copies `plan.png`; the second one lists another file of that name.
async fn with_a_copy_and_a_second_file_of_its_name(comments: u64) -> World {
    let mut world = imported(|s| {
        plan(s, comments);
        embeds(s, 2, "plan.png");
    })
    .await;
    start_again(
        &mut world,
        |s| {
            s.files.insert(
                3,
                vec![
                    png(301, "plan.png"),
                    png(302, "notes.png"),
                    png(303, "plan.png"),
                ],
            );
        },
        true,
    )
    .await;
    world
}

fn delete_the_second_and_restrict(s: &mut Settings) {
    restrict(s);
    s.files
        .insert(3, vec![png(301, "plan.png"), png(302, "notes.png")]);
}

#[tokio::test]
async fn a_copy_is_removed_before_a_download_when_the_runs_list_says_so() {
    let _storage = ScratchStorage::new().await;
    let world = with_a_copy_and_a_second_file_of_its_name(IN_THE_BATCH).await;
    until_the_downloads(&world).await;
    world.mock.set(delete_the_second_and_restrict);
    finish_as(&world, &another_account(&world)).await;
    assert_eq!(jira_ids(&world).await, ["302"]);
    world.finish().await;
}

#[tokio::test]
async fn a_copy_is_removed_by_the_thread_job_when_the_runs_list_says_so() {
    let _storage = ScratchStorage::new().await;
    let world = with_a_copy_and_a_second_file_of_its_name(IN_A_JOB).await;
    after_the_issues(&world).await;
    world.mock.set(delete_the_second_and_restrict);
    finish(&world).await;
    assert_eq!(jira_ids(&world).await, ["302"]);
    world.finish().await;
}

/// The issue had no copy when the thread job looked, so it asked for no list.
#[tokio::test]
async fn a_copy_that_appears_during_the_reading_of_a_thread_does_not_lose_the_public_files() {
    let _storage = ScratchStorage::new().await;
    let mut world = World::bare(COUNT, |mock| {
        mock.set(|s| {
            plan(s, IN_A_JOB);
            s.files
                .insert(3, vec![png(301, "plan.png"), png(304, "extra.png")]);
            quiet(COUNT, s);
        })
    })
    .await;
    world.read(JiraApi::Cloud).await;
    world.start(false).await;
    finish(&world).await;
    start_again(&mut world, restrict, false).await;
    after_the_issues(&world).await;
    let held = world.mock.hold(COMMENTS);
    let step = spawn_step(&world, quick());
    held.arrived().await;
    sqlx::query(
        "INSERT INTO attachments
             (issue_id, uploader_id, storage_key, filename, content_type, size, external_id)
         VALUES ($1, $2, $3, 'extra.png', 'image/png', 1, '304')",
    )
    .bind(issue_three(&world).await)
    .bind(world.fx.user_id)
    .bind(Uuid::new_v4().to_string())
    .execute(&world.pool)
    .await
    .unwrap();
    held.release();
    step.await.unwrap().unwrap();
    finish(&world).await;
    assert_eq!(jira_ids(&world).await, ["304"]);
    assert_eq!(row_states(&world).await.1, "done");
    assert_eq!(comment_one(&world).await, None);
    world.finish().await;
}

#[tokio::test]
async fn a_destination_archived_during_the_reading_fails_no_file() {
    let _storage = ScratchStorage::new().await;
    let world = started(|s| plan(s, IN_THE_BATCH)).await;
    world.mock.set(restrict);
    let held = world.mock.hold(COMMENTS);
    let lane = spawn_as(&world, another_account(&world));
    held.arrived().await;
    sqlx::query("UPDATE projects SET archived_at = now() WHERE id = $1")
        .bind(world.dest.id)
        .execute(&world.pool)
        .await
        .unwrap();
    held.release();
    let answer = lane.await.unwrap();
    assert!(
        matches!(answer, Err(AppError::CodedConflict(..))),
        "{answer:?}"
    );
    let states = file_states(&world).await;
    assert!(states.iter().all(|file| file.1 == "pending"), "{states:?}");
    world.finish().await;
}

/// A file that failed has a copy all the same, when only its linking failed.
#[tokio::test]
async fn a_failed_file_whose_copy_is_removed_is_left_out() {
    let _storage = ScratchStorage::new().await;
    let mut world = imported(|s| plan(s, IN_A_JOB)).await;
    start_again(&mut world, restrict, true).await;
    after_the_issues(&world).await;
    sqlx::query(
        "UPDATE import_run_files SET state = 'failed', reason = 'x'
         WHERE run_id = $1 AND source_file_id = '301'",
    )
    .bind(world.run)
    .execute(&world.pool)
    .await
    .unwrap();
    finish(&world).await;
    assert_eq!(
        file_states(&world).await,
        [
            ("301".into(), "left_out".into()),
            ("302".into(), "done".into())
        ]
    );
    world.finish().await;
}

// ---- one judgement by both lists ---------------------------------------------------------------

/// `plan.png` (301) in comment 1, `notes.png` (302) in the description, `extra.png` (304) nowhere.
fn three_files(s: &mut Settings, comments: u64) {
    plan(s, comments);
    s.files.insert(
        3,
        vec![
            png(301, "plan.png"),
            png(302, "notes.png"),
            png(304, "extra.png"),
        ],
    );
}

/// A first run copies three files. The second one also lists `new.png` (307), which comment 2
/// shows, and `loose.png` (308), which nothing embeds.
async fn with_new_files(comments: u64) -> World {
    let mut world = imported(|s| three_files(s, comments)).await;
    start_again(
        &mut world,
        |s| {
            let files = s.files.get_mut(&3).unwrap();
            files.push(png(307, "new.png"));
            files.push(png(308, "loose.png"));
            embeds(s, 2, "new.png");
        },
        true,
    )
    .await;
    world
}

/// An internal note with a new file is written while the run goes on.
fn add_a_note_with_a_file(s: &mut Settings, comments: u64) {
    s.files.get_mut(&3).unwrap().push(png(305, "shot.png"));
    s.comment_totals.insert(3, comments + 1);
    s.internal_notes.insert((3, comments + 1));
    embeds(s, comments + 1, "shot.png");
}

async fn only_the_new_file_of_the_note_is_left(world: &World) {
    assert_eq!(jira_ids(world).await, ["301", "302", "304", "307", "308"]);
    assert_eq!(removed_count(world).await, json!(0));
    assert_eq!(downloads_of(world, 305), 0);
}

#[tokio::test]
async fn a_file_added_to_a_note_during_the_run_takes_nothing_else_in_the_thread_job() {
    let _storage = ScratchStorage::new().await;
    let world = with_new_files(IN_A_JOB).await;
    after_the_issues(&world).await;
    world.mock.set(|s| add_a_note_with_a_file(s, IN_A_JOB));
    finish(&world).await;
    only_the_new_file_of_the_note_is_left(&world).await;
    world.finish().await;
}

#[tokio::test]
async fn a_file_added_to_a_note_during_the_run_takes_nothing_else_in_the_file_job() {
    let _storage = ScratchStorage::new().await;
    let world = with_new_files(IN_THE_BATCH).await;
    until_the_downloads(&world).await;
    world.mock.set(|s| add_a_note_with_a_file(s, IN_THE_BATCH));
    finish_as(&world, &another_account(&world)).await;
    only_the_new_file_of_the_note_is_left(&world).await;
    world.finish().await;
}

/// Jira renames `plan.png` between the reading of the issues and of the thread.
async fn a_renamed_file_is_restricted(name_in_the_note: &str) {
    let _storage = ScratchStorage::new().await;
    let mut world = imported(|s| three_files(s, IN_A_JOB)).await;
    start_again(&mut world, restrict, true).await;
    after_the_issues(&world).await;
    let name = name_in_the_note.to_string();
    world.mock.set(|s| {
        s.files.get_mut(&3).unwrap()[0] = png(301, "renamed.png");
        embeds(s, 1, &name);
    });
    finish(&world).await;
    assert_eq!(jira_ids(&world).await, ["302", "304"]);
    world.finish().await;
}

#[tokio::test]
async fn a_renamed_file_that_a_note_names_as_before_goes_alone() {
    a_renamed_file_is_restricted("plan.png").await;
}

#[tokio::test]
async fn a_renamed_file_that_a_note_names_as_now_goes_alone() {
    a_renamed_file_is_restricted("renamed.png").await;
}

/// Jira's fresh answer holds no list: the run's own still counts.
#[tokio::test]
async fn a_thread_job_without_a_fresh_list_judges_by_the_runs_list() {
    let _storage = ScratchStorage::new().await;
    let mut world = imported(|s| three_files(s, IN_A_JOB)).await;
    start_again(&mut world, restrict, true).await;
    after_the_issues(&world).await;
    world.mock.set(|s| s.omit_attachments = true);
    finish(&world).await;
    assert_eq!(jira_ids(&world).await, ["302", "304"]);
    world.finish().await;
}
