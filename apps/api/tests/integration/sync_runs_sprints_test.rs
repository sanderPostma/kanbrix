//! Import runs: the sprints of scanned issues.
//!
//! Jira is a loopback mock. Where the order of two lanes matters, the mock holds a request
//! (`MockJira::hold_when`) instead of the test sleeping.

use super::support::{
    cleanup, fixture,
    mock_jira::{issue_id, sprint_json, MockJira, SprintRule, EMAIL, SPRINT_FIELD, TOKEN},
    test_pool, test_router, Fixture,
};
use super::sync_runs_step_test::{
    count_state, drive, get_run, limits, row_count, scanning_run_of, set_batch_size, state_of,
};
use chrono::{DateTime, Utc};
use kanbrix_api::domain::workspaces::import_runs::{create_jira_run, run_step, store};
use kanbrix_api::domain::workspaces::jira_content::JiraAuth;
use kanbrix_api::domain::workspaces::jira_source::JiraApi;
use kanbrix_api::domain::workspaces::sync::preview_jira_with_client;
use serde_json::{json, Value};
use sqlx::PgPool;
use std::collections::{BTreeMap, HashSet};
use std::sync::Arc;
use uuid::Uuid;

const BULK: &str = "POST /rest/api/3/issue/bulkfetch";

// ---- helpers ---------------------------------------------------------------

/// Issue `n` is in sprint `n % 4 + 1` (1 active, 2 closed, 3 planned, 4 closed), or in no sprint
/// when `n` is a multiple of 10.
fn quarters() -> SprintRule {
    Arc::new(|n, cloud| {
        if n % 10 == 0 {
            return Some(Value::Null);
        }
        let id = n % 4 + 1;
        let state = match id {
            1 => "active",
            3 => "future",
            _ => "closed",
        };
        Some(json!([sprint_json(
            cloud,
            id,
            state,
            &format!("Sprint {id}")
        )]))
    })
}

async fn mock_with_sprints(count: u64, cloud: bool, rule: Option<SprintRule>) -> MockJira {
    let mock = MockJira::new(count).await;
    mock.set(|s| {
        s.cloud = cloud;
        s.sprint_field = Some(SPRINT_FIELD.into());
        s.sprints = rule;
    });
    mock
}

/// Creates a run the way the route does, against the mock.
async fn created_run(pool: &PgPool, fx: &Fixture, mock: &MockJira) -> Uuid {
    create_jira_run(
        pool,
        fx.workspace_id,
        fx.user_id,
        &reqwest::Client::new(),
        mock.base(),
        &JiraAuth {
            email: Some(EMAIL),
            token: TOKEN,
        },
        "KEY",
    )
    .await
    .unwrap()
    .id
}

async fn field_of(pool: &PgPool, run: Uuid) -> (Option<String>, bool) {
    sqlx::query_as("SELECT sprint_field, sprint_field_known FROM import_runs WHERE id = $1")
        .bind(run)
        .fetch_one(pool)
        .await
        .unwrap()
}

/// The run row as a scan of a run that was inserted by hand needs it.
async fn know_the_field(pool: &PgPool, run: Uuid) {
    sqlx::query(
        "UPDATE import_runs SET sprint_field = $2, sprint_field_known = true WHERE id = $1",
    )
    .bind(run)
    .bind(SPRINT_FIELD)
    .execute(pool)
    .await
    .unwrap();
}

#[derive(Debug, PartialEq)]
struct Stored {
    external_id: String,
    name: String,
    goal: Option<String>,
    status: String,
    start_date: Option<DateTime<Utc>>,
    end_date: Option<DateTime<Utc>>,
    seq: i32,
}

async fn stored_sprints(pool: &PgPool, run: Uuid) -> Vec<Stored> {
    sqlx::query_as::<
        _,
        (
            String,
            String,
            Option<String>,
            String,
            Option<DateTime<Utc>>,
            Option<DateTime<Utc>>,
            i32,
        ),
    >(
        "SELECT external_id, name, goal, status, start_date, end_date, seq
         FROM import_run_sprints WHERE run_id = $1 ORDER BY external_id COLLATE \"C\"",
    )
    .bind(run)
    .fetch_all(pool)
    .await
    .unwrap()
    .into_iter()
    .map(
        |(external_id, name, goal, status, start_date, end_date, seq)| Stored {
            external_id,
            name,
            goal,
            status,
            start_date,
            end_date,
            seq,
        },
    )
    .collect()
}

