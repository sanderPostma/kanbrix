use std::time::Duration;

use super::support::{
    github::{Answer, Asked, FakeGitHub, Query, Repository, TOKEN},
    log::Log,
    *,
};
use axum::{
    http::{Method, StatusCode},
    Router,
};
use chrono::{DateTime, Months, SecondsFormat, TimeDelta, Utc};
use kanbrix_api::{
    config::AppConfig,
    domain::github::{
        sync::{sync_due, Rounds},
        worker::handle_pending,
    },
};
use serde_json::{json, Value};
use sqlx::{
    postgres::{PgConnectOptions, PgListener, PgPoolOptions},
    AssertSqlSafe, PgPool,
};
use uuid::Uuid;

const OTHER_TOKEN: &str = "github_pat_other_9876543210";

/// How late an answer is that something happens during.
const LATE: Duration = Duration::from_millis(1500);

/// A workspace with the project `KEY` and a connection with a token, whose repositories are all
/// ticked.
pub(crate) struct Hub {
    pub(crate) pool: PgPool,
    pub(crate) github: FakeGitHub,
    pub(crate) app: Router,
    pub(crate) config: AppConfig,
    pub(crate) owner: Fixture,
    pub(crate) connection: Uuid,
}

pub(crate) fn time(minutes_ago: i64) -> String {
    (Utc::now() - TimeDelta::minutes(minutes_ago)).to_rfc3339_opts(SecondsFormat::Secs, true)
}

/// Open pull request, last changed `minutes_ago`.
pub(crate) fn pull(number: i64, title: &str, minutes_ago: i64) -> Value {
    json!({
        "number": number, "title": title, "body": "", "state": "OPEN", "isDraft": false,
        "headRefName": format!("topic-{number}"), "baseRefName": "main",
        "headRefOid": "abc", "headRepository": {"databaseId": 1}, "mergeCommit": null,
        "author": {"__typename": "User", "login": "jane-doe"},
        "createdAt": time(minutes_ago + 5), "updatedAt": time(minutes_ago), "mergedAt": null,
        "latestReviews": {"nodes": []}, "latestOpinionatedReviews": {"nodes": []},
        "reviewRequests": {"nodes": []},
    })
}

/// `count` pull requests, numbered from 1, the first changed last, all `from` minutes ago or
/// earlier.
fn pulls(count: i64, from: i64) -> Vec<Value> {
    (1..=count)
        .map(|number| pull(number, "Change", from + number))
        .collect()
}

pub(crate) fn branch(name: &str, commit: &str) -> Value {
    json!({"name": name, "target": {
        "oid": commit, "message": "Change\n\nMore", "committedDate": time(600),
        "author": {"name": "Jane Doe", "user": {"login": "jane-doe"}},
    }})
}

pub(crate) fn repository(id: i64, name: &str) -> Repository {
    let mut repository = Repository::new(id, name);
    repository.branches = vec![branch("main", "aaa")];
    repository
}

pub(crate) fn web() -> Repository {
    let mut web = repository(1, "example/web");
    web.pull_requests = vec![pull(7, "KEY-1 Sign in", 60)];
    web.branches.push(branch("KEY-2-fix", "bbb"));
    web
}

pub(crate) async fn start(repositories: Vec<Repository>) -> Hub {
    start_with(repositories, false).await
}

