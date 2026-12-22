//! Import runs: issue numbers. A run never changes the number of an existing issue, says which
//! new issues did not get the number of their key, and keeps a renumbering out while it may still
//! create issues on the numbers it has planned.
//!
//! Jira is a loopback mock with the issues `KEY-1` to `KEY-n`, listed newest first.

use super::support::{
    cleanup, json_request,
    mock_jira::{LabelRule, Settings},
    wait_until_blocked_by,
};
use super::sync_runs_issues_test::{app_of, World};
use super::sync_runs_step_test::{drive, get_run, run_path};
use axum::http::{Method, StatusCode};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::sync::Arc;
use uuid::Uuid;

const UNFINISHED: &str =
    "An import into this project has not finished. Finish or stop it, then renumber.";

/// Every row of a section of the report, in pages of `limit`.
async fn section(world: &World, name: &str, limit: i64) -> Vec<Value> {
    let app = app_of(world);
    let (mut rows, mut after) = (Vec::new(), String::new());
    loop {
        let page = json_request(
            &app,
            &world.fx.token,
            Method::GET,
            &format!(
                "{}/report?section={name}&limit={limit}{after}",
                run_path(&world.fx, world.run)
            ),
            json!({}),
            StatusCode::OK,
        )
        .await;
        rows.extend(page["rows"].as_array().unwrap().iter().cloned());
        match page["next"].as_str() {
            Some(next) => after = format!("&after={next}"),
            None => return rows,
        }
    }
}

async fn collision_count(world: &World) -> Value {
    get_run(&app_of(world), &world.fx, world.run).await["number_collision_count"].clone()
}

/// The number of every issue of the destination by its Jira key, or its title when it has none.
async fn numbers(world: &World) -> BTreeMap<String, i32> {
    sqlx::query_as::<_, (String, i32)>(
        "SELECT COALESCE(external_id, title), issue_number FROM issues WHERE project_id = $1",
    )
    .bind(world.dest.id)
    .fetch_all(&world.pool)
    .await
    .unwrap()
    .into_iter()
    .collect()
}

async fn id_of(world: &World, key: &str) -> Uuid {
    sqlx::query_scalar("SELECT id FROM issues WHERE project_id = $1 AND external_id = $2")
        .bind(world.dest.id)
        .bind(key)
        .fetch_one(&world.pool)
        .await
        .unwrap()
}

fn of(entries: &[(&str, i32)]) -> BTreeMap<String, i32> {
    entries
        .iter()
        .map(|(name, number)| (name.to_string(), *number))
        .collect()
}

fn renumber_path(world: &World) -> String {
    format!(
        "/api/v1/workspaces/{}/projects/{}/renumber",
        world.fx.workspace_id, world.dest.id
    )
}

async fn preview(world: &World) -> Value {
    json_request(
        &app_of(world),
        &world.fx.token,
        Method::GET,
        &renumber_path(world),
        json!({}),
        StatusCode::OK,
    )
    .await
}

/// Posts the plan of a preview taken now, and expects this answer.
async fn renumber(world: &World, expected: StatusCode) -> Value {
    let plan = preview(world).await["plan_id"].clone();
    json_request(
        &app_of(world),
        &world.fx.token,
        Method::POST,
        &renumber_path(world),
        json!({ "plan_id": plan }),
        expected,
    )
    .await
}

#[tokio::test]
async fn a_collision_in_a_run_is_counted_reported_and_a_merge_event_reaches_the_holder() {
    let world = World::ready(3).await;
    let holder = world.existing(2, None, "Backlog").await;
    world.start(false).await;
    world.settle().await;
    assert_eq!(world.run_status().await, "finished");

    assert_eq!(
        numbers(&world).await,
        of(&[("Existing 2", 2), ("KEY-1", 1), ("KEY-2", 4), ("KEY-3", 3)])
    );
    assert_eq!(world.counter().await, 4);
    assert_eq!(collision_count(&world).await, 1);
    let imported = id_of(&world, "KEY-2").await;
    assert_eq!(
        section(&world, "number_collisions", 1000).await,
        [
            json!({"row": 2, "external_id": "KEY-2", "issue_id": imported,
                "requested_number": 2, "assigned_number": 4})
        ]
    );

    let token = format!("git-{}", world.fx.workspace_id);
    sqlx::query("INSERT INTO integration_settings(workspace_id, token_hash) VALUES($1, $2)")
        .bind(world.fx.workspace_id)
        .bind(kanbrix_api::common::auth::hash_token(&token))
        .execute(&world.pool)
        .await
        .unwrap();
    let answer = json_request(
        &app_of(&world),
        &token,
        Method::POST,
        &format!(
            "/api/v1/workspaces/{}/integrations/git-webhook",
            world.fx.workspace_id
        ),
        json!({"action": "closed", "pull_request": {
            "title": "KEY-2: fix", "merged": true, "html_url": "https://example.test/pull/1",
        }}),
        StatusCode::OK,
    )
    .await;
    assert_eq!(answer["linked_issues"], json!(["KEY-2"]));
    let commented: Vec<Uuid> = sqlx::query_scalar(
        "SELECT issue_id FROM comments WHERE body LIKE 'Git PR%' AND issue_id = ANY($1)",
    )
    .bind(vec![holder, imported])
    .fetch_all(&world.pool)
    .await
    .unwrap();
    assert_eq!(commented, [holder]);
    world.finish().await;
}