/// The sprint ids of every issue of the run, by issue number.
async fn sprint_ids_of(pool: &PgPool, run: Uuid) -> BTreeMap<u64, Option<Vec<String>>> {
    sqlx::query_as::<_, (String, Option<Vec<String>>)>(
        "SELECT source_issue_id, sprint_ids FROM import_run_issues WHERE run_id = $1",
    )
    .bind(run)
    .fetch_all(pool)
    .await
    .unwrap()
    .into_iter()
    .map(|(id, sprints)| (id.parse::<u64>().unwrap() - 100_000, sprints))
    .collect()
}

fn date(text: &str) -> Option<DateTime<Utc>> {
    Some(text.parse().unwrap())
}

/// The sprints of `quarters`, as a scan stores them.
fn quarter_sprints(first_seq: [i32; 4]) -> Vec<Stored> {
    let make = |id: u64, status: &str, end: &str, seq: i32| Stored {
        external_id: id.to_string(),
        name: format!("Sprint {id}"),
        goal: Some(format!("Goal of Sprint {id}")),
        status: status.into(),
        start_date: date("2026-01-05T09:00:00Z"),
        end_date: date(end),
        seq,
    };
    vec![
        make(1, "active", "2026-01-19T09:00:00Z", first_seq[0]),
        // A closed sprint ends when it was completed.
        make(2, "completed", "2026-01-18T16:30:00Z", first_seq[1]),
        make(3, "planned", "2026-01-19T09:00:00Z", first_seq[2]),
        make(4, "completed", "2026-01-18T16:30:00Z", first_seq[3]),
    ]
}

/// The lowest `seq` of an issue that is in each of the sprints 1 to 4, when the project has
/// `count` issues and the listing runs from the highest number down.
fn first_seqs(count: u64) -> [i32; 4] {
    let mut first = [0i32; 4];
    for (index, slot) in first.iter_mut().enumerate() {
        let id = index as u64 + 1;
        let n = (1..=count)
            .rev()
            .find(|n| n % 10 != 0 && n % 4 + 1 == id)
            .unwrap();
        *slot = (count - n) as i32 + 1;
    }
    first
}

fn bulk_bodies(mock: &MockJira) -> Vec<Value> {
    mock.requests()
        .into_iter()
        .filter(|seen| seen.route == BULK)
        .map(|seen| serde_json::from_str(&seen.body).unwrap())
        .collect()
}

fn asks_for_the_sprint_field(body: &Value) -> bool {
    body["fields"]
        .as_array()
        .unwrap()
        .iter()
        .any(|field| field == SPRINT_FIELD)
}

fn expected_ids(count: u64) -> BTreeMap<u64, Option<Vec<String>>> {
    (1..=count)
        .map(|n| {
            let ids = if n % 10 == 0 {
                Vec::new()
            } else {
                vec![(n % 4 + 1).to_string()]
            };
            (n, Some(ids))
        })
        .collect()
}

// ---- finding the sprints ----------------------------------------------------

