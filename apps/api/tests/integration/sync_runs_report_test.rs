//! Import runs: the report of a run, in pages.
//!
//! Jira is a loopback mock. Where the order of two things matters, the test holds a request in
//! the mock (`MockJira::hold_when`) and waits until it has arrived, instead of sleeping. Every
//! test that can store a file holds a scratch storage directory of its own.

use super::support::{
    cleanup, fixture, json_request,
    mock_jira::{issue_id, Settings, EMAIL, TOKEN},
    test_pool, test_router, Fixture, ScratchStorage,
};
use super::sync_runs_files_test::{
    analyzed, every_kind_of_file, nodes, quiet, ISSUES_OF_EVERY_KIND,
};
use super::sync_runs_issues_test::{add_existing, app_of, World, BULK};
use super::sync_runs_step_test::{add_run, get_run, limits, run_path, runs_path, seed_listed};
use axum::http::{Method, StatusCode};
use kanbrix_api::domain::workspaces::import_runs::run_step;
use kanbrix_api::domain::workspaces::jira_attachments::{
    copy_attachments_from_jira, AttachmentTarget, CommentFiles, RequestedFile,
};
use kanbrix_api::domain::workspaces::jira_content::{copy_comments, JiraAuth, ReadLimits};
use kanbrix_api::domain::workspaces::jira_source::JiraApi;
use kanbrix_api::domain::workspaces::sync::preview_jira_with_client;
use serde_json::{json, Value};
use sqlx::PgPool;
use std::collections::{BTreeMap, BTreeSet};
use std::time::Duration;
use tokio::task::JoinSet;
use uuid::Uuid;

// ---- helpers ---------------------------------------------------------------

/// Percent-encodes a cursor for a query string.
fn encode(text: &str) -> String {
    text.bytes()
        .map(|byte| {
            if byte.is_ascii_alphanumeric() || b"-_.~:".contains(&byte) {
                (byte as char).to_string()
            } else {
                format!("%{byte:02X}")
            }
        })
        .collect()
}

fn report_path(fx: &Fixture, run: Uuid, query: &str) -> String {
    format!("{}/report?{query}", run_path(fx, run))
}

async fn get_report(world: &World, query: &str) -> Value {
    json_request(
        &app_of(world),
        &world.fx.token,
        Method::GET,
        &report_path(&world.fx, world.run, query),
        json!({}),
        StatusCode::OK,
    )
    .await
}

/// Every row of a section, page by page; and the number of pages it took.
async fn read_section(world: &World, section: &str, limit: i64) -> (Vec<Value>, usize) {
    let app = app_of(world);
    let (mut rows, mut pages, mut after) = (Vec::new(), 0, None::<String>);
    loop {
        let query = match &after {
            None => format!("section={section}&limit={limit}"),
            Some(cursor) => format!("section={section}&limit={limit}&after={}", encode(cursor)),
        };
        let page = json_request(
            &app,
            &world.fx.token,
            Method::GET,
            &report_path(&world.fx, world.run, &query),
            json!({}),
            StatusCode::OK,
        )
        .await;
        pages += 1;
        let got = page["rows"].as_array().unwrap();
        assert!(
            got.len() as i64 <= limit,
            "a page of {limit} held {}",
            got.len()
        );
        rows.extend(got.iter().cloned());
        match page["next"].as_str() {
            Some(next) => {
                assert!(!got.is_empty(), "a page without rows has a next page");
                after = Some(next.to_string());
            }
            None => return (rows, pages),
        }
        assert!(pages < 100_000, "the pages never end");
    }
}

async fn section(world: &World, name: &str) -> Vec<Value> {
    read_section(world, name, 1000).await.0
}

/// Four lanes, each of which steps until the run is finished.
fn lanes(world: &World, count: usize) -> JoinSet<()> {
    let mut set = JoinSet::new();
    for _ in 0..count {
        let (state, source, user, run) = (
            world.state.clone(),
            world.source(),
            world.fx.user_id,
            world.run,
        );
        set.spawn(async move {
            for _ in 0..4000 {
                let result = run_step(&state, run, user, &source, &limits())
                    .await
                    .unwrap();
                if result.status == "finished" {
                    return;
                }
                if result.wait_seconds > 0 {
                    tokio::time::sleep(Duration::from_millis(20)).await;
                }
            }
            panic!("the run never finished");
        });
    }
    set
}

