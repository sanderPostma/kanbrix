//! Import runs: the sprints of a run are imported once its issues are.
//!
//! Jira is a loopback mock. Where the order of two lanes or two transactions matters, the test
//! holds a lock in the database and waits until PostgreSQL reports the other session as blocked
//! (`wait_until_blocked_by`) instead of sleeping. The one test that checks a time limit says so.

use super::support::{
    json_request,
    mock_jira::{sprint_json, MockJira, SprintRule, SPRINT_FIELD, TOKEN},
    test_pool, wait_until_blocked_by,
};
use super::sync_runs_issues_test::{app_of, column_of, Holder, ThreadHeld, World, WAIT};
use super::sync_runs_start_test::{destination, destination_keyed};
use super::sync_runs_step_test::{add_run_with, get_run, limits, run_path, state_of};
use axum::http::{Method, StatusCode};
use chrono::{DateTime, Utc};
use kanbrix_api::common::state::AppState;
use kanbrix_api::domain::workspaces::import_runs::start::{start_run, StartOutcome};
use kanbrix_api::domain::workspaces::import_runs::{run_step, StepLimits, StepResult};
use kanbrix_api::domain::workspaces::jira_source::JiraApi;
use kanbrix_api::domain::workspaces::sync::preview_jira_with_client;
use serde_json::{json, Value};
use sqlx::PgPool;
use std::sync::Arc;
use std::time::{Duration, Instant};
use uuid::Uuid;

const DISABLED: &str = "Sprints are turned off for this project, so none were imported.";
const FORBIDDEN: &str = "You may not manage sprints in this workspace, so none were imported.";
const REFUSED: &str = "Kanbrix cannot store one of the sprints of Jira, so none were imported. \
                       The issues are not affected.";
const GAVE_UP: &str = "Importing the sprints failed three times, so none were imported. \
                       The issues are not affected.";

// ---- what the mock site says about sprints ---------------------------------------------------

/// The sprints of one issue in the mock.
#[derive(Clone)]
pub(super) enum Spr {
    /// The field cannot be read: the issue keeps its sprint.
    #[allow(dead_code)]
    Unreadable,
    /// The issue is in these sprints (id and Jira state), possibly in none.
    In(Vec<(u64, &'static str)>),
}

pub(super) fn rule(sprints: impl Fn(u64) -> Spr + Send + Sync + 'static) -> SprintRule {
    Arc::new(move |n, cloud| match sprints(n) {
        Spr::Unreadable => None,
        Spr::In(list) if list.is_empty() => Some(Value::Null),
        Spr::In(list) => Some(Value::Array(
            list.into_iter()
                .map(|(id, state)| sprint_json(cloud, id, state, &format!("Sprint {id}")))
                .collect(),
        )),
    })
}

/// Sprint 1 is active, 2 and 4 are closed, 3 is planned. Issue `n` is in sprint `n % 4 + 1`, or
/// in none when `n` is a multiple of 10.
fn state_of_sprint(id: u64) -> &'static str {
    match id {
        1 => "active",
        3 => "future",
        _ => "closed",
    }
}

pub(super) fn quarters() -> SprintRule {
    rule(|n| {
        if n.is_multiple_of(10) {
            return Spr::In(vec![]);
        }
        let id = n % 4 + 1;
        Spr::In(vec![(id, state_of_sprint(id))])
    })
}

/// Issues that were in several sprints, and some whose sprints cannot be read.
fn several() -> SprintRule {
    rule(|n| {
        if n.is_multiple_of(11) {
            return Spr::Unreadable;
        }
        Spr::In(match n % 5 {
            0 => vec![(2, "closed"), (1, "active")],
            1 => vec![(2, "closed"), (4, "closed")],
            2 => vec![(3, "future"), (4, "closed")],
            3 => vec![(1, "active")],
            _ => vec![],
        })
    })
}

/// Before: sprint 1 is active (even issues), sprint 2 is planned (odd ones).
fn before_the_sprint_ends() -> SprintRule {
    rule(|n| {
        if n.is_multiple_of(7) {
            return Spr::In(vec![]);
        }
        if n.is_multiple_of(2) {
            Spr::In(vec![(1, "active")])
        } else {
            Spr::In(vec![(2, "future")])
        }
    })
}

/// After: sprint 1 is completed and sprint 3 runs, sprint 2 runs too; some issues are unreadable.
fn after_the_sprint_ended() -> SprintRule {
    rule(|n| {
        if n.is_multiple_of(13) {
            return Spr::Unreadable;
        }
        if n.is_multiple_of(7) {
            return Spr::In(vec![]);
        }
        match n % 4 {
            0 | 2 => Spr::In(vec![(1, "closed"), (3, "active")]),
            1 => Spr::In(vec![(1, "closed")]),
            _ => Spr::In(vec![(2, "active")]),
        }
    })
}

pub(super) fn configure(mock: &MockJira, cloud: bool, sprints: SprintRule) {
    mock.set(|s| {
        s.cloud = cloud;
        s.sprint_field = Some(SPRINT_FIELD.into());
        s.sprints = Some(sprints);
    });
}

fn api_of(cloud: bool) -> JiraApi {
    if cloud {
        JiraApi::Cloud
    } else {
        JiraApi::Server
    }
}

// ---- what a project looks like ----------------------------------------------------------------

#[derive(Debug, PartialEq)]
struct SprintRow {
    external_id: String,
    name: String,
    goal: Option<String>,
    status: String,
    start_date: Option<DateTime<Utc>>,
    end_date: Option<DateTime<Utc>>,
}

/// The sprints of a project in the order they were created.
async fn sprint_rows(pool: &PgPool, project: Uuid) -> Vec<SprintRow> {
    sqlx::query_as::<
        _,
        (
            String,
            String,
            Option<String>,
            String,
            Option<DateTime<Utc>>,
            Option<DateTime<Utc>>,
        ),
    >(
        "SELECT external_id, name, goal, status, start_date, end_date FROM sprints
         WHERE project_id = $1 AND external_id IS NOT NULL ORDER BY created_at, id",
    )
    .bind(project)
    .fetch_all(pool)
    .await
    .unwrap()
    .into_iter()
    .map(
        |(external_id, name, goal, status, start_date, end_date)| SprintRow {
            external_id,
            name,
            goal,
            status,
            start_date,
            end_date,
        },
    )
    .collect()
}

/// The sprint (Jira id) of every imported issue, by its key, with the status of that sprint.
pub(super) async fn placement(
    pool: &PgPool,
    project: Uuid,
) -> Vec<(String, Option<String>, Option<String>)> {
    sqlx::query_as(
        "SELECT i.external_id, s.external_id, s.status FROM issues i
         LEFT JOIN sprints s ON s.id = i.sprint_id
         WHERE i.project_id = $1 AND i.external_id IS NOT NULL
         ORDER BY i.external_id COLLATE \"C\"",
    )
    .bind(project)
    .fetch_all(pool)
    .await
    .unwrap()
}

async fn board_filter(pool: &PgPool, project: Uuid) -> Value {
    sqlx::query_scalar(
        "SELECT filter_params FROM project_boards WHERE project_id = $1 AND is_default",
    )
    .bind(project)
    .fetch_one(pool)
    .await
    .unwrap()
}

async fn sprint_count(pool: &PgPool, project: Uuid) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM sprints WHERE project_id = $1")
        .bind(project)
        .fetch_one(pool)
        .await
        .unwrap()
}

/// `sprints_state`, its reason, the number imported and the attempts that were counted.
pub(super) async fn sprints_of(pool: &PgPool, run: Uuid) -> (String, Option<String>, i32, i16) {
    sqlx::query_as(
        "SELECT sprints_state, sprints_reason, sprints_imported, sprints_attempts
         FROM import_runs WHERE id = $1",
    )
    .bind(run)
    .fetch_one(pool)
    .await
    .unwrap()
}

async fn state_name(pool: &PgPool, run: Uuid) -> String {
    sprints_of(pool, run).await.0
}

// ---- both ways of importing ---------------------------------------------------------------