#[tokio::test]
async fn a_cloud_run_remembers_the_sprint_field_and_the_sprints_of_its_issues() {
    let pool = test_pool().await;
    let state = state_of(&pool);
    let app = test_router(pool.clone());
    let fx = fixture(&pool, "Owner").await;
    let mock = mock_with_sprints(120, true, Some(quarters())).await;

    let run = created_run(&pool, &fx, &mock).await;
    assert_eq!(
        field_of(&pool, run).await,
        (Some(SPRINT_FIELD.to_string()), true)
    );
    // The field list of the API that knows the project, asked once.
    assert_eq!(mock.route_count("GET /rest/api/3/field"), 1);
    assert_eq!(mock.route_count("GET /rest/api/2/field"), 0);

    drive(&state, run, &mock.source(JiraApi::Cloud), "ready").await;
    let bodies = bulk_bodies(&mock);
    assert!(!bodies.is_empty());
    assert!(
        bodies.iter().all(asks_for_the_sprint_field),
        "every scan batch asks for the field"
    );
    assert_eq!(sprint_ids_of(&pool, run).await, expected_ids(120));
    assert_eq!(
        stored_sprints(&pool, run).await,
        quarter_sprints(first_seqs(120))
    );
    // One row per sprint, and `seq` is the lowest of an issue that is in it.
    let lowest: Vec<(i32, Option<i32>)> = sqlx::query_as(
        "SELECT s.seq, (SELECT min(i.seq) FROM import_run_issues i
                        WHERE i.run_id = s.run_id AND s.external_id = ANY(i.sprint_ids))
         FROM import_run_sprints s WHERE s.run_id = $1",
    )
    .bind(run)
    .fetch_all(&pool)
    .await
    .unwrap();
    assert_eq!(lowest.len(), 4);
    assert!(lowest.iter().all(|(seq, min)| Some(*seq) == *min));

    let json = get_run(&app, &fx, run).await;
    assert_eq!(
        json["sprints"],
        json!({"known": true, "active": 1, "planned": 1, "completed": 2, "unknown_issues": 0, "empty_issues": 12, "state": "none", "reason": null, "imported": 0})
    );
    cleanup(&pool, &[fx]).await;
}

#[tokio::test]
async fn a_server_run_remembers_the_sprints_too() {
    let pool = test_pool().await;
    let state = state_of(&pool);
    let fx = fixture(&pool, "Owner").await;
    let mock = mock_with_sprints(120, false, Some(quarters())).await;

    let run = created_run(&pool, &fx, &mock).await;
    assert_eq!(
        field_of(&pool, run).await,
        (Some(SPRINT_FIELD.to_string()), true)
    );
    // The project is only known to API v2 here, and so is the field list.
    assert_eq!(mock.route_count("GET /rest/api/2/field"), 1);
    assert_eq!(mock.route_count("GET /rest/api/3/field"), 0);

    drive(&state, run, &mock.source(JiraApi::Server), "ready").await;
    assert_eq!(sprint_ids_of(&pool, run).await, expected_ids(120));
    // The same sprints as on Cloud, read from Jira Server's text form.
    assert_eq!(
        stored_sprints(&pool, run).await,
        quarter_sprints(first_seqs(120))
    );
    assert!(mock
        .routes()
        .iter()
        .all(|route| !route.contains("/rest/api/3/issue")));
    cleanup(&pool, &[fx]).await;
}

#[tokio::test]
async fn an_issue_in_no_sprint_differs_from_one_whose_sprints_could_not_be_read() {
    let pool = test_pool().await;
    let state = state_of(&pool);
    let fx = fixture(&pool, "Owner").await;
    let rule: SprintRule = Arc::new(|n, cloud| match n {
        1 => Some(Value::Null),
        2 => None,
        3 => Some(json!(["not a sprint"])),
        4 => Some(json!([sprint_json(cloud, 4, "active", "Sprint 4")])),
        5 => Some(json!([])),
        _ => Some(json!([
            sprint_json(cloud, 4, "active", "Sprint 4"),
            "also not a sprint"
        ])),
    });
    let mock = mock_with_sprints(6, true, Some(rule)).await;
    let run = created_run(&pool, &fx, &mock).await;

    drive(&state, run, &mock.source(JiraApi::Cloud), "ready").await;
    let ids = sprint_ids_of(&pool, run).await;
    assert_eq!(ids[&1], Some(vec![]), "null: in no sprint");
    assert_eq!(ids[&2], None, "the field is missing from the answer");
    assert_eq!(ids[&3], None, "an entry that is no sprint");
    assert_eq!(ids[&4], Some(vec!["4".to_string()]));
    assert_eq!(ids[&5], Some(vec![]), "an empty list: in no sprint");
    assert_eq!(ids[&6], None, "half of the facts say nothing");
    // Sprint 4 is still known: the issues that were readable are in it.
    let stored = stored_sprints(&pool, run).await;
    assert_eq!(
        stored
            .iter()
            .map(|s| s.external_id.as_str())
            .collect::<Vec<_>>(),
        ["4"]
    );
    cleanup(&pool, &[fx]).await;
}