/// The results of a pass over all the outcomes, after it was checked that every listed issue is
/// there exactly once, in the order of the listing.
async fn one_pass(world: &World, listed: i64, limit: i64) -> BTreeMap<String, i64> {
    let (rows, pages) = read_section(world, "outcomes", limit).await;
    let numbers: Vec<i64> = rows
        .iter()
        .map(|row| row["row"].as_i64().unwrap())
        .collect();
    assert_eq!(
        numbers,
        (1..=listed).collect::<Vec<_>>(),
        "every listed issue once, in order"
    );
    assert_eq!(pages as i64, (listed + limit - 1) / limit, "limit {limit}");
    let mut results = BTreeMap::new();
    for row in &rows {
        *results
            .entry(row["result"].as_str().unwrap().to_string())
            .or_insert(0) += 1;
    }
    results
}

// ---- paging ----------------------------------------------------------------

#[tokio::test]
async fn report_pages_cover_every_row_once() {
    let world = World::started(120, false).await;
    // Nothing is imported yet: every listed issue is there, and none was imported.
    let before = one_pass(&world, 120, 7).await;
    assert_eq!(before, BTreeMap::from([("not_imported".to_string(), 120)]));
    // Whatever the limit, the same rows.
    for limit in [1, 50, 120, 1000] {
        one_pass(&world, 120, limit).await;
    }
    let (rows, _) = read_section(&world, "outcomes", 1000).await;
    let first = &rows[0];
    assert_eq!(first["row"], 1);
    assert_eq!(first["external_id"], "KEY-120");
    assert!(first.get("issue_id").is_none() && first.get("reason").is_none());
    // After the last row there is nothing, and no next page.
    let past = get_report(&world, "section=outcomes&after=120").await;
    assert_eq!(past, json!({"rows": [], "next": null}));

    // While the lanes import, each pass still sees every row once. The first request for issues
    // is held, so that the run is certainly importing during the first pass.
    let held = world.mock.hold(BULK);
    let mut lanes = lanes(&world, 4);
    held.arrived().await;
    assert_eq!(world.run_status().await, "importing");
    one_pass(&world, 120, 7).await;
    held.release();
    let mut passes_while_importing = 1;
    loop {
        let importing = world.run_status().await == "importing";
        one_pass(
            &world,
            120,
            if passes_while_importing % 2 == 0 {
                7
            } else {
                31
            },
        )
        .await;
        if importing && world.run_status().await == "importing" {
            passes_while_importing += 1;
        }
        if !importing {
            break;
        }
    }
    while let Some(lane) = lanes.join_next().await {
        lane.unwrap();
    }
    assert_eq!(world.run_status().await, "finished");

    // At the end every issue has what became of it, and the counts are the run's.
    let after = one_pass(&world, 120, 7).await;
    assert!(!after.contains_key("not_imported"), "{after:?}");
    let states = world.states().await;
    for (result, count) in &after {
        assert_eq!(states.get(result), Some(count), "{result}");
    }
    assert_eq!(after.values().sum::<i64>(), 120);
    world.finish().await;
}

#[tokio::test]
async fn a_cancelled_run_lists_what_was_not_imported() {
    let world = World::started(30, false).await;
    world.set_batch_size(10).await;
    // The first batch of ten is imported; the second is held while the run is cancelled.
    let second = issue_id(15);
    let held = world
        .mock
        .hold_when(BULK, move |body| body.contains(&second));
    let step = tokio::spawn({
        let (state, source, user, run) = (
            world.state.clone(),
            world.source(),
            world.fx.user_id,
            world.run,
        );
        async move { run_step(&state, run, user, &source, &limits()).await }
    });
    held.arrived().await;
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

    let results = one_pass(&world, 30, 8).await;
    assert_eq!(results.get("not_imported"), Some(&20), "{results:?}");
    assert_eq!(results.values().sum::<i64>(), 30);
    let states = world.states().await;
    assert_eq!(
        results["created"] + results.get("updated").copied().unwrap_or(0),
        10
    );
    assert_eq!(states.get("created"), Some(&10));
    let rows = section(&world, "outcomes").await;
    // The ones that were not imported are the later part of the listing, with no issue and no
    // reason; the ones that were have the issue they became.
    for row in &rows[..10] {
        assert_eq!(row["result"], "created", "{row}");
        assert!(row["issue_id"].is_string());
    }
    for row in &rows[10..] {
        assert_eq!(row["result"], "not_imported", "{row}");
        assert!(row.get("issue_id").is_none() && row.get("reason").is_none());
        assert!(row["external_id"].is_string());
    }
    world.finish().await;
}