/// The way the route runs: read the project, start, and step until nothing is left.
async fn import_by_run(world: &mut World, api: JiraApi) {
    world.read(api).await;
    world.start(false).await;
    world.settle().await;
    assert_eq!(world.run_status().await, "finished");
}

/// The single import of what the preview shows, with its sprints.
async fn import_at_once(world: &World) -> Value {
    let client = reqwest::Client::new();
    let preview = preview_jira_with_client(
        &client,
        world.mock.base(),
        Some(super::support::mock_jira::EMAIL),
        TOKEN,
        "KEY",
    )
    .await
    .unwrap();
    let request = world.dest.request();
    // Jira lists the newest issue first, as the run does; the mock's search is ascending.
    let mut issues = preview.issues.clone();
    issues.reverse();
    json_request(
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
                "workflow_revision": request.status_mapping.workflow_revision,
                "status_ids": request.status_mapping.status_ids,
            },
            "issues": issues,
            "sprints": preview.sprints,
            "keep_source_ids": true,
        }),
        StatusCode::OK,
    )
    .await
}

/// Both worlds hold the same project; their sprints, the sprint of every issue and the filter
/// of the default board are the same.
async fn assert_same_sprints(run_world: &World, single_world: &World, what: &str) {
    let from_run = sprint_rows(&run_world.pool, run_world.dest.id).await;
    let from_single = sprint_rows(&single_world.pool, single_world.dest.id).await;
    assert_eq!(
        from_run, from_single,
        "{what}: the sprints, in the order they were made"
    );
    let placed_by_run = placement(&run_world.pool, run_world.dest.id).await;
    let placed_by_single = placement(&single_world.pool, single_world.dest.id).await;
    assert_eq!(
        placed_by_run, placed_by_single,
        "{what}: the sprint of every issue"
    );
    assert_eq!(
        board_filter(&run_world.pool, run_world.dest.id).await,
        board_filter(&single_world.pool, single_world.dest.id).await,
        "{what}: the filter of the default board"
    );
}

struct Scenario {
    name: &'static str,
    cloud: bool,
    /// What the site says in each import, one after the other into the same project.
    imports: Vec<SprintRule>,
}

async fn compare(scenario: &Scenario) {
    // Threads of 20 comments or more are read by a later phase and keep a run open.
    const ISSUES: u64 = 19;
    let first = scenario.imports[0].clone();
    let mut run_world = World::bare(ISSUES, |mock| {
        configure(mock, scenario.cloud, first.clone())
    })
    .await;
    let single_world = World::bare(ISSUES, |mock| {
        configure(mock, scenario.cloud, first.clone())
    })
    .await;
    for (index, sprints) in scenario.imports.iter().enumerate() {
        let what = format!("{}, import {}", scenario.name, index + 1);
        configure(&run_world.mock, scenario.cloud, sprints.clone());
        configure(&single_world.mock, scenario.cloud, sprints.clone());
        import_by_run(&mut run_world, api_of(scenario.cloud)).await;
        let answer = import_at_once(&single_world).await;
        assert_same_sprints(&run_world, &single_world, &what).await;
        assert_eq!(
            sprints_of(&run_world.pool, run_world.run).await.2 as i64,
            answer["sprint_count"].as_i64().unwrap(),
            "{what}: the number of sprints"
        );
        assert_eq!(
            state_name(&run_world.pool, run_world.run).await,
            "done",
            "{what}"
        );
    }
    // The comparison is not empty.
    let placed = placement(&run_world.pool, run_world.dest.id).await;
    assert!(
        placed.iter().any(|(_, sprint, _)| sprint.is_some()),
        "{}",
        scenario.name
    );
    assert!(
        placed.iter().any(|(_, sprint, _)| sprint.is_none()),
        "{}",
        scenario.name
    );
    assert!(sprint_count(&run_world.pool, run_world.dest.id).await >= 3);
    run_world.finish().await;
    single_world.finish().await;
}

#[tokio::test]
async fn run_matches_single_import_for_sprints() {
    for scenario in [
        Scenario {
            name: "first import",
            cloud: true,
            imports: vec![quarters()],
        },
        Scenario {
            name: "issues in several sprints and unreadable sprint data",
            cloud: true,
            imports: vec![several()],
        },
        Scenario {
            name: "re-import in which the active sprint is completed and a new one runs",
            cloud: true,
            imports: vec![before_the_sprint_ends(), after_the_sprint_ended()],
        },
    ] {
        compare(&scenario).await;
    }
}

#[tokio::test]
async fn a_server_run_matches_the_single_import_for_sprints() {
    compare(&Scenario {
        name: "Server, first import and re-import",
        cloud: false,
        imports: vec![before_the_sprint_ends(), after_the_sprint_ended()],
    })
    .await;
}

#[tokio::test]
async fn finished_issues_stay_in_a_completed_sprint_and_the_others_return_to_the_backlog() {
    let mut world = World::bare(19, |mock| configure(mock, true, quarters())).await;
    import_by_run(&mut world, JiraApi::Cloud).await;
    let placed = placement(&world.pool, world.dest.id).await;
    assert_eq!(placed.len(), 19);
    let mut stayed = 0;
    let mut returned = 0;
    for (key, sprint, status) in &placed {
        let n: u64 = key.trim_start_matches("KEY-").parse().unwrap();
        let in_jira = n % 4 + 1;
        // Done is the status of every third issue (`n % 3 == 2`).
        let expected = if n.is_multiple_of(10) {
            None
        } else if state_of_sprint(in_jira) == "closed" && n % 3 != 2 {
            returned += 1;
            None
        } else {
            if state_of_sprint(in_jira) == "closed" {
                stayed += 1;
            }
            Some(in_jira.to_string())
        };
        assert_eq!(sprint, &expected, "{key}");
        if sprint.is_some() {
            assert_eq!(status.as_deref(), Some(state_name_of(in_jira)), "{key}");
        }
    }
    assert!(
        stayed > 0 && returned > 0,
        "{stayed} stayed, {returned} returned"
    );
    world.finish().await;
}

fn state_name_of(id: u64) -> &'static str {
    match state_of_sprint(id) {
        "future" => "planned",
        "closed" => "completed",
        other => other,
    }
}

#[tokio::test]
async fn an_issue_with_unknown_sprint_data_keeps_its_sprint() {
    let mut world = World::bare(19, |mock| configure(mock, true, before_the_sprint_ends())).await;
    import_by_run(&mut world, JiraApi::Cloud).await;
    let before = placement(&world.pool, world.dest.id).await;
    let at = |placed: &[(String, Option<String>, Option<String>)], key: &str| {
        placed.iter().find(|row| row.0 == key).unwrap().1.clone()
    };
    assert_eq!(at(&before, "KEY-13").as_deref(), Some("2"));
    configure(&world.mock, true, after_the_sprint_ended());
    import_by_run(&mut world, JiraApi::Cloud).await;
    let after = placement(&world.pool, world.dest.id).await;
    // KEY-13 is unreadable now: it stays where it was. KEY-12 is readable and moves.
    assert_eq!(at(&after, "KEY-13").as_deref(), Some("2"));
    assert_eq!(at(&after, "KEY-12").as_deref(), Some("3"));
    world.finish().await;
}