#[tokio::test]
async fn a_site_without_a_sprint_field_has_no_sprints_and_says_so() {
    let pool = test_pool().await;
    let state = state_of(&pool);
    let app = test_router(pool.clone());
    let fx = fixture(&pool, "Owner").await;
    let mock = MockJira::new(30).await;

    let run = created_run(&pool, &fx, &mock).await;
    assert_eq!(
        field_of(&pool, run).await,
        (None, true),
        "the site answered: there is no such field"
    );
    drive(&state, run, &mock.source(JiraApi::Cloud), "ready").await;

    assert!(
        bulk_bodies(&mock)
            .iter()
            .all(|body| !body.to_string().contains("customfield")),
        "no sprint field is asked for"
    );
    let ids = sprint_ids_of(&pool, run).await;
    assert_eq!(ids.len(), 30);
    assert!(
        ids.values().all(Option::is_none),
        "nothing is said about them"
    );
    assert!(stored_sprints(&pool, run).await.is_empty());
    let json = get_run(&app, &fx, run).await;
    assert_eq!(
        json["sprints"],
        json!({"known": true, "active": 0, "planned": 0, "completed": 0, "unknown_issues": 0, "empty_issues": 0, "state": "none", "reason": null, "imported": 0})
    );
    cleanup(&pool, &[fx]).await;
}

#[tokio::test]
async fn a_failed_field_lookup_never_fails_the_creation_and_says_it_does_not_know() {
    let pool = test_pool().await;
    let state = state_of(&pool);
    let app = test_router(pool.clone());
    let fx = fixture(&pool, "Owner").await;
    // The site has sprints, but cannot tell which field holds them.
    let mock = mock_with_sprints(30, true, None).await;
    for status in [401u16, 403, 404, 500, 503] {
        mock.set(|s| s.field_status = Some(status));
        let run = created_run(&pool, &fx, &mock).await;
        assert_eq!(field_of(&pool, run).await, (None, false), "{status}");
        let json = get_run(&app, &fx, run).await;
        assert_eq!(json["status"], "listing");
        assert_eq!(
            json["sprints"],
            json!({"known": false, "active": 0, "planned": 0, "completed": 0, "unknown_issues": 0, "empty_issues": 0, "state": "none", "reason": null, "imported": 0}),
            "{status}"
        );
    }

    // The scan of such a run asks for no field and keeps every issue where it is.
    let run = created_run(&pool, &fx, &mock).await;
    mock.reset_log();
    drive(&state, run, &mock.source(JiraApi::Cloud), "ready").await;
    assert!(bulk_bodies(&mock)
        .iter()
        .all(|body| !body.to_string().contains("customfield")));
    assert!(sprint_ids_of(&pool, run)
        .await
        .values()
        .all(Option::is_none));
    assert!(stored_sprints(&pool, run).await.is_empty());
    cleanup(&pool, &[fx]).await;
}

#[tokio::test]
async fn an_invalid_sprint_definition_does_not_fail_the_scan() {
    let pool = test_pool().await;
    let state = state_of(&pool);
    let fx = fixture(&pool, "Owner").await;
    let rule: SprintRule = Arc::new(|n, cloud| {
        let good = sprint_json(cloud, 1, "active", "Sprint 1");
        Some(match n {
            // A name the database cannot store, next to a good sprint.
            3 => json!([good, sprint_json(cloud, 99, "active", "bad\u{0}name")]),
            // An id longer than the sprints table holds.
            4 => json!([{"id": "x".repeat(200), "name": "Long", "state": "active"}]),
            // A year before the first one the database knows.
            5 => {
                let mut sprint = sprint_json(cloud, 98, "active", "Ancient");
                sprint["startDate"] = json!("-5000-01-05T09:00:00.000+0000");
                json!([good, sprint])
            }
            _ => json!([good]),
        })
    });
    let mock = mock_with_sprints(8, true, Some(rule)).await;
    let run = created_run(&pool, &fx, &mock).await;

    drive(&state, run, &mock.source(JiraApi::Cloud), "ready").await;
    // Nothing failed, nothing was skipped.
    assert_eq!(count_state(&pool, run).await.get("pending"), Some(&8));
    let ids = sprint_ids_of(&pool, run).await;
    assert_eq!(
        ids[&3], None,
        "its sprints cannot all be stored: it keeps its sprint"
    );
    assert_eq!(ids[&4], None);
    assert_eq!(ids[&5], None);
    for n in [1, 2, 6, 7, 8] {
        assert_eq!(ids[&n], Some(vec!["1".to_string()]), "issue {n}");
    }
    // Only the definitions that can be stored are kept.
    let stored = stored_sprints(&pool, run).await;
    assert_eq!(
        stored
            .iter()
            .map(|s| s.external_id.as_str())
            .collect::<Vec<_>>(),
        ["1"]
    );
    cleanup(&pool, &[fx]).await;
}

