use std::time::Duration;

use axum::http::Method;
use chrono::{DateTime, SecondsFormat, TimeDelta, Utc};
use kanbrix_api::domain::github::{sync::sync_due, worker::handle_pending};
use serde_json::{json, Value};
use sqlx::{postgres::PgListener, AssertSqlSafe};

use super::{
    github_receive_test::{Hook, Message},
    github_sync_test::{about, pull, repository, start, start_with, web, Hub},
    support::{
        github::{parameter, Answer, Asked, Query, TOKEN},
        log::Log,
    },
};

const RUNS: &str = "/repos/example/web/actions/runs";
const NEW_TOKEN: &str = "github_pat_new_1234567890";

fn at(seconds_ago: i64) -> String {
    (Utc::now() - TimeDelta::seconds(seconds_ago)).to_rfc3339_opts(SecondsFormat::Secs, true)
}

/// A run of `main` as GitHub gives it, made and last changed at `created`.
fn run_at(id: i64, created: &str, status: &str, conclusion: Option<&str>) -> Value {
    json!({
        "id": id, "workflow_id": 5, "name": "CI", "display_title": "Change", "run_number": id,
        "run_attempt": 1, "event": "push", "head_branch": "main",
        "head_repository": {"id": 1}, "head_sha": "aaa", "status": status,
        "conclusion": conclusion, "created_at": created, "run_started_at": created,
        "updated_at": created, "repository": {"id": 1},
    })
}

fn run(id: i64, minutes_ago: i64, status: &str, conclusion: Option<&str>) -> Value {
    run_at(id, &at(minutes_ago * 60), status, conclusion)
}

/// `count` successful runs from `first` on, a second apart, the first `seconds_ago` old.
fn passed(first: i64, count: i64, seconds_ago: i64) -> Vec<Value> {
    (0..count)
        .map(|n| {
            run_at(
                first + n,
                &at(seconds_ago + n),
                "completed",
                Some("success"),
            )
        })
        .collect()
}

async fn hub(runs: Vec<Value>) -> Hub {
    let mut web = web();
    web.runs = runs;
    start(vec![web]).await
}

fn requests(asked: &[Asked]) -> Vec<&Asked> {
    asked
        .iter()
        .filter(|asked| asked.path.starts_with(RUNS))
        .collect()
}

#[derive(Debug, sqlx::FromRow)]
struct Builds {
    runs_etag: Option<String>,
    runs_newest_at: Option<DateTime<Utc>>,
    runs_done_at: Option<DateTime<Utc>>,
    runs_error: Option<String>,
    /// Seconds until the builds are asked for again.
    wait: Option<i64>,
}

async fn builds(hub: &Hub) -> Builds {
    sqlx::query_as(
        "SELECT runs_etag, runs_newest_at, runs_done_at, runs_error,
                EXTRACT(EPOCH FROM runs_next_at - NOW())::bigint AS wait
         FROM github_repositories WHERE connection_id = $1",
    )
    .bind(hub.connection)
    .fetch_one(&hub.pool)
    .await
    .unwrap()
}

/// The stored runs as `id state attempt`.
async fn stored(hub: &Hub) -> Vec<String> {
    hub.strings(
        "SELECT g.run_id || ' ' || g.state || ' ' || g.attempt FROM github_runs g
         JOIN github_repositories r ON r.id = g.repository_id
         WHERE r.connection_id = $1 ORDER BY g.run_id",
    )
    .await
}

async fn count(hub: &Hub) -> usize {
    stored(hub).await.len()
}

/// A turn of the pull requests and one of the builds, as once they are due again.
async fn later(hub: &Hub) {
    hub.set("runs_next_at = NULL, runs_listed_at = NULL").await;
    hub.again().await;
}

/// Turns until the history of the builds is read.
async fn load(hub: &Hub) {
    hub.sync().await;
    for _ in 0..10 {
        if builds(hub).await.runs_done_at.is_some() {
            return;
        }
        hub.set("runs_next_at = NULL").await;
        hub.sync().await;
    }
    panic!(
        "the history of the builds does not end: {} stored",
        count(hub).await
    );
}

fn message(run: Value) -> Value {
    json!({"action": "completed", "repository": {"id": 1}, "workflow_run": run})
}

#[tokio::test]
async fn a_turn_stores_the_builds_and_the_next_one_asks_for_changes() {
    let mut other = run(2, 20, "queued", None);
    other["head_branch"] = Value::Null;
    other["head_repository"] = Value::Null;
    let mut broken = run(3, 30, "completed", Some("success"));
    broken["id"] = json!("three");
    let hub = hub(vec![
        run(1, 10, "completed", Some("timed_out")),
        other,
        broken,
    ])
    .await;

    hub.sync().await;

    assert_eq!(stored(&hub).await, ["1 failure 1", "2 queued 1"]);
    let columns = hub
        .strings(
            "SELECT concat_ws(' ', g.workflow_id, g.workflow, g.title, g.number, g.event,
                              g.branch, g.head_repository_id, g.commit_id)
             FROM github_runs g JOIN github_repositories r ON r.id = g.repository_id
             WHERE r.connection_id = $1 ORDER BY g.run_id",
        )
        .await;
    assert_eq!(
        columns,
        ["5 CI Change 1 push main 1 aaa", "5 CI Change 2 push aaa"]
    );
    let asked = hub.github.asked();
    let first = requests(&asked);
    assert_eq!(first[0].path, RUNS);
    assert_eq!(parameter(&first[0].query, "per_page").unwrap(), "50");
    assert_eq!(
        parameter(&first[0].query, "exclude_pull_requests").unwrap(),
        "true"
    );
    // Nothing is changed at GitHub: the only other requests are queries.
    assert!(asked
        .iter()
        .all(|a| a.method == Method::GET || a.path == "/graphql"));
    // Pull requests and branches come first.
    let builds_at = asked.iter().position(|a| a.path == RUNS).unwrap();
    assert!(asked[builds_at..].iter().all(|a| a.path != "/graphql"));
    let state = builds(&hub).await;
    assert!(state.runs_etag.is_some() && state.runs_newest_at.is_some());
    assert!(state.runs_done_at.is_some());
    assert_eq!(state.runs_error, None);
    assert!(about(state.wait, 300), "{:?}", state.wait);

    let before = hub.asked();
    later(&hub).await;

    let asked = hub.asked_since(before);
    let next = requests(&asked);
    assert!(next[0].headers.contains_key("if-none-match"));
    // The one that waits is asked for by itself: which runs the unchanged page has is not
    // stored.
    assert_eq!(
        next.iter().map(|a| a.path.as_str()).collect::<Vec<_>>(),
        [RUNS, "/repos/example/web/actions/runs/2"]
    );
    assert!(about(hub.row(1).await.wait, 300));
    hub.done().await;
}

