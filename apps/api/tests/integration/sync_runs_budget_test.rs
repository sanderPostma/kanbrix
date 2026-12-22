//! Import runs: what a run asks of Jira and of Kanbrix, and that every listed issue ends with
//! exactly one outcome.
//!
//! Jira is a loopback mock that counts its requests and records the largest answer. Every test
//! that can store a file holds a scratch storage directory of its own.

use super::support::{
    mock_jira::{comment_total, LabelRule, MockFile, Settings},
    ScratchStorage,
};
use super::sync_runs_comments_test::{quick, settle_with};
use super::sync_runs_files_test::{every_kind_of_file, ISSUES_OF_EVERY_KIND};
use super::sync_runs_issues_test::{app_of, World};
use super::sync_runs_step_test::run_path;
use axum::{
    body::{to_bytes, Body},
    http::{header, Method, Request, StatusCode},
};
use kanbrix_api::domain::workspaces::jira_source::JiraApi;
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use tower::ServiceExt;
use uuid::Uuid;

const PROJECT: &str = "GET /rest/api/3/project/{key}";
const COUNT: &str = "POST /rest/api/3/search/approximate-count";
const FIELDS: &str = "GET /rest/api/3/field";
const SEARCH: &str = "POST /rest/api/3/search/jql";
const BULK: &str = "POST /rest/api/3/issue/bulkfetch";
const COMMENTS: &str = "GET /rest/api/3/issue/{key}/comment";
const PLACE: &str = "GET /rest/api/3/issue/{key}";
const DOWNLOAD: &str = "GET /rest/api/3/attachment/content/{id}";

// ---- the budget ------------------------------------------------------------------------

/// How many files the mock gives issue `n` by its own rule: two for a multiple of 6, one when the
/// remainder is 1.
fn files_by_rule(n: u64) -> usize {
    match n % 6 {
        0 => 2,
        1 => 1,
        _ => 0,
    }
}

#[tokio::test]
async fn request_counts_match_the_budget() {
    const ISSUES: u64 = 500;
    const PAGE: u64 = 200;
    let _storage = ScratchStorage::new().await;
    let world = World::ready_with(ISSUES, |mock| mock.set(|s| s.cloud_page_cap = PAGE)).await;
    world.start(true).await;
    let result = settle_with(&world, &quick()).await;
    assert_eq!(result.status, "finished");
    assert_eq!(world.states().await.get("created"), Some(&(ISSUES as i64)));

    let count = |route: &str| world.mock.route_count(route);
    // The project and an estimate of its size, once; and where the site keeps its sprints.
    assert_eq!(count(PROJECT), 1);
    assert_eq!(count(COUNT), 1);
    assert_eq!(count(FIELDS), 1);
    // The ids of the issues, as many pages as Jira gives them in.
    assert_eq!(count(SEARCH) as u64, ISSUES.div_ceil(PAGE));
    // The scan reads the issues 100 at a time, and so does the import (it takes the comments of
    // the issues that have fewer than 20 with them).
    assert_eq!(count(BULK) as u64, 2 * ISSUES.div_ceil(100));
    // A thread of 20 comments or more is read on its own, 100 comments a page: the issues whose
    // remainder of 100 is 20 or 21, and the one with 1,200 comments (12 pages).
    let long_threads = (1..=ISSUES).filter(|n| matches!(n % 100, 20 | 21)).count();
    let pages: u64 = (1..=ISSUES)
        .filter(|n| matches!(n % 100, 20 | 21) || comment_total(*n) > 100)
        .map(|n| comment_total(n).div_ceil(100))
        .sum();
    assert_eq!(long_threads, 10);
    assert_eq!(pages, 22);
    assert_eq!(count(COMMENTS) as u64, pages);
    // One request for each file, and none to find out what the issues have. Before a file is
    // copied, and before a thread is written, Jira is asked which project the issue is in.
    let files: usize = (1..=ISSUES).map(files_by_rule).sum();
    assert_eq!(count(DOWNLOAD), files);
    let threads = (1..=ISSUES).filter(|n| comment_total(*n) >= 20).count();
    assert_eq!(count(PLACE), files + threads);
    let total =
        3 + ISSUES.div_ceil(PAGE) + 2 * ISSUES.div_ceil(100) + pages + (2 * files + threads) as u64;
    assert_eq!(
        world.mock.total_requests(),
        total,
        "no other request: {:?}",
        world.mock.routes().into_iter().fold(
            BTreeMap::new(),
            |mut counts: BTreeMap<String, u64>, route| {
                *counts.entry(route).or_default() += 1;
                counts
            }
        )
    );
    world.finish().await;
}