#[tokio::test]
async fn nothing_of_a_moved_or_unplaced_issue_is_stored_not_even_its_sprints() {
    let pool = test_pool().await;
    let state = state_of(&pool);
    let fx = fixture(&pool, "Owner").await;
    // Only issue 5 is in sprint 77.
    let rule: SprintRule = Arc::new(|n, cloud| {
        let id = if n == 5 { 77 } else { 1 };
        Some(json!([sprint_json(
            cloud,
            id,
            "active",
            &format!("Sprint {id}")
        )]))
    });
    let mock = mock_with_sprints(10, true, Some(rule)).await;
    mock.set(|s| s.moved = [5].into_iter().collect());
    let run = created_run(&pool, &fx, &mock).await;

    drive(&state, run, &mock.source(JiraApi::Cloud), "ready").await;
    let stored = stored_sprints(&pool, run).await;
    assert_eq!(
        stored
            .iter()
            .map(|s| s.external_id.as_str())
            .collect::<Vec<_>>(),
        ["1"],
        "the sprint of the moved issue is not kept"
    );
    assert_eq!(sprint_ids_of(&pool, run).await[&5], None);

    // Jira says nothing about the project of any issue.
    mock.set(|s| {
        s.moved.clear();
        s.omit_project = true;
    });
    let run = created_run(&pool, &fx, &mock).await;
    drive(&state, run, &mock.source(JiraApi::Cloud), "ready").await;
    assert!(stored_sprints(&pool, run).await.is_empty());
    assert!(sprint_ids_of(&pool, run)
        .await
        .values()
        .all(Option::is_none));
    cleanup(&pool, &[fx]).await;
}

/// How the run's JSON counts the issues that Jira says are in no sprint.
async fn empty_issues(app: &axum::Router, fx: &Fixture, run: Uuid) -> Value {
    get_run(app, fx, run).await["sprints"]["empty_issues"].clone()
}

/// How the run's JSON counts the issues whose sprints are not known.
async fn unknown_issues(app: &axum::Router, fx: &Fixture, run: Uuid) -> Value {
    get_run(app, fx, run).await["sprints"]["unknown_issues"].clone()
}

async fn set_state_of(pool: &PgPool, run: Uuid, number: u64, state: &str) {
    sqlx::query(
        "UPDATE import_run_issues SET state = $3, reason = 'for the test'
         WHERE run_id = $1 AND source_issue_id = $2",
    )
    .bind(run)
    .bind(issue_id(number))
    .bind(state)
    .execute(pool)
    .await
    .unwrap();
}

#[tokio::test]
async fn issues_whose_sprints_are_not_known_are_counted() {
    let pool = test_pool().await;
    let state = state_of(&pool);
    let app = test_router(pool.clone());
    let fx = fixture(&pool, "Owner").await;
    let rule: SprintRule = Arc::new(|n, cloud| match n {
        // In no sprint: known.
        1 => Some(Value::Null),
        // The field is missing from the answer, holds something that is no sprint, or names a
        // sprint the database cannot store: not known.
        2 | 7 => None,
        3 => Some(json!(["not a sprint"])),
        4 => Some(json!([sprint_json(cloud, 99, "active", "bad\u{0}name")])),
        _ => Some(json!([sprint_json(cloud, 5, "active", "Sprint 5")])),
    });
    let mock = mock_with_sprints(8, true, Some(rule)).await;
    // Issue 7 moved to another project: it is skipped and its sprints are not stored.
    mock.set(|s| s.moved = [7].into_iter().collect());
    let run = created_run(&pool, &fx, &mock).await;
    assert_eq!(
        unknown_issues(&app, &fx, run).await,
        0,
        "nothing was scanned yet"
    );

    drive(&state, run, &mock.source(JiraApi::Cloud), "ready").await;
    assert_eq!(count_state(&pool, run).await.get("skipped"), Some(&1));
    assert_eq!(
        unknown_issues(&app, &fx, run).await,
        3,
        "issues 2, 3 and 4; the skipped issue 7 is not counted, nor the ones that are known"
    );

    // Only scanned issues count, whatever became of them since: not those that failed or were
    // skipped.
    set_state_of(&pool, run, 2, "failed").await;
    assert_eq!(unknown_issues(&app, &fx, run).await, 2);
    set_state_of(&pool, run, 3, "skipped").await;
    assert_eq!(unknown_issues(&app, &fx, run).await, 1);
    set_state_of(&pool, run, 4, "created").await;
    assert_eq!(
        unknown_issues(&app, &fx, run).await,
        1,
        "imported issues count"
    );
    set_state_of(&pool, run, 4, "updated").await;
    assert_eq!(unknown_issues(&app, &fx, run).await, 1);

    // A run that has no sprint field has nothing to be unknown about, and neither has one that
    // could not find the field: its sprints are said to be unknown by `known`.
    sqlx::query("UPDATE import_runs SET sprint_field = NULL WHERE id = $1")
        .bind(run)
        .execute(&pool)
        .await
        .unwrap();
    assert_eq!(unknown_issues(&app, &fx, run).await, 0);
    cleanup(&pool, &[fx]).await;
}