/// The exception: completing a sprint sends every unfinished issue back, also one that this run
/// skipped or could not import; and such an issue is not put in another sprint.
#[tokio::test]
async fn a_skipped_and_a_failed_issue_return_to_the_backlog_with_their_completed_sprint() {
    let mut world = World::bare(12, |mock| {
        mock.set(|s| {
            // No issue is finished, so completing the sprint returns every one of them.
            s.status_names = (1..=12).map(|n| (n, "To Do".to_string())).collect();
        });
        configure(mock, true, rule(|_| Spr::In(vec![(1, "active")])));
    })
    .await;
    import_by_run(&mut world, JiraApi::Cloud).await;
    let placed = placement(&world.pool, world.dest.id).await;
    assert!(
        placed.iter().all(|row| row.1.as_deref() == Some("1")),
        "{placed:?}"
    );

    // Sprint 1 is completed, sprint 2 runs. After the scan KEY-3 is gone from Jira (skipped)
    // and KEY-5 has a label that cannot be stored (failed).
    configure(
        &world.mock,
        true,
        rule(|_| Spr::In(vec![(1, "closed"), (2, "active")])),
    );
    world.mock.set(|s| {
        s.labels = Some(Arc::new(
            |n| if n == 5 { vec!["x".repeat(65)] } else { vec![] },
        ));
    });
    world.read(JiraApi::Cloud).await;
    world.mock.set(|s| s.deleted = [3].into_iter().collect());
    world.start(false).await;
    world.settle().await;
    let rows = world.rows().await;
    assert_eq!(rows[&3].state, "skipped");
    assert_eq!(rows[&5].state, "failed");
    assert_eq!(world.run_status().await, "finished");
    assert_eq!(state_name(&world.pool, world.run).await, "done");

    let placed = placement(&world.pool, world.dest.id).await;
    for (key, sprint, _) in &placed {
        let n: u64 = key.trim_start_matches("KEY-").parse().unwrap();
        let expected = if n == 3 || n == 5 {
            None
        } else {
            Some("2".to_string())
        };
        assert_eq!(sprint, &expected, "{key}");
    }
    world.finish().await;
}

/// Only a row that was created or updated puts its issue in a sprint, whatever else the row says.
#[tokio::test]
async fn only_rows_that_were_created_or_updated_place_their_issues() {
    let world = world_with_sprints_to_do(18).await;
    // Issues 4, 8 and 12 are all in the active sprint. Two rows now say something else.
    sqlx::query(
        "UPDATE import_run_issues SET state = CASE source_issue_id
             WHEN '100004' THEN 'skipped' ELSE 'failed' END
         WHERE run_id = $1 AND source_issue_id IN ('100004', '100008')",
    )
    .bind(world.run)
    .execute(&world.pool)
    .await
    .unwrap();
    world.settle().await;
    assert_eq!(state_name(&world.pool, world.run).await, "done");
    let placed = placement(&world.pool, world.dest.id).await;
    let sprint_of = |key: &str| placed.iter().find(|row| row.0 == key).unwrap().1.clone();
    assert_eq!(sprint_of("KEY-4"), None);
    assert_eq!(sprint_of("KEY-8"), None);
    assert_eq!(sprint_of("KEY-12").as_deref(), Some("1"));
    world.finish().await;
}

/// An issue that was deleted, or moved to another project, since its row was written is simply
/// not touched, and the others are placed.
#[tokio::test]
async fn an_issue_deleted_or_moved_meanwhile_is_not_touched() {
    let world = world_with_sprints_to_do(18).await;
    let issue_of = |n: u64| {
        let (pool, run) = (world.pool.clone(), world.run);
        async move {
            sqlx::query_scalar::<_, Uuid>(
                "SELECT issue_id FROM import_run_issues WHERE run_id = $1 AND source_issue_id = $2",
            )
            .bind(run)
            .bind((100_000 + n).to_string())
            .fetch_one(&pool)
            .await
            .unwrap()
        }
    };
    // KEY-4 and KEY-8 are in the active sprint in Jira.
    let (deleted, moved) = (issue_of(4).await, issue_of(8).await);
    sqlx::query("DELETE FROM issues WHERE id = $1")
        .bind(deleted)
        .execute(&world.pool)
        .await
        .unwrap();
    let (other_project, other_status): (Uuid, Uuid) = sqlx::query_as(
        "SELECT p.id, s.id FROM projects p JOIN issue_statuses s ON s.project_id = p.id
         WHERE p.workspace_id = $1 AND p.project_key = 'TST'",
    )
    .bind(world.fx.workspace_id)
    .fetch_one(&world.pool)
    .await
    .unwrap();
    sqlx::query(
        "UPDATE issues SET project_id = $2, status_id = $3, issue_number = 900 WHERE id = $1",
    )
    .bind(moved)
    .bind(other_project)
    .bind(other_status)
    .execute(&world.pool)
    .await
    .unwrap();

    world.settle().await;
    assert_eq!(state_name(&world.pool, world.run).await, "done");
    assert_eq!(world.run_status().await, "finished");
    let in_sprint: Option<Uuid> = sqlx::query_scalar("SELECT sprint_id FROM issues WHERE id = $1")
        .bind(moved)
        .fetch_one(&world.pool)
        .await
        .unwrap();
    assert_eq!(in_sprint, None, "an issue of another project is left alone");
    let placed = placement(&world.pool, world.dest.id).await;
    assert!(placed
        .iter()
        .all(|row| row.0 != "KEY-4" && row.0 != "KEY-8"));
    assert_eq!(
        placed
            .iter()
            .find(|row| row.0 == "KEY-12")
            .unwrap()
            .1
            .as_deref(),
        Some("1")
    );
    world.finish().await;
}

// ---- when the unit runs -----------------------------------------------------------------------

/// The issues of the run are imported and its sprints are still to do, as when a lane stopped
/// right after the last issue (or when a failed unit is tried again).
async fn issues_in_sprints_to_do(world: &World) {
    sqlx::query("UPDATE import_runs SET sprints_state = 'none' WHERE id = $1")
        .bind(world.run)
        .execute(&world.pool)
        .await
        .unwrap();
    world.settle().await;
    assert_eq!(world.run_status().await, "finished");
    open_again(world).await;
}

/// Sets the sprints of a finished run back to `pending`, as a retry does, and the run to
/// `importing`.
async fn open_again(world: &World) {
    sqlx::query(
        "UPDATE import_runs SET status = 'importing', finished_at = NULL, sprints_state = 'pending',
             sprints_reason = NULL, sprints_attempts = 0, sprints_imported = 0
         WHERE id = $1",
    )
    .bind(world.run)
    .execute(&world.pool)
    .await
    .unwrap();
}

async fn world_with_sprints_to_do(issues: u64) -> World {
    let mut world = World::bare(issues, |mock| configure(mock, true, quarters())).await;
    world.read(JiraApi::Cloud).await;
    world.start(false).await;
    assert_eq!(state_name(&world.pool, world.run).await, "pending");
    issues_in_sprints_to_do(&world).await;
    assert_eq!(sprint_count(&world.pool, world.dest.id).await, 0);
    world
}

fn spawn_step(
    world: &World,
    limits: StepLimits,
) -> tokio::task::JoinHandle<Result<StepResult, kanbrix_api::common::error::AppError>> {
    let (state, source, user, run): (AppState, _, _, _) = (
        world.state.clone(),
        world.source(),
        world.fx.user_id,
        world.run,
    );
    tokio::spawn(async move { run_step(&state, run, user, &source, &limits).await })
}

#[tokio::test]
async fn the_sprints_wait_until_no_issue_is_pending() {
    let mut world = World::bare(15, |mock| configure(mock, true, quarters())).await;
    world.read(JiraApi::Cloud).await;
    world.start(false).await;
    world.set_batch_size(5).await;
    // One row stays with a lane that is still at work.
    sqlx::query(
        "UPDATE import_run_issues SET claim = uuid_generate_v4(), claimed_until = now() + interval '1 hour'
         WHERE run_id = $1 AND seq = 3",
    )
    .bind(world.run)
    .execute(&world.pool)
    .await
    .unwrap();
    let mut last = world.step().await.unwrap();
    for _ in 0..20 {
        if last.wait_reason == Some("busy") {
            break;
        }
        last = world.step().await.unwrap();
    }
    assert_eq!(last.wait_reason, Some("busy"), "{last:?}");
    assert_eq!(world.states().await.get("pending"), Some(&1));
    assert_eq!(state_name(&world.pool, world.run).await, "pending");
    assert_eq!(
        sprint_count(&world.pool, world.dest.id).await,
        0,
        "not before the last issue"
    );

    sqlx::query(
        "UPDATE import_run_issues SET claim = NULL, claimed_until = NULL WHERE run_id = $1",
    )
    .bind(world.run)
    .execute(&world.pool)
    .await
    .unwrap();
    world.settle().await;
    assert_eq!(state_name(&world.pool, world.run).await, "done");
    assert_eq!(world.run_status().await, "finished");
    assert!(sprint_count(&world.pool, world.dest.id).await > 0);
    world.finish().await;
}

