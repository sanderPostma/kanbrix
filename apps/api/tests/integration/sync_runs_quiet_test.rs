//! Import runs are quiet: they create no webhook event, no automation event and no notification,
//! while the single import and everything else a person does still do.
//!
//! The workspace of every test has a webhook subscription for every event, a webhook destination,
//! an automation for each trigger, and a member who is the assignee of some imported issues and
//! would be told about them. Where the order of two sessions matters, a lock held in the database
//! and PostgreSQL's own report of who is blocked take the place of sleeping. Every test that
//! stores a file holds a scratch storage directory of its own.

use super::support::{
    add_session, cleanup, fixture, json_request,
    mock_jira::{MockJira, Settings, SPRINT_FIELD},
    test_pool, test_router, wait_until_blocked_by, Fixture, ScratchStorage,
};
use super::sync_runs_comments_test::{quick, settle_with};
use super::sync_runs_issues_test::{app_of, pool_of, Holder, World};
use super::sync_runs_start_test::{destination, destination_keyed};
use super::sync_runs_step_test::{limits, state_of};
use axum::http::{Method, StatusCode};
use kanbrix_api::domain::workspaces::import_runs::run_step;
use kanbrix_api::domain::workspaces::jira_source::JiraApi;
use serde_json::json;
use sqlx::{postgres::PgListener, PgPool};
use std::time::Duration;
use uuid::Uuid;

// ---- the workspace that would be told ----------------------------------------------------------

/// What the workspace has received: events for webhooks, events for automations, and the
/// notifications of the member whom the issues are assigned to.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
struct Outgoing {
    webhooks: i64,
    automations: i64,
    notifications: i64,
}

/// A member named like the Jira person `acc-1` ("John Roe", whose email Jira hides), so that the
/// issues of that person are assigned to this member. Returns the member.
async fn subscribe(pool: &PgPool, fx: &Fixture) -> Uuid {
    let member = Uuid::new_v4();
    sqlx::query("INSERT INTO users(id, name, email, password_hash) VALUES ($1, 'John Roe', $2, 'test-hash')")
        .bind(member)
        .bind(format!("{member}@quiet-test.invalid"))
        .execute(pool)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO workspace_members(workspace_id, user_id, role) VALUES ($1, $2, 'Member')",
    )
    .bind(fx.workspace_id)
    .bind(member)
    .execute(pool)
    .await
    .unwrap();
    // A webhook for every event, delivered to the destination of the workspace and to one that a
    // person added, and the member is told.
    sqlx::query(
        "INSERT INTO integration_settings (workspace_id, events, destination, notify_assignee)
         VALUES ($1, ARRAY['issue.created', 'issue.status_changed', 'issue.due'],
                 'https://hooks.example.test/in', true)
         ON CONFLICT (workspace_id) DO UPDATE
         SET events = EXCLUDED.events, destination = EXCLUDED.destination,
             notify_assignee = EXCLUDED.notify_assignee",
    )
    .bind(fx.workspace_id)
    .execute(pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO workspace_webhook_destinations (workspace_id, name, url)
         VALUES ($1, 'Chat', 'https://chat.example.test/hook')",
    )
    .bind(fx.workspace_id)
    .execute(pool)
    .await
    .unwrap();
    // An automation for every trigger.
    for trigger in ["issue.created", "issue.status_changed"] {
        sqlx::query(
            "INSERT INTO workspace_automation_rules
                 (workspace_id, name, trigger, action_type, action_config)
             VALUES ($1, $2, $3, 'webhook', '{}'::jsonb)",
        )
        .bind(fx.workspace_id)
        .bind(format!("Rule for {trigger}"))
        .bind(trigger)
        .execute(pool)
        .await
        .unwrap();
    }
    member
}

async fn outgoing(pool: &PgPool, fx: &Fixture, member: Uuid) -> Outgoing {
    let count = |sql: &'static str, id: Uuid| async move {
        sqlx::query_scalar::<_, i64>(sql)
            .bind(id)
            .fetch_one(pool)
            .await
            .unwrap()
    };
    Outgoing {
        webhooks: count(
            "SELECT count(*) FROM integration_events WHERE workspace_id = $1",
            fx.workspace_id,
        )
        .await,
        automations: count(
            "SELECT count(*) FROM automation_events WHERE workspace_id = $1",
            fx.workspace_id,
        )
        .await,
        notifications: count(
            "SELECT count(*) FROM notifications WHERE recipient_id = $1",
            member,
        )
        .await,
    }
}