#[tokio::test]
async fn issues_that_jira_says_are_in_no_sprint_are_counted() {
    let pool = test_pool().await;
    let state = state_of(&pool);
    let app = test_router(pool.clone());
    let fx = fixture(&pool, "Owner").await;
    // Issues 1 to 4 are in no sprint; 5 does not say; the others are in one.
    let rule: SprintRule = Arc::new(|n, cloud| match n {
        1 | 2 => Some(Value::Null),
        3 | 4 => Some(json!([])),
        5 => None,
        _ => Some(json!([sprint_json(cloud, 5, "active", "Sprint 5")])),
    });
    let mock = mock_with_sprints(8, true, Some(rule)).await;
    let run = created_run(&pool, &fx, &mock).await;
    assert_eq!(empty_issues(&app, &fx, run).await, 0, "nothing was scanned");
    drive(&state, run, &mock.source(JiraApi::Cloud), "ready").await;
    assert_eq!(empty_issues(&app, &fx, run).await, 4);
    assert_eq!(unknown_issues(&app, &fx, run).await, 1);

    // The same issues count as for the ones that are not known: scanned, not failed or skipped.
    for (number, state, left) in [
        (1, "created", 4),
        (2, "updated", 4),
        (3, "failed", 3),
        (4, "skipped", 2),
    ] {
        set_state_of(&pool, run, number, state).await;
        assert_eq!(empty_issues(&app, &fx, run).await, left, "{state}");
    }
    sqlx::query("UPDATE import_runs SET sprint_field = NULL WHERE id = $1")
        .bind(run)
        .execute(&pool)
        .await
        .unwrap();
    assert_eq!(empty_issues(&app, &fx, run).await, 0);
    cleanup(&pool, &[fx]).await;
}

// ---- two lanes ------------------------------------------------------------------

/// Issue `n` is in sprint 7, and every issue names it differently.
fn named_by_the_issue() -> SprintRule {
    Arc::new(|n, cloud| {
        Some(json!([sprint_json(
            cloud,
            7,
            "active",
            &format!("Name from issue {n}")
        )]))
    })
}

/// A scanning run over issues 4, 3, 2 and 1 (`seq` 1 to 4) in batches of two.
async fn two_batches(pool: &PgPool, fx: &Fixture) -> Uuid {
    let run = scanning_run_of(pool, fx.workspace_id, &[4, 3, 2, 1]).await;
    know_the_field(pool, run).await;
    set_batch_size(pool, run, 2).await;
    run
}

fn reads(first_issue: u64) -> impl Fn(&str) -> bool + Send + Sync + 'static {
    let needle = format!("\"{}\"", issue_id(first_issue));
    move |body| body.contains(&needle)
}

async fn name_and_seq_of_sprint_7(pool: &PgPool, run: Uuid) -> (String, i32) {
    let stored = stored_sprints(pool, run).await;
    assert_eq!(stored.len(), 1, "{stored:?}");
    (stored[0].name.clone(), stored[0].seq)
}