/// The rows of a section by the key of the issue, `None` for the rows that have none.
fn by_key(rows: &[Value], field: &str) -> BTreeMap<Option<String>, Vec<Value>> {
    let mut by: BTreeMap<Option<String>, Vec<Value>> = BTreeMap::new();
    for row in rows {
        by.entry(row[field].as_str().map(str::to_string))
            .or_default()
            .push(row.clone());
    }
    by
}

#[tokio::test]
async fn an_outcome_without_a_key_carries_the_id_jira_gave_the_issue() {
    // The scan cannot read issue 14, so the row never had a key.
    let world = World::ready_with(20, |mock| {
        mock.set(|s| {
            s.fail_ids.insert(14);
        })
    })
    .await;
    world.start(false).await;
    world.settle().await;
    let rows = section(&world, "outcomes").await;
    assert_eq!(rows.len(), 20);
    let by = by_key(&rows, "external_id");
    let keyless = &by[&None];
    assert_eq!(keyless.len(), 1, "{keyless:?}");
    assert_eq!(keyless[0]["result"], "failed");
    assert_eq!(keyless[0]["source_issue_id"], issue_id(14));
    // Rows with a key do not repeat Jira's id: the key finds the issue.
    for row in rows.iter().filter(|row| row["external_id"].is_string()) {
        assert!(row.get("source_issue_id").is_none(), "{row}");
    }
    world.finish().await;
}

#[tokio::test]
async fn a_failed_thread_or_file_of_an_issue_without_a_key_carries_the_id_jira_gave_the_issue() {
    let _storage = ScratchStorage::new().await;
    let world = World::ready_with(30, |mock| {
        mock.set(|s| {
            quiet(30, s);
            s.comment_failures.insert(21);
            s.files.insert(
                6,
                vec![super::support::mock_jira::MockFile::new(601, "gone.png")
                    .typed("image/png", "image/png")],
            );
            s.file_status.insert(601, (404, None));
        })
    })
    .await;
    world.start(true).await;
    world.settle().await;
    assert_eq!(world.run_status().await, "finished");
    // Jira always sends a key. The rows are made keyless by hand, as the row of an issue that
    // the writer created from a blank key would be.
    sqlx::query(
        "UPDATE import_run_issues SET external_id = NULL
         WHERE run_id = $1 AND source_issue_id = ANY($2)",
    )
    .bind(world.run)
    .bind(vec![issue_id(21), issue_id(6)])
    .execute(&world.pool)
    .await
    .unwrap();
    let rows = section(&world, "content_failures").await;
    assert_eq!(rows.len(), 2, "{rows:?}");
    let ids: BTreeSet<String> = rows
        .iter()
        .map(|row| row["source_issue_id"].as_str().unwrap().to_string())
        .collect();
    assert_eq!(ids, BTreeSet::from([issue_id(21), issue_id(6)]));
    for row in &rows {
        assert!(row["issue_key"].is_null(), "{row}");
    }
    // With a key the row has the key and not the id.
    sqlx::query("UPDATE import_run_issues SET external_id = 'KEY-' || seq WHERE run_id = $1 AND external_id IS NULL")
        .bind(world.run)
        .execute(&world.pool)
        .await
        .unwrap();
    for row in section(&world, "content_failures").await {
        assert!(row["issue_key"].is_string());
        assert!(row.get("source_issue_id").is_none(), "{row}");
    }
    world.finish().await;
}

// ---- who may ask, and what -------------------------------------------------