// ---- the size of the largest request and response ------------------------------------------------

/// What one call of a route sent and got, in bytes.
struct Call {
    status: StatusCode,
    request: usize,
    response: Vec<u8>,
}

async fn call(world: &World, method: Method, path: &str, body: Value) -> Call {
    let body = if body.is_null() {
        String::new()
    } else {
        body.to_string()
    };
    let response = app_of(world)
        .oneshot(
            Request::builder()
                .method(method)
                .uri(path)
                .header(header::AUTHORIZATION, format!("Bearer {}", world.fx.token))
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(body.clone()))
                .unwrap(),
        )
        .await
        .unwrap();
    let status = response.status();
    Call {
        status,
        request: body.len(),
        response: to_bytes(response.into_body(), 64 * 1024 * 1024)
            .await
            .unwrap()
            .to_vec(),
    }
}

/// The largest request and the largest response seen for each route a page uses.
type Largest = BTreeMap<String, (usize, usize)>;

fn note(largest: &mut Largest, label: &str, call: &Call, expected: StatusCode) {
    assert_eq!(
        call.status,
        expected,
        "{label}: {}",
        String::from_utf8_lossy(&call.response)
    );
    let entry = largest.entry(label.to_string()).or_default();
    entry.0 = entry.0.max(call.request);
    entry.1 = entry.1.max(call.response.len());
}