#[tokio::test]
async fn a_later_definition_does_not_replace_an_earlier_one_when_the_later_lane_commits_first() {
    let pool = test_pool().await;
    let state = state_of(&pool);
    let fx = fixture(&pool, "Owner").await;
    let mock = Arc::new(mock_with_sprints(4, true, Some(named_by_the_issue())).await);
    let run = two_batches(&pool, &fx).await;

    // Lane A claims seq 1 and 2, and its read is held at Jira.
    let held_a = mock.hold_when(BULK, reads(4));
    let lane_a = tokio::spawn({
        let (state, mock) = (state.clone(), mock.clone());
        async move {
            run_step(
                &state,
                run,
                Uuid::nil(),
                &mock.source(JiraApi::Cloud),
                &limits(),
            )
            .await
        }
    });
    held_a.arrived().await;
    // Lane B claims seq 3 and 4 and commits before A.
    let lane_b = tokio::spawn({
        let (state, mock) = (state.clone(), mock.clone());
        async move {
            run_step(
                &state,
                run,
                Uuid::nil(),
                &mock.source(JiraApi::Cloud),
                &limits(),
            )
            .await
        }
    });
    lane_b.await.unwrap().unwrap();
    assert_eq!(
        name_and_seq_of_sprint_7(&pool, run).await,
        ("Name from issue 2".to_string(), 3)
    );

    // A commits second, with the definition of a lower seq: it replaces the other.
    held_a.release();
    let done = lane_a.await.unwrap().unwrap();
    assert_eq!(done.status, "ready");
    assert_eq!(
        name_and_seq_of_sprint_7(&pool, run).await,
        ("Name from issue 4".to_string(), 1)
    );
    cleanup(&pool, &[fx]).await;
}

#[tokio::test]
async fn a_later_definition_does_not_replace_an_earlier_one_when_the_earlier_lane_commits_first() {
    let pool = test_pool().await;
    let state = state_of(&pool);
    let fx = fixture(&pool, "Owner").await;
    let mock = Arc::new(mock_with_sprints(4, true, Some(named_by_the_issue())).await);
    let run = two_batches(&pool, &fx).await;

    // Both lanes have claimed their rows and wait at Jira: A seq 1 and 2, B seq 3 and 4.
    let held_a = mock.hold_when(BULK, reads(4));
    let lane_a = tokio::spawn({
        let (state, mock) = (state.clone(), mock.clone());
        async move {
            run_step(
                &state,
                run,
                Uuid::nil(),
                &mock.source(JiraApi::Cloud),
                &limits(),
            )
            .await
        }
    });
    held_a.arrived().await;
    let held_b = mock.hold_when(BULK, reads(2));
    let lane_b = tokio::spawn({
        let (state, mock) = (state.clone(), mock.clone());
        async move {
            run_step(
                &state,
                run,
                Uuid::nil(),
                &mock.source(JiraApi::Cloud),
                &limits(),
            )
            .await
        }
    });
    held_b.arrived().await;

    held_a.release();
    lane_a.await.unwrap().unwrap();
    assert_eq!(
        name_and_seq_of_sprint_7(&pool, run).await,
        ("Name from issue 4".to_string(), 1)
    );

    // B commits second, with a definition of a higher seq: the stored one stays.
    held_b.release();
    let done = lane_b.await.unwrap().unwrap();
    assert_eq!(done.status, "ready");
    assert_eq!(
        name_and_seq_of_sprint_7(&pool, run).await,
        ("Name from issue 4".to_string(), 1)
    );
    cleanup(&pool, &[fx]).await;
}

#[tokio::test]
async fn one_batch_keeps_the_definition_of_its_lowest_seq() {
    let pool = test_pool().await;
    let state = state_of(&pool);
    let fx = fixture(&pool, "Owner").await;
    let mock = mock_with_sprints(4, true, Some(named_by_the_issue())).await;
    let run = scanning_run_of(&pool, fx.workspace_id, &[4, 3, 2, 1]).await;
    know_the_field(&pool, run).await;

    drive(&state, run, &mock.source(JiraApi::Cloud), "ready").await;
    assert_eq!(
        name_and_seq_of_sprint_7(&pool, run).await,
        ("Name from issue 4".to_string(), 1)
    );
    cleanup(&pool, &[fx]).await;
}