#[tokio::test]
async fn the_report_answers_in_every_status_and_refuses_what_it_does_not_know() {
    let pool = test_pool().await;
    let app = test_router(pool.clone());
    let fx = fixture(&pool, "Owner").await;
    for status in [
        "uploading",
        "listing",
        "scanning",
        "ready",
        "importing",
        "finished",
        "cancelled",
    ] {
        let run = add_run(&pool, fx.workspace_id, status).await;
        seed_listed(&pool, run, 3).await;
        let page = json_request(
            &app,
            &fx.token,
            Method::GET,
            &report_path(&fx, run, "section=outcomes"),
            json!({}),
            StatusCode::OK,
        )
        .await;
        assert_eq!(page["rows"].as_array().unwrap().len(), 3, "{status}");
        for section in [
            "renumbered",
            "content_failures",
            "restricted_comments",
            "removed_comments",
            "empty_comments",
            "restricted_files",
        ] {
            let page = json_request(
                &app,
                &fx.token,
                Method::GET,
                &report_path(&fx, run, &format!("section={section}")),
                json!({}),
                StatusCode::OK,
            )
            .await;
            assert_eq!(
                page,
                json!({"rows": [], "next": null}),
                "{status} {section}"
            );
        }
    }
    let run = add_run(&pool, fx.workspace_id, "finished").await;
    seed_listed(&pool, run, 3).await;
    for query in [
        "",
        "section=",
        "section=people",
        "section=Outcomes",
        "section=outcomes&limit=0",
        "section=outcomes&limit=1001",
        "section=outcomes&limit=-5",
        "section=outcomes&after=x",
        "section=outcomes&after=-1",
        "section=removed_comments&after=1.5",
        "section=empty_comments&after=",
        "section=restricted_comments&after=abc",
        "section=restricted_files&after=-3",
        "section=renumbered&after=3",
        "section=renumbered&after=3:not-an-id",
        "section=renumbered&after=x:00000000-0000-0000-0000-000000000000",
        "section=content_failures&after=3",
        "section=content_failures&after=3:2:0:a",
        "section=content_failures&after=a:0:0:b",
    ] {
        let answer = json_request(
            &app,
            &fx.token,
            Method::GET,
            &report_path(&fx, run, query),
            json!({}),
            StatusCode::BAD_REQUEST,
        )
        .await;
        assert!(answer["error"]["message"].is_string(), "{query}: {answer}");
    }
    // The largest limit is allowed, and so is a cursor that was given.
    for query in [
        "section=outcomes&limit=1000",
        "section=outcomes&limit=1",
        "section=renumbered&after=3:00000000-0000-0000-0000-000000000000",
        "section=content_failures&after=3:1:0:a%20b%3Ac",
    ] {
        json_request(
            &app,
            &fx.token,
            Method::GET,
            &report_path(&fx, run, query),
            json!({}),
            StatusCode::OK,
        )
        .await;
    }
    // An administrator of another workspace may not look at the run, and a run of another
    // workspace is not found.
    let other = fixture(&pool, "Owner").await;
    json_request(
        &app,
        &other.token,
        Method::GET,
        &report_path(&fx, run, "section=outcomes"),
        json!({}),
        StatusCode::FORBIDDEN,
    )
    .await;
    json_request(
        &app,
        &other.token,
        Method::GET,
        &report_path(&other, run, "section=outcomes"),
        json!({}),
        StatusCode::NOT_FOUND,
    )
    .await;
    assert!(runs_path(&fx).ends_with("/sync/runs"));
    cleanup(&pool, &[fx, other]).await;
}

#[tokio::test]
async fn no_answer_of_the_report_holds_a_description_a_comment_a_token_or_an_email() {
    let _storage = ScratchStorage::new().await;
    let world = World::ready_with(40, |mock| mock.set(every_kind_of_file)).await;
    // The mock's people have addresses; the destination has an administrator with one.
    world.start(true).await;
    world.settle().await;
    assert_eq!(world.run_status().await, "finished");
    let mut text = String::new();
    for name in [
        "outcomes",
        "renumbered",
        "content_failures",
        "restricted_comments",
        "removed_comments",
        "empty_comments",
        "restricted_files",
    ] {
        text.push_str(&serde_json::to_string(&section(&world, name).await).unwrap());
    }
    let user_email: String = sqlx::query_scalar("SELECT email FROM users WHERE id = $1")
        .bind(world.fx.user_id)
        .fetch_one(&world.pool)
        .await
        .unwrap();
    for secret in [
        TOKEN,
        EMAIL,
        user_email.as_str(),
        "Comment 1 of KEY",
        "@",
        "description",
    ] {
        assert!(!text.contains(secret), "{secret} is in the report");
    }
    // The report is not empty: the run had things to say.
    assert!(text.contains("KEY-1"));
    world.finish().await;
}

// ---- the counters of the comments ---------------------------------------------------------

/// A comment of the destination that Jira does not know any more.
async fn add_ghost_comment(pool: &PgPool, fx: &Fixture, issue: Uuid) {
    sqlx::query(
        "INSERT INTO comments (issue_id, author_id, body, external_id)
         VALUES ($1, $2, 'A copy of a comment that is gone', 'ghost')",
    )
    .bind(issue)
    .bind(fx.user_id)
    .execute(pool)
    .await
    .unwrap();
}