#[tokio::test]
async fn a_run_without_sprints_never_enters_the_unit() {
    // A site without a sprint field.
    let mut world = World::bare(18, |_| {}).await;
    world.read(JiraApi::Cloud).await;
    world.start(false).await;
    let mut phases = Vec::new();
    for _ in 0..50 {
        let result = world.step().await.unwrap();
        phases.push(result.phase);
        if result.units == 0 && result.wait_seconds == 0 {
            break;
        }
    }
    assert!(!phases.contains(&Some("sprints")), "{phases:?}");
    assert_eq!(sprints_of(&world.pool, world.run).await.0, "none");
    assert_eq!(sprint_count(&world.pool, world.dest.id).await, 0);
    world.finish().await;

    // A site with sprints, and a person who left them out.
    let mut world = World::bare(18, |mock| configure(mock, true, quarters())).await;
    world.read(JiraApi::Cloud).await;
    let mut request = world.dest.request();
    request.import_sprints = false;
    request.import_attachments = false;
    let started = start_run(&world.state, world.run, world.fx.user_id, request, WAIT)
        .await
        .unwrap();
    assert!(matches!(started, StartOutcome::Started(_)));
    let mut phases = Vec::new();
    for _ in 0..50 {
        let result = world.step().await.unwrap();
        phases.push(result.phase);
        if result.units == 0 && result.wait_seconds == 0 {
            break;
        }
    }
    assert!(!phases.contains(&Some("sprints")), "{phases:?}");
    assert_eq!(sprints_of(&world.pool, world.run).await.0, "none");
    assert_eq!(sprint_count(&world.pool, world.dest.id).await, 0);
    assert_eq!(world.run_status().await, "finished");
    world.finish().await;
}

#[tokio::test]
async fn the_sprints_come_before_the_threads_that_are_still_open() {
    // KEY-20 and KEY-21 have threads that are read once the issues and the sprints are done:
    // when the first read is under way, the sprints are done and the run is open.
    let mut world = World::bare(21, |mock| configure(mock, true, quarters())).await;
    world.read(JiraApi::Cloud).await;
    world.start(false).await;
    assert_eq!(state_name(&world.pool, world.run).await, "pending");
    let held = ThreadHeld::start(&world).await;
    assert_eq!(state_name(&world.pool, world.run).await, "done");
    assert_eq!(
        world.run_status().await,
        "importing",
        "open threads keep the run open"
    );
    let open: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM import_run_issues WHERE run_id = $1 AND comments_state = 'pending'",
    )
    .bind(world.run)
    .fetch_one(&world.pool)
    .await
    .unwrap();
    assert!(open > 0);
    assert!(sprint_count(&world.pool, world.dest.id).await > 0);
    held.release().await;
    assert_eq!(world.settle().await.status, "finished");
    world.finish().await;
}

#[tokio::test]
async fn two_lanes_at_once_import_the_sprints_once() {
    let world = world_with_sprints_to_do(18).await;
    let holder = Holder::project(&world.pool, world.dest.id).await;
    let (lane_a, lane_b) = (spawn_step(&world, limits()), spawn_step(&world, limits()));
    // One lane's task holds the run and waits for the project. The other finds the run locked
    // and answers at once.
    let (answered, other) = loop {
        if lane_a.is_finished() {
            break (lane_a, lane_b);
        }
        if lane_b.is_finished() {
            break (lane_b, lane_a);
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    };
    let answered = answered.await.unwrap().unwrap();
    assert_eq!(
        (answered.units, answered.wait_reason),
        (0, Some("busy")),
        "{answered:?}"
    );
    wait_until_blocked_by(&world.pool, holder.pid, 1).await;
    let blocked: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM pg_stat_activity WHERE $1 = ANY(pg_blocking_pids(pid))",
    )
    .bind(holder.pid)
    .fetch_one(&world.pool)
    .await
    .unwrap();
    assert_eq!(blocked, 1, "one task works, not two");
    assert_eq!(state_name(&world.pool, world.run).await, "pending");
    holder.release().await;

    let worked = other.await.unwrap().unwrap();
    assert_eq!(worked.units, 1);
    let (state, _, imported, attempts) = sprints_of(&world.pool, world.run).await;
    assert_eq!((state.as_str(), attempts), ("done", 0));
    assert_eq!(
        imported as i64,
        sprint_count(&world.pool, world.dest.id).await
    );
    assert_eq!(imported, 4);
    assert_eq!(world.run_status().await, "finished");
    world.finish().await;
}

#[tokio::test]
async fn a_lane_that_finds_the_run_locked_answers_busy() {
    let world = world_with_sprints_to_do(18).await;
    let mut holder = Holder::new(&world.pool).await;
    sqlx::query("SELECT id FROM import_runs WHERE id = $1 FOR UPDATE")
        .bind(world.run)
        .fetch_one(&mut *holder.tx)
        .await
        .unwrap();
    let result = world.step().await.unwrap();
    assert_eq!(
        (result.units, result.wait_reason),
        (0, Some("busy")),
        "{result:?}"
    );
    assert!(result.wait_seconds >= 1);
    assert_eq!(state_name(&world.pool, world.run).await, "pending");
    assert_eq!(sprint_count(&world.pool, world.dest.id).await, 0);
    holder.release().await;

    world.settle().await;
    assert_eq!(state_name(&world.pool, world.run).await, "done");
    world.finish().await;
}