#[tokio::test]
async fn a_run_cancelled_during_a_read_keeps_no_sprint_of_that_read() {
    let pool = test_pool().await;
    let state = state_of(&pool);
    let fx = fixture(&pool, "Owner").await;
    let mock = Arc::new(mock_with_sprints(4, true, Some(named_by_the_issue())).await);
    let run = scanning_run_of(&pool, fx.workspace_id, &[4, 3, 2, 1]).await;
    know_the_field(&pool, run).await;

    let held = mock.hold(BULK);
    let lane = tokio::spawn({
        let (state, mock) = (state.clone(), mock.clone());
        async move {
            run_step(
                &state,
                run,
                Uuid::nil(),
                &mock.source(JiraApi::Cloud),
                &limits(),
            )
            .await
        }
    });
    held.arrived().await;
    store::cancel_run(&pool, fx.workspace_id, run)
        .await
        .unwrap();
    held.release();
    let result = lane.await.unwrap().unwrap();
    assert_eq!(result.status, "cancelled");
    assert!(stored_sprints(&pool, run).await.is_empty());
    assert!(sprint_ids_of(&pool, run)
        .await
        .values()
        .all(Option::is_none));
    assert_eq!(row_count(&pool, run).await, 4);
    cleanup(&pool, &[fx]).await;
}

// ---- the summary ----------------------------------------------------------------

#[tokio::test]
async fn the_summary_counts_the_sprints_as_the_preview_does_for_the_same_project() {
    let pool = test_pool().await;
    let state = state_of(&pool);
    let app = test_router(pool.clone());
    let fx = fixture(&pool, "Owner").await;
    // 250 issues in 300 possible sprints: 250 of the sprints are in use, in all three states.
    let mock = mock_with_sprints(250, true, None).await;

    let preview = preview_jira_with_client(
        &reqwest::Client::new(),
        mock.base(),
        Some(EMAIL),
        TOKEN,
        "KEY",
    )
    .await
    .unwrap();
    let run = created_run(&pool, &fx, &mock).await;
    drive(&state, run, &mock.source(JiraApi::Cloud), "ready").await;

    let previewed = preview.sprints.expect("the preview knows the sprints");
    let count = |status: &str| {
        previewed
            .iter()
            .filter(|sprint| serde_json::to_value(sprint.status).unwrap() == status)
            .count()
    };
    assert!(count("active") > 0 && count("planned") > 0 && count("completed") > 0);
    let json = get_run(&app, &fx, run).await;
    assert_eq!(
        json["sprints"],
        json!({"known": true, "active": count("active"), "planned": count("planned"),
               "completed": count("completed"), "unknown_issues": 0, "empty_issues": 35, "state": "none", "reason": null, "imported": 0})
    );

    // Not only the counts: every definition and every issue's sprints are the preview's.
    let stored = stored_sprints(&pool, run).await;
    let mut previewed_sorted = previewed.clone();
    previewed_sorted.sort_by(|a, b| a.external_id.cmp(&b.external_id));
    assert_eq!(stored.len(), previewed_sorted.len());
    for (kept, sprint) in stored.iter().zip(&previewed_sorted) {
        assert_eq!(kept.external_id, sprint.external_id);
        assert_eq!(kept.name, sprint.name);
        assert_eq!(kept.goal, sprint.goal);
        assert_eq!(
            json!(kept.status),
            serde_json::to_value(sprint.status).unwrap()
        );
        assert_eq!(kept.start_date, sprint.start_date);
        assert_eq!(kept.end_date, sprint.end_date);
    }
    let by_key: BTreeMap<String, Option<Vec<String>>> = preview
        .issues
        .iter()
        .map(|item| (item.external_id.clone(), item.sprint_ids.clone()))
        .collect();
    let ours: BTreeMap<String, Option<Vec<String>>> = sprint_ids_of(&pool, run)
        .await
        .into_iter()
        .map(|(n, ids)| (format!("KEY-{n}"), ids))
        .collect();
    assert_eq!(ours, by_key);
    let unique: HashSet<_> = stored.iter().map(|s| &s.external_id).collect();
    assert_eq!(unique.len(), stored.len());
    cleanup(&pool, &[fx]).await;
}