fn counts_by_issue(rows: &[Value]) -> BTreeMap<String, i64> {
    rows.iter()
        .map(|row| {
            (
                row["issue_key"].as_str().unwrap().to_string(),
                row["count"].as_i64().unwrap(),
            )
        })
        .collect()
}

#[tokio::test]
async fn both_comment_paths_count_the_removed_and_the_empty_comments() {
    let world = World::ready_with(30, |mock| {
        mock.set(|s| {
            // Issue 3 has a long thread (read by a job), issue 7 an embedded one. Each has an empty
            // comment, and each has a copy of a comment that Jira no longer returns.
            s.comment_totals.insert(3, 25);
            s.empty_comments.insert((3, 2));
            s.empty_comments.insert((7, 1));
        })
    })
    .await;
    let source = world.source_id().await;
    for number in [3, 7] {
        let issue = add_existing(
            &world.pool,
            &world.fx,
            world.dest.id,
            500 + number,
            Some(&format!("KEY-{number}")),
            Some(&source),
            "Backlog",
        )
        .await;
        add_ghost_comment(&world.pool, &world.fx, issue).await;
    }
    world.start(false).await;
    world.settle().await;
    assert_eq!(world.run_status().await, "finished");

    let removed = counts_by_issue(&section(&world, "removed_comments").await);
    assert_eq!(
        removed,
        BTreeMap::from([("KEY-3".to_string(), 1), ("KEY-7".to_string(), 1)])
    );
    let empty = counts_by_issue(&section(&world, "empty_comments").await);
    assert_eq!(
        empty,
        BTreeMap::from([("KEY-3".to_string(), 1), ("KEY-7".to_string(), 1)])
    );
    // The restricted ones of the rule (an even comment of issues 13 and 26).
    let restricted = counts_by_issue(&section(&world, "restricted_comments").await);
    assert_eq!(restricted.get("KEY-13"), Some(&1), "{restricted:?}");
    // In order of the listing: the newest issue first.
    let keys: Vec<String> = section(&world, "removed_comments")
        .await
        .iter()
        .map(|row| row["issue_key"].as_str().unwrap().to_string())
        .collect();
    assert_eq!(keys, ["KEY-7", "KEY-3"]);
    world.finish().await;
}

#[tokio::test]
async fn the_run_counts_its_threads_and_what_was_removed_and_the_issues_with_failed_files() {
    let _storage = ScratchStorage::new().await;
    let world = World::ready_with(30, |mock| {
        mock.set(|s| {
            quiet(30, s);
            // Issues 20, 21 and 22 have a long thread, which the thread phase reads.
            s.comment_totals.insert(21, 25);
            s.comment_totals.insert(22, 25);
            // Two files of issue 6 are gone, one of issue 8; issue 7 has a good one.
            s.files.insert(
                6,
                vec![
                    super::support::mock_jira::MockFile::new(601, "a.png"),
                    super::support::mock_jira::MockFile::new(602, "b.png"),
                ],
            );
            s.files.insert(
                7,
                vec![super::support::mock_jira::MockFile::new(701, "c.png")],
            );
            s.files.insert(
                8,
                vec![super::support::mock_jira::MockFile::new(801, "d.png")],
            );
            for id in [601, 602, 801] {
                s.file_status.insert(id, (404, None));
            }
        })
    })
    .await;
    // Before the start, nothing is mapped.
    let before = super::sync_runs_comments_test::run_json(&world).await;
    assert_eq!(before["mapping"], Value::Null);
    // A copy of a comment that Jira no longer returns, on an issue of the run.
    let source = world.source_id().await;
    let existing = add_existing(
        &world.pool,
        &world.fx,
        world.dest.id,
        500,
        Some("KEY-3"),
        Some(&source),
        "Backlog",
    )
    .await;
    add_ghost_comment(&world.pool, &world.fx, existing).await;
    world.start(true).await;
    let started = super::sync_runs_comments_test::run_json(&world).await;
    let columns = world.dest.request().status_mapping.status_ids;
    assert_eq!(
        started["mapping"],
        json!(columns),
        "the status of Jira and the column it goes to"
    );
    // The issues and the sprints are in; the two threads are still to read.
    super::sync_runs_comments_test::after_the_issues(&world).await;
    let mid = super::sync_runs_comments_test::run_json(&world).await;
    assert_eq!(mid["comments"]["total_issues"], 3, "{mid}");
    assert_eq!(mid["comments"]["pending_issues"], 3, "{mid}");
    world.settle().await;
    let done = super::sync_runs_comments_test::run_json(&world).await;
    assert_eq!(done["status"], "finished");
    assert_eq!(done["comments"]["total_issues"], 3, "done or not");
    assert_eq!(done["comments"]["pending_issues"], 0);
    assert_eq!(done["comments"]["removed"], 1, "{done}");
    assert_eq!(done["files"]["failed"], 3);
    assert_eq!(
        done["files"]["failed_issues"], 2,
        "issues 6 and 8, not three files: {done}"
    );
    world.finish().await;
}