/// A step waits for the task only as long as its own deadline allows (this test is about a time
/// limit, so it uses a short one), then answers busy and the task goes on.
#[tokio::test]
async fn a_step_answers_busy_when_the_task_outlasts_its_deadline() {
    let world = world_with_sprints_to_do(18).await;
    let holder = Holder::project(&world.pool, world.dest.id).await;
    let short = StepLimits {
        work: Duration::from_secs(20),
        total: Duration::from_secs(2),
        claim: Duration::from_secs(90),
        attempt_spacing: Duration::ZERO,
        ..StepLimits::default()
    };
    let started = Instant::now();
    let result = run_step(
        &world.state,
        world.run,
        world.fx.user_id,
        &world.source(),
        &short,
    )
    .await
    .unwrap();
    assert!(started.elapsed() < Duration::from_secs(10));
    assert_eq!(
        (result.units, result.wait_reason),
        (0, Some("busy")),
        "{result:?}"
    );
    assert_eq!(state_name(&world.pool, world.run).await, "pending");

    // The task is still there: the project is released and it finishes by itself, and with it
    // the run: nobody steps again.
    holder.release().await;
    for _ in 0..500 {
        if world.run_status().await == "finished" {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(state_name(&world.pool, world.run).await, "done");
    assert_eq!(
        world.run_status().await,
        "finished",
        "the task that closed the last open work finished the run itself"
    );
    assert_eq!(sprints_of(&world.pool, world.run).await.2, 4);
    world.finish().await;
}

#[tokio::test]
async fn a_lane_with_one_connection_that_finds_the_run_locked_answers_busy() {
    let world = world_with_sprints_to_do(18).await;
    let holder = Holder::run(&world.pool, world.run).await;
    let url = std::env::var("DATABASE_URL").expect("DATABASE_URL");
    let one = sqlx::postgres::PgPoolOptions::new()
        .max_connections(1)
        .acquire_timeout(Duration::from_millis(500))
        .connect(&url)
        .await
        .unwrap();
    let result = run_step(
        &state_of(&one),
        world.run,
        world.fx.user_id,
        &world.source(),
        &limits(),
    )
    .await
    .unwrap();
    assert_eq!(
        (result.units, result.wait_reason),
        (0, Some("busy")),
        "{result:?}"
    );
    assert_eq!(state_name(&world.pool, world.run).await, "pending");
    holder.release().await;
    world.finish().await;
}

// ---- cancel -----------------------------------------------------------------------------------

async fn cancel(world: &World, expected: StatusCode) -> Value {
    json_request(
        &app_of(world),
        &world.fx.token,
        Method::POST,
        &format!("{}/cancel", run_path(&world.fx, world.run)),
        json!({}),
        expected,
    )
    .await
}

#[tokio::test]
async fn cancel_before_the_unit_leaves_every_sprint_alone() {
    let world = world_with_sprints_to_do(18).await;
    cancel(&world, StatusCode::OK).await;
    let result = world.step().await.unwrap();
    assert_eq!((result.status.as_str(), result.units), ("cancelled", 0));
    assert_eq!(sprint_count(&world.pool, world.dest.id).await, 0);
    assert_eq!(state_name(&world.pool, world.run).await, "pending");
    assert_eq!(board_filter(&world.pool, world.dest.id).await, json!({}));
    world.finish().await;
}

#[tokio::test]
async fn cancel_during_the_unit_is_refused_after_the_short_wait() {
    let world = world_with_sprints_to_do(18).await;
    let holder = Holder::project(&world.pool, world.dest.id).await;
    let lane = spawn_step(&world, limits());
    // The task holds the run and waits for the project.
    wait_until_blocked_by(&world.pool, holder.pid, 1).await;
    let refused = cancel(&world, StatusCode::CONFLICT).await;
    assert!(
        refused["error"]["message"]
            .as_str()
            .is_some_and(|m| m.contains("busy")),
        "{refused}"
    );
    assert_eq!(world.run_status().await, "importing");
    holder.release().await;
    lane.await.unwrap().unwrap();
    assert_eq!(state_name(&world.pool, world.run).await, "done");
    assert_eq!(world.run_status().await, "finished");
    world.finish().await;
}

#[tokio::test]
async fn cancel_after_the_unit_keeps_the_sprints() {
    let mut world = World::bare(21, |mock| configure(mock, true, quarters())).await;
    world.read(JiraApi::Cloud).await;
    world.start(false).await;
    // The run is open while the first long thread is read (held): the sprints are done.
    let held = ThreadHeld::start(&world).await;
    assert_eq!(state_name(&world.pool, world.run).await, "done");
    assert_eq!(world.run_status().await, "importing");
    let before = placement(&world.pool, world.dest.id).await;
    let sprints = sprint_rows(&world.pool, world.dest.id).await;
    assert!(!sprints.is_empty());
    cancel(&world, StatusCode::OK).await;
    held.release().await;
    assert_eq!(world.run_status().await, "cancelled");
    assert_eq!(state_name(&world.pool, world.run).await, "done");
    assert_eq!(sprint_rows(&world.pool, world.dest.id).await, sprints);
    assert_eq!(placement(&world.pool, world.dest.id).await, before);
    world.finish().await;
}

// ---- what happens to the sprints ------------------------------------------------------------

#[tokio::test]
async fn sprints_turned_off_after_the_start_are_skipped_with_the_reason() {
    let mut world = World::bare(18, |mock| configure(mock, true, quarters())).await;
    world.read(JiraApi::Cloud).await;
    world.start(false).await;
    assert_eq!(state_name(&world.pool, world.run).await, "pending");
    sqlx::query("UPDATE projects SET sprint_enabled = false WHERE id = $1")
        .bind(world.dest.id)
        .execute(&world.pool)
        .await
        .unwrap();
    world.settle().await;
    assert_eq!(
        sprints_of(&world.pool, world.run).await,
        ("skipped".to_string(), Some(DISABLED.to_string()), 0, 0)
    );
    assert_eq!(sprint_count(&world.pool, world.dest.id).await, 0);
    assert_eq!(world.run_status().await, "finished");
    assert!(placement(&world.pool, world.dest.id)
        .await
        .iter()
        .all(|row| row.1.is_none()));
    world.finish().await;
}

#[tokio::test]
async fn without_the_permission_at_the_start_no_sprint_is_imported() {
    let mut world = World::bare(18, |mock| configure(mock, true, quarters())).await;
    // An admin who may import but not manage sprints.
    sqlx::query("UPDATE workspace_members SET role = 'Admin' WHERE workspace_id = $1")
        .bind(world.fx.workspace_id)
        .execute(&world.pool)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO configuration_revisions (workspace_id, revision, configuration) VALUES ($1, 1, $2)",
    )
    .bind(world.fx.workspace_id)
    .bind(json!({"restrictions": {"Admin": ["manage_sprints"]}}))
    .execute(&world.pool)
    .await
    .unwrap();
    world.read(JiraApi::Cloud).await;
    world.start(false).await;
    assert_eq!(
        sprints_of(&world.pool, world.run).await.0,
        "skipped",
        "decided at the start"
    );
    world.settle().await;
    assert_eq!(
        sprints_of(&world.pool, world.run).await,
        ("skipped".to_string(), Some(FORBIDDEN.to_string()), 0, 0)
    );
    assert_eq!(sprint_count(&world.pool, world.dest.id).await, 0);
    assert_eq!(world.run_status().await, "finished");
    world.finish().await;
}

#[tokio::test]
async fn a_sprint_made_in_kanbrix_stays() {
    let mut world = World::bare(18, |mock| configure(mock, true, quarters())).await;
    world.read(JiraApi::Cloud).await;
    // A sprint of the project that Jira knows nothing of, with an issue in it that Jira says is
    // in no sprint (KEY-10), and a sprint-less issue elsewhere.
    let own: Uuid = sqlx::query_scalar(
        "INSERT INTO sprints (project_id, name, status) VALUES ($1, 'Made here', 'active') RETURNING id",
    )
    .bind(world.dest.id)
    .fetch_one(&world.pool)
    .await
    .unwrap();
    let existing = world.existing(10, Some("KEY-10"), "Backlog").await;
    sqlx::query("UPDATE issues SET sprint_id = $2 WHERE id = $1")
        .bind(existing)
        .bind(own)
        .execute(&world.pool)
        .await
        .unwrap();
    world.start(false).await;
    world.settle().await;
    assert_eq!(world.run_status().await, "finished");

    let sprint_of: Option<Uuid> = sqlx::query_scalar("SELECT sprint_id FROM issues WHERE id = $1")
        .bind(existing)
        .fetch_one(&world.pool)
        .await
        .unwrap();
    assert_eq!(
        sprint_of,
        Some(own),
        "an issue Jira puts in no sprint stays in a sprint made here"
    );
    let stays: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM sprints WHERE id = $1 AND status = 'active' AND external_id IS NULL",
    )
    .bind(own)
    .fetch_one(&world.pool)
    .await
    .unwrap();
    assert_eq!(stays, 1);
    world.finish().await;
}

#[tokio::test]
async fn the_run_shows_the_state_of_its_sprints() {
    let mut world = World::bare(18, |mock| configure(mock, true, quarters())).await;
    world.read(JiraApi::Cloud).await;
    let app = app_of(&world);
    let shown = get_run(&app, &world.fx, world.run).await["sprints"].clone();
    assert_eq!(shown["state"], "none");
    assert_eq!(shown["reason"], Value::Null);
    assert_eq!(shown["imported"], 0);
    world.start(false).await;
    let shown = get_run(&app, &world.fx, world.run).await["sprints"].clone();
    assert_eq!(
        shown,
        json!({"known": true, "active": 1, "planned": 1, "completed": 2, "unknown_issues": 0, "empty_issues": 1,
               "state": "pending", "reason": null, "imported": 0})
    );
    world.settle().await;
    let shown = get_run(&app, &world.fx, world.run).await["sprints"].clone();
    assert_eq!(
        shown,
        json!({"known": true, "active": 1, "planned": 1, "completed": 2, "unknown_issues": 0, "empty_issues": 1,
               "state": "done", "reason": null, "imported": 4})
    );
    world.finish().await;
}

// ---- errors -----------------------------------------------------------------------------------