/// Every route a page uses for one run of this many issues, with the largest request and
/// response of each, and the same for what the run sends to Jira and gets back. The report is
/// read in pages of 1,000 rows (and for the rows a page held, the largest page).
async fn sizes_of_a_run(issues: u64) -> (Largest, (usize, usize), usize) {
    let mut world = World::bare(issues, |mock| {
        mock.set(|s| {
            // Jira gives 500 ids in a page, however large the project is.
            s.cloud_page_cap = 500;
            // A thread, a restricted comment and an empty one are in every size of project.
            s.comment_totals.insert(20, 25);
            s.empty_comments.insert((6, 1));
        })
    })
    .await;
    let mut largest = Largest::new();
    world.read(JiraApi::Cloud).await;
    let (ws, run) = (world.fx.workspace_id, world.run);
    let runs = format!("/api/v1/workspaces/{ws}/sync/runs");

    note(
        &mut largest,
        "GET run",
        &call(&world, Method::GET, &run_path(&world.fx, run), Value::Null).await,
        StatusCode::OK,
    );
    note(
        &mut largest,
        "GET runs",
        &call(
            &world,
            Method::GET,
            &format!("{runs}?open=true"),
            Value::Null,
        )
        .await,
        StatusCode::OK,
    );
    note(
        &mut largest,
        "GET people",
        &call(
            &world,
            Method::GET,
            &format!("{}/people?limit=1000", run_path(&world.fx, run)),
            Value::Null,
        )
        .await,
        StatusCode::OK,
    );
    let request = world.dest.request();
    let mapping = json!({
        "workflow_revision": request.status_mapping.workflow_revision,
        "status_ids": request.status_mapping.status_ids,
    });
    note(
        &mut largest,
        "POST start",
        &call(
            &world,
            Method::POST,
            &format!("{}/start", run_path(&world.fx, run)),
            json!({
                "target_project_id": world.dest.id,
                "status_mapping": mapping,
                "import_attachments": false,
                "import_sprints": false,
            }),
        )
        .await,
        StatusCode::OK,
    );
    note(
        &mut largest,
        "PATCH mapping",
        &call(
            &world,
            Method::PATCH,
            &format!("{}/mapping", run_path(&world.fx, run)),
            json!({"status_ids": request.status_mapping.status_ids}),
        )
        .await,
        StatusCode::OK,
    );
    // The step is answered with a few numbers whatever the size; its largest answer is noted
    // while the issues are imported.
    let mut steps = (0usize, 0usize);
    for _ in 0..4000 {
        let step = kanbrix_api::domain::workspaces::import_runs::run_step(
            &world.state,
            world.run,
            world.fx.user_id,
            &world.source(),
            &quick(),
        )
        .await
        .unwrap();
        steps.1 = steps.1.max(serde_json::to_string(&step).unwrap().len());
        note(
            &mut largest,
            "GET run (importing)",
            &call(&world, Method::GET, &run_path(&world.fx, run), Value::Null).await,
            StatusCode::OK,
        );
        if step.units == 0 && step.wait_seconds == 0 {
            break;
        }
        if step.wait_seconds > 0 {
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
    }
    assert_eq!(world.run_status().await, "finished");
    largest.insert("POST step".into(), steps);

    let mut most_rows = 0usize;
    for section in [
        "outcomes",
        "number_collisions",
        "content_failures",
        "restricted_comments",
        "removed_comments",
        "empty_comments",
        "restricted_files",
        "removed_files",
    ] {
        let mut after: Option<String> = None;
        loop {
            let query = match &after {
                None => format!("section={section}&limit=1000"),
                Some(cursor) => format!("section={section}&limit=1000&after={cursor}"),
            };
            let page = call(
                &world,
                Method::GET,
                &format!("{}/report?{query}", run_path(&world.fx, run)),
                Value::Null,
            )
            .await;
            note(
                &mut largest,
                &format!("GET report {section}"),
                &page,
                StatusCode::OK,
            );
            let parsed: Value = serde_json::from_slice(&page.response).unwrap();
            most_rows = most_rows.max(parsed["rows"].as_array().unwrap().len());
            match parsed["next"].as_str() {
                Some(next) => after = Some(next.to_string()),
                None => break,
            }
        }
    }
    // What the run sent to Jira, and what Jira sent back.
    let sent = world
        .mock
        .requests()
        .iter()
        .map(|seen| seen.body.len())
        .max()
        .unwrap_or(0);
    let got = world.mock.largest_response();
    world.finish().await;
    (largest, (sent, got), most_rows)
}

#[tokio::test]
async fn largest_request_and_response_do_not_grow_with_project_size() {
    let (small, small_jira, small_rows) = sizes_of_a_run(500).await;
    let (large, large_jira, large_rows) = sizes_of_a_run(5000).await;
    assert_eq!(small_rows, 500);
    assert_eq!(
        large_rows, 1000,
        "pages are as large as the limit, and no larger"
    );

    // Numbers in an answer may have more digits (the key of an issue is repeated in every row of
    // a batch of a hundred); nothing else grows.
    let allowed = |size: usize| size + size / 20 + 48;
    for (label, (request, response)) in &small {
        let (big_request, big_response) = large[label];
        if label.starts_with("GET report") {
            // A page holds at most 1,000 rows, and a row is as long as in the small project
            // (looked at below); the number of rows of a section is the project's.
            assert!(
                big_response <= 128_000,
                "{label}: a page of at most 1,000 rows is {big_response} bytes"
            );
            continue;
        }
        assert!(
            big_request <= allowed(*request),
            "{label}: request {request} -> {big_request}"
        );
        assert!(
            big_response <= allowed(*response),
            "{label}: response {response} -> {big_response}"
        );
    }
    // The report pages: a row costs what it cost, and a page has at most 1,000 of them.
    let (_, outcomes_small) = small["GET report outcomes"];
    let (_, outcomes_large) = large["GET report outcomes"];
    let row_small = outcomes_small / small_rows;
    assert!(
        outcomes_large <= 1000 * (row_small + 8),
        "a page of 1,000 outcomes is {outcomes_large} bytes, a row of the small run {row_small}"
    );
    // The same holds for what goes to Jira and what comes back: the pages and the batches are the
    // same size.
    assert!(
        large_jira.0 <= allowed(small_jira.0),
        "to Jira: {small_jira:?} -> {large_jira:?}"
    );
    assert!(
        large_jira.1 <= allowed(small_jira.1),
        "from Jira: {small_jira:?} -> {large_jira:?}"
    );
    println!("largest by route, 500 issues: {small:?}, Jira {small_jira:?}");
    println!("largest by route, 5,000 issues: {large:?}, Jira {large_jira:?}");
}

// ---- every issue has one outcome -------------------------------------------------------------

/// 60 issues with everything in them: one that cannot be read, deleted, moved and refused ones, a
/// long thread, one over the cap, one whose thread cannot be read, restricted comments, empty
/// ones, and files that are copied, left out, missing, too large and shared by name.
fn everything(s: &mut Settings) {
    every_kind_of_file(s);
    for n in 1..=60u64 {
        s.files.entry(n).or_default();
    }
    s.fail_ids.insert(44);
    s.deleted.extend([8, 28]);
    s.moved.extend([9, 29]);
    let rule: LabelRule = Arc::new(|n| {
        if n == 10 {
            vec!["fine".into(), "x".repeat(65)]
        } else {
            vec![]
        }
    });
    s.labels = Some(rule);
    s.comment_totals.insert(22, 120);
    // Restricted comments in a thread that is read on its own (the even comments of issue 26).
    s.comment_totals.insert(26, 25);
    s.comment_totals.insert(50, 25);
    s.comment_failures.insert(50);
    s.empty_comments.insert((6, 1));
}

/// How many comments Jira says issue `n` has.
fn comments_of(n: u64) -> u64 {
    match n {
        1 | 13 => 3,
        26 => 25,
        4 | 39 => 4,
        22 => 120,
        50 => 25,
        other => comment_total(other),
    }
}

#[tokio::test]
async fn every_listed_issue_has_exactly_one_outcome() {
    const ISSUES: u64 = 60;
    let _storage = ScratchStorage::new().await;
    let world = World::ready_with(ISSUES, |mock| mock.set(everything)).await;
    let listed: i64 =
        sqlx::query_scalar("SELECT count(*) FROM import_run_issues WHERE run_id = $1")
            .bind(world.run)
            .fetch_one(&world.pool)
            .await
            .unwrap();
    assert_eq!(listed, ISSUES as i64, "Jira listed every issue");
    world.start(true).await;
    // A thread over the cap of the reader is one whose reading is refused for its length.
    let mut capped = quick();
    capped.thread_read.max_comments = 60;
    assert_eq!(settle_with(&world, &capped).await.status, "finished");

    // The outcomes add up to the listed issues, one row each, in the order of the listing.
    let report = |section: &'static str| {
        let world = &world;
        async move {
            let mut rows = Vec::new();
            let mut after: Option<String> = None;
            loop {
                let query = match &after {
                    None => format!("section={section}&limit=25"),
                    Some(cursor) => format!("section={section}&limit=25&after={cursor}"),
                };
                let page = call(
                    world,
                    Method::GET,
                    &format!("{}/report?{query}", run_path(&world.fx, world.run)),
                    Value::Null,
                )
                .await;
                assert_eq!(page.status, StatusCode::OK);
                let parsed: Value = serde_json::from_slice(&page.response).unwrap();
                rows.extend(parsed["rows"].as_array().unwrap().iter().cloned());
                match parsed["next"].as_str() {
                    Some(next) => after = Some(next.to_string()),
                    None => return rows,
                }
            }
        }
    };
    let outcomes = report("outcomes").await;
    let numbers: Vec<i64> = outcomes
        .iter()
        .map(|row| row["row"].as_i64().unwrap())
        .collect();
    assert_eq!(numbers, (1..=ISSUES as i64).collect::<Vec<_>>());
    let mut results: BTreeMap<&str, Vec<String>> = BTreeMap::new();
    for row in &outcomes {
        let result = row["result"].as_str().unwrap();
        assert_ne!(result, "not_imported", "{row}");
        results.entry(result).or_default().push(
            row["external_id"]
                .as_str()
                .unwrap_or("(no key)")
                .to_string(),
        );
        if matches!(result, "skipped" | "failed") {
            assert!(
                row["reason"]
                    .as_str()
                    .is_some_and(|reason| !reason.is_empty()),
                "{row}"
            );
        }
    }
    // The one that cannot be read has no key, the deleted ones neither; the moved ones have
    // another key now.
    let mut failed = results["failed"].clone();
    failed.sort();
    assert_eq!(failed, ["(no key)", "KEY-10"]);
    assert_eq!(results["skipped"].len(), 4, "{:?}", results["skipped"]);
    let created: BTreeSet<&String> = results["created"].iter().collect();
    assert_eq!(created.len() as u64, ISSUES - 6);
    for n in [8, 28, 9, 29, 10, 44] {
        assert!(!created.contains(&format!("KEY-{n}")), "{n}");
    }
    for n in ISSUES_OF_EVERY_KIND {
        assert!(created.contains(&format!("KEY-{n}")), "{n}");
    }

    // No claim is left, and every row says what became of its issue.
    let claims: i64 = sqlx::query_scalar(
        "SELECT (SELECT count(*) FROM import_run_issues WHERE run_id = $1 AND claim IS NOT NULL)
              + (SELECT count(*) FROM import_run_files WHERE run_id = $1 AND claim IS NOT NULL)",
    )
    .bind(world.run)
    .fetch_one(&world.pool)
    .await
    .unwrap();
    assert_eq!(claims, 0);
    let open: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM import_run_issues
         WHERE run_id = $1 AND (state NOT IN ('created', 'updated', 'skipped', 'failed')
                                OR comments_state = 'pending')",
    )
    .bind(world.run)
    .fetch_one(&world.pool)
    .await
    .unwrap();
    assert_eq!(open, 0);

    // Every file of an issue that was imported has an outcome.
    let files: Vec<(String, String, Option<String>)> = sqlx::query_as(
        "SELECT i.external_id, f.state, f.reason
         FROM import_run_files f JOIN import_run_issues i ON i.run_id = f.run_id AND i.seq = f.seq
         WHERE f.run_id = $1",
    )
    .bind(world.run)
    .fetch_all(&world.pool)
    .await
    .unwrap();
    assert!(files.len() > 10);
    let states: BTreeSet<&str> = files.iter().map(|file| file.1.as_str()).collect();
    assert_eq!(states, BTreeSet::from(["done", "failed", "left_out"]));
    for (key, state, reason) in &files {
        if state != "done" {
            assert!(
                reason.as_deref().is_some_and(|reason| !reason.is_empty()),
                "{key}: {state}"
            );
        }
    }
    let by_issue: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM import_run_files f
         JOIN import_run_issues i ON i.run_id = f.run_id AND i.seq = f.seq
         WHERE f.run_id = $1 AND i.state NOT IN ('created', 'updated')",
    )
    .bind(world.run)
    .fetch_one(&world.pool)
    .await
    .unwrap();
    assert_eq!(by_issue, 0, "only imported issues have files");

    // The threads: what was copied, left out and found empty adds up to what Jira says, for
    // every thread that was read; a thread that was not read left nothing.
    let threads: Vec<(String, String, Uuid, i32, i32)> = sqlx::query_as(
        "SELECT external_id, comments_state, issue_id, restricted_comments, empty_comments
         FROM import_run_issues
         WHERE run_id = $1 AND state IN ('created', 'updated')",
    )
    .bind(world.run)
    .fetch_all(&world.pool)
    .await
    .unwrap();
    let mut failed_threads = BTreeSet::new();
    for (key, state, issue, restricted, empty) in &threads {
        let n: u64 = key.trim_start_matches("KEY-").parse().unwrap();
        let stored: i64 = sqlx::query_scalar("SELECT count(*) FROM comments WHERE issue_id = $1")
            .bind(issue)
            .fetch_one(&world.pool)
            .await
            .unwrap();
        match state.as_str() {
            "done" => assert_eq!(
                stored + i64::from(*restricted) + i64::from(*empty),
                comments_of(n) as i64,
                "the comments of {key}"
            ),
            "failed" => {
                assert_eq!(stored, 0, "a thread is whole or not at all: {key}");
                failed_threads.insert(key.clone());
            }
            other => panic!("{key}: its thread is {other}"),
        }
    }
    assert_eq!(
        failed_threads,
        BTreeSet::from(["KEY-22".to_string(), "KEY-50".to_string()])
    );
    let restricted_total: i64 = threads.iter().map(|t| i64::from(t.3)).sum();
    assert!(restricted_total > 0);
    assert!(threads.iter().any(|t| t.4 > 0), "an empty comment");

    // Every failure is in the report, and the report has nothing else.
    let failures = report("content_failures").await;
    let in_report: BTreeSet<(String, String)> = failures
        .iter()
        .map(|row| {
            (
                row["issue_key"].as_str().unwrap().to_string(),
                row["error"].as_str().unwrap().to_string(),
            )
        })
        .collect();
    assert_eq!(in_report.len(), failures.len(), "no row twice");
    let failed_files: Vec<&(String, String, Option<String>)> =
        files.iter().filter(|file| file.1 == "failed").collect();
    assert_eq!(failures.len(), failed_threads.len() + failed_files.len());
    for key in &failed_threads {
        assert!(
            in_report.iter().any(|(issue, _)| issue == key),
            "{key} has no row"
        );
    }
    for (key, _, reason) in failed_files {
        assert!(
            in_report
                .iter()
                .any(|(issue, error)| issue == key && error.ends_with(reason.as_deref().unwrap())),
            "{key}: {reason:?}"
        );
    }
    let restricted_rows: i64 = report("restricted_comments")
        .await
        .iter()
        .map(|row| row["count"].as_i64().unwrap())
        .sum();
    assert_eq!(restricted_rows, restricted_total);
    let left_out = files.iter().filter(|file| file.1 == "left_out").count();
    let left_out_rows: usize = report("restricted_files")
        .await
        .iter()
        .map(|row| row["files"].as_array().unwrap().len())
        .sum();
    assert_eq!(left_out_rows, left_out);
    world.finish().await;
}