// ---- the same as the page --------------------------------------------------------------------

/// What a report says, in a form that two reports of the same project can be compared in.
#[derive(Debug, PartialEq)]
struct Sections {
    /// Row, key, result, reason and whether the row has an issue.
    outcomes: Vec<(i64, String, String, Option<String>, bool)>,
    /// From, to and reason.
    renumbered: Vec<(i64, i64, String)>,
    failures: BTreeSet<(String, String)>,
    restricted: BTreeMap<String, i64>,
    removed: BTreeMap<String, i64>,
    empty: BTreeMap<String, i64>,
    restricted_files: BTreeMap<String, Vec<String>>,
}

fn project(s: &mut Settings) {
    every_kind_of_file(s);
    quiet(40, s);
    // An empty comment in an issue that is updated, and one in a new issue.
    s.empty_comments.insert((7, 1));
    s.empty_comments.insert((8, 1));
}

/// The existing issues of the destination: two that are in the way of the numbers of new issues,
/// one that the import updates and that has a copy of a comment Jira no longer returns, and one
/// that the import cannot match because its source is not known.
async fn existing_issues(world_pool: &PgPool, fx: &Fixture, dest: Uuid, source: &str) {
    add_existing(world_pool, fx, dest, 3, None, None, "Backlog").await;
    add_existing(world_pool, fx, dest, 9, None, None, "Backlog").await;
    let updated = add_existing(
        world_pool,
        fx,
        dest,
        700,
        Some("KEY-7"),
        Some(source),
        "Backlog",
    )
    .await;
    add_ghost_comment(world_pool, fx, updated).await;
    add_existing(world_pool, fx, dest, 701, Some("KEY-12"), None, "Backlog").await;
}

async fn run_sections(world: &World) -> Sections {
    let outcomes = section(world, "outcomes")
        .await
        .into_iter()
        .map(|row| {
            (
                row["row"].as_i64().unwrap(),
                row["external_id"].as_str().unwrap().to_string(),
                row["result"].as_str().unwrap().to_string(),
                row["reason"].as_str().map(str::to_string),
                row.get("issue_id").is_some(),
            )
        })
        .collect();
    let mut renumbered: Vec<(i64, i64, String)> = section(world, "renumbered")
        .await
        .into_iter()
        .map(|row| {
            (
                row["from"].as_i64().unwrap(),
                row["to"].as_i64().unwrap(),
                row["reason"].as_str().unwrap().to_string(),
            )
        })
        .collect();
    renumbered.sort();
    let failures = section(world, "content_failures")
        .await
        .into_iter()
        .map(|row| {
            (
                row["issue_key"].as_str().unwrap().to_string(),
                row["error"].as_str().unwrap().to_string(),
            )
        })
        .collect();
    let restricted_files = section(world, "restricted_files")
        .await
        .into_iter()
        .map(|row| {
            let mut files: Vec<String> = row["files"]
                .as_array()
                .unwrap()
                .iter()
                .map(|name| name.as_str().unwrap().to_string())
                .collect();
            files.sort();
            (row["issue_key"].as_str().unwrap().to_string(), files)
        })
        .collect();
    Sections {
        outcomes,
        renumbered,
        failures,
        restricted: counts_by_issue(&section(world, "restricted_comments").await),
        removed: counts_by_issue(&section(world, "removed_comments").await),
        empty: counts_by_issue(&section(world, "empty_comments").await),
        restricted_files,
    }
}