#[tokio::test]
async fn a_deadlock_is_retried_and_nothing_is_recorded() {
    let world = world_with_sprints_to_do(18).await;
    // An issue that the unit puts in the active sprint.
    let issue: Uuid = sqlx::query_scalar(
        "SELECT issue_id FROM import_run_issues
         WHERE run_id = $1 AND sprint_ids = ARRAY['1'] ORDER BY seq LIMIT 1",
    )
    .bind(world.run)
    .fetch_one(&world.pool)
    .await
    .unwrap();
    // A second session holds that issue and then wants the run, which the unit holds: a cycle.
    let mut other = world.pool.begin().await.unwrap();
    let pid: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
        .fetch_one(&mut *other)
        .await
        .unwrap();
    sqlx::query("SELECT id FROM issues WHERE id = $1 FOR UPDATE")
        .bind(issue)
        .fetch_one(&mut *other)
        .await
        .unwrap();
    // The session that looks for a cycle first ends it, and ends itself: that is the unit, which
    // waits first and looks after its second. The other session does not look for
    // a long time, so the victim does not depend on how the two timers happen to fall.
    sqlx::query("SET LOCAL deadlock_timeout = '60s'")
        .execute(&mut *other)
        .await
        .unwrap();
    let lane = spawn_step(&world, limits());
    wait_until_blocked_by(&world.pool, pid, 1).await;
    let wants = sqlx::query("SELECT id FROM import_runs WHERE id = $1 FOR UPDATE")
        .bind(world.run)
        .fetch_one(&mut *other);
    // PostgreSQL ends the cycle by aborting the unit: only then does the other session get the run.
    tokio::time::timeout(Duration::from_secs(20), wants)
        .await
        .expect("the deadlock was never resolved")
        .expect("the unit must be the one that is aborted");
    // The other session still holds the run when the step tries again, so the step is told to
    // come back; it is not an error of the step.
    let answered = lane.await.unwrap();
    other.rollback().await.unwrap();
    assert!(
        answered
            .as_ref()
            .is_ok_and(|result| (result.units, result.wait_reason) == (0, Some("busy"))),
        "{answered:?}"
    );
    assert_eq!(
        sprints_of(&world.pool, world.run).await,
        ("pending".to_string(), None, 0, 0),
        "nothing was recorded"
    );
    assert_eq!(sprint_count(&world.pool, world.dest.id).await, 0);

    world.settle().await;
    assert_eq!(
        sprints_of(&world.pool, world.run).await,
        ("done".to_string(), None, 4, 0),
        "tried again, and the deadlock was not counted"
    );
    assert_eq!(world.run_status().await, "finished");
    world.finish().await;
}

#[tokio::test]
async fn a_sprint_that_cannot_be_stored_fails_at_once_and_the_run_still_finishes() {
    let world = world_with_sprints_to_do(18).await;
    sqlx::query(
        "UPDATE import_run_sprints SET name = '   ' WHERE run_id = $1 AND external_id = '2'",
    )
    .bind(world.run)
    .execute(&world.pool)
    .await
    .unwrap();
    world.settle().await;
    let (state, reason, imported, attempts) = sprints_of(&world.pool, world.run).await;
    assert_eq!(state, "failed");
    assert_eq!(reason.as_deref(), Some(REFUSED));
    assert_eq!(
        (imported, attempts),
        (0, 0),
        "at once: no attempts are counted"
    );
    assert_eq!(sprint_count(&world.pool, world.dest.id).await, 0);
    assert_eq!(world.run_status().await, "finished");
    assert_eq!(
        world.states().await.get("created"),
        Some(&18),
        "the issues are not undone"
    );
    assert!(placement(&world.pool, world.dest.id)
        .await
        .iter()
        .all(|row| row.1.is_none()));
    world.finish().await;
}

#[tokio::test]
async fn an_unexpected_failure_is_counted_and_fails_the_sprints_after_three_attempts() {
    let world = world_with_sprints_to_do(18).await;
    // A run of a source without an identity cannot place its sprints.
    sqlx::query("UPDATE import_runs SET source_id = NULL WHERE id = $1")
        .bind(world.run)
        .execute(&world.pool)
        .await
        .unwrap();
    world.settle().await;
    let (state, reason, imported, attempts) = sprints_of(&world.pool, world.run).await;
    assert_eq!(state, "failed");
    assert_eq!(reason.as_deref(), Some(GAVE_UP));
    assert_eq!((imported, attempts), (0, 3));
    assert_eq!(sprint_count(&world.pool, world.dest.id).await, 0);
    assert_eq!(world.run_status().await, "finished");
    assert_eq!(world.states().await.get("created"), Some(&18));
    world.finish().await;
}

#[tokio::test]
async fn the_unit_run_again_after_failed_is_set_back_to_pending_gives_the_right_result() {
    // What a single import of the same project makes of it.
    let single = World::bare(18, |mock| configure(mock, true, quarters())).await;
    import_at_once(&single).await;

    let world = world_with_sprints_to_do(18).await;
    sqlx::query(
        "UPDATE import_run_sprints SET name = '   ' WHERE run_id = $1 AND external_id = '2'",
    )
    .bind(world.run)
    .execute(&world.pool)
    .await
    .unwrap();
    world.settle().await;
    assert_eq!(state_name(&world.pool, world.run).await, "failed");
    assert_eq!(sprint_count(&world.pool, world.dest.id).await, 0);

    // The definition is right again and the sprints are set back to pending.
    sqlx::query(
        "UPDATE import_run_sprints SET name = 'Sprint 2' WHERE run_id = $1 AND external_id = '2'",
    )
    .bind(world.run)
    .execute(&world.pool)
    .await
    .unwrap();
    open_again(&world).await;
    world.settle().await;
    assert_eq!(
        sprints_of(&world.pool, world.run).await,
        ("done".to_string(), None, 4, 0)
    );
    assert_eq!(world.run_status().await, "finished");
    let after_failed = (
        sprint_rows(&world.pool, world.dest.id).await,
        placement(&world.pool, world.dest.id).await,
        board_filter(&world.pool, world.dest.id).await,
    );
    assert_eq!(
        after_failed.0,
        sprint_rows(&single.pool, single.dest.id).await
    );
    assert_eq!(
        after_failed.1,
        placement(&single.pool, single.dest.id).await
    );
    assert_eq!(
        after_failed.2,
        board_filter(&single.pool, single.dest.id).await
    );

    // And once more after `done`: nothing is made twice and nothing moves.
    open_again(&world).await;
    world.settle().await;
    assert_eq!(state_name(&world.pool, world.run).await, "done");
    assert_eq!(
        sprint_rows(&world.pool, world.dest.id).await,
        after_failed.0
    );
    assert_eq!(placement(&world.pool, world.dest.id).await, after_failed.1);
    assert_eq!(
        board_filter(&world.pool, world.dest.id).await,
        after_failed.2
    );
    assert_eq!(sprint_count(&world.pool, world.dest.id).await, 4);
    single.finish().await;
    world.finish().await;
}