#[tokio::test]
async fn the_collisions_of_a_run_are_paged_by_row() {
    let world = World::ready(9).await;
    for number in [2, 5, 8] {
        world.existing(number, None, "Backlog").await;
    }
    world.start(false).await;
    world.settle().await;
    assert_eq!(collision_count(&world).await, 3);
    let rows: Vec<(i64, i64)> = section(&world, "number_collisions", 2)
        .await
        .iter()
        .map(|row| {
            (
                row["row"].as_i64().unwrap(),
                row["requested_number"].as_i64().unwrap(),
            )
        })
        .collect();
    assert_eq!(rows, [(2, 8), (5, 5), (8, 2)]);
    world.finish().await;
}

#[tokio::test]
async fn a_run_does_not_reuse_the_number_of_an_issue_moved_to_another_project() {
    let world = World::ready(3).await;
    let moved = world.existing(2, None, "Backlog").await;
    let (other_project, other_status): (Uuid, Uuid) =
        sqlx::query_as("SELECT project_id, status_id FROM issues WHERE id = $1")
            .bind(world.fx.issue_id)
            .fetch_one(&world.pool)
            .await
            .unwrap();
    // The fixture's issue 1 did not go through the counter.
    sqlx::query("UPDATE projects SET issue_counter = 1 WHERE id = $1")
        .bind(other_project)
        .execute(&world.pool)
        .await
        .unwrap();
    json_request(
        &app_of(&world),
        &world.fx.token,
        Method::POST,
        &format!("/api/v1/issues/{moved}/move"),
        json!({"target_project_id": other_project, "target_status_id": other_status}),
        StatusCode::OK,
    )
    .await;

    world.start(false).await;
    world.settle().await;
    // Commits and links that name KEY-2 mean the issue that was moved.
    assert_eq!(
        numbers(&world).await,
        of(&[("KEY-1", 1), ("KEY-2", 4), ("KEY-3", 3)])
    );
    let rows = section(&world, "number_collisions", 1000).await;
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(rows[0]["requested_number"], 2);
    world.finish().await;
}

#[tokio::test]
async fn a_number_given_up_by_renumbering_goes_to_its_jira_issue_in_a_run() {
    let world = World::ready(3).await;
    // An earlier import that collided left KEY-7 on number 2.
    world.existing(2, Some("KEY-7"), "Backlog").await;
    renumber(&world, StatusCode::OK).await;
    world.start(false).await;
    world.settle().await;
    assert_eq!(
        numbers(&world).await,
        of(&[("KEY-1", 1), ("KEY-2", 2), ("KEY-3", 3), ("KEY-7", 7)])
    );
    assert_eq!(collision_count(&world).await, 0);
    world.finish().await;
}

#[tokio::test]
async fn a_retry_reports_each_collision_once() {
    let world = World::ready_with(12, |mock| {
        mock.set(|s: &mut Settings| {
            let rule: LabelRule = Arc::new(|n| if n == 9 { vec!["x".repeat(65)] } else { vec![] });
            s.labels = Some(rule);
        })
    })
    .await;
    world.existing(3, None, "Backlog").await;
    world.existing(9, None, "Backlog").await;
    world.start(false).await;
    world.settle().await;
    assert_eq!(world.states().await.get("failed"), Some(&1));
    // The row that failed wanted a taken number too, but it created nothing.
    assert_eq!(collision_count(&world).await, 1);

    world.mock.set(|s| s.labels = None);
    let path = format!("{}/retry", run_path(&world.fx, world.run));
    json_request(
        &app_of(&world),
        &world.fx.token,
        Method::POST,
        &path,
        json!({}),
        StatusCode::OK,
    )
    .await;
    // The retried run has not planned a number yet: it does not stand in the way.
    renumber(&world, StatusCode::OK).await;
    drive(&world.state, world.run, &world.source(), "ready").await;
    world.start(false).await;
    world.settle().await;
    assert_eq!(world.run_status().await, "finished");

    assert_eq!(collision_count(&world).await, 2);
    let requested: Vec<i64> = section(&world, "number_collisions", 1000)
        .await
        .iter()
        .map(|row| row["requested_number"].as_i64().unwrap())
        .collect();
    assert_eq!(requested, [9, 3], "KEY-9 is row 4, KEY-3 row 10");
    world.finish().await;
}