/// What the page does today: the preview, the single import, then for each issue it created or
/// updated the comments request and one files request for each file, and its report from the
/// answers.
async fn page_sections(world: &World) -> Sections {
    let client = reqwest::Client::new();
    let auth = JiraAuth {
        email: Some(EMAIL),
        token: TOKEN,
    };
    let preview = preview_jira_with_client(&client, world.mock.base(), Some(EMAIL), TOKEN, "KEY")
        .await
        .unwrap();
    existing_issues(&world.pool, &world.fx, world.dest.id, &preview.source_id).await;
    // Newest first, as Jira lists them and as a run takes them.
    let mut issues = preview.issues.clone();
    issues.reverse();
    let mapping = world.dest.request().status_mapping;
    let answer = json_request(
        &app_of(world),
        &world.fx.token,
        Method::POST,
        &format!("/api/v1/workspaces/{}/sync/import", world.fx.workspace_id),
        json!({
            "target_project_id": world.dest.id,
            "source_id": preview.source_id,
            "project_name": "Destination",
            "project_key": "KEY",
            "status_mapping": {
                "workflow_revision": mapping.workflow_revision,
                "status_ids": mapping.status_ids,
            },
            "issues": issues,
            "keep_source_ids": true,
        }),
        StatusCode::OK,
    )
    .await;
    let outcomes = answer["outcomes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| {
            (
                row["row"].as_i64().unwrap(),
                row["external_id"].as_str().unwrap().to_string(),
                row["result"].as_str().unwrap().to_string(),
                row["reason"].as_str().map(str::to_string),
                row.get("issue_id").is_some(),
            )
        })
        .collect();
    let mut renumbered: Vec<(i64, i64, String)> = answer["renumbered"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| {
            (
                row["from"].as_i64().unwrap(),
                row["to"].as_i64().unwrap(),
                row["reason"].as_str().unwrap().to_string(),
            )
        })
        .collect();
    renumbered.sort();

    let mut sections = Sections {
        outcomes,
        renumbered,
        failures: BTreeSet::new(),
        restricted: BTreeMap::new(),
        removed: BTreeMap::new(),
        empty: BTreeMap::new(),
        restricted_files: BTreeMap::new(),
    };
    for outcome in answer["outcomes"].as_array().unwrap() {
        if !matches!(outcome["result"].as_str(), Some("created" | "updated")) {
            continue;
        }
        let key = outcome["external_id"].as_str().unwrap().to_string();
        let issue: Uuid = outcome["issue_id"].as_str().unwrap().parse().unwrap();
        let counts = copy_comments(
            &world.pool,
            world.fx.workspace_id,
            world.fx.user_id,
            issue,
            &key,
            &client,
            world.mock.base(),
            &auth,
            &ReadLimits::default(),
        )
        .await
        .unwrap();
        for (target, count) in [
            (&mut sections.restricted, counts.restricted),
            (&mut sections.removed, counts.removed),
            (&mut sections.empty, counts.empty),
        ] {
            if count > 0 {
                target.insert(key.clone(), count as i64);
            }
        }
        let comment_files = CommentFiles {
            restricted: counts.restricted_files.clone(),
            also_public: counts.restricted_files_also_public.clone(),
            restricted_unnamed: counts.restricted_unnamed,
            public: counts.public_files.clone(),
        };
        let listed = preview
            .issues
            .iter()
            .find(|item| item.external_id == key)
            .map(|item| item.attachments.clone())
            .unwrap_or_default();
        let mut left_out = Vec::new();
        for file in &listed {
            let answer = copy_attachments_from_jira(
                &world.pool,
                &AttachmentTarget {
                    workspace_id: world.fx.workspace_id,
                    issue_id: issue,
                    importer: world.fx.user_id,
                    issue_key: &key,
                },
                &[RequestedFile {
                    id: file.id.clone(),
                }],
                &comment_files,
                &client,
                world.mock.base(),
                &auth,
                100 * 1024 * 1024,
            )
            .await
            .unwrap();
            for failed in answer.failed {
                // The server names a file it does not find on the issue by its id.
                let name = if failed.filename == file.id {
                    &file.filename
                } else {
                    &failed.filename
                };
                sections
                    .failures
                    .insert((key.clone(), format!("{name}: {}", failed.reason)));
            }
            left_out.extend(answer.left_out);
        }
        if !left_out.is_empty() {
            left_out.sort();
            sections.restricted_files.insert(key.clone(), left_out);
        }
    }
    sections
}