#[tokio::test]
async fn new_builds_are_read_until_the_known_ones() {
    let hub = hub(passed(1, 3, 3600)).await;
    hub.sync().await;
    hub.github
        .change(1, |web| web.runs.extend(passed(100, 120, 1)));

    later(&hub).await;

    assert_eq!(count(&hub).await, 123);
    hub.done().await;
}

#[tokio::test]
async fn many_new_builds_are_read_like_the_history() {
    let hub = hub(passed(1, 3, 3600)).await;
    hub.sync().await;
    assert!(builds(&hub).await.runs_done_at.is_some());
    hub.github
        .change(1, |web| web.runs.extend(passed(100, 700, 1)));
    let before = hub.asked();

    later(&hub).await;

    // Ten pages of the newest; the rest by date, which goes on where a turn ends.
    let asked = hub.asked_since(before);
    let (by_date, newest): (Vec<_>, Vec<_>) = requests(&asked)
        .into_iter()
        .partition(|asked| parameter(&asked.query, "created").is_some());
    assert_eq!(newest.len(), 10);
    assert!(!by_date.is_empty());
    load(&hub).await;
    assert_eq!(count(&hub).await, 703);
    hub.done().await;
}

#[tokio::test]
async fn builds_are_not_asked_for_while_the_history_is_loading() {
    let mut web = web();
    web.runs = passed(1, 3, 600);
    web.pull_requests = (1..=600).map(|n| pull(n, "Change", 60 + n)).collect();
    let hub = start(vec![web]).await;

    hub.sync().await;

    assert!(hub.row(1).await.history_done_at.is_none());
    assert!(requests(&hub.github.asked()).is_empty());
    later(&hub).await;
    assert_eq!(count(&hub).await, 3);
    hub.done().await;
}

#[tokio::test]
async fn the_history_of_the_builds_ends_at_the_chosen_date() {
    let day = 24 * 3600;
    let mut runs = passed(1, 60, 3600);
    runs.extend(passed(100, 60, 300 * day));
    runs.extend(passed(200, 60, 400 * day));
    let hub = hub(runs).await;

    load(&hub).await;

    assert_eq!(count(&hub).await, 120);
    hub.done().await;
}

#[tokio::test]
async fn more_than_a_thousand_builds_are_read_over_several_turns() {
    let hub = hub(passed(1, 1300, 600)).await;

    hub.sync().await;
    let after_one = count(&hub).await;
    assert!(after_one > 400 && after_one <= 550, "{after_one}");
    let asked = hub.github.asked();
    assert_eq!(requests(&asked).len(), 11);
    assert!(builds(&hub).await.runs_done_at.is_none());
    load(&hub).await;

    assert_eq!(count(&hub).await, 1300);
    hub.done().await;
}

#[tokio::test]
async fn builds_of_one_second_are_read_page_by_page() {
    let second = at(3600);
    let mut runs: Vec<Value> = (1..=1100)
        .map(|id| run_at(id, &second, "completed", Some("success")))
        .collect();
    runs.extend(passed(2000, 70, 7200));
    let log = Log::default();
    let _guard = log.capture(tracing::Level::WARN);
    let hub = hub(runs).await;

    load(&hub).await;

    // GitHub gives no more than 1,000 of one search, so 100 of that second stay unknown.
    assert_eq!(count(&hub).await, 1070);
    let warned = log.lines_with("cannot all be read");
    assert_eq!(warned.len(), 1, "{warned:?}");
    hub.done().await;
}

#[tokio::test]
async fn a_build_that_is_run_again_shows_the_new_result() {
    let mut runs = passed(100, 60, 60);
    runs.push(run(1, 3 * 24 * 60, "completed", Some("failure")));
    let hub = hub(runs).await;
    load(&hub).await;
    assert_eq!(stored(&hub).await[0], "1 failure 1");
    hub.github.change(1, |web| {
        let again = web.runs.last_mut().unwrap();
        again["run_attempt"] = json!(2);
        again["conclusion"] = json!("success");
        again["updated_at"] = json!(at(0));
    });

    later(&hub).await;
    assert_eq!(stored(&hub).await[0], "1 failure 1", "within the hour");
    hub.set("runs_checked_at = NOW() - INTERVAL '2 hours'")
        .await;
    later(&hub).await;

    assert_eq!(stored(&hub).await[0], "1 success 2");
    // A late message about the first attempt changes nothing.
    let mut late = run(1, 3 * 24 * 60, "completed", Some("failure"));
    late["updated_at"] = json!(at(0));
    hub.deliver("workflow_run", message(late)).await;
    assert_eq!(stored(&hub).await[0], "1 success 2");
    hub.done().await;
}

#[tokio::test]
async fn a_running_build_is_asked_for_until_it_has_ended() {
    let mut runs = passed(100, 60, 60);
    runs.push(run(1, 90, "in_progress", None));
    runs.push(run(2, 91, "queued", None));
    let hub = hub(runs).await;
    load(&hub).await;
    assert_eq!(stored(&hub).await[..2], ["1 running 1", "2 queued 1"]);
    hub.github.change(1, |web| {
        web.runs.retain(|run| run["id"] != 2);
        let ended = web.runs.iter_mut().find(|run| run["id"] == 1).unwrap();
        ended["status"] = json!("completed");
        ended["conclusion"] = json!("success");
        ended["updated_at"] = json!(at(0));
    });

    later(&hub).await;

    assert_eq!(stored(&hub).await[..2], ["1 success 1", "100 success 1"]);
    hub.done().await;
}

#[tokio::test]
async fn at_most_twenty_waiting_builds_are_asked_for_in_turn() {
    let mut runs = passed(100, 60, 60);
    runs.extend((1..=25).map(|id| run(id, 90 + id, "queued", None)));
    let hub = hub(runs).await;
    load(&hub).await;
    let single = |asked: &[Asked]| -> Vec<String> {
        requests(asked)
            .iter()
            .filter_map(|a| a.path.strip_prefix(&format!("{RUNS}/")).map(String::from))
            .collect()
    };

    let before = hub.asked();
    later(&hub).await;
    let first = single(&hub.asked_since(before));
    let before = hub.asked();
    later(&hub).await;
    let second = single(&hub.asked_since(before));

    assert_eq!((first.len(), second.len()), (20, 20));
    let all: std::collections::HashSet<_> = first.iter().chain(&second).collect();
    assert_eq!(all.len(), 25);
    hub.done().await;
}