pub(crate) async fn start_with(repositories: Vec<Repository>, webhook: bool) -> Hub {
    let pool = test_pool().await;
    let github = FakeGitHub::start().await;
    for repository in repositories {
        github.add(repository);
    }
    let mut config = test_config();
    config.github_api = github.url.clone();
    let app = test_router_with_config(pool.clone(), config.clone());
    let owner = fixture(&pool, "Owner").await;
    sqlx::query("INSERT INTO projects(workspace_id,name,project_key) VALUES($1,'KEY','KEY')")
        .bind(owner.workspace_id)
        .execute(&pool)
        .await
        .unwrap();
    let base = format!(
        "/api/v1/workspaces/{}/integrations/github",
        owner.workspace_id
    );
    let body = json!({"name": "Example", "webhook": webhook, "token": TOKEN});
    let created = json_request(
        &app,
        &owner.token,
        Method::POST,
        &base,
        body,
        StatusCode::OK,
    )
    .await;
    let connection: Uuid = created["connection"]["id"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap();
    let hub = Hub {
        pool,
        github,
        app,
        config,
        owner,
        connection,
    };
    for repository in created["connection"]["repositories"].as_array().unwrap() {
        hub.tick(repository["id"].as_str().unwrap(), true).await;
    }
    hub
}

/// A repository's row, as far as these tests look at it.
#[derive(Debug, sqlx::FromRow)]
pub(crate) struct Row {
    pub(crate) full_name: String,
    pub(crate) url: String,
    pub(crate) private: bool,
    pub(crate) default_branch: String,
    pub(crate) node_id: Option<String>,
    pub(crate) synced_at: Option<DateTime<Utc>>,
    pub(crate) sync_error: Option<String>,
    pub(crate) sync_attempts: i32,
    pub(crate) newest_at: Option<DateTime<Utc>>,
    pub(crate) history_from: Option<DateTime<Utc>>,
    pub(crate) history_cursor: Option<String>,
    pub(crate) history_done_at: Option<DateTime<Utc>>,
    pub(crate) history_loaded: i32,
    pub(crate) history_restarts: i32,
    pub(crate) branches_at: Option<DateTime<Utc>>,
    pub(crate) branches_count: Option<i32>,
    pub(crate) missed_at: Option<DateTime<Utc>>,
    /// Seconds until the next turn.
    pub(crate) wait: Option<i64>,
}

#[derive(Debug, sqlx::FromRow)]
struct ConnectionRow {
    token_error: Option<String>,
    claimed_until: Option<DateTime<Utc>>,
    /// Seconds for which GitHub is not asked.
    pause: Option<i64>,
    /// How long ago, in seconds counted up to 30, the list of repositories was read.
    listed_ago: Option<i64>,
}

pub(crate) fn about(seconds: Option<i64>, expected: i64) -> bool {
    seconds.is_some_and(|seconds| (expected - 30.min(expected)..=expected).contains(&seconds))
}

impl Hub {
    pub(crate) fn base(&self) -> String {
        format!(
            "/api/v1/workspaces/{}/integrations/github/{}",
            self.owner.workspace_id, self.connection
        )
    }

    pub(crate) async fn request(&self, method: Method, path: &str, body: Value) -> Value {
        let path = format!("{}{path}", self.base());
        json_request(
            &self.app,
            &self.owner.token,
            method,
            &path,
            body,
            StatusCode::OK,
        )
        .await
    }

    pub(crate) async fn tick(&self, repository: &str, enabled: bool) {
        let path = format!("/repositories/{repository}");
        self.request(Method::PUT, &path, json!({ "enabled": enabled }))
            .await;
    }

    pub(crate) async fn sync(&self) -> usize {
        sync_due(&self.pool, &self.config, Some(self.connection))
            .await
            .unwrap()
    }

    /// Lets every repository that is read be due, without a pause or a claim.
    pub(crate) async fn due(&self) {
        self.set("next_sync_at = NOW()").await;
        self.connection_set("paused_until = NULL").await;
    }

    pub(crate) async fn again(&self) -> usize {
        self.due().await;
        self.sync().await
    }

    pub(crate) async fn set(&self, assignments: &str) {
        let sql = format!(
            "UPDATE github_repositories SET {assignments}
             WHERE connection_id = $1 AND next_sync_at IS NOT NULL"
        );
        sqlx::query(AssertSqlSafe(sql))
            .bind(self.connection)
            .execute(&self.pool)
            .await
            .unwrap();
    }

    pub(crate) async fn connection_set(&self, assignments: &str) {
        let sql = format!("UPDATE github_connections SET {assignments} WHERE id = $1");
        sqlx::query(AssertSqlSafe(sql))
            .bind(self.connection)
            .execute(&self.pool)
            .await
            .unwrap();
    }

    pub(crate) async fn row(&self, github_id: i64) -> Row {
        sqlx::query_as(
            "SELECT *, EXTRACT(EPOCH FROM next_sync_at - NOW())::bigint AS wait
             FROM github_repositories WHERE connection_id = $1 AND github_id = $2",
        )
        .bind(self.connection)
        .bind(github_id)
        .fetch_one(&self.pool)
        .await
        .unwrap()
    }

    async fn connection_row(&self) -> ConnectionRow {
        sqlx::query_as(
            "SELECT token_error, claimed_until,
                    EXTRACT(EPOCH FROM paused_until - NOW())::bigint AS pause,
                    30 - EXTRACT(EPOCH FROM NOW() - listed_at)::bigint AS listed_ago
             FROM github_connections WHERE id = $1",
        )
        .bind(self.connection)
        .fetch_one(&self.pool)
        .await
        .unwrap()
    }

    pub(crate) async fn strings(&self, sql: &'static str) -> Vec<String> {
        sqlx::query_scalar(sql)
            .bind(self.connection)
            .fetch_all(&self.pool)
            .await
            .unwrap()
    }

    /// The pull requests as `number title`.
    pub(crate) async fn pull_requests(&self) -> Vec<String> {
        self.strings(
            "SELECT p.number || ' ' || p.title FROM github_pull_requests p
             JOIN github_repositories r ON r.id = p.repository_id
             WHERE r.connection_id = $1 ORDER BY p.number",
        )
        .await
    }

    /// The branches as `name commit`, deleted ones as `name deleted`.
    pub(crate) async fn branches(&self) -> Vec<String> {
        self.strings(
            "SELECT b.name || ' ' || CASE WHEN b.deleted_at IS NULL
                 THEN COALESCE(b.commit_id, '-') ELSE 'deleted' END
             FROM github_branches b JOIN github_repositories r ON r.id = b.repository_id
             WHERE r.connection_id = $1 ORDER BY b.name COLLATE \"C\"",
        )
        .await
    }

    async fn keys(&self) -> Vec<String> {
        self.strings(
            "SELECT k.item || ' ' || k.project_key || '-' || k.number FROM github_named_keys k
             JOIN github_repositories r ON r.id = k.repository_id
             WHERE r.connection_id = $1 ORDER BY 1",
        )
        .await
    }

    pub(crate) fn asked_since(&self, from: usize) -> Vec<Asked> {
        self.github.asked().split_off(from)
    }

    pub(crate) fn asked(&self) -> usize {
        self.github.asked().len()
    }

    /// Starts a turn in the background and returns once the fake got the query `count` times.
    pub(crate) async fn until_asked(
        &self,
        query: Query,
        count: usize,
    ) -> tokio::task::JoinHandle<usize> {
        let before = self.asked();
        let (pool, config, connection) = (self.pool.clone(), self.config.clone(), self.connection);
        let turn =
            tokio::spawn(async move { sync_due(&pool, &config, Some(connection)).await.unwrap() });
        while of(&self.asked_since(before), query).len() < count {
            assert!(!turn.is_finished(), "the question was never asked");
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        turn
    }

    /// A query about to be answered late.
    pub(crate) fn late(&self, query: Query) {
        self.github
            .answer_next(Answer::usual().for_query(query).delay(LATE));
    }

    /// Receives a message of a webhook and handles it.
    pub(crate) async fn deliver(&self, event: &str, payload: Value) {
        sqlx::query(
            "INSERT INTO github_deliveries
                 (connection_id, delivery_id, event, github_repository_id, payload)
             VALUES ($1, $2, $3, 1, $4)",
        )
        .bind(self.connection)
        .bind(Uuid::new_v4().to_string())
        .bind(event)
        .bind(payload)
        .execute(&self.pool)
        .await
        .unwrap();
        handle_pending(&self.pool, Some(self.owner.workspace_id))
            .await
            .unwrap();
    }

    pub(crate) async fn done(self) {
        cleanup(&self.pool, &[self.owner]).await;
    }
}

/// The requests that are this query.
pub(crate) fn of(asked: &[Asked], query: Query) -> Vec<&Asked> {
    asked
        .iter()
        .filter(|asked| {
            let Some(text) = asked.body["query"].as_str() else {
                return false;
            };
            query
                == if text.contains("pullRequests(") {
                    Query::PullRequests
                } else if text.contains("committedDate") {
                    Query::Branches
                } else {
                    Query::Overview
                }
        })
        .collect()
}

fn lists(asked: &[Asked]) -> usize {
    asked
        .iter()
        .filter(|asked| asked.path == "/user/repos")
        .count()
}

/// The size and cursor of each query for pull requests.
fn pages(asked: &[Asked]) -> Vec<(u64, Option<String>)> {
    of(asked, Query::PullRequests)
        .into_iter()
        .map(|asked| {
            let variables = &asked.body["variables"];
            (
                variables["first"].as_u64().unwrap(),
                variables["after"].as_str().map(String::from),
            )
        })
        .collect()
}

#[tokio::test]
async fn a_first_turn_loads_the_history_and_the_branches() {
    let hub = start(vec![web()]).await;
    let mut gone = pull(8, "Old work", 70);
    gone["author"] = Value::Null;
    hub.github.change(1, |web| web.pull_requests.push(gone));
    let asked = hub.asked();

    assert_eq!(hub.sync().await, 1);

    assert_eq!(hub.pull_requests().await, ["7 KEY-1 Sign in", "8 Old work"]);
    assert_eq!(hub.branches().await, ["KEY-2-fix bbb", "main aaa"]);
    assert_eq!(hub.keys().await, ["7 KEY-1", "KEY-2-fix KEY-2"]);
    let authors = hub
        .strings(
            "SELECT p.author FROM github_pull_requests p
             JOIN github_repositories r ON r.id = p.repository_id
             WHERE r.connection_id = $1 ORDER BY p.number",
        )
        .await;
    assert_eq!(authors, ["jane-doe", ""]);
    let asked = hub.asked_since(asked);
    assert_eq!(of(&asked, Query::Overview).len(), 1);
    assert_eq!(pages(&asked), [(50, None)]);
    assert_eq!(of(&asked, Query::Branches).len(), 1);
    assert_eq!(lists(&asked), 0);

    let row = hub.row(1).await;
    assert!(row.synced_at.is_some() && row.history_done_at.is_some() && row.newest_at.is_some());
    assert_eq!((row.history_loaded, row.history_cursor), (2, None));
    assert_eq!((row.sync_error, row.sync_attempts), (None, 0));
    assert_eq!(row.branches_count, Some(2));
    assert!(row.branches_at.is_some() && row.missed_at.is_none());
    assert!(about(row.wait, 300), "{:?}", row.wait);
    let year = Utc::now().checked_sub_months(Months::new(12)).unwrap();
    assert!((row.history_from.unwrap() - year).abs() < TimeDelta::minutes(1));
    let connection = hub.connection_row().await;
    assert_eq!((connection.claimed_until, connection.pause), (None, None));

    // Nothing is due, so nothing is asked.
    assert_eq!(hub.sync().await, 0);
    let before = hub.asked();
    assert_eq!(hub.sync().await, 0);
    assert_eq!(hub.asked(), before);
    hub.done().await;
}

#[tokio::test]
async fn a_turn_takes_over_what_the_overview_says() {
    let hub = start(vec![web()]).await;
    hub.github.change(1, |web| {
        web.full_name = "other/site".into();
        web.url = "https://github.com/other/site".into();
        web.private = false;
        web.default_branch = "trunk".into();
    });
    hub.sync().await;

    let row = hub.row(1).await;
    assert_eq!(row.full_name, "other/site");
    assert_eq!(row.url, "https://github.com/other/site");
    assert_eq!((row.private, row.default_branch.as_str()), (false, "trunk"));
    assert_eq!(row.node_id.as_deref(), Some("R_1"));
    hub.done().await;
}

#[tokio::test]
async fn history_ends_at_the_chosen_date() {
    let day = 24 * 60;
    let mut web = web();
    web.pull_requests = vec![
        pull(1, "New", day),
        pull(2, "Months old", 200 * day),
        pull(3, "Years old", 900 * day),
    ];
    let hub = start(vec![web]).await;
    hub.request(Method::POST, "/load", json!({"history_months": 3}))
        .await;
    hub.sync().await;
    assert_eq!(hub.pull_requests().await, ["1 New"]);
    let row = hub.row(1).await;
    assert_eq!(
        (row.history_loaded, row.history_done_at.is_some()),
        (1, true)
    );
    let three = Utc::now().checked_sub_months(Months::new(3)).unwrap();
    assert!((row.history_from.unwrap() - three).abs() < TimeDelta::minutes(1));

    hub.request(Method::POST, "/load", json!({"history_months": null}))
        .await;
    hub.sync().await;
    assert_eq!(
        hub.pull_requests().await,
        ["1 New", "2 Months old", "3 Years old"]
    );
    let row = hub.row(1).await;
    assert_eq!((row.history_loaded, row.history_from), (3, None));
    assert!(row.history_done_at.is_some());
    hub.done().await;
}

#[tokio::test]
async fn a_long_history_takes_several_turns_and_continues_after_a_restart() {
    let mut web = web();
    web.pull_requests = pulls(520, 3000);
    let hub = start(vec![web]).await;

    hub.sync().await;
    let row = hub.row(1).await;
    assert_eq!(row.history_loaded, 500);
    assert!(row.history_done_at.is_none() && row.history_cursor.is_some());
    // Five seconds from the end of the turn, of which some may have passed.
    assert!(row.wait.is_some_and(|wait| wait <= 5), "{:?}", row.wait);
    // A server that stopped in the middle keeps its claim until it runs out.
    hub.connection_set("claimed_until = NOW() + INTERVAL '5 minutes'")
        .await;
    assert_eq!(hub.again().await, 0);
    hub.connection_set("claimed_until = NOW() - INTERVAL '1 second'")
        .await;
    // Something changes while the history is loaded.
    hub.github
        .change(1, |web| web.pull_requests.push(pull(900, "Fresh", 0)));
    let asked = hub.asked();
    assert_eq!(hub.sync().await, 1);

    let asked = hub.asked_since(asked);
    let cursors = pages(&asked);
    assert_eq!(cursors[0], (50, None), "the changes first");
    assert_eq!(cursors[1], (50, row.history_cursor), "then the history");
    assert_eq!(cursors.len(), 2);
    let row = hub.row(1).await;
    assert_eq!(row.history_loaded, 520);
    assert!(row.history_done_at.is_some() && row.history_cursor.is_none());
    assert_eq!(hub.pull_requests().await.len(), 521);
    assert!(row.missed_at.is_none(), "the first load misses nothing");
    hub.done().await;
}

#[tokio::test]
async fn changes_are_read_until_what_is_known() {
    let mut web = web();
    web.pull_requests = pulls(120, 3000);
    let hub = start(vec![web]).await;
    hub.sync().await;
    let known = hub.row(1).await.newest_at.unwrap();
    hub.github.change(1, |web| {
        web.pull_requests[2] = pull(3, "Renamed", 1);
        web.pull_requests.push(pull(121, "Fresh", 0));
    });
    let asked = hub.asked();

    hub.again().await;

    assert_eq!(pages(&hub.asked_since(asked)), [(50, None)]);
    let stored = hub.pull_requests().await;
    assert!(stored.contains(&"3 Renamed".into()) && stored.contains(&"121 Fresh".into()));
    assert!(hub.row(1).await.newest_at.unwrap() > known);
    hub.done().await;
}

#[tokio::test]
async fn a_pass_over_the_changes_that_is_cut_off_starts_at_the_front() {
    let hub = start(vec![web()]).await;
    hub.sync().await;
    let known = hub.row(1).await.newest_at;
    hub.github.change(1, |web| {
        web.pull_requests = (1..=60).map(|number| pull(number, "Fresh", 0)).collect();
    });
    for answer in [Answer::usual(), Answer::status(500), Answer::status(500)] {
        hub.github
            .answer_next(answer.for_query(Query::PullRequests));
    }
    hub.again().await;
    assert_eq!(hub.row(1).await.newest_at, known);
    assert_eq!(hub.row(1).await.sync_attempts, 1);

    let asked = hub.asked();
    hub.again().await;
    let cursors = pages(&hub.asked_since(asked));
    assert_eq!((cursors.len(), &cursors[0]), (2, &(50, None)));
    assert!(hub.row(1).await.newest_at > known);
    assert_eq!(hub.pull_requests().await.len(), 60);
    hub.done().await;
}

#[tokio::test]
async fn after_a_page_that_is_not_answered_the_turn_asks_for_ten() {
    let mut web = web();
    web.pull_requests = pulls(70, 60);
    let hub = start(vec![web]).await;
    hub.github.answer_next(
        Answer::graphql_error("RESOURCE_LIMITS_EXCEEDED", &[], Value::Null)
            .for_query(Query::PullRequests),
    );
    let asked = hub.asked();
    hub.sync().await;

    let sizes: Vec<u64> = pages(&hub.asked_since(asked))
        .into_iter()
        .map(|(size, _)| size)
        .collect();
    assert_eq!(sizes, [50, 10, 10, 10, 10, 10, 10, 10]);
    assert_eq!(hub.row(1).await.history_loaded, 70);
    assert_eq!(hub.row(1).await.sync_attempts, 0);
    hub.done().await;
}

#[tokio::test]
async fn an_item_that_cannot_be_read_is_left_out() {
    let hub = start(vec![web()]).await;
    hub.github.change(1, |web| {
        web.pull_requests
            .push(json!({"number": 9, "updatedAt": time(1)}))
    });
    hub.sync().await;
    assert_eq!(hub.pull_requests().await, ["7 KEY-1 Sign in"]);
    assert!(hub.row(1).await.history_done_at.is_some());
    hub.done().await;
}

#[tokio::test]
async fn reviewers_that_github_does_not_tell_are_kept() {
    let hub = start(vec![web()]).await;
    hub.github.change(1, |web| {
        web.pull_requests[0]["reviewRequests"] =
            json!({"nodes": [{"requestedReviewer": {"__typename": "User", "login": "rev"}}]});
    });
    hub.sync().await;
    hub.github.change(1, |web| {
        web.pull_requests[0]["reviewRequests"] = Value::Null;
        web.pull_requests[0]["updatedAt"] = json!(time(0));
    });
    hub.again().await;

    let reviews = hub
        .strings(
            "SELECT p.reviews->0->>'name' FROM github_pull_requests p
             JOIN github_repositories r ON r.id = p.repository_id WHERE r.connection_id = $1",
        )
        .await;
    assert_eq!(reviews, ["rev"]);
    hub.done().await;
}

#[tokio::test]
async fn branches_are_read_again_when_they_may_have_changed() {
    let hub = start(vec![web()]).await;
    hub.sync().await;
    let read = |from: usize| of(&hub.asked_since(from), Query::Branches).len();

    let asked = hub.asked();
    hub.again().await;
    assert_eq!(read(asked), 0);

    hub.github.change(1, |web| web.pushed_at = Some(time(1)));
    let asked = hub.asked();
    hub.again().await;
    assert_eq!(read(asked), 1);

    hub.github
        .change(1, |web| web.branches.push(branch("new", "ccc")));
    let asked = hub.asked();
    hub.again().await;
    assert_eq!(read(asked), 1);
    assert_eq!(
        hub.branches().await,
        ["KEY-2-fix bbb", "main aaa", "new ccc"]
    );

    hub.set("branches_at = NOW() - INTERVAL '61 minutes'").await;
    let asked = hub.asked();
    hub.again().await;
    assert_eq!(read(asked), 1);
    hub.done().await;
}

/// A second page of branches that says the list has another length.
fn other_length(total: i64) -> Answer {
    Answer::json(json!({"data": {"node": {"refs": {
        "totalCount": total, "pageInfo": {"hasNextPage": false, "endCursor": null}, "nodes": [],
    }}}}))
    .for_query(Query::Branches)
}

#[tokio::test]
async fn a_list_of_branches_that_changes_while_it_is_read_is_asked_again() {
    let mut web = web();
    web.branches = (100..250)
        .map(|number| branch(&format!("b{number}"), "aaa"))
        .collect();
    let hub = start(vec![web]).await;
    let pairs = |hub: &Hub, times: usize| {
        for _ in 0..times {
            hub.github
                .answer_next(Answer::usual().for_query(Query::Branches));
            hub.github.answer_next(other_length(149));
        }
    };

    pairs(&hub, 1);
    let asked = hub.asked();
    hub.sync().await;
    assert_eq!(of(&hub.asked_since(asked), Query::Branches).len(), 4);
    assert_eq!(hub.branches().await.len(), 150);
    assert_eq!(hub.row(1).await.branches_count, Some(150));

    // Three times in a row: what was read is stored, but nothing is deleted.
    hub.github.change(1, |web| {
        web.branches.remove(149);
        web.branches.push(branch("z", "zzz"));
        web.pushed_at = Some(time(1));
    });
    let read = hub.row(1).await.branches_at;
    pairs(&hub, 3);
    let asked = hub.asked();
    hub.again().await;
    assert_eq!(of(&hub.asked_since(asked), Query::Branches).len(), 6);
    let branches = hub.branches().await;
    assert!(branches.contains(&"b249 aaa".into()), "{branches:?}");
    assert_eq!(hub.row(1).await.branches_at, read);

    hub.again().await;
    let branches = hub.branches().await;
    assert!(branches.contains(&"b249 deleted".into()) && branches.contains(&"z zzz".into()));
    hub.done().await;
}

#[tokio::test]
async fn a_webhook_message_during_the_listing_wins() {
    let hub = start_with(vec![web()], true).await;
    hub.sync().await;
    hub.github.change(1, |web| web.pushed_at = Some(time(30)));
    hub.due().await;
    hub.late(Query::Branches);
    let turn = hub.until_asked(Query::Branches, 1).await;
    let payload = json!({
        "ref_type": "branch", "ref": "KEY-3-new",
        "repository": {"id": 1, "full_name": "example/web", "pushed_at": time(0)},
    });
    hub.deliver("create", payload).await;
    assert!(
        !turn.is_finished(),
        "the list was stored before the message"
    );
    turn.await.unwrap();

    assert_eq!(
        hub.branches().await,
        ["KEY-2-fix bbb", "KEY-3-new -", "main aaa"]
    );
    hub.done().await;
}

/// Runs `meanwhile` while the question for pull requests is under way, and returns the turn.
async fn during_a_page(hub: &Hub, meanwhile: impl std::future::Future<Output = ()>) {
    hub.late(Query::PullRequests);
    let turn = hub.until_asked(Query::PullRequests, 1).await;
    // No lock is held while GitHub is asked.
    tokio::time::timeout(Duration::from_millis(1200), meanwhile)
        .await
        .expect("nothing waits for the worker");
    turn.await.unwrap();
}

#[tokio::test]
async fn unticking_during_a_page_stores_nothing() {
    let hub = start(vec![web()]).await;
    let id = hub
        .strings("SELECT id::text FROM github_repositories WHERE connection_id = $1")
        .await;
    during_a_page(&hub, hub.tick(&id[0], false)).await;

    assert_eq!(hub.pull_requests().await, Vec::<String>::new());
    assert_eq!(hub.branches().await, Vec::<String>::new());
    let row = hub.row(1).await;
    assert_eq!((row.synced_at, row.newest_at, row.wait), (None, None, None));
    assert_eq!(hub.connection_row().await.claimed_until, None);
    hub.done().await;
}

#[tokio::test]
async fn loading_again_during_a_page_drops_the_answer() {
    let mut web = web();
    web.pull_requests = pulls(60, 60);
    let hub = start(vec![web]).await;
    during_a_page(&hub, async {
        hub.request(Method::POST, "/load", json!({"history_months": 3}))
            .await;
    })
    .await;

    assert_eq!(hub.pull_requests().await, Vec::<String>::new());
    let row = hub.row(1).await;
    assert_eq!((row.history_cursor, row.history_loaded), (None, 0));
    // Due at once, as the load left it.
    assert!(row.newest_at.is_none() && row.wait.is_some_and(|wait| wait <= 0));
    hub.sync().await;
    assert_eq!(hub.row(1).await.history_loaded, 60);
    hub.done().await;
}

#[tokio::test]
async fn a_token_that_is_replaced_during_a_page_drops_the_answer() {
    let hub = start(vec![web()]).await;
    hub.github.accept(OTHER_TOKEN);
    during_a_page(&hub, async {
        hub.request(Method::PUT, "/token", json!({ "token": OTHER_TOKEN }))
            .await;
    })
    .await;

    assert_eq!(hub.pull_requests().await, Vec::<String>::new());
    assert!(hub.row(1).await.synced_at.is_none());
    hub.sync().await;
    assert_eq!(hub.pull_requests().await, ["7 KEY-1 Sign in"]);
    hub.done().await;
}

#[tokio::test]
async fn an_answer_is_dropped_when_the_claim_is_lost() {
    let hub = start(vec![web()]).await;
    during_a_page(&hub, async {
        hub.connection_set("claimed_until = NOW() + INTERVAL '1 hour'")
            .await;
    })
    .await;
    assert_eq!(hub.pull_requests().await, Vec::<String>::new());
    // The other one's claim stays.
    assert!(hub.connection_row().await.claimed_until.is_some());
    hub.done().await;
}

#[tokio::test]
async fn the_claim_is_renewed_while_the_turn_goes_on() {
    let hub = start(vec![web()]).await;
    hub.late(Query::Overview);
    hub.late(Query::Branches);
    let turn = hub.until_asked(Query::Overview, 1).await;
    let first = hub.connection_row().await.claimed_until.unwrap();
    assert!((first - Utc::now() - TimeDelta::minutes(5)).abs() < TimeDelta::seconds(30));
    let before = hub.asked();
    while of(&hub.asked_since(before), Query::Branches).is_empty() {
        assert!(!turn.is_finished(), "the branches were never asked for");
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    assert!(hub.connection_row().await.claimed_until.unwrap() > first);
    turn.await.unwrap();
    assert_eq!(hub.connection_row().await.claimed_until, None);
    hub.done().await;
}

#[tokio::test]
async fn two_servers_ask_once() {
    let hub = start(vec![web()]).await;
    hub.late(Query::Overview);
    let asked = hub.asked();
    let (first, second) = tokio::join!(hub.sync(), hub.sync());
    assert_eq!(first + second, 1);
    assert_eq!(of(&hub.asked_since(asked), Query::Overview).len(), 1);
    hub.done().await;
}

#[tokio::test]
async fn history_moves_no_issue_and_notifies_nobody() {
    let mut web = web();
    let mut merged = pull(8, "Fixes TST-1", 30);
    merged["state"] = json!("MERGED");
    merged["mergedAt"] = json!(time(30));
    merged["body"] = json!("Closes TST-1 @jane-doe");
    web.pull_requests.push(merged);
    let hub = start(vec![web]).await;
    let state = || async {
        let status: Uuid = sqlx::query_scalar("SELECT status_id FROM issues WHERE id = $1")
            .bind(hub.owner.issue_id)
            .fetch_one(&hub.pool)
            .await
            .unwrap();
        let notifications: i64 =
            sqlx::query_scalar("SELECT count(*) FROM notifications WHERE recipient_id = $1")
                .bind(hub.owner.user_id)
                .fetch_one(&hub.pool)
                .await
                .unwrap();
        let comments: i64 = sqlx::query_scalar("SELECT count(*) FROM comments WHERE issue_id = $1")
            .bind(hub.owner.issue_id)
            .fetch_one(&hub.pool)
            .await
            .unwrap();
        (status, notifications, comments)
    };
    let before = state().await;
    hub.sync().await;
    assert_eq!(hub.pull_requests().await.len(), 2);
    assert_eq!(state().await, before);
    hub.done().await;
}

#[tokio::test]
async fn open_windows_are_told_about_the_issues() {
    let mut web = web();
    web.pull_requests = vec![pull(7, "TST-1 Sign in", 60)];
    let hub = start(vec![web]).await;
    let mut notifications = PgListener::connect_with(&hub.pool).await.unwrap();
    notifications.listen("kanbrix_development").await.unwrap();
    hub.sync().await;
    let told = tokio::time::timeout(Duration::from_secs(5), async {
        let issue = hub.owner.issue_id.to_string();
        while notifications.recv().await.unwrap().payload() != issue {}
    })
    .await;
    assert!(told.is_ok(), "no notification arrived");
    hub.done().await;
}

#[tokio::test]
async fn a_refused_token_is_tried_once_a_day() {
    let hub = start(vec![web(), repository(2, "example/api")]).await;
    hub.sync().await;
    hub.github
        .answer_next(Answer::status(401).for_query(Query::Overview));
    let asked = hub.asked();
    hub.again().await;

    assert_eq!(hub.asked_since(asked).len(), 1);
    let connection = hub.connection_row().await;
    assert_eq!(connection.token_error.as_deref(), Some("refused"));
    // No pause: a person can have the list read at any time.
    assert_eq!((connection.pause, connection.claimed_until), (None, None));
    assert!(
        about(connection.listed_ago, 30),
        "{:?}",
        connection.listed_ago
    );
    assert_eq!(hub.pull_requests().await, ["7 KEY-1 Sign in"]);
    hub.set("next_sync_at = NOW()").await;
    let asked = hub.asked();
    assert_eq!(hub.sync().await, 0);
    assert_eq!(hub.asked(), asked);

    // A day later the list is asked first. GitHub not answering leaves the token refused.
    hub.connection_set("listed_at = NOW() - INTERVAL '25 hours'")
        .await;
    hub.github.answer_next(Answer::status(500));
    let asked = hub.asked();
    assert_eq!(hub.sync().await, 0);
    assert_eq!(hub.asked_since(asked).len(), 1);
    assert!(hub.connection_row().await.token_error.is_some());

    // Refused again: another day.
    hub.connection_set("listed_at = NOW() - INTERVAL '25 hours'")
        .await;
    hub.github.answer_next(Answer::status(401));
    let asked = hub.asked();
    hub.sync().await;
    hub.sync().await;
    assert_eq!(hub.asked_since(asked).len(), 1);

    // The token works again.
    hub.connection_set("listed_at = NOW() - INTERVAL '25 hours'")
        .await;
    let asked = hub.asked();
    assert_eq!(hub.sync().await, 2);
    assert_eq!(hub.asked_since(asked)[0].path, "/user/repos");
    assert_eq!(hub.connection_row().await.token_error, None);
    hub.done().await;
}

#[tokio::test]
async fn a_refusal_of_a_former_token_is_not_kept() {
    let hub = start(vec![web()]).await;
    hub.github.accept(OTHER_TOKEN);
    hub.github.answer_next(Answer::status(401).delay(LATE));
    let turn = hub.until_asked(Query::Overview, 1).await;
    hub.request(Method::PUT, "/token", json!({ "token": OTHER_TOKEN }))
        .await;
    turn.await.unwrap();

    let connection = hub.connection_row().await;
    assert_eq!((connection.token_error, connection.pause), (None, None));
    hub.done().await;
}

#[tokio::test]
async fn a_limit_pauses_the_whole_connection() {
    let hub = start(vec![web(), repository(2, "example/api")]).await;
    hub.github
        .answer_next(Answer::status(429).header("retry-after", 600));
    let asked = hub.asked();
    hub.sync().await;

    assert_eq!(hub.asked_since(asked).len(), 1);
    let connection = hub.connection_row().await;
    assert!(about(connection.pause, 600), "{:?}", connection.pause);
    assert_eq!(connection.token_error, None);
    assert_eq!(
        hub.row(1).await.sync_attempts + hub.row(2).await.sync_attempts,
        0
    );
    let asked = hub.asked();
    assert_eq!(hub.sync().await, 0);
    assert_eq!(hub.asked(), asked);
    hub.done().await;
}

#[tokio::test]
async fn a_fifth_of_the_limit_stays_free() {
    let mut web = web();
    web.pull_requests = pulls(70, 60);
    let hub = start(vec![web, repository(2, "example/api")]).await;
    let reset = Utc::now().timestamp() + 900;
    hub.set("next_sync_at = NOW() + INTERVAL '1 hour'").await;
    sqlx::query("UPDATE github_repositories SET next_sync_at = NOW() WHERE connection_id = $1 AND github_id = 1")
        .bind(hub.connection)
        .execute(&hub.pool)
        .await
        .unwrap();
    hub.github.set_limits(5000, 999, reset);
    let asked = hub.asked();
    hub.sync().await;

    // The overview is stored, and nothing more is asked.
    assert_eq!(hub.asked_since(asked).len(), 1);
    assert!(hub.row(1).await.newest_at.is_some());
    let pause = hub.connection_row().await.pause;
    assert!(about(pause, 900), "{pause:?}");

    hub.github.set_limits(5000, 1001, reset);
    hub.again().await;
    assert_eq!(hub.row(1).await.history_loaded, 70);
    assert_eq!(hub.connection_row().await.pause, None);
    hub.done().await;
}

fn forbidden(query: Query, field: &str) -> Answer {
    Answer::graphql_error("FORBIDDEN", &["node", field], json!({"node": null})).for_query(query)
}

#[tokio::test]
async fn a_missing_permission_leaves_the_other_part() {
    let hub = start(vec![web()]).await;
    hub.github.answer_next(forbidden(Query::Branches, "refs"));
    hub.sync().await;
    let row = hub.row(1).await;
    assert_eq!(row.sync_error.as_deref(), Some("contents"));
    assert!(about(row.wait, 3600), "{:?}", row.wait);
    assert_eq!(hub.pull_requests().await.len(), 1);
    assert_eq!((row.branches_at, row.sync_attempts), (None, 0));

    hub.again().await;
    let row = hub.row(1).await;
    assert_eq!(row.sync_error, None);
    assert_eq!(hub.branches().await.len(), 2);

    hub.github
        .answer_next(forbidden(Query::PullRequests, "pullRequests"));
    hub.github
        .change(1, |web| web.branches.push(branch("new", "ccc")));
    hub.again().await;
    let row = hub.row(1).await;
    assert_eq!(row.sync_error.as_deref(), Some("pull_requests"));
    assert!(about(row.wait, 3600), "{:?}", row.wait);
    assert_eq!(hub.branches().await.len(), 3);
    assert!(row.history_done_at.is_some());
    hub.done().await;
}

#[tokio::test]
async fn without_the_permission_for_pull_requests_the_history_waits() {
    let hub = start(vec![web()]).await;
    hub.github
        .answer_next(forbidden(Query::PullRequests, "pullRequests"));
    hub.sync().await;
    let row = hub.row(1).await;
    assert_eq!(row.sync_error.as_deref(), Some("pull_requests"));
    assert!(row.history_done_at.is_none() && about(row.wait, 3600));
    assert_eq!(hub.branches().await.len(), 2);

    hub.again().await;
    let row = hub.row(1).await;
    assert_eq!((row.sync_error, row.history_loaded), (None, 1));
    assert!(row.history_done_at.is_some());
    hub.done().await;
}

#[tokio::test]
async fn a_repository_that_is_gone_is_asked_for_again_in_a_day() {
    let hub = start(vec![web(), repository(2, "example/api")]).await;
    hub.sync().await;
    hub.github.remove(1);
    assert_eq!(hub.again().await, 2);

    let row = hub.row(1).await;
    assert_eq!(row.sync_error.as_deref(), Some("gone"));
    assert!(about(row.wait, 86_400), "{:?}", row.wait);
    assert_eq!(hub.row(2).await.sync_error, None);
    assert_eq!(hub.pull_requests().await, ["7 KEY-1 Sign in"]);

    hub.github.add(web());
    hub.again().await;
    assert_eq!(hub.row(1).await.sync_error, None);
    hub.done().await;
}

#[tokio::test]
async fn a_failure_is_tried_again_later_and_later() {
    let hub = start(vec![web()]).await;
    for (attempt, wait, error) in [
        (1, 60, None),
        (2, 300, None),
        (3, 1800, Some("failed")),
        (4, 3600, Some("failed")),
        (5, 3600, Some("failed")),
    ] {
        let answer = if attempt % 2 == 0 {
            Answer::json(json!({"surprise": true}))
        } else {
            Answer::status(502)
        };
        hub.github.answer_next(answer);
        hub.again().await;
        let row = hub.row(1).await;
        assert_eq!(
            (row.sync_attempts, row.sync_error.as_deref()),
            (attempt, error)
        );
        assert!(about(row.wait, wait), "{attempt}: {:?}", row.wait);
        assert!(row.synced_at.is_none());
    }
    hub.again().await;
    let row = hub.row(1).await;
    assert_eq!((row.sync_attempts, row.sync_error), (0, None));
    hub.done().await;
}

#[tokio::test]
async fn an_answer_that_cannot_be_stored_counts_as_a_failure() {
    let hub = start(vec![web()]).await;
    // A server whose database refuses this pull request.
    let schema = format!("refusing_{}", Uuid::new_v4().simple());
    for statement in [
        format!("CREATE SCHEMA {schema}"),
        format!(
            "CREATE TABLE {schema}.github_pull_requests
                 (LIKE public.github_pull_requests INCLUDING ALL)"
        ),
        format!(
            "ALTER TABLE {schema}.github_pull_requests
                 ADD CHECK (title <> 'KEY-1 Sign in')"
        ),
    ] {
        sqlx::query(AssertSqlSafe(statement))
            .execute(&hub.pool)
            .await
            .unwrap();
    }
    let options: PgConnectOptions = std::env::var("DATABASE_URL").unwrap().parse().unwrap();
    let path = format!("{schema},public");
    let refusing = PgPoolOptions::new()
        .max_connections(2)
        .connect_with(options.options([("search_path", path.as_str())]))
        .await
        .unwrap();

    sync_due(&refusing, &hub.config, Some(hub.connection))
        .await
        .unwrap();

    let row = hub.row(1).await;
    assert_eq!(row.sync_attempts, 1);
    assert!(about(row.wait, 60), "{:?}", row.wait);
    assert_eq!(hub.connection_row().await.claimed_until, None);
    refusing.close().await;
    sqlx::query(AssertSqlSafe(format!("DROP SCHEMA {schema} CASCADE")))
        .execute(&hub.pool)
        .await
        .unwrap();
    hub.done().await;
}

#[tokio::test]
async fn a_repository_with_a_webhook_is_asked_hourly_until_a_change_is_missed() {
    let hub = start_with(vec![web()], true).await;
    hub.set("last_event_at = NOW(), pull_event_at = NOW()")
        .await;
    hub.sync().await;
    let row = hub.row(1).await;
    assert!(
        row.missed_at.is_none() && about(row.wait, 3600),
        "{:?}",
        row.wait
    );

    // A change that a message may still tell of is not missed.
    hub.github
        .change(1, |web| web.pull_requests[0] = pull(7, "KEY-1 Young", 1));
    hub.again().await;
    assert!(hub.row(1).await.missed_at.is_none());

    // An answer older than what is stored changes nothing, so the stored one is put back.
    sqlx::query("UPDATE github_pull_requests SET updated_at = NOW() - INTERVAL '20 minutes' WHERE title = 'KEY-1 Young' AND repository_id IN (SELECT id FROM github_repositories WHERE connection_id = $1)")
        .bind(hub.connection)
        .execute(&hub.pool)
        .await
        .unwrap();
    hub.github.change(1, |web| {
        web.pull_requests[0] = pull(7, "KEY-1 Missed", 3);
    });
    hub.set("newest_at = NOW() - INTERVAL '10 minutes'").await;
    hub.again().await;
    let row = hub.row(1).await;
    assert!(
        row.missed_at.is_some() && about(row.wait, 300),
        "{:?}",
        row.wait
    );

    hub.set("missed_at = NOW() - INTERVAL '25 hours'").await;
    hub.again().await;
    assert!(about(hub.row(1).await.wait, 3600));

    // Messages that stopped arriving.
    hub.set("pull_event_at = NOW() - INTERVAL '25 hours'").await;
    hub.again().await;
    assert!(about(hub.row(1).await.wait, 300));
    hub.done().await;
}

#[tokio::test]
async fn a_comment_is_no_missed_change_but_a_branch_can_be() {
    let hub = start_with(vec![web()], true).await;
    hub.set("last_event_at = NOW(), pull_event_at = NOW()")
        .await;
    hub.sync().await;
    // Only the time of the pull request moves, as with a comment.
    hub.github.change(1, |web| {
        web.pull_requests[0]["updatedAt"] = json!(time(3));
    });
    hub.set("newest_at = NOW() - INTERVAL '10 minutes'").await;
    hub.again().await;
    assert!(hub.row(1).await.missed_at.is_none());

    hub.github.change(1, |web| {
        web.branches.pop();
        web.pushed_at = Some(time(3));
    });
    hub.again().await;
    assert!(hub.row(1).await.missed_at.is_some());
    hub.done().await;
}

#[tokio::test]
async fn without_a_webhook_a_repository_is_asked_every_five_minutes() {
    let hub = start(vec![web()]).await;
    hub.set("last_event_at = NOW(), pull_event_at = NOW()")
        .await;
    hub.sync().await;
    assert!(about(hub.row(1).await.wait, 300));
    hub.done().await;
}

#[tokio::test]
async fn the_list_of_repositories_is_read_once_a_day() {
    let hub = start(vec![web()]).await;
    hub.sync().await;
    hub.github.add(repository(2, "example/api"));
    hub.connection_set("listed_at = NOW() - INTERVAL '25 hours'")
        .await;
    let asked = hub.asked();
    // No repository is due.
    hub.sync().await;
    assert_eq!(lists(&hub.asked_since(asked)), 1);
    assert_eq!(hub.row(2).await.full_name, "example/api");
    let asked = hub.asked();
    hub.sync().await;
    assert_eq!(hub.asked(), asked);

    // A list that is not answered is asked for again later, not at once.
    hub.connection_set("listed_at = NOW() - INTERVAL '25 hours'")
        .await;
    hub.github.answer_next(Answer::status(500));
    hub.sync().await;
    let asked = hub.asked();
    hub.sync().await;
    assert_eq!(hub.asked(), asked);
    hub.done().await;
}

#[tokio::test]
async fn the_list_is_read_again_without_a_ticked_repository() {
    let hub = start(vec![web()]).await;
    let id = hub
        .strings("SELECT id::text FROM github_repositories WHERE connection_id = $1")
        .await;
    hub.tick(&id[0], false).await;
    hub.github.add(repository(2, "example/api"));
    hub.connection_set("listed_at = NULL").await;
    let asked = hub.asked();
    assert_eq!(hub.sync().await, 0);
    assert_eq!(hub.asked_since(asked).len(), 1);
    assert_eq!(hub.row(2).await.full_name, "example/api");
    hub.done().await;
}

#[tokio::test]
async fn a_daily_list_of_a_former_token_is_not_stored() {
    let hub = start(vec![web()]).await;
    hub.sync().await;
    hub.github.accept(OTHER_TOKEN);
    hub.connection_set("listed_at = NOW() - INTERVAL '25 hours'")
        .await;
    hub.github
        .answer_next(Answer::json(json!([])).for_path("/user/repos").delay(LATE));
    let before = hub.asked();
    let (pool, config, connection) = (hub.pool.clone(), hub.config.clone(), hub.connection);
    let turn = tokio::spawn(async move { sync_due(&pool, &config, Some(connection)).await });
    while lists(&hub.asked_since(before)) == 0 {
        assert!(!turn.is_finished(), "the list was never asked for");
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    hub.request(Method::PUT, "/token", json!({ "token": OTHER_TOKEN }))
        .await;
    turn.await.unwrap().unwrap();
    assert_eq!(hub.row(1).await.node_id.as_deref(), Some("R_1"));
    hub.done().await;
}

#[tokio::test]
async fn a_synced_repository_counts_as_heard_from() {
    let mut web = web();
    web.pull_requests = vec![pull(7, "TST-1 Sign in", 60)];
    let hub = start(vec![web]).await;
    let path = format!("/api/v1/issues/{}/development", hub.owner.issue_id);
    let heard = || async {
        let answer = json_request(
            &hub.app,
            &hub.owner.token,
            Method::GET,
            &path,
            Value::Null,
            StatusCode::OK,
        )
        .await;
        answer["last_heard_at"].clone()
    };
    assert_eq!(heard().await, Value::Null);
    hub.sync().await;
    let synced = hub.row(1).await.synced_at.unwrap();
    let told: DateTime<Utc> = heard().await.as_str().unwrap().parse().unwrap();
    assert_eq!(told, synced);
    // A later message counts.
    hub.connection_set("last_event_at = NOW() + INTERVAL '1 hour'")
        .await;
    let told: DateTime<Utc> = heard().await.as_str().unwrap().parse().unwrap();
    assert!(told > synced);
    hub.done().await;
}

#[tokio::test]
async fn a_change_is_not_lost_when_the_clocks_differ() {
    let hub = start(vec![web(), repository(2, "example/api")]).await;
    hub.sync().await;
    // A load starts a day back, whatever the time of GitHub is.
    let day = Utc::now() - TimeDelta::days(1);
    let started = hub.row(1).await.newest_at.unwrap();
    assert!((started - day).abs() < TimeDelta::minutes(1), "{started}");
    hub.again().await;
    let known = hub.row(1).await.newest_at.unwrap();
    assert!((known - (Utc::now() - TimeDelta::minutes(60))).abs() < TimeDelta::minutes(1));
    // Without a pull request there is no time of GitHub to go by.
    let empty = hub.row(2).await.newest_at.unwrap();
    assert!((empty - day).abs() < TimeDelta::minutes(1), "{empty}");

    // Written after the pass, by a clock that is behind.
    hub.github
        .change(1, |web| web.pull_requests.push(pull(9, "Behind", 4)));
    hub.again().await;
    assert_eq!(hub.pull_requests().await, ["7 KEY-1 Sign in", "9 Behind"]);
    hub.done().await;
}

/// Another workspace with a connection that reads the same repositories of the same GitHub.
async fn another(hub: &Hub) -> Hub {
    let owner = fixture(&hub.pool, "Owner").await;
    let base = format!(
        "/api/v1/workspaces/{}/integrations/github",
        owner.workspace_id
    );
    let body = json!({"name": "Another", "webhook": false, "token": TOKEN});
    let created = json_request(
        &hub.app,
        &owner.token,
        Method::POST,
        &base,
        body,
        StatusCode::OK,
    )
    .await;
    let other = Hub {
        pool: hub.pool.clone(),
        github: hub.github.clone(),
        app: hub.app.clone(),
        config: hub.config.clone(),
        owner,
        connection: created["connection"]["id"]
            .as_str()
            .unwrap()
            .parse()
            .unwrap(),
    };
    for repository in created["connection"]["repositories"].as_array().unwrap() {
        other.tick(repository["id"].as_str().unwrap(), true).await;
    }
    other
}

#[tokio::test]
async fn a_round_starts_no_further_repository_after_its_time() {
    let hub = start(vec![web(), repository(2, "example/api")]).await;
    hub.late(Query::Overview);
    let mut rounds = Rounds::new(&hub.pool, &hub.config)
        .only(&[hub.connection])
        .lasting(Duration::from_secs(1));
    assert_eq!(rounds.start().await.unwrap(), 1);
    assert_eq!(rounds.finish().await.unwrap(), 1);
    assert_eq!(hub.connection_row().await.claimed_until, None);
    // The other one stays due.
    assert_eq!(hub.sync().await, 1);
    hub.done().await;
}

#[tokio::test]
async fn a_slow_connection_does_not_hold_up_another() {
    let slow = start(vec![web()]).await;
    let quick = another(&slow).await;
    quick.set("next_sync_at = NOW() + INTERVAL '1 hour'").await;
    slow.late(Query::Overview);
    let both = [slow.connection, quick.connection];
    let mut rounds = Rounds::new(&slow.pool, &slow.config).only(&both);
    let asked = slow.asked();
    assert_eq!(rounds.start().await.unwrap(), 1);
    while of(&slow.asked_since(asked), Query::Overview).is_empty() {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    quick.due().await;
    assert_eq!(rounds.start().await.unwrap(), 1);
    tokio::time::timeout(Duration::from_secs(1), async {
        while quick.row(1).await.synced_at.is_none() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("the other connection is served");
    assert!(slow.row(1).await.synced_at.is_none());
    assert_eq!(rounds.finish().await.unwrap(), 2);
    quick.done().await;
    slow.done().await;
}

#[tokio::test]
async fn at_most_four_rounds_are_under_way() {
    let first = start(vec![web()]).await;
    let mut hubs = Vec::new();
    for _ in 0..4 {
        hubs.push(another(&first).await);
    }
    hubs.push(first);
    for _ in 0..5 {
        hubs[0].late(Query::Overview);
    }
    let all: Vec<Uuid> = hubs.iter().map(|hub| hub.connection).collect();
    let mut rounds = Rounds::new(&hubs[0].pool, &hubs[0].config).only(&all);
    assert_eq!(rounds.start().await.unwrap(), 4);
    assert_eq!(rounds.start().await.unwrap(), 0);
    assert_eq!(rounds.finish().await.unwrap(), 4);
    for hub in hubs {
        hub.done().await;
    }
}

#[tokio::test]
async fn an_overview_does_not_undo_a_newer_message() {
    let hub = start_with(vec![web()], true).await;
    hub.late(Query::Overview);
    let turn = hub.until_asked(Query::Overview, 1).await;
    // What a message that arrives now writes.
    hub.set(
        "full_name = 'example/renamed', private = FALSE, default_branch = 'trunk',
         url = 'https://github.com/example/renamed', last_event_at = NOW()",
    )
    .await;
    turn.await.unwrap();

    let row = hub.row(1).await;
    assert_eq!(row.full_name, "example/renamed");
    assert_eq!(row.url, "https://github.com/example/renamed");
    assert_eq!((row.private, row.default_branch.as_str()), (false, "trunk"));
    hub.done().await;
}

#[tokio::test]
async fn a_review_that_no_message_told_is_missed() {
    let hub = start_with(vec![web()], true).await;
    hub.sync().await;
    hub.github.change(1, |web| {
        web.pull_requests[0]["latestReviews"] = json!({"nodes": [{
            "author": {"__typename": "User", "login": "rev"}, "state": "APPROVED",
            "submittedAt": time(3),
        }]});
        web.pull_requests[0]["updatedAt"] = json!(time(3));
    });
    hub.set("newest_at = NOW() - INTERVAL '10 minutes'").await;
    hub.again().await;
    assert!(hub.row(1).await.missed_at.is_some());
    hub.done().await;
}

#[tokio::test]
async fn a_list_of_branches_that_shifts_with_the_same_length_is_asked_again() {
    let mut web = web();
    web.branches = (100..250)
        .map(|number| branch(&format!("b{number}"), "aaa"))
        .collect();
    let hub = start(vec![web]).await;
    hub.github
        .answer_next(Answer::usual().for_query(Query::Branches));
    hub.late(Query::Branches);
    let turn = hub.until_asked(Query::Branches, 2).await;
    // One of the first page goes and one comes: what was on the second moves to the first.
    hub.github.change(1, |web| {
        web.branches.remove(0);
        web.branches.push(branch("z", "zzz"));
        web.pushed_at = Some(time(0));
    });
    turn.await.unwrap();

    let branches = hub.branches().await;
    assert!(branches.contains(&"b200 aaa".into()), "{branches:?}");
    assert!(branches.contains(&"z zzz".into()));
    assert!(!branches.iter().any(|branch| branch.ends_with("deleted")));
    assert_eq!(hub.row(1).await.branches_count, Some(150));
    hub.done().await;
}

#[tokio::test]
async fn the_branches_are_read_when_the_history_fails() {
    let hub = start(vec![web()]).await;
    for _ in 0..2 {
        hub.github
            .answer_next(Answer::status(502).for_query(Query::PullRequests));
    }
    hub.sync().await;
    assert_eq!(hub.branches().await.len(), 2);
    let row = hub.row(1).await;
    assert_eq!((row.sync_attempts, row.synced_at), (1, None));
    assert!(about(row.wait, 60), "{:?}", row.wait);
    hub.done().await;
}

#[tokio::test]
async fn a_daily_list_makes_a_repository_that_was_gone_due() {
    let hub = start(vec![web(), repository(2, "example/api")]).await;
    hub.sync().await;
    hub.set("next_sync_at = NOW() + INTERVAL '1 day'").await;
    for (id, error) in [(1, "gone"), (2, "contents")] {
        sqlx::query(
            "UPDATE github_repositories SET sync_error = $3
             WHERE connection_id = $1 AND github_id = $2",
        )
        .bind(hub.connection)
        .bind(id)
        .bind(error)
        .execute(&hub.pool)
        .await
        .unwrap();
    }
    hub.connection_set("listed_at = NOW() - INTERVAL '25 hours'")
        .await;
    assert_eq!(hub.sync().await, 1);
    assert_eq!(hub.row(1).await.sync_error, None);
    assert_eq!(hub.row(2).await.sync_error.as_deref(), Some("contents"));
    hub.done().await;
}

#[tokio::test]
async fn a_list_that_cannot_be_stored_does_not_stop_the_repositories() {
    let hub = start(vec![web()]).await;
    // A name that the database cannot hold.
    hub.github.add(repository(2, &"x".repeat(300)));
    hub.connection_set("listed_at = NOW() - INTERVAL '25 hours'")
        .await;
    assert_eq!(hub.sync().await, 1);
    assert_eq!(hub.pull_requests().await, ["7 KEY-1 Sign in"]);
    let asked = hub.asked();
    assert_eq!(hub.sync().await, 0);
    assert_eq!(hub.asked(), asked);
    let due_in: i64 = sqlx::query_scalar(
        "SELECT EXTRACT(EPOCH FROM listed_at + INTERVAL '1 day' - NOW())::bigint
         FROM github_connections WHERE id = $1",
    )
    .bind(hub.connection)
    .fetch_one(&hub.pool)
    .await
    .unwrap();
    assert!(about(Some(due_in), 3600), "{due_in}");
    hub.done().await;
}

#[tokio::test]
async fn a_replaced_token_is_not_used_any_more() {
    let hub = start(vec![web(), repository(2, "example/api")]).await;
    hub.github.accept(OTHER_TOKEN);
    hub.late(Query::Overview);
    let asked = hub.asked();
    let turn = hub.until_asked(Query::Overview, 1).await;
    hub.request(Method::PUT, "/token", json!({ "token": OTHER_TOKEN }))
        .await;
    turn.await.unwrap();

    let former = format!("Bearer {TOKEN}");
    let with_former = hub
        .asked_since(asked)
        .iter()
        .filter(|asked| asked.headers["authorization"] == former.as_str())
        .count();
    assert_eq!(with_former, 1);
    assert_eq!(hub.connection_row().await.claimed_until, None);
    hub.done().await;
}

#[tokio::test]
async fn a_pause_lasts_at_least_a_minute() {
    let hub = start(vec![web()]).await;
    hub.github
        .answer_next(Answer::status(429).header("retry-after", 0));
    hub.sync().await;
    let pause = hub.connection_row().await.pause;
    assert!(about(pause, 60), "{pause:?}");

    // A window of GitHub that has ended by the clock here.
    hub.github
        .set_limits(5000, 10, Utc::now().timestamp() - 600);
    hub.again().await;
    let pause = hub.connection_row().await.pause;
    assert!(about(pause, 60), "{pause:?}");
    hub.done().await;
}

/// The page of the changes is answered, the one at the stored cursor is not understood.
async fn refuse_the_cursor(hub: &Hub) -> Row {
    hub.github
        .answer_next(Answer::usual().for_query(Query::PullRequests));
    hub.github
        .answer_next(Answer::json(json!({})).for_query(Query::PullRequests));
    hub.again().await;
    hub.row(1).await
}

#[tokio::test]
async fn a_history_cursor_that_github_refuses_twice_starts_the_history_over() {
    let mut web = web();
    web.pull_requests = pulls(520, 3000);
    let hub = start(vec![web]).await;
    hub.sync().await;
    let cursor = hub.row(1).await.history_cursor;
    assert!(cursor.is_some());

    // Each time: the pauses after the two refusals and the state after the second one.
    for (restarts, first, second, error) in [
        (1, 60, 300, None),
        (2, 60, 1800, Some("failed")),
        (3, 300, 3600, Some("failed")),
    ] {
        let row = refuse_the_cursor(&hub).await;
        assert_eq!((&row.history_cursor, row.history_loaded), (&cursor, 500));
        assert!(about(row.wait, first), "{:?}", row.wait);

        let row = refuse_the_cursor(&hub).await;
        assert_eq!((row.history_cursor, row.history_loaded), (None, 0));
        assert_eq!(row.history_restarts, restarts);
        assert_eq!(row.sync_error.as_deref(), error);
        assert!(about(row.wait, second), "{:?}", row.wait);
        assert_eq!(hub.pull_requests().await.len(), 500);

        // It starts from the front, and a turn that goes well does not forget that it did.
        let asked = hub.asked();
        hub.again().await;
        assert_eq!(pages(&hub.asked_since(asked))[1], (50, None));
        let row = hub.row(1).await;
        assert_eq!((row.sync_error, row.history_loaded), (None, 500));
        assert_eq!((row.sync_attempts, row.history_restarts), (0, restarts));
    }
    hub.again().await;
    let row = hub.row(1).await;
    assert!(row.history_done_at.is_some());
    assert_eq!((row.sync_attempts, row.history_restarts), (0, 0));
    hub.done().await;
}

#[tokio::test]
async fn a_cursor_that_is_refused_later_in_a_turn_is_an_ordinary_failure() {
    let mut web = web();
    web.pull_requests = pulls(1100, 3000);
    let hub = start(vec![web]).await;
    hub.sync().await;
    let cursor = hub.row(1).await.history_cursor;
    hub.set("sync_attempts = 1").await;
    for _ in 0..2 {
        hub.github
            .answer_next(Answer::usual().for_query(Query::PullRequests));
    }
    hub.github
        .answer_next(Answer::json(json!({})).for_query(Query::PullRequests));
    hub.again().await;

    let row = hub.row(1).await;
    assert!(row.history_cursor.is_some() && row.history_cursor != cursor);
    assert_eq!((row.history_loaded, row.sync_attempts), (550, 2));
    hub.done().await;
}

#[tokio::test]
async fn a_failure_to_answer_is_forgotten_by_a_turn_that_goes_well() {
    let mut web = web();
    web.pull_requests = pulls(1100, 3000);
    let hub = start(vec![web]).await;
    hub.sync().await;
    hub.github.answer_next(Answer::status(502));
    hub.again().await;
    assert_eq!(hub.row(1).await.sync_attempts, 1);
    hub.again().await;
    let row = hub.row(1).await;
    assert!(row.history_done_at.is_none());
    assert_eq!(row.sync_attempts, 0);
    hub.done().await;
}

#[tokio::test]
async fn a_quiet_repository_stays_within_the_chosen_history() {
    let mut web = web();
    web.pull_requests = vec![pull(1, "KEY-1 Years old", 900 * 24 * 60)];
    let hub = start_with(vec![web], true).await;
    hub.sync().await;
    for _ in 0..2 {
        hub.again().await;
    }
    assert_eq!(hub.pull_requests().await, Vec::<String>::new());
    assert!(hub.row(1).await.missed_at.is_none());
    hub.done().await;
}

#[tokio::test]
async fn an_incomplete_list_of_branches_is_read_again_after_an_hour_while_loading() {
    let mut web = web();
    web.pull_requests = pulls(1600, 3000);
    web.branches = (100..250)
        .map(|number| branch(&format!("b{number}"), "aaa"))
        .collect();
    let hub = start(vec![web]).await;
    let never_the_same = |hub: &Hub| {
        for _ in 0..3 {
            hub.github
                .answer_next(Answer::usual().for_query(Query::Branches));
            hub.github.answer_next(other_length(149));
        }
    };
    let read = |from: usize| of(&hub.asked_since(from), Query::Branches).len();

    never_the_same(&hub);
    let asked = hub.asked();
    hub.sync().await;
    assert_eq!(read(asked), 6);
    // No list is complete.
    assert_eq!(hub.row(1).await.branches_count, None);

    let asked = hub.asked();
    hub.again().await;
    assert_eq!(read(asked), 0);

    hub.set("branches_at = NOW() - INTERVAL '61 minutes'").await;
    never_the_same(&hub);
    let asked = hub.asked();
    hub.again().await;
    assert_eq!(read(asked), 6);
    assert!(hub.row(1).await.history_done_at.is_none());

    // The turn that ends the load reads them by the usual rule.
    let asked = hub.asked();
    hub.again().await;
    assert_eq!(read(asked), 2);
    let row = hub.row(1).await;
    assert!(row.history_done_at.is_some());
    assert_eq!(row.branches_count, Some(150));
    assert!(row.missed_at.is_none());
    hub.done().await;
}

/// The connection reads many repositories, and its list is due.
async fn with_a_long_list(hub: &Hub) {
    for id in 100..250 {
        hub.github
            .add(Repository::new(id, &format!("example/repository-{id}")));
    }
    hub.set("next_sync_at = NOW() + INTERVAL '1 hour'").await;
    hub.connection_set("listed_at = NOW() - INTERVAL '25 hours'")
        .await;
}

async fn repositories_of(hub: &Hub) -> usize {
    hub.strings("SELECT full_name FROM github_repositories WHERE connection_id = $1")
        .await
        .len()
}

#[tokio::test]
async fn the_claim_is_renewed_between_the_pages_of_the_list() {
    let hub = start(vec![web()]).await;
    with_a_long_list(&hub).await;
    for _ in 0..2 {
        hub.github
            .answer_next(Answer::usual().for_path("/user/repos").delay(LATE));
    }
    let before = hub.asked();
    let (pool, config, connection) = (hub.pool.clone(), hub.config.clone(), hub.connection);
    let turn = tokio::spawn(async move { sync_due(&pool, &config, Some(connection)).await });
    let mut claims = Vec::new();
    for page in 1..=2 {
        while lists(&hub.asked_since(before)) < page {
            assert!(!turn.is_finished(), "page {page} was never asked for");
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        claims.push(hub.connection_row().await.claimed_until.unwrap());
    }
    assert!(claims[1] > claims[0], "{claims:?}");
    turn.await.unwrap().unwrap();
    assert_eq!(repositories_of(&hub).await, 151);
    hub.done().await;
}

#[tokio::test]
async fn a_list_that_breaks_off_is_not_stored() {
    let hub = start(vec![web()]).await;
    with_a_long_list(&hub).await;
    hub.github
        .set_limits(5000, 100, Utc::now().timestamp() + 900);
    let asked = hub.asked();
    hub.sync().await;
    assert_eq!(lists(&hub.asked_since(asked)), 1);
    assert_eq!(repositories_of(&hub).await, 1);
    // Only the list waits: what it spends is not what the pull requests are read with.
    assert_eq!(hub.connection_row().await.pause, None);
    let due_in: i64 = sqlx::query_scalar(
        "SELECT EXTRACT(EPOCH FROM listed_at + INTERVAL '1 day' - NOW())::bigint
         FROM github_connections WHERE id = $1",
    )
    .bind(hub.connection)
    .fetch_one(&hub.pool)
    .await
    .unwrap();
    assert!(about(Some(due_in), 3600), "{due_in}");

    // The same when a later page is not given.
    hub.github
        .set_limits(5000, 4000, Utc::now().timestamp() + 900);
    hub.connection_set("listed_at = NOW() - INTERVAL '25 hours'")
        .await;
    hub.github
        .answer_next(Answer::usual().for_path("/user/repos"));
    hub.github
        .answer_next(Answer::status(500).for_path("/user/repos"));
    hub.sync().await;
    assert_eq!(repositories_of(&hub).await, 1);
    hub.done().await;
}

#[tokio::test]
async fn an_older_daily_list_does_not_overwrite_a_refresh() {
    let hub = start(vec![web()]).await;
    hub.set("next_sync_at = NOW() + INTERVAL '1 hour'").await;
    hub.connection_set("listed_at = NOW() - INTERVAL '25 hours'")
        .await;
    hub.github.answer_next(
        Answer::json(json!([{
            "id": 1, "node_id": "R_1", "full_name": "example/web", "private": true,
            "default_branch": "main", "html_url": "https://github.com/example/web",
        }]))
        .for_path("/user/repos")
        .delay(LATE),
    );
    let before = hub.asked();
    let (pool, config, connection) = (hub.pool.clone(), hub.config.clone(), hub.connection);
    let turn = tokio::spawn(async move { sync_due(&pool, &config, Some(connection)).await });
    while lists(&hub.asked_since(before)) == 0 {
        assert!(!turn.is_finished(), "the list was never asked for");
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    hub.github.add(repository(2, "example/api"));
    hub.request(Method::POST, "/repositories", Value::Null)
        .await;
    turn.await.unwrap().unwrap();
    assert_eq!(repositories_of(&hub).await, 2);
    hub.done().await;
}

#[tokio::test]
async fn an_overview_that_is_denied_is_the_missing_permission() {
    let hub = start(vec![web()]).await;
    hub.github.answer_next(
        Answer::graphql_error("INSUFFICIENT_SCOPES", &[], Value::Null).for_query(Query::Overview),
    );
    hub.sync().await;
    let row = hub.row(1).await;
    assert_eq!(row.sync_error.as_deref(), Some("pull_requests"));
    assert_eq!(row.sync_attempts, 0);
    assert!(about(row.wait, 3600), "{:?}", row.wait);
    hub.done().await;
}

#[tokio::test]
async fn denied_contents_are_asked_for_hourly_while_the_history_loads() {
    let mut web = web();
    web.pull_requests = pulls(1600, 3000);
    let hub = start(vec![web]).await;
    let read = |from: usize| of(&hub.asked_since(from), Query::Branches).len();
    let refuse = || {
        hub.github.answer_next(forbidden(Query::Branches, "refs"));
    };
    refuse();
    hub.sync().await;

    let asked = hub.asked();
    hub.again().await;
    assert_eq!(read(asked), 0);
    let row = hub.row(1).await;
    assert_eq!(row.sync_error.as_deref(), Some("contents"));
    assert!(row.history_done_at.is_none());

    hub.set("branches_at = NOW() - INTERVAL '61 minutes'").await;
    refuse();
    let asked = hub.asked();
    hub.again().await;
    assert_eq!(read(asked), 1);

    // A person who gave the permission does not wait for the hour.
    hub.request(Method::POST, "/repositories", Value::Null)
        .await;
    let asked = hub.asked();
    hub.sync().await;
    assert_eq!(read(asked), 1);
    assert_eq!(hub.row(1).await.sync_error, None);
    hub.done().await;
}

#[tokio::test]
async fn a_token_that_cannot_be_opened_is_left_alone_until_the_restart() {
    let log = Log::default();
    let _guard = log.capture(tracing::Level::WARN);
    let hub = start(vec![web()]).await;
    hub.connection_set("access_token = 'v1:unreadable'").await;
    let mut rounds = Rounds::new(&hub.pool, &hub.config).only(&[hub.connection]);
    assert_eq!(rounds.start().await.unwrap(), 1);
    rounds.finish().await.unwrap();
    let connection = hub.connection_row().await;
    assert_eq!((connection.pause, connection.claimed_until), (None, None));

    // It takes no room from others.
    assert_eq!(rounds.start().await.unwrap(), 0);
    let lines = log.lines_with(&hub.connection.to_string());
    assert_eq!(lines.len(), 1, "{lines:?}");
    hub.done().await;
}

#[tokio::test]
async fn a_page_reads_the_projects_once() {
    let mut web = web();
    web.pull_requests = pulls(30, 60);
    web.branches.clear();
    let hub = start(vec![web]).await;
    let log = Log::default();
    let guard = log.capture(tracing::Level::DEBUG);
    hub.sync().await;
    drop(guard);
    assert_eq!(hub.pull_requests().await.len(), 30);
    let read = log.lines_with("SELECT project_key FROM projects");
    // One for the page and one for the list of branches.
    assert!((1..=4).contains(&read.len()), "{}", read.len());
    hub.done().await;
}