#[tokio::test]
async fn renumbering_is_refused_while_a_run_has_not_finished_and_works_after_it() {
    let world = World::ready(3).await;
    world.existing(5, Some("KEY-20"), "Backlog").await;
    // A run that has not started has planned nothing.
    assert_eq!(preview(&world).await["moves"].as_array().unwrap().len(), 1);
    world.start(false).await;

    let before = numbers(&world).await;
    let refused = renumber(&world, StatusCode::BAD_REQUEST).await;
    assert_eq!(refused["error"]["message"], UNFINISHED);
    assert_eq!(numbers(&world).await, before);
    assert_eq!(preview(&world).await["moves"].as_array().unwrap().len(), 1);

    world.settle().await;
    assert_eq!(world.run_status().await, "finished");
    renumber(&world, StatusCode::OK).await;
    assert_eq!(numbers(&world).await["KEY-20"], 20);
    world.finish().await;
}

#[tokio::test]
async fn renumbering_works_after_a_run_was_stopped() {
    let world = World::ready(3).await;
    world.existing(5, Some("KEY-20"), "Backlog").await;
    world.start(false).await;
    renumber(&world, StatusCode::BAD_REQUEST).await;
    json_request(
        &app_of(&world),
        &world.fx.token,
        Method::POST,
        &format!("{}/cancel", run_path(&world.fx, world.run)),
        json!({}),
        StatusCode::OK,
    )
    .await;
    renumber(&world, StatusCode::OK).await;
    assert_eq!(numbers(&world).await["KEY-20"], 20);
    world.finish().await;
}

#[tokio::test]
async fn a_renumbering_that_waits_for_a_start_is_refused() {
    let world = World::ready(3).await;
    world.existing(5, Some("KEY-20"), "Backlog").await;
    let plan = preview(&world).await["plan_id"].clone();

    let mut holder = world.pool.begin().await.unwrap();
    let pid: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
        .fetch_one(&mut *holder)
        .await
        .unwrap();
    sqlx::query("SELECT id FROM projects WHERE id = $1 FOR UPDATE")
        .bind(world.dest.id)
        .fetch_one(&mut *holder)
        .await
        .unwrap();
    let start = tokio::spawn({
        let (state, run, user, request) = (
            world.state.clone(),
            world.run,
            world.fx.user_id,
            world.dest.request(),
        );
        async move {
            let wait = std::time::Duration::from_secs(30);
            kanbrix_api::domain::workspaces::import_runs::start::start_run(
                &state, run, user, request, wait,
            )
            .await
        }
    });
    wait_until_blocked_by(&world.pool, pid, 1).await;
    let post = tokio::spawn({
        let (app, token, path) = (
            app_of(&world),
            world.fx.token.clone(),
            renumber_path(&world),
        );
        async move {
            json_request(
                &app,
                &token,
                Method::POST,
                &path,
                json!({ "plan_id": plan }),
                StatusCode::BAD_REQUEST,
            )
            .await
        }
    });
    wait_until_blocked_by(&world.pool, pid, 2).await;
    holder.rollback().await.unwrap();
    start.await.unwrap().unwrap();
    assert_eq!(post.await.unwrap()["error"]["message"], UNFINISHED);
    cleanup(&world.pool, &[world.fx]).await;
}

#[tokio::test]
async fn a_start_that_waits_for_a_renumbering_plans_on_the_new_numbers() {
    let world = World::ready(3).await;
    // KEY-7 is on the number KEY-2 wants: renumbering takes it to 7.
    let moving = world.existing(2, Some("KEY-7"), "Backlog").await;
    let plan = preview(&world).await["plan_id"].clone();

    // The renumbering takes the project and then waits for the issue it has to move.
    let mut holder = world.pool.begin().await.unwrap();
    let pid: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
        .fetch_one(&mut *holder)
        .await
        .unwrap();
    sqlx::query("SELECT id FROM issues WHERE id = $1 FOR UPDATE")
        .bind(moving)
        .fetch_one(&mut *holder)
        .await
        .unwrap();
    let post = tokio::spawn({
        let (app, token, path) = (
            app_of(&world),
            world.fx.token.clone(),
            renumber_path(&world),
        );
        async move {
            json_request(
                &app,
                &token,
                Method::POST,
                &path,
                json!({ "plan_id": plan }),
                StatusCode::OK,
            )
            .await
        }
    });
    wait_until_blocked_by(&world.pool, pid, 1).await;
    let start = tokio::spawn({
        let (state, run, user, request) = (
            world.state.clone(),
            world.run,
            world.fx.user_id,
            world.dest.request(),
        );
        async move {
            let wait = std::time::Duration::from_secs(30);
            kanbrix_api::domain::workspaces::import_runs::start::start_run(
                &state, run, user, request, wait,
            )
            .await
        }
    });
    wait_until_blocked_by(&world.pool, pid, 2).await;
    holder.rollback().await.unwrap();
    post.await.unwrap();
    start.await.unwrap().unwrap();
    world.settle().await;

    assert_eq!(
        numbers(&world).await,
        of(&[("KEY-1", 1), ("KEY-2", 2), ("KEY-3", 3), ("KEY-7", 7)])
    );
    assert_eq!(collision_count(&world).await, 0);
    world.finish().await;
}