/// A user who is a member of the workspace and has a session of their own.
async fn another_user(pool: &PgPool, fx: &Fixture) -> (Uuid, String) {
    let user = Uuid::new_v4();
    let token = format!("quiet-test-{user}");
    sqlx::query("INSERT INTO users(id, name, email, password_hash) VALUES ($1, 'Pat Editor', $2, 'test-hash')")
        .bind(user)
        .bind(format!("{user}@quiet-test.invalid"))
        .execute(pool)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO workspace_members(workspace_id, user_id, role) VALUES ($1, $2, 'Member')",
    )
    .bind(fx.workspace_id)
    .bind(user)
    .execute(pool)
    .await
    .unwrap();
    add_session(pool, user, &token).await;
    (user, token)
}

async fn delete_users(pool: &PgPool, users: &[Uuid]) {
    for user in users {
        sqlx::query("DELETE FROM users WHERE id = $1")
            .bind(user)
            .execute(pool)
            .await
            .unwrap();
    }
}

// ---- a run with everything in it ----------------------------------------------------------------

/// A project with sprints (some of them completed), comments, files, and three issues of the
/// destination that the run has to deal with: a plain one on a number that a Jira issue wants
/// (the run gives that issue another one), and two issues of this source whose status the run
/// changes.
struct Everything {
    world: World,
    /// The statuses the two updated issues had before the run.
    before: Vec<(Uuid, Uuid)>,
}

async fn everything_on(pool: PgPool) -> Everything {
    let state = state_of(&pool);
    let fx = fixture(&pool, "Owner").await;
    let dest = destination(&pool, &fx).await;
    let mock = MockJira::new(40).await;
    mock.set(|s: &mut Settings| {
        s.sprint_field = Some(SPRINT_FIELD.to_string());
    });
    let mut world = World {
        pool,
        state,
        fx,
        mock,
        dest,
        api: JiraApi::Cloud,
        run: Uuid::nil(),
    };
    world.read(JiraApi::Cloud).await;
    world.existing(3, None, "Backlog").await;
    let mut before = Vec::new();
    for (number, column) in [(7, "Done"), (8, "Backlog")] {
        let id = world
            .existing(number, Some(&format!("KEY-{number}")), column)
            .await;
        before.push((id, world.column(column).await));
    }
    Everything { world, before }
}

/// Settles the run, and checks that it did all its work: collided on a number, changed a status,
/// copied comments and files, imported the sprints with a completed one. Nothing of this may be
/// missing, or the silence that the callers check would prove nothing.
async fn work_is_done(everything: &Everything) {
    let world = &everything.world;
    settle_with(world, &quick()).await;
    assert_eq!(world.run_status().await, "finished");
    let one = |sql: &'static str| async move {
        sqlx::query_scalar::<_, i64>(sql)
            .bind(world.dest.id)
            .fetch_one(&world.pool)
            .await
            .unwrap()
    };
    let collisions: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM import_run_issues
         WHERE run_id = $1 AND requested_number IS NOT NULL AND state = 'created'",
    )
    .bind(world.run)
    .fetch_one(&world.pool)
    .await
    .unwrap();
    assert!(collisions >= 1, "no number was taken");
    let created = world.states().await.get("created").copied().unwrap_or(0);
    assert!(created >= 30, "{created} issues were created");
    for (id, column) in &everything.before {
        let now: Uuid = sqlx::query_scalar("SELECT status_id FROM issues WHERE id = $1")
            .bind(id)
            .fetch_one(&world.pool)
            .await
            .unwrap();
        assert_ne!(
            now, *column,
            "a status the run had to change was not changed"
        );
    }
    assert!(
        one("SELECT count(*) FROM comments c JOIN issues i ON i.id = c.issue_id WHERE i.project_id = $1")
            .await
            > 0
    );
    assert!(
        one("SELECT count(*) FROM attachments a JOIN issues i ON i.id = a.issue_id WHERE i.project_id = $1")
            .await
            > 0
    );
    assert!(one("SELECT count(*) FROM sprints WHERE project_id = $1").await > 0);
    assert!(
        one("SELECT count(*) FROM sprints WHERE project_id = $1 AND status = 'completed'").await
            > 0
    );
}