// ---- the size -----------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "measures the sprints of 80,000 issues in 300 sprints; run by hand"]
async fn import_the_sprints_of_80000_issues_in_300_sprints() {
    let pool = test_pool().await;
    let state = state_of(&pool);
    let fx = super::support::fixture(&pool, "Owner").await;
    let dest = destination(&pool, &fx).await;
    let run = add_run_with(
        &pool,
        fx.workspace_id,
        "jira",
        "importing",
        "https://example.atlassian.net",
        None,
    )
    .await;
    sqlx::query(
        "UPDATE import_runs SET project_id = $2, started_by = $3, sprints_state = 'pending',
             import_sprints = true, sprint_field = $4, sprint_field_known = true
         WHERE id = $1",
    )
    .bind(run)
    .bind(dest.id)
    .bind(fx.user_id)
    .bind(SPRINT_FIELD)
    .execute(&pool)
    .await
    .unwrap();
    let done: Uuid =
        sqlx::query_scalar("SELECT id FROM issue_statuses WHERE project_id = $1 AND name = 'Done'")
            .bind(dest.id)
            .fetch_one(&pool)
            .await
            .unwrap();
    let backlog: Uuid = sqlx::query_scalar(
        "SELECT id FROM issue_statuses WHERE project_id = $1 AND name = 'Backlog'",
    )
    .bind(dest.id)
    .fetch_one(&pool)
    .await
    .unwrap();
    let source: String = sqlx::query_scalar("SELECT source_id FROM import_runs WHERE id = $1")
        .bind(run)
        .fetch_one(&pool)
        .await
        .unwrap();
    // Issue g is in sprint g % 300 + 1; every third issue is finished.
    sqlx::query(
        "INSERT INTO issues (project_id, issue_number, title, status_id, reporter_id,
                             external_id, external_source)
         SELECT $1, g, 'Issue ' || g, CASE WHEN g % 3 = 2 THEN $2 ELSE $3 END, $4, 'KEY-' || g, $5
         FROM generate_series(1, 80000) g",
    )
    .bind(dest.id)
    .bind(done)
    .bind(backlog)
    .bind(fx.user_id)
    .bind(&source)
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO import_run_issues (run_id, seq, source_issue_id, external_id, state, issue_id,
                                        sprint_ids)
         SELECT $1, i.issue_number, (100000 + i.issue_number)::text, i.external_id, 'created', i.id,
                ARRAY[(i.issue_number % 300 + 1)::text]
         FROM issues i WHERE i.project_id = $2",
    )
    .bind(run)
    .bind(dest.id)
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO import_run_sprints (run_id, external_id, name, status, start_date, end_date, seq)
         SELECT $1, g::text, 'Sprint ' || g,
                CASE g % 3 WHEN 0 THEN 'completed' WHEN 1 THEN 'active' ELSE 'planned' END,
                now() - make_interval(days => 300 - g), now() - make_interval(days => 299 - g), g
         FROM generate_series(1, 300) g",
    )
    .bind(run)
    .execute(&pool)
    .await
    .unwrap();

    let mock = MockJira::new(1).await;
    let started = Instant::now();
    let mut steps = 0;
    loop {
        steps += 1;
        run_step(
            &state,
            run,
            fx.user_id,
            &mock.source(JiraApi::Cloud),
            &limits(),
        )
        .await
        .unwrap();
        if state_name(&pool, run).await != "pending" {
            break;
        }
        assert!(steps < 100, "the sprints were never imported");
    }
    let took = started.elapsed();
    println!("the sprints of 80,000 issues in 300 sprints: {took:?} in {steps} step(s)");
    assert_eq!(
        sprints_of(&pool, run).await,
        ("done".to_string(), None, 300, 0)
    );
    assert_eq!(sprint_count(&pool, dest.id).await, 300);
    let (placed, in_completed): (i64, i64) = sqlx::query_as(
        "SELECT count(*) FILTER (WHERE i.sprint_id IS NOT NULL),
                count(*) FILTER (WHERE s.status = 'completed')
         FROM issues i LEFT JOIN sprints s ON s.id = i.sprint_id WHERE i.project_id = $1",
    )
    .bind(dest.id)
    .fetch_one(&pool)
    .await
    .unwrap();
    // Unfinished issues of the 100 completed sprints went back; the finished ones stayed.
    assert!(
        placed > 0 && in_completed > 0 && in_completed < placed,
        "{placed} {in_completed}"
    );
    super::support::cleanup(&pool, &[fx]).await;
}

// ---- sprints of a run that is imported again -------------------------------------------------

/// Every issue is in sprint 1, which is active.
fn all_in_the_first_sprint() -> SprintRule {
    rule(|_| Spr::In(vec![(1, "active")]))
}

#[tokio::test]
async fn a_known_empty_sprint_field_takes_the_issues_out_of_the_sprints_they_were_imported_into() {
    let mut world = World::bare(3, |mock| configure(mock, true, all_in_the_first_sprint())).await;
    import_by_run(&mut world, JiraApi::Cloud).await;
    let placed = placement(&world.pool, world.dest.id).await;
    assert!(
        placed.iter().all(|row| row.1.as_deref() == Some("1")),
        "{placed:?}"
    );
    // Jira now says, for every issue, that it is in no sprint.
    world
        .mock
        .set(|s| s.sprints = Some(rule(|_| Spr::In(vec![]))));
    import_by_run(&mut world, JiraApi::Cloud).await;
    assert_eq!(
        placement(&world.pool, world.dest.id).await,
        [
            ("KEY-1".to_string(), None, None),
            ("KEY-2".to_string(), None, None),
            ("KEY-3".to_string(), None, None),
        ],
        "the field is known and empty, so the issues leave the sprint"
    );
    assert_eq!(state_name(&world.pool, world.run).await, "done");
    world.finish().await;
}

#[tokio::test]
async fn an_issue_that_was_archived_before_the_sprints_are_placed_is_left_alone() {
    let world = world_with_sprints_to_do(12).await;
    let archived: Uuid = sqlx::query_scalar(
        "UPDATE issues SET archived_at = now() WHERE project_id = $1 AND external_id = 'KEY-5'
         RETURNING id",
    )
    .bind(world.dest.id)
    .fetch_one(&world.pool)
    .await
    .unwrap();
    world.settle().await;
    assert_eq!(state_name(&world.pool, world.run).await, "done");
    let placed = placement(&world.pool, world.dest.id).await;
    let five = placed.iter().find(|row| row.0 == "KEY-5").unwrap();
    assert_eq!(
        (five.1.clone(), five.2.clone()),
        (None, None),
        "KEY-5 is in no sprint"
    );
    assert!(
        placed
            .iter()
            .filter(|row| row.0 != "KEY-5")
            .any(|row| row.1.is_some()),
        "the others are placed"
    );
    let touched: bool =
        sqlx::query_scalar("SELECT sprint_id IS NOT NULL FROM issues WHERE id = $1")
            .bind(archived)
            .fetch_one(&world.pool)
            .await
            .unwrap();
    assert!(!touched);
    world.finish().await;
}

#[tokio::test]
async fn an_edit_that_archives_an_issue_does_not_wait_for_the_project_the_sprint_unit_holds() {
    let world = world_with_sprints_to_do(12).await;
    // KEY-4 is in the active sprint. An editor holds it as the editor of issues does; the unit
    // waits for it, holding the project.
    let issue: Uuid =
        sqlx::query_scalar("SELECT id FROM issues WHERE project_id = $1 AND external_id = 'KEY-4'")
            .bind(world.dest.id)
            .fetch_one(&world.pool)
            .await
            .unwrap();
    let mut editor = Holder::new(&world.pool).await;
    sqlx::query("SELECT id FROM issues WHERE id = $1 FOR UPDATE")
        .bind(issue)
        .fetch_one(&mut *editor.tx)
        .await
        .unwrap();
    let lane = spawn_step(&world, limits());
    wait_until_blocked_by(&world.pool, editor.pid, 1).await;
    // Archiving writes a row of the history of the issue, which references the project. If the
    // two wait for each other, the editor is the one that PostgreSQL ends: it looks first.
    sqlx::query("SET LOCAL deadlock_timeout = '10ms'")
        .execute(&mut *editor.tx)
        .await
        .unwrap();
    let edit = sqlx::query("UPDATE issues SET archived_at = now() WHERE id = $1")
        .bind(issue)
        .execute(&mut *editor.tx)
        .await;
    assert!(edit.is_ok(), "the edit was chosen as the victim: {edit:?}");
    editor.tx.commit().await.unwrap();
    let result = lane.await.unwrap();
    assert!(result.is_ok(), "the unit was the victim: {result:?}");
    world.settle().await;
    assert_eq!(state_name(&world.pool, world.run).await, "done");
    world.finish().await;
}

// ---- people who edit issues while the sprints are placed ---------------------------------------

/// A sprint that an earlier import made for Jira's sprint `external`.
async fn imported_sprint(world: &World, external: &str, status: &str) -> Uuid {
    sqlx::query_scalar(
        "INSERT INTO sprints (project_id, external_source, external_id, name, status)
         VALUES ($1, $2, $3, 'Sprint ' || $3, $4) RETURNING id",
    )
    .bind(world.dest.id)
    .bind(world.source_id().await)
    .bind(external)
    .bind(status)
    .fetch_one(&world.pool)
    .await
    .unwrap()
}

async fn issue_by_key(world: &World, key: &str) -> Uuid {
    sqlx::query_scalar("SELECT id FROM issues WHERE project_id = $1 AND external_id = $2")
        .bind(world.dest.id)
        .bind(key)
        .fetch_one(&world.pool)
        .await
        .unwrap()
}