#[tokio::test]
async fn without_the_permission_for_actions_everything_else_goes_on() {
    let mut web = web();
    web.runs = passed(1, 3, 600);
    web.actions = false;
    let hub = start(vec![web]).await;

    hub.sync().await;

    assert_eq!(hub.pull_requests().await, ["7 KEY-1 Sign in"]);
    let row = hub.row(1).await;
    assert_eq!((row.sync_error, row.sync_attempts), (None, 0));
    assert!(row.synced_at.is_some() && about(row.wait, 300));
    let state = builds(&hub).await;
    assert_eq!(state.runs_error.as_deref(), Some("actions"));
    assert!(about(state.wait, 3600), "{:?}", state.wait);
    let connection: Option<String> =
        sqlx::query_scalar("SELECT token_error FROM github_connections WHERE id = $1")
            .bind(hub.connection)
            .fetch_one(&hub.pool)
            .await
            .unwrap();
    assert_eq!(connection, None);

    // Not asked again within the hour.
    let before = hub.asked();
    hub.again().await;
    assert!(requests(&hub.asked_since(before)).is_empty());
    hub.github.change(1, |web| web.actions = true);
    hub.set("runs_next_at = NOW()").await;
    later(&hub).await;
    assert_eq!(count(&hub).await, 3);
    assert_eq!(builds(&hub).await.runs_error, None);
    hub.done().await;
}

#[tokio::test]
async fn a_hidden_list_of_builds_is_a_missing_permission() {
    let hub = hub(Vec::new()).await;
    hub.github.answer_next(Answer::status(404).for_path(RUNS));

    hub.sync().await;

    assert_eq!(builds(&hub).await.runs_error.as_deref(), Some("actions"));
    assert_eq!(hub.row(1).await.sync_error, None);
    hub.done().await;
}

#[tokio::test]
async fn a_hidden_list_is_a_missing_permission_also_without_the_one_for_contents() {
    let hub = hub(Vec::new()).await;
    let branches = json!({"node": null});
    hub.github.answer_next(
        Answer::graphql_error("FORBIDDEN", &["node", "refs"], branches).for_query(Query::Branches),
    );
    hub.github.answer_next(Answer::status(404).for_path(RUNS));

    hub.sync().await;

    assert_eq!(hub.row(1).await.sync_error.as_deref(), Some("contents"));
    assert_eq!(builds(&hub).await.runs_error.as_deref(), Some("actions"));
    hub.done().await;
}

#[tokio::test]
async fn builds_that_fail_are_tried_later_and_leave_the_rest() {
    let hub = hub(passed(1, 3, 600)).await;
    for (attempt, pause) in [(1, 60), (2, 300), (3, 1800)] {
        hub.github.answer_next(Answer::status(500).for_path(RUNS));
        hub.set("runs_next_at = NULL").await;
        later(&hub).await;
        let state = builds(&hub).await;
        assert!(about(state.wait, pause), "{attempt}: {:?}", state.wait);
        assert_eq!(
            state.runs_error.as_deref(),
            (attempt == 3).then_some("failed")
        );
        let row = hub.row(1).await;
        assert_eq!((row.sync_error, row.sync_attempts), (None, 0));
        assert!(about(row.wait, 300), "{:?}", row.wait);
    }
    hub.set("runs_next_at = NULL").await;
    later(&hub).await;
    assert_eq!(builds(&hub).await.runs_error, None);
    assert_eq!(count(&hub).await, 3);
    hub.done().await;
}

#[tokio::test]
async fn builds_start_again_like_the_history() {
    let hub = hub(passed(1, 3, 600)).await;
    hub.sync().await;
    let repository: String = hub
        .strings("SELECT id::text FROM github_repositories WHERE connection_id = $1")
        .await
        .remove(0);
    let started_again = |state: Builds| {
        state.runs_etag.is_none() && state.runs_newest_at.is_none() && state.runs_done_at.is_none()
    };

    hub.request(Method::POST, "/load", json!({"history_months": 3}))
        .await;
    assert!(started_again(builds(&hub).await), "load again");
    hub.sync().await;

    hub.github.accept(NEW_TOKEN);
    hub.request(Method::PUT, "/token", json!({"token": NEW_TOKEN}))
        .await;
    assert!(started_again(builds(&hub).await), "new token");
    hub.sync().await;
    assert_ne!(NEW_TOKEN, TOKEN);

    hub.tick(&repository, false).await;
    assert_eq!(count(&hub).await, 0);
    assert!(started_again(builds(&hub).await), "unticked");
    hub.tick(&repository, true).await;
    hub.sync().await;
    assert_eq!(count(&hub).await, 3);
    hub.done().await;
}

#[tokio::test]
async fn unticking_while_builds_are_asked_for_stores_nothing() {
    let hub = hub(passed(1, 3, 600)).await;
    let repository: String = hub
        .strings("SELECT id::text FROM github_repositories WHERE connection_id = $1")
        .await
        .remove(0);
    hub.github.answer_next(
        Answer::usual()
            .for_path(RUNS)
            .delay(Duration::from_millis(1500)),
    );
    let (pool, config, connection) = (hub.pool.clone(), hub.config.clone(), hub.connection);
    let turn =
        tokio::spawn(async move { sync_due(&pool, &config, Some(connection)).await.unwrap() });
    while requests(&hub.github.asked()).is_empty() {
        assert!(!turn.is_finished(), "the builds were never asked for");
        tokio::time::sleep(Duration::from_millis(5)).await;
    }

    tokio::time::timeout(Duration::from_millis(1200), hub.tick(&repository, false))
        .await
        .expect("nothing waits for the worker");
    turn.await.unwrap();

    assert_eq!(count(&hub).await, 0);
    hub.done().await;
}

#[tokio::test]
async fn open_windows_are_told_about_builds_of_linked_items() {
    let mut web = web();
    web.pull_requests = vec![pull(7, "TST-1 Sign in", 60)];
    let hub = start(vec![web]).await;
    hub.sync().await;
    let mut notifications = PgListener::connect_with(&hub.pool).await.unwrap();
    notifications.listen("kanbrix_development").await.unwrap();
    let issue = hub.owner.issue_id.to_string();
    let told = |mut notifications: PgListener, issue: String| async move {
        tokio::time::timeout(Duration::from_secs(2), async move {
            while notifications.recv().await.unwrap().payload() != issue {}
            notifications
        })
        .await
        .ok()
    };
    let mut other = run(2, 5, "completed", Some("success"));
    other["head_sha"] = json!("zzz");
    hub.github.change(1, |web| web.runs.push(other));

    // A run of `main` belongs to no linked item.
    later(&hub).await;
    let silent = tokio::time::timeout(Duration::from_millis(300), async {
        while notifications.recv().await.unwrap().payload() != issue {}
    })
    .await;
    assert!(silent.is_err(), "told about a build of no item");

    let mut own = run(3, 1, "in_progress", None);
    own["head_branch"] = json!("topic-7");
    own["head_sha"] = json!("zzz");
    hub.deliver("workflow_run", message(own)).await;
    assert!(told(notifications, issue).await.is_some(), "not told");
    hub.done().await;
}

#[tokio::test]
async fn a_webhook_message_about_a_build_is_stored() {
    let hub = start_with(vec![web()], true).await;

    hub.deliver("workflow_run", message(run(9, 5, "waiting", None)))
        .await;
    assert_eq!(stored(&hub).await, ["9 queued 1"]);
    let mut ended = run(9, 5, "completed", Some("stale"));
    ended["updated_at"] = json!(at(0));
    hub.deliver("workflow_run", message(ended)).await;

    assert_eq!(stored(&hub).await, ["9 neutral 1"]);
    hub.done().await;
}