#[tokio::test]
async fn report_matches_the_single_import_report() {
    let _storage = ScratchStorage::new().await;
    // The run.
    let run_world = World::ready_with(40, |mock| mock.set(project)).await;
    let source = run_world.source_id().await;
    existing_issues(&run_world.pool, &run_world.fx, run_world.dest.id, &source).await;
    run_world.start(true).await;
    run_world.settle().await;
    assert_eq!(run_world.run_status().await, "finished");
    let run = run_sections(&run_world).await;

    // The same project through the page's own steps.
    let page_world = World::bare(40, |mock| mock.set(project)).await;
    let page = page_sections(&page_world).await;

    // The comparison is worth something: every section has rows.
    assert!(!page.renumbered.is_empty());
    assert!(!page.failures.is_empty());
    assert!(!page.restricted.is_empty());
    assert!(!page.removed.is_empty());
    assert!(!page.empty.is_empty());
    assert!(!page.restricted_files.is_empty());
    assert!(page.outcomes.iter().any(|row| row.2 == "skipped"));
    assert!(page.outcomes.iter().any(|row| row.2 == "updated"));
    for n in ISSUES_OF_EVERY_KIND {
        assert!(
            page.outcomes.iter().any(|row| row.1 == format!("KEY-{n}")),
            "{n}"
        );
    }

    assert_eq!(run.outcomes, page.outcomes, "outcomes");
    assert_eq!(run.renumbered, page.renumbered, "renumbered");
    assert_eq!(run.failures, page.failures, "content_failures");
    assert_eq!(run.restricted, page.restricted, "restricted_comments");
    assert_eq!(run.removed, page.removed, "removed_comments");
    assert_eq!(run.empty, page.empty, "empty_comments");
    assert_eq!(
        run.restricted_files, page.restricted_files,
        "restricted_files"
    );
    run_world.finish().await;
    page_world.finish().await;
}

#[tokio::test]
async fn the_pages_of_the_renumbered_issues_are_read_from_an_index_in_the_order_of_the_cursor() {
    let pool = test_pool().await;
    let fx = fixture(&pool, "Owner").await;
    let run = add_run(&pool, fx.workspace_id, "importing").await;
    sqlx::query(
        "INSERT INTO import_run_moves (run_id, issue_id, from_number, to_number, reason)
         SELECT $1, uuid_generate_v4(), g, 100000 + g, 'moved_for_jira_id'
         FROM generate_series(1, 4000) g",
    )
    .bind(run)
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query("ANALYZE import_run_moves")
        .execute(&pool)
        .await
        .unwrap();
    let plan = analyzed(
        &pool,
        format!(
            "SELECT issue_id, from_number, to_number, reason FROM import_run_moves
             WHERE run_id = '{run}'
               AND (from_number, issue_id) > (2000, '00000000-0000-0000-0000-000000000000')
             ORDER BY from_number, issue_id LIMIT 1000"
        ),
    )
    .await;
    let all = nodes(&plan);
    assert!(
        all.iter()
            .any(|node| node["Index Name"] == "import_run_moves_cursor"),
        "{plan}"
    );
    assert!(
        all.iter().all(|node| node["Node Type"] != "Sort"),
        "the page is sorted instead of read in order: {plan}"
    );
    sqlx::query("DELETE FROM import_runs WHERE id = $1")
        .bind(run)
        .execute(&pool)
        .await
        .unwrap();
    cleanup(&pool, &[fx]).await;
}

#[tokio::test]
async fn the_run_says_when_it_ended_once_it_has_finished_or_was_cancelled() {
    let mut world = World::ready(3).await;
    let app = app_of(&world);
    let json = get_run(&app, &world.fx, world.run).await;
    assert_eq!(json["finished_at"], Value::Null, "it is open");
    world.start(false).await;
    let json = get_run(&app, &world.fx, world.run).await;
    assert_eq!(json["started_by_name"], "Endpoint Test User");
    assert_eq!(json["finished_at"], Value::Null, "it is importing");
    world.settle().await;
    let json = get_run(&app, &world.fx, world.run).await;
    assert_eq!(json["status"], "finished");
    assert!(json["finished_at"].is_string(), "{json}");

    world.read(JiraApi::Cloud).await;
    let path = format!("{}/cancel", run_path(&world.fx, world.run));
    let token = &world.fx.token;
    let json = json_request(&app, token, Method::POST, &path, json!({}), StatusCode::OK).await;
    assert_eq!(json["status"], "cancelled");
    assert!(json["finished_at"].is_string(), "{json}");
    world.finish().await;
}