/// An editor that holds the issue, as the request that edits one does.
async fn editor_of(world: &World, issue: Uuid) -> Holder {
    let mut editor = Holder::new(&world.pool).await;
    sqlx::query("SELECT id FROM issues WHERE id = $1 FOR UPDATE")
        .bind(issue)
        .fetch_one(&mut *editor.tx)
        .await
        .unwrap();
    editor
}

/// The unit waits for `issue`; its editor then puts it in `sprint`, and would be the one
/// PostgreSQL ends if the two waited for each other.
async fn assign_while_the_unit_waits(world: &World, issue: Uuid, sprint: Uuid) {
    let mut editor = editor_of(world, issue).await;
    let lane = spawn_step(world, limits());
    wait_until_blocked_by(&world.pool, editor.pid, 1).await;
    sqlx::query("SET LOCAL deadlock_timeout = '10ms'")
        .execute(&mut *editor.tx)
        .await
        .unwrap();
    let edit = sqlx::query("UPDATE issues SET sprint_id = $2 WHERE id = $1")
        .bind(issue)
        .bind(sprint)
        .execute(&mut *editor.tx)
        .await;
    assert!(edit.is_ok(), "the edit was chosen as the victim: {edit:?}");
    editor.tx.commit().await.unwrap();
    let result = lane.await.unwrap();
    assert!(result.is_ok(), "the unit was the victim: {result:?}");
    world.settle().await;
    assert_eq!(state_name(&world.pool, world.run).await, "done");
}

#[tokio::test]
async fn an_edit_that_assigns_a_sprint_does_not_wait_for_a_sprint_the_unit_holds() {
    let world = world_with_sprints_to_do(12).await;
    let sprint = imported_sprint(&world, "1", "active").await;
    let issue = issue_by_key(&world, "KEY-4").await;
    assign_while_the_unit_waits(&world, issue, sprint).await;
    let placed = placement(&world.pool, world.dest.id).await;
    let four = placed.iter().find(|row| row.0 == "KEY-4").unwrap();
    assert_eq!(four.1.as_deref(), Some("1"));
    world.finish().await;
}

#[tokio::test]
async fn an_edit_of_an_issue_in_a_sprint_that_ends_does_not_wait_for_a_sprint_the_unit_holds() {
    let world = world_with_sprints_to_do(12).await;
    let active = imported_sprint(&world, "1", "active").await;
    // Jira has closed sprint 2. Here it still runs, and holds an unfinished issue of people.
    let ending = imported_sprint(&world, "2", "active").await;
    let own = world.existing(900, None, "Backlog").await;
    sqlx::query("UPDATE issues SET sprint_id = $2 WHERE id = $1")
        .bind(own)
        .bind(ending)
        .execute(&world.pool)
        .await
        .unwrap();
    assign_while_the_unit_waits(&world, own, active).await;
    let sprint_of: Option<Uuid> = sqlx::query_scalar("SELECT sprint_id FROM issues WHERE id = $1")
        .bind(own)
        .fetch_one(&world.pool)
        .await
        .unwrap();
    assert_eq!(sprint_of, Some(active), "it keeps what the edit gave it");
    world.finish().await;
}

#[tokio::test]
async fn an_issue_that_enters_an_ending_sprint_while_the_unit_waits_for_it_returns_to_the_backlog()
{
    let world = world_with_sprints_to_do(12).await;
    let ending = imported_sprint(&world, "2", "active").await;
    let own = world.existing(900, None, "Backlog").await;
    let first = editor_of(&world, issue_by_key(&world, "KEY-4").await).await;
    let lane = spawn_step(&world, limits());
    wait_until_blocked_by(&world.pool, first.pid, 1).await;
    // The unit has looked for the issues of the sprint. Now one enters it.
    let mut second = editor_of(&world, own).await;
    let enters = sqlx::query("UPDATE issues SET sprint_id = $2 WHERE id = $1")
        .bind(own)
        .bind(ending)
        .execute(&mut *second.tx);
    tokio::time::timeout(Duration::from_secs(20), enters)
        .await
        .expect("the unit holds a sprint while it waits for an issue")
        .unwrap();
    first.release().await;
    wait_until_blocked_by(&world.pool, second.pid, 1).await;
    second.tx.commit().await.unwrap();
    lane.await.unwrap().unwrap();
    world.settle().await;
    assert_eq!(state_name(&world.pool, world.run).await, "done");
    let sprint_of: Option<Uuid> = sqlx::query_scalar("SELECT sprint_id FROM issues WHERE id = $1")
        .bind(own)
        .fetch_one(&world.pool)
        .await
        .unwrap();
    assert_eq!(
        sprint_of, None,
        "an unfinished issue leaves a sprint that ends"
    );
    world.finish().await;
}

/// The issues the unit has recorded as placed, by key.
async fn recorded_as_placed(world: &World) -> Vec<String> {
    let mut keys: Vec<String> = sqlx::query_scalar(
        "SELECT external_id FROM import_run_issues WHERE run_id = $1 AND sprints_placed",
    )
    .bind(world.run)
    .fetch_all(&world.pool)
    .await
    .unwrap();
    keys.sort();
    keys
}

/// KEY-5 is finished and in sprint 2, which is completed here and in Jira. `change` is what its
/// editor does to it while the unit waits for it. What the unit then makes of the issue: its
/// sprint, and whether it is recorded as placed.
async fn changed_while_the_unit_waits(change: &'static str) -> (Option<Uuid>, bool) {
    let world = world_with_sprints_to_do(12).await;
    imported_sprint(&world, "2", "completed").await;
    let issue = issue_by_key(&world, "KEY-5").await;
    sqlx::query("UPDATE issues SET status_id = $2 WHERE id = $1")
        .bind(issue)
        .bind(world.column("Done").await)
        .execute(&world.pool)
        .await
        .unwrap();
    let other = destination_keyed(&world.pool, &world.fx, "OTHER").await;
    let to: Uuid = match change {
        "status" => world.column("Backlog").await,
        "project" => column_of(&world.pool, other.id, "Done").await,
        _ => Uuid::nil(),
    };
    let mut editor = editor_of(&world, issue).await;
    let lane = spawn_step(&world, limits());
    wait_until_blocked_by(&world.pool, editor.pid, 1).await;
    let sql = match change {
        "archive" => "UPDATE issues SET archived_at = now() WHERE id = $1 AND $2 IS NOT NULL AND $3 IS NOT NULL",
        "status" => "UPDATE issues SET status_id = $2 WHERE id = $1 AND $3 IS NOT NULL",
        "project" => "UPDATE issues SET status_id = $2, project_id = $3 WHERE id = $1",
        other => panic!("{other}"),
    };
    sqlx::query(sql)
        .bind(issue)
        .bind(to)
        .bind(other.id)
        .execute(&mut *editor.tx)
        .await
        .unwrap();
    editor.tx.commit().await.unwrap();
    lane.await.unwrap().unwrap();
    world.settle().await;
    assert_eq!(state_name(&world.pool, world.run).await, "done");
    let sprint: Option<Uuid> = sqlx::query_scalar("SELECT sprint_id FROM issues WHERE id = $1")
        .bind(issue)
        .fetch_one(&world.pool)
        .await
        .unwrap();
    let placed = recorded_as_placed(&world).await;
    assert!(placed.len() >= 11, "the others are placed: {placed:?}");
    let recorded = placed.contains(&"KEY-5".to_string());
    world.finish().await;
    (sprint, recorded)
}

#[tokio::test]
async fn an_issue_archived_while_the_unit_waits_for_it_gets_no_sprint() {
    assert_eq!(changed_while_the_unit_waits("archive").await, (None, false));
}

#[tokio::test]
async fn an_issue_moved_to_another_project_while_the_unit_waits_for_it_gets_no_sprint() {
    assert_eq!(changed_while_the_unit_waits("project").await, (None, false));
}

#[tokio::test]
async fn an_issue_reopened_while_the_unit_waits_for_it_does_not_go_to_a_completed_sprint() {
    assert_eq!(changed_while_the_unit_waits("status").await, (None, true));
}