// ---- the whole size ---------------------------------------------------------------------------------------------

/// The highest memory the test process has used so far, in KiB.
fn peak_memory_kib() -> u64 {
    std::fs::read_to_string("/proc/self/status")
        .ok()
        .and_then(|status| {
            status
                .lines()
                .find(|line| line.starts_with("VmHWM:"))
                .and_then(|line| line.split_whitespace().nth(1))
                .and_then(|kib| kib.parse().ok())
        })
        .unwrap_or(0)
}

/// When each phase of the import was seen to be over, from the start of the import.
#[derive(Default, Debug)]
struct Clock {
    issues: Option<std::time::Duration>,
    sprints: Option<std::time::Duration>,
    threads: Option<std::time::Duration>,
    files: Option<std::time::Duration>,
    finished: Option<std::time::Duration>,
}

/// Looks at the run once a second and notes when each phase is over. The phases overlap in the
/// run; this is when a phase had no work left, not how long it worked.
async fn watch(world: &World, since: std::time::Instant) -> Clock {
    let mut clock = Clock::default();
    loop {
        let (issues, sprints, threads, files, status): (i64, String, i64, i64, String) =
            sqlx::query_as(
                "SELECT (SELECT count(*) FROM import_run_issues WHERE run_id = $1 AND state = 'pending'),
                        r.sprints_state,
                        (SELECT count(*) FROM import_run_issues WHERE run_id = $1 AND comments_state = 'pending'),
                        (SELECT count(*) FROM import_run_files WHERE run_id = $1 AND state = 'pending'),
                        r.status
                 FROM import_runs r WHERE r.id = $1",
            )
            .bind(world.run)
            .fetch_one(&world.pool)
            .await
            .unwrap();
        let now = since.elapsed();
        if issues == 0 {
            clock.issues.get_or_insert(now);
        }
        if issues == 0 && sprints != "pending" {
            clock.sprints.get_or_insert(now);
        }
        // Threads and files are put down by the import of their issue: before the last issue is
        // in, a count of none says nothing.
        if issues == 0 && threads == 0 {
            clock.threads.get_or_insert(now);
        }
        if issues == 0 && files == 0 {
            clock.files.get_or_insert(now);
        }
        if status == "finished" {
            clock.finished = Some(now);
            return clock;
        }
        tokio::time::sleep(std::time::Duration::from_secs(1)).await;
    }
}