#[tokio::test]
async fn a_webhook_without_build_messages_is_as_before() {
    let hub = start_with(vec![web()], true).await;
    let pushed = json!({
        "ref": "refs/heads/KEY-3-more", "after": "ccc", "deleted": false,
        "repository": {"id": 1, "pushed_at": 1_790_000_000},
        "head_commit": {"id": "ccc", "message": "More", "timestamp": at(5),
                        "author": {"name": "Jane Doe"}},
    });

    hub.deliver("push", pushed).await;

    assert_eq!(hub.branches().await, ["KEY-3-more ccc"]);
    assert!(stored(&hub).await.is_empty());
    let state = builds(&hub).await;
    assert_eq!((state.runs_etag, state.runs_error), (None, None));
    hub.done().await;
}

/// How late an answer is that something happens during.
const LATE: Duration = Duration::from_millis(1500);

/// Starts a round in the background and returns once a request of `path` was made.
async fn until_asked(hub: &Hub, path: &str) -> tokio::task::JoinHandle<usize> {
    let before = hub.asked();
    let (pool, config, connection) = (hub.pool.clone(), hub.config.clone(), hub.connection);
    let turn =
        tokio::spawn(async move { sync_due(&pool, &config, Some(connection)).await.unwrap() });
    while !hub.asked_since(before).iter().any(|a| a.path == path) {
        assert!(!turn.is_finished(), "{path} was never asked for");
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    turn
}

/// Two repositories, both loaded with their builds.
async fn two() -> Hub {
    let mut web = web();
    web.runs = passed(1, 3, 600);
    let mut api = repository(2, "example/api");
    api.runs = passed(10, 3, 600);
    for run in &mut api.runs {
        run["repository"] = json!({"id": 2});
    }
    let hub = start(vec![web, api]).await;
    hub.sync().await;
    hub
}

/// Sends a message to the webhook of the connection, as GitHub does, and handles it.
async fn send(hub: &Hub, event: &str, mut payload: Value) {
    let renewed = hub.request(Method::POST, "/secret", Value::Null).await;
    let hook = Hook {
        id: hub.connection,
        secret: renewed["secret"].as_str().unwrap().into(),
    };
    payload["repository"] = json!({"id": 1, "full_name": "example/web"});
    Message::json(&hook, event, payload)
        .accepted(&hub.app)
        .await;
    handle_pending(&hub.pool, Some(hub.owner.workspace_id))
        .await
        .unwrap();
}

async fn paused(hub: &Hub) -> Option<bool> {
    sqlx::query_scalar("SELECT paused_until > NOW() FROM github_connections WHERE id = $1")
        .bind(hub.connection)
        .fetch_one(&hub.pool)
        .await
        .unwrap()
}

/// The requests for single runs, by their id.
fn single(asked: &[Asked]) -> Vec<String> {
    requests(asked)
        .iter()
        .filter_map(|a| a.path.strip_prefix(&format!("{RUNS}/")).map(String::from))
        .collect()
}

#[tokio::test]
async fn pull_requests_of_all_repositories_come_before_any_builds() {
    let hub = two().await;
    hub.set("runs_next_at = NULL, runs_listed_at = NULL").await;
    let before = hub.asked();

    hub.again().await;

    let asked = hub.asked_since(before);
    let first = asked.iter().position(|a| a.path != "/graphql").unwrap();
    assert!(asked[first..].iter().all(|a| a.path != "/graphql"));
    assert_eq!(asked.len() - first, 2);
    hub.done().await;
}

#[tokio::test]
async fn hanging_builds_delay_pull_requests_by_the_request_under_way() {
    let hub = two().await;
    hub.set("next_sync_at = NOW() + INTERVAL '1 hour', runs_listed_at = NULL")
        .await;
    hub.set(
        "runs_next_at = NULL,
         runs_turn_at = NOW() - CASE WHEN github_id = 1
             THEN INTERVAL '2 hours' ELSE INTERVAL '1 hour' END",
    )
    .await;
    hub.github
        .answer_next(Answer::usual().for_path(RUNS).delay(LATE));
    let before = hub.asked();
    let turn = until_asked(&hub, RUNS).await;
    sqlx::query(
        "UPDATE github_repositories SET next_sync_at = NOW()
         WHERE connection_id = $1 AND github_id = 2",
    )
    .bind(hub.connection)
    .execute(&hub.pool)
    .await
    .unwrap();
    turn.await.unwrap();
    // The request that was under way was the last one of the round.
    assert_eq!(hub.asked_since(before).len(), 1);

    let before = hub.asked();
    assert_eq!(hub.sync().await, 1);
    assert_eq!(hub.asked_since(before)[0].path, "/graphql");
    hub.done().await;
}

#[tokio::test]
async fn builds_at_the_reserve_leave_the_pull_requests_running() {
    let hub = two().await;
    let reset = Utc::now().timestamp() + 900;
    hub.github.set_core_limits(5000, 999, reset);
    let before = hub.asked();

    later(&hub).await;

    let asked = hub.asked_since(before);
    assert_eq!(asked.iter().filter(|a| a.path != "/graphql").count(), 1);
    let waits = hub
        .strings(
            "SELECT EXTRACT(EPOCH FROM runs_next_at - NOW())::bigint::text
             FROM github_repositories WHERE connection_id = $1",
        )
        .await;
    for wait in waits {
        assert!(about(wait.parse().ok(), 900), "{wait}");
    }
    assert_eq!(paused(&hub).await, None);
    let before = hub.asked();
    assert_eq!(hub.again().await, 2);
    assert!(hub.asked_since(before).iter().all(|a| a.path == "/graphql"));
    hub.done().await;
}

#[tokio::test]
async fn a_limit_on_builds_pauses_the_whole_connection() {
    let hub = hub(passed(1, 3, 600)).await;
    hub.sync().await;
    hub.set("runs_next_at = NULL, runs_listed_at = NULL").await;
    hub.github.answer_next(
        Answer::status(429)
            .header("retry-after", 600)
            .for_path(RUNS),
    );
    let before = hub.asked();

    hub.sync().await;

    assert_eq!(hub.asked_since(before).len(), 1);
    assert_eq!(paused(&hub).await, Some(true));
    hub.done().await;
}

#[tokio::test]
async fn thousands_of_builds_are_read_in_rounds_of_their_own() {
    let hub = hub(passed(1, 3000, 600)).await;
    hub.sync().await;
    let before = hub.asked();
    let mut rounds = 0;
    while builds(&hub).await.runs_done_at.is_none() {
        let wait = builds(&hub).await.wait;
        assert!(wait.is_some_and(|wait| wait <= 5), "{wait:?}");
        // Five seconds later.
        hub.set("runs_next_at = NOW()").await;
        assert_eq!(hub.sync().await, 0);
        rounds += 1;
        assert!(rounds < 10, "{} stored", count(&hub).await);
    }

    assert_eq!(count(&hub).await, 3000);
    // The newest ones are not asked for again within five minutes.
    let asked = hub.asked_since(before);
    assert!(asked
        .iter()
        .all(|a| parameter(&a.query, "created").is_some()));
    assert!(about(builds(&hub).await.wait, 300));
    assert!(about(hub.row(1).await.wait, 300));
    hub.done().await;
}

#[tokio::test]
async fn a_webhook_that_sends_only_builds_leaves_pull_requests_on_five_minutes() {
    let mut web = web();
    web.runs = passed(1, 3, 600);
    let hub = start_with(vec![web], true).await;
    send(&hub, "workflow_run", message(run(9, 5, "queued", None))).await;
    assert_eq!(stored(&hub).await, ["9 queued 1"]);

    hub.sync().await;

    let wait = hub.row(1).await.wait;
    assert!(about(wait, 300), "{wait:?}");
    // Builds are told of, so the newest ones are asked for hourly.
    let wait = builds(&hub).await.wait;
    assert!(about(wait, 3600), "{wait:?}");
    hub.done().await;
}

#[tokio::test]
async fn a_webhook_without_build_messages_gets_builds_every_five_minutes() {
    let mut web = web();
    web.runs = passed(1, 3, 600);
    let hub = start_with(vec![web], true).await;
    send(&hub, "ping", json!({})).await;

    hub.sync().await;

    let wait = hub.row(1).await.wait;
    assert!(about(wait, 3600), "{wait:?}");
    let wait = builds(&hub).await.wait;
    assert!(about(wait, 300), "{wait:?}");
    hub.done().await;
}

#[tokio::test]
async fn a_late_message_does_not_let_an_ended_build_wait_again() {
    let hub = start_with(vec![web()], true).await;
    let created = at(60);
    for (status, conclusion) in [("completed", Some("skipped")), ("requested", None)] {
        hub.deliver(
            "workflow_run",
            message(run_at(9, &created, status, conclusion)),
        )
        .await;
    }
    assert_eq!(stored(&hub).await, ["9 skipped 1"]);
    hub.done().await;
}

#[tokio::test]
async fn a_build_that_cannot_be_asked_for_does_not_block_the_others() {
    let mut runs = passed(100, 60, 60);
    // Older than the week that is asked for again.
    runs.extend((1..=5).map(|id| run(id, 8 * 24 * 60 + id, "queued", None)));
    let hub = hub(runs).await;
    load(&hub).await;
    hub.github.change(1, |web| {
        for waiting in web.runs.iter_mut().skip(60) {
            waiting["status"] = json!("completed");
            waiting["conclusion"] = json!("success");
            waiting["updated_at"] = json!(at(0));
        }
    });
    hub.set("runs_checked_at = NOW() - INTERVAL '56 minutes'")
        .await;
    hub.github
        .answer_next(Answer::status(500).for_path("/repos/example/web/actions/runs/1"));
    let before = hub.asked();

    later(&hub).await;

    // The next one is asked for all the same.
    assert_eq!(
        stored(&hub).await[..3],
        ["1 queued 1", "2 success 1", "3 success 1"]
    );
    // And the last week, a little before the hour is over.
    let asked = hub.asked_since(before);
    assert!(asked
        .iter()
        .any(|a| parameter(&a.query, "created").is_some()));
    assert_eq!(builds(&hub).await.runs_error, None);
    hub.done().await;
}

#[tokio::test]
async fn three_builds_in_a_row_that_fail_end_the_asking_one_by_one() {
    let mut runs = passed(100, 60, 60);
    runs.extend((1..=5).map(|id| run(id, 90 + id, "queued", None)));
    let hub = hub(runs).await;
    load(&hub).await;
    for path in [
        "/repos/example/web/actions/runs/1",
        "/repos/example/web/actions/runs/2",
        "/repos/example/web/actions/runs/3",
    ] {
        hub.github.answer_next(Answer::status(500).for_path(path));
    }

    let before = hub.asked();
    later(&hub).await;
    assert_eq!(single(&hub.asked_since(before)), ["1", "2", "3"]);
    let before = hub.asked();
    later(&hub).await;
    assert_eq!(single(&hub.asked_since(before))[..2], ["4", "5"]);
    hub.done().await;
}

#[tokio::test]
async fn failures_of_the_history_and_of_the_newest_builds_are_counted_apart() {
    let hub = hub(passed(1, 120, 600)).await;
    // As `attempts of the newest, attempts of the history, error`.
    let failures = || async {
        hub.strings(
            "SELECT runs_attempts || ' ' || runs_history_attempts || ' ' ||
                    COALESCE(runs_error, '-')
             FROM github_repositories WHERE connection_id = $1",
        )
        .await
        .remove(0)
    };
    hub.github.answer_next(Answer::usual().for_path(RUNS));
    hub.github.answer_next(Answer::status(500).for_path(RUNS));
    hub.sync().await;
    assert_eq!(failures().await, "0 1 -");
    // The newest are asked for while the history waits.
    hub.set("runs_next_at = NULL, runs_listed_at = NULL").await;
    let before = hub.asked();
    hub.sync().await;
    assert_eq!(requests(&hub.asked_since(before)).len(), 1);
    assert_eq!(failures().await, "0 1 -");

    hub.set("runs_next_at = NULL, runs_listed_at = NULL").await;
    hub.github.answer_next(Answer::status(500).for_path(RUNS));
    hub.sync().await;
    assert_eq!(failures().await, "1 1 -");
    // The history goes on without forgetting the failure of the newest.
    hub.set("runs_next_at = NULL, runs_listed_at = NOW(), runs_history_next_at = NULL")
        .await;
    hub.sync().await;
    assert_eq!(failures().await, "1 0 -");
    assert_eq!(count(&hub).await, 120);
    hub.done().await;
}

#[tokio::test]
async fn a_failure_of_a_later_page_keeps_the_etag() {
    let hub = hub(passed(1, 3, 3600)).await;
    hub.sync().await;
    let etag = builds(&hub).await.runs_etag;
    hub.github
        .change(1, |web| web.runs.extend(passed(100, 120, 1)));
    hub.set("runs_next_at = NULL, runs_listed_at = NULL").await;
    hub.github.answer_next(Answer::usual().for_path(RUNS));
    hub.github.answer_next(Answer::status(500).for_path(RUNS));

    hub.sync().await;

    assert_eq!(builds(&hub).await.runs_etag, etag);
    assert_eq!(count(&hub).await, 53);
    later(&hub).await;
    assert_eq!(count(&hub).await, 123);
    hub.done().await;
}

#[tokio::test]
async fn the_history_goes_on_when_the_newest_builds_are_unchanged() {
    let hub = hub(passed(1, 1300, 600)).await;
    hub.sync().await;
    let stored_before = count(&hub).await;
    let before = hub.asked();

    later(&hub).await;

    let asked = hub.asked_since(before);
    let builds_asked = requests(&asked);
    assert!(builds_asked[0].headers.contains_key("if-none-match"));
    assert_eq!(builds_asked.len(), 11);
    assert!(count(&hub).await > stored_before);
    hub.done().await;
}

#[tokio::test]
async fn a_hidden_list_waits_for_the_pull_requests_unless_they_were_just_read() {
    let hub = hub(passed(1, 3, 600)).await;
    hub.sync().await;
    hub.set("runs_next_at = NULL, runs_listed_at = NULL").await;
    hub.github.answer_next(Answer::status(404).for_path(RUNS));

    hub.sync().await;

    let state = builds(&hub).await;
    assert_eq!(state.runs_error, None);
    assert!(about(state.wait, 300), "{:?}", state.wait);
    // The pull requests are read again, and it is still hidden.
    hub.github.answer_next(Answer::status(404).for_path(RUNS));
    later(&hub).await;
    assert_eq!(builds(&hub).await.runs_error.as_deref(), Some("actions"));
    hub.done().await;
}

#[tokio::test]
async fn builds_of_another_repository_under_the_name_are_not_stored() {
    let hub = hub(passed(1, 3, 600)).await;
    hub.sync().await;
    hub.github.change(1, |web| {
        web.runs = passed(100, 3, 1);
        for run in &mut web.runs {
            run["repository"] = json!({"id": 99});
        }
    });
    hub.set("runs_next_at = NULL, runs_listed_at = NULL").await;

    hub.sync().await;

    assert_eq!(count(&hub).await, 3);
    let state = builds(&hub).await;
    assert_eq!(state.runs_error, None);
    assert!(about(state.wait, 300), "{:?}", state.wait);
    hub.done().await;
}

#[tokio::test]
async fn a_next_page_is_read_although_the_page_is_short() {
    let hub = hub(Vec::new()).await;
    let body = json!({"workflow_runs": [run(1, 5, "completed", Some("success"))]});
    hub.github.answer_next(
        Answer::json(body)
            .header("link", "<https://api.github.com/next>; rel=\"next\"")
            .for_path(RUNS),
    );

    hub.sync().await;

    // The history is asked for.
    assert_eq!(requests(&hub.github.asked()).len(), 2);
    hub.done().await;
}

#[tokio::test]
async fn a_list_that_brings_nothing_new_ends() {
    let hub = hub(passed(1, 3, 3600)).await;
    hub.sync().await;
    let same = json!({"workflow_runs": passed(100, 3, 1)});
    for _ in 0..4 {
        hub.github.answer_next(
            Answer::json(same.clone())
                .header("link", "<https://api.github.com/next>; rel=\"next\"")
                .for_path(RUNS),
        );
    }
    hub.set("runs_next_at = NULL, runs_listed_at = NULL").await;
    let before = hub.asked();

    hub.sync().await;

    assert_eq!(requests(&hub.asked_since(before)).len(), 2);
    assert_eq!(count(&hub).await, 6);
    hub.done().await;
}

#[tokio::test]
async fn a_fork_and_a_target_branch_tell_no_window() {
    let mut web = web();
    let mut fork = pull(7, "TST-1 From a fork", 60);
    fork["headRepository"] = json!({"databaseId": 2});
    let mut release = pull(8, "TST-1 Release", 61);
    release["headRefName"] = json!("develop");
    let mut into = pull(9, "Into develop", 62);
    into["baseRefName"] = json!("develop");
    web.pull_requests = vec![fork, release, into];
    let hub = start(vec![web]).await;
    hub.sync().await;
    let mut notifications = PgListener::connect_with(&hub.pool).await.unwrap();
    notifications.listen("kanbrix_development").await.unwrap();
    let issue = hub.owner.issue_id.to_string();
    for (id, branch) in [(2, "topic-7"), (3, "develop")] {
        let mut other = run(id, 1, "completed", Some("success"));
        other["head_branch"] = json!(branch);
        other["head_sha"] = json!("zzz");
        hub.deliver("workflow_run", message(other)).await;
    }

    let silent = tokio::time::timeout(Duration::from_millis(300), async {
        while notifications.recv().await.unwrap().payload() != issue {}
    })
    .await;

    assert!(silent.is_err());
    hub.done().await;
}

const DAY: i64 = 24 * 3600;

/// Sets the columns of one repository, by its id at GitHub.
async fn set_of(hub: &Hub, github_id: i64, assignments: &str) {
    let sql = format!(
        "UPDATE github_repositories SET {assignments}
         WHERE connection_id = $1 AND github_id = $2"
    );
    sqlx::query(AssertSqlSafe(sql))
        .bind(hub.connection)
        .bind(github_id)
        .execute(&hub.pool)
        .await
        .unwrap();
}

async fn holds(hub: &Hub, github_id: i64, condition: &str) -> bool {
    let sql = format!(
        "SELECT {condition} FROM github_repositories WHERE connection_id = $1 AND github_id = $2"
    );
    sqlx::query_scalar(AssertSqlSafe(sql))
        .bind(hub.connection)
        .bind(github_id)
        .fetch_one(&hub.pool)
        .await
        .unwrap()
}

#[tokio::test]
async fn a_repository_that_is_interrupted_goes_last_and_keeps_its_place_in_the_week() {
    let mut web = web();
    web.runs = passed(1, 400, 600);
    web.runs.extend(passed(1000, 100, 30 * DAY));
    let mut api = repository(2, "example/api");
    api.runs = passed(2000, 3, 600);
    for run in &mut api.runs {
        run["repository"] = json!({"id": 2});
    }
    let hub = start(vec![web, api]).await;
    hub.sync().await;
    sqlx::query(
        "DELETE FROM github_runs WHERE repository_id IN
             (SELECT id FROM github_repositories WHERE connection_id = $1)",
    )
    .bind(hub.connection)
    .execute(&hub.pool)
    .await
    .unwrap();
    // The newest are read; the week and the history are not.
    set_of(
        &hub,
        1,
        "runs_done_at = NULL, runs_oldest_at = NOW() - INTERVAL '20 days', runs_history_page = 1,
         runs_checked_at = NULL, runs_listed_at = NOW(), runs_next_at = NULL,
         runs_turn_at = NOW() - INTERVAL '2 hours'",
    )
    .await;
    set_of(
        &hub,
        2,
        "runs_listed_at = NULL, runs_next_at = NULL, runs_turn_at = NOW() - INTERVAL '1 hour'",
    )
    .await;

    let done = "runs_done_at IS NOT NULL AND runs_checked_at IS NOT NULL";
    let mut rounds = 0;
    while !holds(&hub, 1, done).await {
        rounds += 1;
        assert!(rounds <= 20, "{} stored", count(&hub).await);
        // Pull requests become due while GitHub answers about the builds of the first.
        hub.github
            .answer_next(Answer::usual().for_path(RUNS).delay(LATE / 5));
        let turn = until_asked(&hub, RUNS).await;
        set_of(&hub, 2, "next_sync_at = NOW()").await;
        turn.await.unwrap();
        if rounds == 2 {
            let other = holds(&hub, 2, "runs_listed_at IS NOT NULL").await;
            assert!(other, "the second repository waits");
        }
    }

    // All of the first: 400 of the week and 100 older ones. The second finds its newest ones
    // unchanged.
    assert_eq!(count(&hub).await, 500);
    hub.done().await;
}

#[tokio::test]
async fn a_week_that_fails_every_time_does_not_hold_back_the_history() {
    let hub = hub(passed(1, 1300, 600)).await;
    hub.sync().await;
    let mut turns = 0;
    while builds(&hub).await.runs_done_at.is_none() {
        turns += 1;
        assert!(turns <= 5, "{} stored", count(&hub).await);
        // The first request of a turn is that of the week.
        hub.github.answer_next(Answer::status(500).for_path(RUNS));
        hub.set("runs_next_at = NULL, runs_listed_at = NOW(), runs_checked_at = NULL")
            .await;
        hub.sync().await;
        // The pause of the week stays, also while history is left.
        let pause = [60, 300, 1800, 3600, 3600][turns - 1];
        let wait = builds(&hub).await.wait;
        assert!(about(wait, pause), "{turns}: {wait:?}");
    }

    assert_eq!(count(&hub).await, 1300);
    assert!(turns >= 2);
    hub.done().await;
}

#[tokio::test]
async fn a_place_from_before_the_week_starts_the_week_again() {
    let hub = hub(passed(1, 3, 2 * 60 * 60)).await;
    load(&hub).await;
    hub.github.change(1, |web| {
        web.runs[0]["run_attempt"] = json!(2);
        web.runs[0]["conclusion"] = json!("failure");
        web.runs[0]["updated_at"] = json!(at(0));
    });

    // The week was interrupted long ago. The newest builds are not due.
    hub.set(
        "runs_checked_at = NOW() - INTERVAL '9 days', runs_week_page = 3,
         runs_week_until = NOW() - INTERVAL '8 days', runs_listed_at = NOW(),
         runs_next_at = NULL",
    )
    .await;
    hub.sync().await;

    assert!(stored(&hub).await.contains(&"1 failure 2".to_string()));
    hub.done().await;
}

#[tokio::test]
async fn a_single_build_that_is_forbidden_is_no_missing_permission() {
    let mut runs = passed(100, 60, 60);
    runs.extend((1..=3).map(|id| run(id, 90 + id, "queued", None)));
    let hub = hub(runs).await;
    load(&hub).await;
    hub.github
        .answer_next(Answer::status(403).for_path("/repos/example/web/actions/runs/1"));
    let before = hub.asked();

    later(&hub).await;

    assert_eq!(single(&hub.asked_since(before)), ["1", "2", "3"]);
    let state = builds(&hub).await;
    assert_eq!(state.runs_error, None);
    assert!(about(state.wait, 300), "{:?}", state.wait);
    hub.done().await;
}

#[tokio::test]
async fn a_renamed_repository_waits_for_the_pull_requests() {
    let hub = hub(passed(1, 3, 600)).await;
    hub.sync().await;
    hub.set("runs_next_at = NULL, runs_listed_at = NULL").await;
    hub.github.answer_next(
        Answer::status(301)
            .header("location", "https://api.github.com/repositories/1")
            .for_path(RUNS),
    );

    hub.sync().await;

    assert_eq!(builds(&hub).await.runs_error, None);
    assert!(holds(&hub, 1, "runs_attempts = 0").await);
    let wait = builds(&hub).await.wait;
    assert!(about(wait, 300), "{wait:?}");
    hub.done().await;
}

#[tokio::test]
async fn a_failure_at_the_reserve_does_not_shorten_the_pause() {
    let hub = hub(passed(1, 3, 600)).await;
    hub.sync().await;
    hub.set("runs_next_at = NULL, runs_listed_at = NULL").await;
    hub.github.answer_next(
        Answer::status(500)
            .header("x-ratelimit-limit", 5000)
            .header("x-ratelimit-remaining", 10)
            .header("x-ratelimit-reset", Utc::now().timestamp() + 900)
            .for_path(RUNS),
    );

    hub.sync().await;

    let wait = builds(&hub).await.wait;
    assert!(about(wait, 900), "{wait:?}");
    hub.done().await;
}

/// An answer of GitHub that the account's hourly limit of REST is used up.
fn used_up(reset: i64) -> Answer {
    Answer::status(403)
        .header("x-ratelimit-remaining", 0)
        .header("x-ratelimit-limit", 5000)
        .header("x-ratelimit-reset", reset)
        .for_path(RUNS)
}

#[tokio::test]
async fn a_used_up_hourly_limit_makes_only_the_builds_wait() {
    let hub = two().await;
    hub.set("runs_next_at = NULL, runs_listed_at = NULL, runs_turn_at = NULL")
        .await;
    let reset = Utc::now().timestamp() + 900;
    hub.github.answer_next(used_up(reset));
    hub.github
        .answer_next(used_up(reset).for_path("/repos/example/api/actions/runs"));
    let before = hub.asked();

    hub.again().await;

    let asked = hub.asked_since(before);
    assert_eq!(asked.iter().filter(|a| a.path != "/graphql").count(), 1);
    assert_eq!(paused(&hub).await, None);
    let waits = hub
        .strings(
            "SELECT EXTRACT(EPOCH FROM runs_next_at - NOW())::bigint::text
             FROM github_repositories WHERE connection_id = $1",
        )
        .await;
    assert_eq!(waits.len(), 2);
    for wait in waits {
        assert!(about(wait.parse().ok(), 900), "{wait}");
    }
    let claimed: Option<DateTime<Utc>> =
        sqlx::query_scalar("SELECT claimed_until FROM github_connections WHERE id = $1")
            .bind(hub.connection)
            .fetch_one(&hub.pool)
            .await
            .unwrap();
    assert_eq!(claimed, None);
    // The pull requests take their next turn.
    let before = hub.asked();
    hub.set("next_sync_at = NOW()").await;
    assert_eq!(hub.sync().await, 2);
    assert!(hub.asked_since(before).iter().all(|a| a.path == "/graphql"));
    hub.done().await;
}

#[tokio::test]
async fn a_used_up_limit_that_names_a_time_to_retry_pauses_the_connection() {
    let hub = hub(passed(1, 3, 600)).await;
    hub.sync().await;
    hub.set("runs_next_at = NULL, runs_listed_at = NULL").await;
    hub.github
        .answer_next(used_up(Utc::now().timestamp() + 900).header("retry-after", 600));

    hub.sync().await;

    assert_eq!(paused(&hub).await, Some(true));
    hub.done().await;
}

/// `example/web` with these runs, loaded, and a second repository whose pull requests can
/// be made due in the middle of a turn of `example/web`.
async fn with_another(runs: Vec<Value>) -> Hub {
    let mut web = web();
    web.runs = runs;
    let hub = start(vec![web, repository(2, "example/api")]).await;
    hub.sync().await;
    hub
}

/// A round whose request of `path` is late. The pull requests of the other repository
/// become due meanwhile, so that nothing is asked after it.
async fn interrupted_at(hub: &Hub, path: &'static str) {
    hub.set("runs_next_at = CASE WHEN github_id = 2 THEN NOW() + INTERVAL '1 hour' END")
        .await;
    hub.github
        .answer_next(Answer::usual().for_path(path).delay(LATE));
    let turn = until_asked(hub, path).await;
    sqlx::query(
        "UPDATE github_repositories SET next_sync_at = NOW()
         WHERE connection_id = $1 AND github_id = 2",
    )
    .bind(hub.connection)
    .execute(&hub.pool)
    .await
    .unwrap();
    let before = hub.asked();
    turn.await.unwrap();
    assert_eq!(hub.asked_since(before).len(), 0);
}

#[tokio::test]
async fn an_interrupted_asking_one_by_one_does_not_start_the_turn_again() {
    let mut runs = passed(100, 60, 60);
    runs.extend((1..=2).map(|id| run(id, 8 * 24 * 60 + id, "queued", None)));
    let hub = with_another(runs).await;
    hub.set("runs_listed_at = NULL, runs_checked_at = NOW() - INTERVAL '2 hours'")
        .await;
    interrupted_at(&hub, "/repos/example/web/actions/runs/1").await;
    let before = hub.asked();

    hub.sync().await;

    // The pull requests, and then the last week without the newest and the single ones.
    let asked = hub.asked_since(before);
    let builds_asked = requests(&asked);
    assert!(!builds_asked.is_empty());
    assert!(
        builds_asked
            .iter()
            .all(|a| parameter(&a.query, "created").is_some()),
        "{:?}",
        builds_asked.iter().map(|a| &a.path).collect::<Vec<_>>()
    );
    // The next regular turn goes on one by one.
    let before = hub.asked();
    later(&hub).await;
    assert_eq!(single(&hub.asked_since(before)), ["2", "1"]);
    hub.done().await;
}

#[tokio::test]
async fn a_build_that_was_deleted_goes_also_when_the_list_is_unchanged() {
    let mut runs = passed(100, 3, 600);
    runs.push(run(1, 5, "in_progress", None));
    let hub = with_another(runs).await;
    hub.github
        .change(1, |web| web.runs.retain(|run| run["id"] != 1));
    hub.set("runs_listed_at = NULL").await;
    // The newest are read without the run, and it is not asked for in that round.
    interrupted_at(&hub, RUNS).await;
    assert_eq!(stored(&hub).await[0], "1 running 1");
    let before = hub.asked();

    later(&hub).await;

    let asked = hub.asked_since(before);
    assert!(requests(&asked)[0].headers.contains_key("if-none-match"));
    assert_eq!(single(&asked), ["1"]);
    assert_eq!(count(&hub).await, 3);
    hub.done().await;
}

#[tokio::test]
async fn a_build_that_ended_while_it_was_asked_for_stays() {
    let mut runs = passed(100, 3, 600);
    runs.push(run(1, 5, "in_progress", None));
    let hub = hub(runs).await;
    hub.sync().await;
    hub.github
        .change(1, |web| web.runs.retain(|run| run["id"] != 1));
    hub.set("runs_next_at = NULL, runs_listed_at = NULL").await;
    let path = "/repos/example/web/actions/runs/1";
    hub.github
        .answer_next(Answer::usual().for_path(path).delay(LATE));
    let turn = until_asked(&hub, path).await;

    // A message tells how it ended before GitHub answers that there is no such build.
    sqlx::query(
        "UPDATE github_runs SET state = 'failure'
         WHERE run_id = 1 AND repository_id IN
             (SELECT id FROM github_repositories WHERE connection_id = $1)",
    )
    .bind(hub.connection)
    .execute(&hub.pool)
    .await
    .unwrap();
    turn.await.unwrap();

    assert_eq!(stored(&hub).await[0], "1 failure 1");
    hub.done().await;
}

/// A token and a webhook that has told of a build.
async fn told() -> Hub {
    let mut web = web();
    web.runs = passed(1, 3, 600);
    let hub = start_with(vec![web], true).await;
    send(
        &hub,
        "workflow_run",
        message(run(9, 5, "completed", Some("success"))),
    )
    .await;
    hub.sync().await;
    hub
}

#[tokio::test]
async fn removing_the_webhook_brings_the_builds_back_to_five_minutes() {
    let hub = told().await;
    assert!(about(builds(&hub).await.wait, 3600));

    hub.request(Method::DELETE, "/webhook", Value::Null).await;

    let wait = builds(&hub).await.wait;
    assert!(about(wait, 300), "{wait:?}");
    let told: Option<DateTime<Utc>> = sqlx::query_scalar(
        "SELECT runs_event_at FROM github_repositories WHERE connection_id = $1",
    )
    .bind(hub.connection)
    .fetch_one(&hub.pool)
    .await
    .unwrap();
    assert_eq!(told, None);
    hub.done().await;
}

#[tokio::test]
async fn removing_the_webhook_keeps_a_pause_of_the_builds() {
    let hub = told().await;
    hub.github.change(1, |web| web.actions = false);
    hub.set("runs_next_at = NULL, runs_listed_at = NOW() - INTERVAL '2 hours'")
        .await;
    hub.sync().await;
    assert!(about(builds(&hub).await.wait, 3600));
    hub.set("runs_next_at = NOW() + INTERVAL '30 minutes'")
        .await;

    hub.request(Method::DELETE, "/webhook", Value::Null).await;

    let wait = builds(&hub).await.wait;
    assert!(about(wait, 1800), "{wait:?}");
    hub.done().await;
}

#[tokio::test]
async fn builds_are_asked_for_hourly_only_with_a_webhook_that_missed_nothing() {
    for (webhook, missed) in [(true, "NOW()"), (false, "NULL")] {
        let mut web = web();
        web.runs = passed(1, 3, 600);
        let hub = start_with(vec![web], webhook).await;
        hub.set(&format!("runs_event_at = NOW(), missed_at = {missed}"))
            .await;

        hub.sync().await;

        let wait = builds(&hub).await.wait;
        assert!(about(wait, 300), "webhook {webhook}: {wait:?}");
        hub.done().await;
    }
}

#[tokio::test]
async fn a_repository_that_the_token_loses_forgets_why_builds_were_missing() {
    let hub = start_with(vec![web()], true).await;
    hub.sync().await;
    hub.set("runs_error = 'actions'").await;
    hub.github.remove(1);

    hub.request(Method::POST, "/repositories", Value::Null)
        .await;

    assert_eq!(builds(&hub).await.runs_error, None);
    hub.done().await;
}