/// The board of the project is told of what the run did, and the history of the issues is written
/// as for any import.
async fn board_and_history_are_not_silent(world: &World, mut listener: PgListener) {
    let told = tokio::time::timeout(Duration::from_secs(20), async {
        loop {
            let message = listener.recv().await.unwrap();
            if message.payload() == world.dest.id.to_string() {
                return;
            }
        }
    })
    .await;
    assert!(
        told.is_ok(),
        "no open board was told that the project changed"
    );
    let history: i64 =
        sqlx::query_scalar("SELECT count(*) FROM issue_history WHERE project_id = $1")
            .bind(world.dest.id)
            .fetch_one(&world.pool)
            .await
            .unwrap();
    assert!(history >= 30, "{history} rows of history");
}

async fn listen_to_boards(pool: &PgPool) -> PgListener {
    let mut listener = PgListener::connect_with(pool).await.unwrap();
    listener.listen("kanbrix_board").await.unwrap();
    listener
}

#[tokio::test]
async fn run_creates_no_webhook_automation_or_notification_rows() {
    let _storage = ScratchStorage::new().await;
    let everything = everything_on(pool_of(12).await).await;
    let world = &everything.world;
    let member = subscribe(&world.pool, &world.fx).await;
    assert_eq!(
        outgoing(&world.pool, &world.fx, member).await,
        Outgoing::default()
    );
    let listener = listen_to_boards(&world.pool).await;

    world.start(true).await;
    work_is_done(&everything).await;

    assert_eq!(
        outgoing(&world.pool, &world.fx, member).await,
        Outgoing::default(),
        "the run queued something for a webhook, an automation or a person"
    );
    // The imported issues are assigned to the member: a person who is not told by chance.
    let assigned: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM issues WHERE project_id = $1 AND assignee_id = $2",
    )
    .bind(world.dest.id)
    .bind(member)
    .fetch_one(&world.pool)
    .await
    .unwrap();
    assert!(
        assigned >= 5,
        "{assigned} issues are assigned to the member"
    );
    board_and_history_are_not_silent(world, listener).await;
    let pool = world.pool.clone();
    everything.world.finish().await;
    delete_users(&pool, &[member]).await;
}

// ---- the single import is not quiet ---------------------------------------------------------------

#[tokio::test]
async fn single_import_still_creates_events() {
    let pool = test_pool().await;
    let fx = fixture(&pool, "Owner").await;
    let member = subscribe(&pool, &fx).await;
    let app = test_router(pool.clone());
    let issue = |key: &str, assignee: bool| {
        let mut item = json!({
            "external_id": key, "title": format!("Issue {key}"), "status": "Todo",
            "issue_type": "task", "priority": "medium",
        });
        if assignee {
            item["assignee"] = json!({"account_id": "acc-1", "display_name": "John Roe"});
        }
        item
    };
    assert_eq!(outgoing(&pool, &fx, member).await, Outgoing::default());
    let answer = json_request(
        &app,
        &fx.token,
        Method::POST,
        &format!("/api/v1/workspaces/{}/sync/import", fx.workspace_id),
        json!({
            "source_id": "jira:quiet", "project_name": "Single", "project_key": "SNG",
            "issues": [issue("SNG-1", true), issue("SNG-2", true), issue("SNG-3", false)],
        }),
        StatusCode::OK,
    )
    .await;
    assert_eq!(answer["imported_count"], 3, "{answer}");
    // One event for each issue, for the webhook and for the automation, and a notification for
    // each of the two that the member got.
    assert_eq!(
        outgoing(&pool, &fx, member).await,
        Outgoing {
            webhooks: 3,
            automations: 3,
            notifications: 2
        }
    );
    cleanup(&pool, &[fx]).await;
    delete_users(&pool, &[member]).await;
}

// ---- what comes after a run -------------------------------------------------------------------------