/// 80,000 issues the whole way: list, scan, start, the issues with their comments, 300 sprints,
/// a long thread for 1 issue in 100 (and a very long one for 1 in 1,000), a small file for 1 issue
/// in 20, and the report. Four lanes. Run by hand, in a debug build:
/// `cargo test --test integration import_80000_issues -- --ignored --nocapture`.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "takes many minutes: run by hand before a release"]
async fn import_80000_issues() {
    use std::time::{Duration, Instant};
    const COUNT: u64 = 80_000;
    let _storage = ScratchStorage::new().await;
    let begun = Instant::now();
    let mut world = World::bare(COUNT, |mock| {
        mock.set(|s| {
            s.sprint_field = Some(super::support::mock_jira::SPRINT_FIELD.into());
            for n in 1..=COUNT {
                // Of the two kinds of long thread of the mock, one in a hundred is left.
                if n % 100 == 21 {
                    s.comment_totals.insert(n, 5);
                }
                // A small file for one issue in 20, and none for the others.
                s.files.insert(
                    n,
                    if n % 20 == 0 {
                        vec![MockFile::new(n * 10, "note.txt")]
                    } else {
                        Vec::new()
                    },
                );
            }
        })
    })
    .await;
    world.read(JiraApi::Cloud).await;
    let scanned = begun.elapsed();
    let requests_to_scan = world.mock.total_requests();

    let started = Instant::now();
    world.start(true).await;
    let planned = started.elapsed();

    let imported = Instant::now();
    let source = Arc::new(world.source());
    let lanes: Vec<_> = (0..4)
        .map(|_| {
            let (state, source, user, run) = (
                world.state.clone(),
                source.clone(),
                world.fx.user_id,
                world.run,
            );
            tokio::spawn(async move {
                loop {
                    let result = kanbrix_api::domain::workspaces::import_runs::run_step(
                        &state,
                        run,
                        user,
                        &source,
                        &super::sync_runs_step_test::limits(),
                    )
                    .await
                    .unwrap();
                    if result.status == "finished" {
                        return;
                    }
                    if result.wait_seconds > 0 {
                        tokio::time::sleep(Duration::from_millis(50)).await;
                    }
                }
            })
        })
        .collect();
    let clock = watch(&world, imported).await;
    for lane in lanes {
        lane.await.unwrap();
    }
    let import_time = imported.elapsed();

    // The report, page by page.
    let reported = Instant::now();
    let mut rows_by_section = BTreeMap::new();
    for section in [
        "outcomes",
        "number_collisions",
        "content_failures",
        "restricted_comments",
        "removed_comments",
        "empty_comments",
        "restricted_files",
        "removed_files",
    ] {
        let mut rows = 0usize;
        let mut after: Option<String> = None;
        loop {
            let query = match &after {
                None => format!("section={section}&limit=1000"),
                Some(cursor) => format!("section={section}&limit=1000&after={cursor}"),
            };
            let page = call(
                &world,
                Method::GET,
                &format!("{}/report?{query}", run_path(&world.fx, world.run)),
                Value::Null,
            )
            .await;
            assert_eq!(page.status, StatusCode::OK);
            let parsed: Value = serde_json::from_slice(&page.response).unwrap();
            rows += parsed["rows"].as_array().unwrap().len();
            match parsed["next"].as_str() {
                Some(next) => after = Some(next.to_string()),
                None => break,
            }
        }
        rows_by_section.insert(section, rows);
    }
    let report_time = reported.elapsed();

    let states = world.states().await;
    let mut routes: BTreeMap<String, u64> = BTreeMap::new();
    for route in world.mock.routes() {
        *routes.entry(route).or_default() += 1;
    }
    println!(
        "80,000 issues, debug build, four lanes:\n  list and scan {scanned:?} ({requests_to_scan} requests)\n  \
         start {planned:?}\n  import {import_time:?}; no work left for: issues {:?}, sprints {:?}, \
         threads {:?}, files {:?}, run finished {:?}\n  report {report_time:?}, rows {rows_by_section:?}\n  \
         requests in all {}: {routes:#?}\n  states {states:?}\n  peak memory of the test process (the \
         server, the mock and the test) {} MiB",
        clock.issues,
        clock.sprints,
        clock.threads,
        clock.files,
        clock.finished,
        world.mock.total_requests(),
        peak_memory_kib() / 1024
    );

    assert_eq!(states.get("created"), Some(&(COUNT as i64)));
    assert_eq!(world.issue_count().await, COUNT as i64);
    assert_eq!(rows_by_section["outcomes"], COUNT as usize);
    let (threads_open, threads_failed, files_done, files_other, sprints, imported_sprints): (
        i64,
        i64,
        i64,
        i64,
        String,
        i32,
    ) = sqlx::query_as(
        "SELECT (SELECT count(*) FROM import_run_issues WHERE run_id = $1 AND comments_state = 'pending'),
                (SELECT count(*) FROM import_run_issues WHERE run_id = $1 AND comments_state = 'failed'),
                (SELECT count(*) FROM import_run_files WHERE run_id = $1 AND state = 'done'),
                (SELECT count(*) FROM import_run_files WHERE run_id = $1 AND state <> 'done'),
                r.sprints_state, r.sprints_imported
         FROM import_runs r WHERE r.id = $1",
    )
    .bind(world.run)
    .fetch_one(&world.pool)
    .await
    .unwrap();
    assert_eq!((threads_open, threads_failed), (0, 0));
    assert_eq!((files_done, files_other), (COUNT as i64 / 20, 0));
    assert_eq!((sprints.as_str(), imported_sprints), ("done", 300));
    world.finish().await;
}