#[tokio::test]
async fn a_change_after_the_run_creates_events_again() {
    let _storage = ScratchStorage::new().await;
    // One connection for everything: the run, and what is done after it, on the same session.
    let everything = everything_on(pool_of(1).await).await;
    let world = &everything.world;
    let member = subscribe(&world.pool, &world.fx).await;
    let session: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
        .fetch_one(&world.pool)
        .await
        .unwrap();

    world.start(true).await;
    work_is_done(&everything).await;
    assert_eq!(
        outgoing(&world.pool, &world.fx, member).await,
        Outgoing::default(),
        "the run queued something for a webhook, an automation or a person"
    );

    // Still the same session, and it is not left quiet.
    let again: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
        .fetch_one(&world.pool)
        .await
        .unwrap();
    assert_eq!(again, session, "the test no longer uses one session");
    let setting: Option<String> =
        sqlx::query_scalar("SELECT current_setting('kanbrix.import', true)")
            .fetch_one(&world.pool)
            .await
            .unwrap();
    assert_ne!(setting.as_deref(), Some("on"));

    // A new issue assigned to the member, then a change of its status, on that session.
    let doing = world.column("Doing").await;
    let backlog = world.column("Backlog").await;
    let created: Uuid = sqlx::query_scalar(
        "INSERT INTO issues (project_id, issue_number, title, status_id, reporter_id, assignee_id)
         VALUES ($1, 90001, 'After the run', $2, $3, $4) RETURNING id",
    )
    .bind(world.dest.id)
    .bind(backlog)
    .bind(world.fx.user_id)
    .bind(member)
    .fetch_one(&world.pool)
    .await
    .unwrap();
    assert_eq!(
        outgoing(&world.pool, &world.fx, member).await,
        Outgoing {
            webhooks: 1,
            automations: 1,
            notifications: 1
        }
    );
    sqlx::query("UPDATE issues SET status_id = $2 WHERE id = $1")
        .bind(created)
        .bind(doing)
        .execute(&world.pool)
        .await
        .unwrap();
    assert_eq!(
        outgoing(&world.pool, &world.fx, member).await,
        Outgoing {
            webhooks: 2,
            automations: 2,
            notifications: 2
        }
    );
    let pool = world.pool.clone();
    everything.world.finish().await;
    delete_users(&pool, &[member]).await;
}

#[tokio::test]
async fn a_normal_edit_by_another_user_while_the_run_writes_still_creates_its_events() {
    let _storage = ScratchStorage::new().await;
    let everything = everything_on(pool_of(12).await).await;
    let world = &everything.world;
    let member = subscribe(&world.pool, &world.fx).await;
    let (editor, editor_token) = another_user(&world.pool, &world.fx).await;
    // The person edits in a project of their own, so that nothing of the run is in their way.
    let other = destination_keyed(&world.pool, &world.fx, "ZED").await;
    let other_backlog: Uuid = sqlx::query_scalar(
        "SELECT id FROM issue_statuses WHERE project_id = $1 AND name = 'Backlog'",
    )
    .bind(other.id)
    .fetch_one(&world.pool)
    .await
    .unwrap();
    let other_doing: Uuid = sqlx::query_scalar(
        "SELECT id FROM issue_statuses WHERE project_id = $1 AND name = 'Doing'",
    )
    .bind(other.id)
    .fetch_one(&world.pool)
    .await
    .unwrap();
    assert_eq!(
        outgoing(&world.pool, &world.fx, member).await,
        Outgoing::default()
    );

    world.start(true).await;
    // One lane writes the issues. Its transaction is open when it waits for the project that the
    // test holds, and it has begun as a run's transaction does.
    let holder = Holder::project(&world.pool, world.dest.id).await;
    let lane = tokio::spawn({
        let (state, source, user, run) = (
            world.state.clone(),
            world.source(),
            world.fx.user_id,
            world.run,
        );
        async move { run_step(&state, run, user, &source, &limits()).await }
    });
    wait_until_blocked_by(&world.pool, holder.pid, 1).await;

    let app = app_of(world);
    let created = json_request(
        &app,
        &editor_token,
        Method::POST,
        &format!("/api/v1/projects/{}/issues", other.id),
        json!({"title": "Made by a person", "status_id": other_backlog}),
        StatusCode::CREATED,
    )
    .await;
    let created_id = created["id"].as_str().unwrap().to_string();
    json_request(
        &app,
        &editor_token,
        Method::PATCH,
        &format!("/api/v1/issues/{created_id}"),
        json!({"status_id": other_doing}),
        StatusCode::OK,
    )
    .await;
    // The two edits of the person are in the queues while the run's write is still open.
    assert_eq!(
        outgoing(&world.pool, &world.fx, member).await,
        Outgoing {
            webhooks: 2,
            automations: 2,
            notifications: 0
        }
    );

    holder.release().await;
    lane.await.unwrap().unwrap();
    work_is_done(&everything).await;
    // The run added nothing to them.
    assert_eq!(
        outgoing(&world.pool, &world.fx, member).await,
        Outgoing {
            webhooks: 2,
            automations: 2,
            notifications: 0
        },
        "the run queued something for a webhook, an automation or a person"
    );
    let pool = world.pool.clone();
    everything.world.finish().await;
    delete_users(&pool, &[member, editor]).await;
}
