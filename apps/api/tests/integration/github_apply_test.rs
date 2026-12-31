use super::support::*;
use axum::{http::Method, Router};
use chrono::{DateTime, Duration, Utc};
use kanbrix_api::domain::{
    development::keys::IssueKey,
    github::{
        apply::{apply, Delivery},
        worker::{delete_old, handle_pending},
    },
};
use serde_json::{json, Value};
use sqlx::{
    postgres::{PgConnectOptions, PgListener, PgPoolOptions},
    AssertSqlSafe, PgPool,
};
use uuid::Uuid;

/// The GitHub id of the ticked repository of a `Hub`.
const REPOSITORY: i64 = 2;

/// A workspace with a connection, one ticked repository and the projects `KEY` and `TST`.
struct Hub {
    pool: PgPool,
    owner: Fixture,
    connection: Uuid,
    repository: Uuid,
}

async fn hub() -> Hub {
    let pool = test_pool().await;
    let owner = fixture(&pool, "Owner").await;
    sqlx::query("INSERT INTO projects(workspace_id,name,project_key) VALUES($1,'Keys','KEY')")
        .bind(owner.workspace_id)
        .execute(&pool)
        .await
        .unwrap();
    let connection: Uuid = sqlx::query_scalar(
        "INSERT INTO github_connections (workspace_id, name, webhook_secret)
         VALUES ($1, 'Example', 'unused') RETURNING id",
    )
    .bind(owner.workspace_id)
    .fetch_one(&pool)
    .await
    .unwrap();
    let repository: Uuid = sqlx::query_scalar(
        "INSERT INTO github_repositories
             (connection_id, workspace_id, github_id, full_name, enabled)
         VALUES ($1, $2, $3, 'example/web', TRUE) RETURNING id",
    )
    .bind(connection)
    .bind(owner.workspace_id)
    .bind(REPOSITORY)
    .fetch_one(&pool)
    .await
    .unwrap();
    Hub {
        pool,
        owner,
        connection,
        repository,
    }
}

#[derive(Debug, Clone, PartialEq, sqlx::FromRow)]
struct PullRow {
    number: i64,
    title: String,
    state: String,
    draft: bool,
    source_branch: String,
    target_branch: String,
    author: String,
    reviews: Value,
    created_at: DateTime<Utc>,
    updated_at: DateTime<Utc>,
    merged_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, PartialEq, sqlx::FromRow)]
struct BranchRow {
    name: String,
    commit_id: Option<String>,
    commit_title: Option<String>,
    commit_at: Option<DateTime<Utc>>,
    commit_author: Option<String>,
    first_seen_at: DateTime<Utc>,
    deleted_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, PartialEq, sqlx::FromRow)]
struct KeyRow {
    project_key: String,
    number: i32,
    kind: String,
    item: String,
    place: String,
    written_at: DateTime<Utc>,
}

#[derive(Debug, sqlx::FromRow)]
struct DeliveryRow {
    handled: bool,
    has_payload: bool,
    attempts: i32,
    error: Option<String>,
    pause: f64,
}

impl Hub {
    async fn send_at(&self, event: &str, payload: Value, received: DateTime<Utc>) -> String {
        let delivery = Uuid::new_v4().to_string();
        sqlx::query(
            "INSERT INTO github_deliveries
                 (connection_id, delivery_id, event, github_repository_id, payload, received_at)
             VALUES ($1, $2, $3, $4, $5, $6)",
        )
        .bind(self.connection)
        .bind(&delivery)
        .bind(event)
        .bind(REPOSITORY)
        .bind(payload)
        .bind(received)
        .execute(&self.pool)
        .await
        .unwrap();
        delivery
    }

    async fn send(&self, event: &str, payload: Value) -> String {
        self.send_at(event, payload, Utc::now()).await
    }

    async fn work(&self) -> usize {
        handle_pending(&self.pool, Some(self.owner.workspace_id))
            .await
            .unwrap()
    }

    /// Sends one message and handles it.
    async fn deliver(&self, event: &str, payload: Value) -> String {
        let delivery = self.send(event, payload).await;
        assert_eq!(self.work().await, 1);
        let row = self.delivery(&delivery).await;
        assert_eq!(row.error, None, "{event}");
        assert!(row.handled && !row.has_payload);
        delivery
    }

    async fn delivery(&self, delivery: &str) -> DeliveryRow {
        sqlx::query_as(
            "SELECT handled_at IS NOT NULL AS handled, payload IS NOT NULL AS has_payload,
                    attempts, error,
                    EXTRACT(EPOCH FROM next_attempt_at - NOW())::float8 AS pause
             FROM github_deliveries WHERE connection_id = $1 AND delivery_id = $2",
        )
        .bind(self.connection)
        .bind(delivery)
        .fetch_one(&self.pool)
        .await
        .unwrap()
    }

    async fn postpone(&self, delivery: &str, seconds: i32) {
        sqlx::query(
            "UPDATE github_deliveries SET next_attempt_at = NOW() + make_interval(secs => $3)
             WHERE connection_id = $1 AND delivery_id = $2",
        )
        .bind(self.connection)
        .bind(delivery)
        .bind(f64::from(seconds))
        .execute(&self.pool)
        .await
        .unwrap();
    }

    async fn pulls(&self) -> Vec<PullRow> {
        sqlx::query_as(
            "SELECT * FROM github_pull_requests WHERE repository_id = $1 ORDER BY number",
        )
        .bind(self.repository)
        .fetch_all(&self.pool)
        .await
        .unwrap()
    }

    async fn pull(&self) -> PullRow {
        let pulls = self.pulls().await;
        assert_eq!(pulls.len(), 1, "{pulls:?}");
        pulls[0].clone()
    }

    async fn branches(&self) -> Vec<BranchRow> {
        sqlx::query_as("SELECT * FROM github_branches WHERE repository_id = $1 ORDER BY name")
            .bind(self.repository)
            .fetch_all(&self.pool)
            .await
            .unwrap()
    }

    async fn branch(&self) -> BranchRow {
        let branches = self.branches().await;
        assert_eq!(branches.len(), 1, "{branches:?}");
        branches[0].clone()
    }

    async fn keys(&self) -> Vec<KeyRow> {
        sqlx::query_as(
            "SELECT project_key, number, kind, item, place, written_at FROM github_named_keys
             WHERE workspace_id = $1 AND repository_id = $2
             ORDER BY kind, item, project_key, number",
        )
        .bind(self.owner.workspace_id)
        .bind(self.repository)
        .fetch_all(&self.pool)
        .await
        .unwrap()
    }

    /// The named keys as `KEY-1 title`.
    async fn named(&self) -> Vec<String> {
        self.keys()
            .await
            .into_iter()
            .map(|key| format!("{}-{} {}", key.project_key, key.number, key.place))
            .collect()
    }

    async fn done(self) {
        cleanup(&self.pool, &[self.owner]).await;
    }
}

fn at(minute: i64) -> DateTime<Utc> {
    "2026-03-01T10:00:00Z".parse::<DateTime<Utc>>().unwrap() + Duration::minutes(minute)
}

fn stamp(minute: i64) -> String {
    at(minute).to_rfc3339()
}

/// The `pull_request` object of open pull request 7, last changed at `minute`.
fn pull(title: &str, minute: i64) -> Value {
    json!({
        "number": 7,
        "title": title,
        "state": "open",
        "draft": false,
        "body": null,
        "merged_at": null,
        "head": {"ref": "feature/login", "repo": {"id": REPOSITORY}},
        "base": {"ref": "main"},
        "user": {"login": "jane"},
        "html_url": "https://github.com/example/web/pull/7",
        "created_at": stamp(0),
        "updated_at": stamp(minute),
        "requested_reviewers": [],
    })
}

fn event(action: &str, pull: Value) -> Value {
    json!({"action": action, "pull_request": pull})
}

fn edited(pull: Value, title_from: &str) -> Value {
    json!({"action": "edited", "changes": {"title": {"from": title_from}}, "pull_request": pull})
}

fn review(pull: Value, reviewer: &str, state: &str, minute: i64) -> Value {
    json!({
        "action": if state == "dismissed" { "dismissed" } else { "submitted" },
        "pull_request": pull,
        "review": {"user": {"login": reviewer}, "state": state, "submitted_at": stamp(minute)},
    })
}

fn verdict(name: &str, verdict: Option<&str>, requested: bool, minute: Option<i64>) -> Value {
    json!({"name": name, "verdict": verdict, "requested": requested, "at": minute.map(at)})
}

/// The reviews as `name verdict requested`.
fn verdicts(pull: &PullRow) -> Vec<String> {
    pull.reviews
        .as_array()
        .unwrap()
        .iter()
        .map(|review| {
            format!(
                "{} {} {}",
                review["name"].as_str().unwrap(),
                review["verdict"].as_str().unwrap_or("-"),
                review["requested"]
            )
        })
        .collect()
}

fn commit(id: &str, message: &str, minute: i64) -> Value {
    json!({
        "id": id,
        "message": message,
        "timestamp": stamp(minute),
        "author": {"name": "Jane Doe", "username": "jane"},
    })
}

fn push(branch: &str, head: Value) -> Value {
    json!({
        "ref": format!("refs/heads/{branch}"),
        "deleted": false,
        "after": "1111111111111111111111111111111111111111",
        "head_commit": head,
    })
}

fn branch_ref(branch: &str) -> Value {
    json!({"ref": branch, "ref_type": "branch"})
}

#[tokio::test]
async fn a_pull_request_is_stored_with_its_keys() {
    let hub = hub().await;
    let mut opened = pull("KEY-2 Sign in", 1);
    opened["draft"] = json!(true);
    opened["head"] = json!({"ref": "feature/key-1-login", "repo": null});
    opened["body"] = json!("Relates to KEY-3, TST-4, KEY-1 and NOPE-5.");
    hub.deliver("pull_request", event("opened", opened)).await;

    assert_eq!(
        hub.pull().await,
        PullRow {
            number: 7,
            title: "KEY-2 Sign in".into(),
            state: "open".into(),
            draft: true,
            source_branch: "feature/key-1-login".into(),
            target_branch: "main".into(),
            author: "jane".into(),
            reviews: json!([]),
            created_at: at(0),
            updated_at: at(1),
            merged_at: None,
        }
    );
    // No issue has any of these keys.
    let keys = hub.keys().await;
    assert_eq!(
        hub.named().await,
        [
            "KEY-1 branch",
            "KEY-2 title",
            "KEY-3 description",
            "TST-4 description"
        ]
    );
    assert!(keys
        .iter()
        .all(|key| key.kind == "pull_request" && key.item == "7" && key.written_at == at(0)));
    hub.done().await;
}

#[tokio::test]
async fn odd_pull_requests_are_stored() {
    let hub = hub().await;
    sqlx::query("UPDATE projects SET archived_at = NOW() WHERE workspace_id = $1")
        .bind(hub.owner.workspace_id)
        .execute(&hub.pool)
        .await
        .unwrap();
    let title = format!("{} KEY-1 XKEY-2", "é".repeat(1000));
    let mut odd = pull(&title, 1);
    odd["user"] = Value::Null;
    odd["head"]["ref"] = json!("x".repeat(255));
    odd.as_object_mut().unwrap().remove("draft");
    hub.deliver("pull_request", event("opened", odd)).await;

    let stored = hub.pull().await;
    assert_eq!(stored.title, title);
    assert_eq!(stored.author, "");
    assert!(!stored.draft);
    // Keys of archived projects are named too.
    assert_eq!(hub.named().await, ["KEY-1 title"]);
    hub.done().await;
}

#[tokio::test]
async fn a_pull_request_is_merged_when_it_has_a_merge_date() {
    let hub = hub().await;
    let mut closed = pull("Sign in", 1);
    closed["state"] = json!("closed");
    hub.deliver("pull_request", event("closed", closed.clone()))
        .await;
    assert_eq!(hub.pull().await.state, "closed");

    hub.deliver("pull_request", event("reopened", pull("Sign in", 2)))
        .await;
    assert_eq!(hub.pull().await.state, "open");

    // A review's pull request has no `merged` field.
    closed["updated_at"] = json!(stamp(3));
    closed["merged_at"] = json!(stamp(3));
    hub.deliver("pull_request_review", review(closed, "kim", "commented", 3))
        .await;
    let merged = hub.pull().await;
    assert_eq!(
        (merged.state.as_str(), merged.merged_at),
        ("merged", Some(at(3)))
    );
    hub.done().await;
}

#[tokio::test]
async fn an_older_pull_request_changes_nothing_and_an_equal_one_is_applied() {
    let hub = hub().await;
    let mut merged = pull("KEY-2 New", 5);
    merged["state"] = json!("closed");
    merged["merged_at"] = json!(stamp(5));
    hub.deliver("pull_request", event("closed", merged.clone()))
        .await;
    let stored = hub.pull().await;
    let keys = hub.keys().await;

    let mut older = pull("KEY-1 Old", 4);
    older["requested_reviewers"] = json!([{"login": "kim"}]);
    hub.deliver("pull_request", event("opened", older)).await;
    assert_eq!(hub.pull().await, stored);
    assert_eq!(hub.keys().await, keys);

    merged["title"] = json!("KEY-3 Same time");
    hub.deliver("pull_request", event("edited", merged)).await;
    assert_eq!(hub.pull().await.title, "KEY-3 Same time");
    assert_eq!(hub.named().await, ["KEY-3 title"]);
    hub.done().await;
}

/// `head_id`, `head_repository_id` and `merge_commit_id` of the only pull request.
async fn head(hub: &Hub) -> (Option<String>, Option<i64>, Option<String>) {
    sqlx::query_as(
        "SELECT head_id, head_repository_id, merge_commit_id FROM github_pull_requests
         WHERE repository_id = $1",
    )
    .bind(hub.repository)
    .fetch_one(&hub.pool)
    .await
    .unwrap()
}

#[tokio::test]
async fn the_head_and_the_merge_commit_of_a_pull_request_are_kept() {
    let hub = hub().await;
    let mut opened = pull("Sign in", 1);
    opened["head"] = json!({"ref": "feature/login", "sha": "aaa", "repo": {"id": 77}});
    // While it is open, GitHub puts the commit of a trial merge there.
    opened["merge_commit_sha"] = json!("trial");
    hub.deliver("pull_request", event("opened", opened.clone()))
        .await;
    assert_eq!(head(&hub).await, (Some("aaa".into()), Some(77), None));

    // A deleted fork leaves its repository out, which does not erase the known one.
    let mut merged = opened;
    merged["head"] = json!({"ref": "feature/login", "sha": "bbb", "repo": null});
    merged["state"] = json!("closed");
    merged["merged_at"] = json!(stamp(2));
    merged["updated_at"] = json!(stamp(2));
    merged["merge_commit_sha"] = json!("ccc");
    hub.deliver("pull_request", event("closed", merged)).await;
    assert_eq!(
        head(&hub).await,
        (Some("bbb".into()), Some(77), Some("ccc".into()))
    );
    hub.done().await;
}

#[tokio::test]
async fn a_closed_pull_request_opens_again_at_the_same_time_only_by_reopening() {
    let hub = hub().await;
    let mut closed = pull("KEY-1", 2);
    closed["state"] = json!("closed");
    hub.deliver("pull_request", event("closed", closed)).await;

    for action in ["opened", "synchronize", "edited"] {
        hub.deliver("pull_request", event(action, pull("KEY-2", 2)))
            .await;
    }
    hub.deliver(
        "pull_request_review",
        review(pull("KEY-2", 2), "kim", "commented", 1),
    )
    .await;
    assert_eq!(hub.pull().await.state, "closed");
    assert_eq!(hub.named().await, ["KEY-1 title"]);

    hub.deliver("pull_request", event("reopened", pull("KEY-2", 2)))
        .await;
    assert_eq!(hub.pull().await.state, "open");
    hub.done().await;
}

#[tokio::test]
async fn an_edit_keeps_the_dates_of_keys_and_dates_the_added_ones() {
    let hub = hub().await;
    let mut opened = pull("KEY-1 and KEY-9", 0);
    opened["body"] = json!("KEY-2");
    hub.deliver("pull_request", event("opened", opened)).await;

    // KEY-2 moves from the description to the title, KEY-9 goes, KEY-3 is added.
    let edit = json!({
        "action": "edited",
        "changes": {"title": {"from": "KEY-1 and KEY-9"}, "body": {"from": "KEY-2"}},
        "pull_request": pull("KEY-1 KEY-2 KEY-3", 4),
    });
    hub.deliver("pull_request", edit).await;
    let dates: Vec<_> = hub
        .keys()
        .await
        .into_iter()
        .map(|key| (key.number, key.place, key.written_at))
        .collect();
    assert_eq!(
        dates,
        [
            (1, "title".to_string(), at(0)),
            (2, "title".to_string(), at(0)),
            (3, "title".to_string(), at(4)),
        ]
    );

    // A description that was empty before.
    let mut filled = pull("KEY-1 KEY-2 KEY-3", 6);
    filled["body"] = json!("KEY-4");
    let edit =
        json!({"action": "edited", "changes": {"body": {"from": null}}, "pull_request": filled});
    hub.deliver("pull_request", edit).await;
    assert_eq!(hub.keys().await[3].written_at, at(6));
    hub.done().await;
}

#[tokio::test]
async fn opened_edited_and_closed_give_the_same_end_in_every_order() {
    let mut closed = pull("KEY-1 KEY-2", 9);
    closed["state"] = json!("closed");
    let messages = [
        event("opened", pull("KEY-1 KEY-9", 0)),
        edited(pull("KEY-1 KEY-2", 4), "KEY-1 KEY-9"),
        event("closed", closed),
    ];
    let mut ends = Vec::new();
    for order in [
        [0, 1, 2],
        [0, 2, 1],
        [1, 0, 2],
        [1, 2, 0],
        [2, 0, 1],
        [2, 1, 0],
    ] {
        let hub = hub().await;
        for index in order {
            hub.deliver("pull_request", messages[index].clone()).await;
        }
        ends.push((order, hub.pull().await, hub.keys().await));
        hub.done().await;
    }
    let (_, pull, keys) = &ends[0];
    assert_eq!((pull.state.as_str(), pull.updated_at), ("closed", at(9)));
    let dates: Vec<_> = keys
        .iter()
        .map(|key| (key.number, key.written_at))
        .collect();
    assert_eq!(dates, [(1, at(0)), (2, at(4))]);
    for (order, other_pull, other_keys) in &ends {
        assert_eq!((other_pull, other_keys), (pull, keys), "{order:?}");
    }
}

#[tokio::test]
async fn reviews_keep_the_newest_verdict_of_each_reviewer() {
    let hub = hub().await;
    let mut opened = pull("Sign in", 1);
    opened["requested_reviewers"] = json!([{"login": "max"}, {"login": "kim"}]);
    opened["requested_teams"] = json!([{"slug": "web"}]);
    hub.deliver("pull_request", event("opened", opened)).await;
    assert_eq!(
        hub.pull().await.reviews,
        json!([
            verdict("kim", None, true, None),
            verdict("max", None, true, None)
        ])
    );

    let step = |reviewer: &'static str, state: &'static str, minute: i64| {
        let hub = &hub;
        async move {
            let mut after = pull("Sign in", minute.max(1));
            after["requested_reviewers"] = json!([{"login": "max"}]);
            hub.deliver(
                "pull_request_review",
                review(after, reviewer, state, minute),
            )
            .await;
            verdicts(&hub.pull().await)
        }
    };
    let waiting = "max - true";
    assert_eq!(
        step("kim", "approved", 3).await,
        ["kim approved false", waiting]
    );
    assert_eq!(
        step("kim", "commented", 4).await,
        ["kim approved false", waiting]
    );
    assert_eq!(
        step("kim", "changes_requested", 2).await,
        ["kim approved false", waiting]
    );
    assert_eq!(
        step("kim", "changes_requested", 5).await,
        ["kim changes_requested false", waiting]
    );
    assert_eq!(
        step("kim", "dismissed", 3).await,
        ["kim changes_requested false", waiting]
    );
    assert_eq!(
        step("kim", "dismissed", 5).await,
        ["kim dismissed false", waiting]
    );
    // The submission of the dismissed review, arriving late.
    assert_eq!(
        step("kim", "changes_requested", 5).await,
        ["kim dismissed false", waiting]
    );
    // A later comment leaves the dismissal, so an older approval does not come back.
    assert_eq!(
        step("kim", "commented", 6).await,
        ["kim dismissed false", waiting]
    );
    assert_eq!(
        step("kim", "approved", 4).await,
        ["kim dismissed false", waiting]
    );
    assert_eq!(
        step("kim", "approved", 7).await,
        ["kim approved false", waiting]
    );
    // The author's own review and one of a deleted user are left out.
    assert_eq!(
        step("jane", "commented", 7).await,
        ["kim approved false", waiting]
    );
    let mut ghost = review(pull("Sign in", 8), "x", "approved", 8);
    ghost["review"]["user"] = Value::Null;
    hub.deliver("pull_request_review", ghost).await;
    assert_eq!(verdicts(&hub.pull().await), ["kim approved false"]);

    // Asked again, then not any more.
    let mut again = pull("Sign in", 9);
    again["requested_reviewers"] = json!([{"login": "kim"}]);
    hub.deliver("pull_request", event("review_requested", again))
        .await;
    assert_eq!(
        hub.pull().await.reviews,
        json!([verdict("kim", Some("approved"), true, Some(7))])
    );
    hub.deliver(
        "pull_request",
        event("review_request_removed", pull("Sign in", 10)),
    )
    .await;
    assert_eq!(
        hub.pull().await.reviews,
        json!([verdict("kim", Some("approved"), false, Some(7))])
    );
    hub.done().await;
}

#[tokio::test]
async fn a_review_of_an_older_pull_request_adds_only_the_verdict() {
    let hub = hub().await;
    hub.deliver("pull_request", event("edited", pull("KEY-2 New", 5)))
        .await;
    let mut older = pull("KEY-1 Old", 3);
    older["requested_reviewers"] = json!([{"login": "max"}]);
    hub.deliver("pull_request_review", review(older, "kim", "approved", 3))
        .await;

    let stored = hub.pull().await;
    assert_eq!(
        (stored.title.as_str(), stored.updated_at),
        ("KEY-2 New", at(5))
    );
    assert_eq!(verdicts(&stored), ["kim approved false"]);
    assert_eq!(hub.named().await, ["KEY-2 title"]);
    hub.done().await;
}

#[tokio::test]
async fn a_review_without_a_description_keeps_the_keys_of_the_description() {
    let hub = hub().await;
    let mut opened = pull("KEY-1", 1);
    opened["body"] = json!("KEY-2");
    hub.deliver("pull_request", event("opened", opened)).await;

    let mut bare = pull("KEY-3", 2);
    bare.as_object_mut().unwrap().remove("body");
    hub.deliver("pull_request_review", review(bare, "kim", "approved", 2))
        .await;
    assert_eq!(hub.named().await, ["KEY-2 description", "KEY-3 title"]);

    hub.deliver("pull_request", event("synchronize", pull("KEY-3", 3)))
        .await;
    assert_eq!(hub.named().await, ["KEY-3 title"]);
    hub.done().await;
}

#[tokio::test]
async fn a_push_stores_the_branch_with_its_last_commit() {
    let hub = hub().await;
    let received = at(1);
    hub.send_at(
        "push",
        push("feature/KEY-1-login", commit("abc", "Sign in\n\nKEY-2", 1)),
        received,
    )
    .await;
    assert_eq!(hub.work().await, 1);
    assert_eq!(
        hub.branch().await,
        BranchRow {
            name: "feature/KEY-1-login".into(),
            commit_id: Some("abc".into()),
            commit_title: Some("Sign in".into()),
            commit_at: Some(at(1)),
            commit_author: Some("jane".into()),
            first_seen_at: received,
            deleted_at: None,
        }
    );
    assert_eq!(
        hub.keys().await,
        [KeyRow {
            project_key: "KEY".into(),
            number: 1,
            kind: "branch".into(),
            item: "feature/KEY-1-login".into(),
            place: "branch".into(),
            written_at: received,
        }]
    );

    let mut anonymous = commit("def", "Next", 2);
    anonymous["author"] = json!({"name": "Jane Doe"});
    hub.deliver("push", push("feature/KEY-1-login", anonymous))
        .await;
    hub.deliver("push", push("feature/KEY-1-login", Value::Null))
        .await;
    hub.deliver("create", branch_ref("feature/KEY-1-login"))
        .await;
    let stored = hub.branch().await;
    // The push without its commit told the id only, and the new branch message keeps that.
    assert_eq!(
        (stored.commit_id.as_deref(), stored.commit_author.as_deref()),
        (Some("1111111111111111111111111111111111111111"), None)
    );
    assert_eq!(stored.first_seen_at, received);
    assert_eq!(hub.keys().await[0].written_at, received);
    hub.done().await;
}

#[tokio::test]
async fn a_push_without_its_last_commit_still_moves_the_branch() {
    let hub = hub().await;
    let head = "1111111111111111111111111111111111111111";
    let expected = BranchRow {
        name: "key-1".into(),
        commit_id: Some(head.into()),
        commit_title: None,
        commit_at: None,
        commit_author: None,
        first_seen_at: at(1),
        deleted_at: None,
    };
    // Once for a branch that is new, and once for one with a commit that is now behind it.
    for before in [None, Some(commit("abc", "Old", 1))] {
        if let Some(before) = before {
            hub.send_at("push", push("key-1", before), at(1)).await;
            assert_eq!(hub.work().await, 1);
        }
        hub.send_at("push", push("key-1", Value::Null), at(1)).await;
        assert_eq!(hub.work().await, 1);
        assert_eq!(hub.branch().await, expected);
        sqlx::query("DELETE FROM github_branches WHERE repository_id = $1")
            .bind(hub.repository)
            .execute(&hub.pool)
            .await
            .unwrap();
    }
    hub.done().await;
}

#[tokio::test]
async fn a_branch_is_marked_deleted_and_can_come_back() {
    let hub = hub().await;
    for (delete, payload) in [
        ("delete", branch_ref("key-12")),
        ("push", {
            let mut deleted = push("key-12", Value::Null);
            deleted["deleted"] = json!(true);
            deleted
        }),
        ("push", {
            let mut zero = push("key-12", Value::Null);
            zero["after"] = json!("0".repeat(40));
            zero
        }),
    ] {
        hub.send_at("push", push("key-12", commit("abc", "Old", 1)), at(1))
            .await;
        hub.send_at(delete, payload, at(2)).await;
        assert_eq!(hub.work().await, 2);
        assert_eq!(hub.branch().await.deleted_at, Some(at(2)));
        // The keys of a deleted branch stay.
        assert_eq!(hub.named().await, ["KEY-12 branch"]);

        hub.send_at("create", branch_ref("key-12"), at(3)).await;
        assert_eq!(hub.work().await, 1);
        let back = hub.branch().await;
        assert_eq!((back.deleted_at, back.first_seen_at), (None, at(3)));
        assert_eq!(back.commit_id, None);
        assert_eq!(hub.keys().await[0].written_at, at(3));
        hub.deliver("delete", branch_ref("key-12")).await;
        sqlx::query("DELETE FROM github_branches WHERE repository_id = $1")
            .bind(hub.repository)
            .execute(&hub.pool)
            .await
            .unwrap();
    }
    hub.done().await;
}

#[tokio::test]
async fn refs_that_are_not_branches_are_ignored() {
    let hub = hub().await;
    let mut tag = push("x", commit("abc", "Release", 1));
    tag["ref"] = json!("refs/tags/KEY-1");
    hub.deliver("push", tag).await;
    for event in ["create", "delete"] {
        hub.deliver(event, json!({"ref": "KEY-1", "ref_type": "tag"}))
            .await;
    }
    hub.deliver("repository", json!({"action": "renamed"}))
        .await;
    assert!(hub.branches().await.is_empty());
    assert!(hub.keys().await.is_empty());
    hub.done().await;
}

#[tokio::test]
async fn a_retried_push_does_not_replace_a_newer_one() {
    let hub = hub().await;
    let first = hub
        .send("push", push("main", commit("one", "One", 1)))
        .await;
    hub.postpone(&first, 3600).await;
    hub.deliver("push", push("main", commit("two", "Two", 2)))
        .await;
    hub.postpone(&first, 0).await;
    assert_eq!(hub.work().await, 1);

    assert_eq!(hub.branch().await.commit_id.as_deref(), Some("two"));
    assert!(hub.delivery(&first).await.handled);
    hub.done().await;
}

#[tokio::test]
async fn a_late_older_push_does_not_bring_back_a_deleted_branch() {
    let hub = hub().await;
    // The branch is known in the first round and unknown in the second.
    for (branch, known) in [("key-1", true), ("key-2", false)] {
        if known {
            hub.deliver("create", branch_ref(branch)).await;
        }
        let late = hub
            .send("push", push(branch, commit("one", "One", 1)))
            .await;
        hub.postpone(&late, 3600).await;
        hub.deliver("delete", branch_ref(branch)).await;
        hub.postpone(&late, 0).await;
        assert_eq!(hub.work().await, 1);
    }
    let branches = hub.branches().await;
    assert_eq!(branches.len(), 2);
    assert!(branches
        .iter()
        .all(|branch| branch.deleted_at.is_some() && branch.commit_id.is_none()));
    hub.done().await;
}

/// A branch message of a repository that was last pushed at `pushed_at`.
fn pushed(mut payload: Value, pushed_at: Value) -> Value {
    payload["repository"] = json!({"id": REPOSITORY, "pushed_at": pushed_at});
    payload
}

/// A push of commit `id` to `main`, made at `minute`: push messages give the time as a number.
fn push_of(id: &str, minute: i64) -> Value {
    pushed(
        push("main", commit(id, id, minute)),
        json!(at(minute).timestamp()),
    )
}

#[tokio::test]
async fn a_push_delivered_after_the_delete_does_not_bring_back_the_branch() {
    let hub = hub().await;
    for (branch, known) in [("key-1", true), ("key-2", false)] {
        if known {
            hub.deliver("create", pushed(branch_ref(branch), json!(stamp(1))))
                .await;
        }
        hub.deliver("delete", pushed(branch_ref(branch), json!(stamp(3))))
            .await;
        let late = push(branch, commit("one", "One", 2));
        hub.deliver("push", pushed(late, json!(at(2).timestamp())))
            .await;
    }
    let branches = hub.branches().await;
    assert_eq!(branches.len(), 2);
    assert!(branches
        .iter()
        .all(|branch| branch.deleted_at.is_some() && branch.commit_id.is_none()));
    hub.done().await;
}

#[tokio::test]
async fn a_deleted_branch_comes_back_only_by_a_newer_push_time() {
    let hub = hub().await;
    let time = json!(at(2).timestamp());
    hub.deliver("create", pushed(branch_ref("key-1"), time.clone()))
        .await;
    // Deleting on the website can leave the push time as it was.
    hub.deliver("delete", pushed(branch_ref("key-1"), time.clone()))
        .await;

    let late = push("key-1", commit("one", "One", 2));
    hub.deliver("push", pushed(late, time.clone())).await;
    hub.deliver("create", pushed(branch_ref("key-1"), time))
        .await;
    let deleted = hub.branch().await;
    assert!(deleted.deleted_at.is_some() && deleted.commit_id.is_none());

    let newer = push("key-1", commit("two", "Two", 3));
    hub.deliver("push", pushed(newer, json!(at(3).timestamp())))
        .await;
    let back = hub.branch().await;
    assert_eq!(
        (back.deleted_at, back.commit_id.as_deref()),
        (None, Some("two"))
    );
    hub.done().await;
}

#[tokio::test]
async fn an_older_push_delivered_after_a_newer_one_is_skipped() {
    let hub = hub().await;
    hub.deliver("push", push_of("two", 2)).await;
    hub.deliver("push", push_of("one", 1)).await;
    assert_eq!(hub.branch().await.commit_id.as_deref(), Some("two"));

    // A newer push that is retried after an older one that was delivered later.
    let newer = hub.send("push", push_of("four", 4)).await;
    hub.postpone(&newer, 3600).await;
    hub.deliver("push", push_of("three", 3)).await;
    hub.postpone(&newer, 0).await;
    assert_eq!(hub.work().await, 1);
    assert_eq!(hub.branch().await.commit_id.as_deref(), Some("four"));
    // The same second: the order of arrival decides.
    let same = push("main", commit("five", "five", 4));
    hub.deliver("push", pushed(same, json!(at(4).timestamp())))
        .await;
    assert_eq!(hub.branch().await.commit_id.as_deref(), Some("five"));
    hub.done().await;
}

#[tokio::test]
async fn without_a_push_time_the_order_of_arrival_decides() {
    let hub = hub().await;
    hub.deliver("push", push_of("first", 5)).await;
    for (id, value) in [
        ("missing", Value::Null),
        ("words", json!("yesterday")),
        ("object", json!({"at": 1})),
    ] {
        let message = push("main", commit(id, id, 1));
        hub.deliver("push", pushed(message, value)).await;
        assert_eq!(hub.branch().await.commit_id.as_deref(), Some(id));
    }
    // The stored time stays, and an older push is still skipped.
    hub.deliver("push", push_of("older", 4)).await;
    assert_eq!(hub.branch().await.commit_id.as_deref(), Some("object"));
    hub.done().await;
}

#[tokio::test]
async fn a_push_time_more_than_a_day_ahead_is_ignored() {
    let hub = hub().await;
    let ahead = |id: &str, hours: i64| {
        let time = (Utc::now() + Duration::hours(hours)).timestamp();
        pushed(push("main", commit(id, id, 1)), json!(time))
    };
    hub.deliver("push", ahead("far", 48)).await;
    hub.deliver("push", push_of("two", 2)).await;
    assert_eq!(hub.branch().await.commit_id.as_deref(), Some("two"));

    // Less than a day ahead is a clock that differs, and counts.
    hub.deliver("push", ahead("near", 23)).await;
    hub.deliver("push", push_of("three", 3)).await;
    assert_eq!(hub.branch().await.commit_id.as_deref(), Some("near"));
    hub.done().await;
}

#[tokio::test]
async fn a_skipped_push_does_not_give_a_new_branch_its_commit() {
    let hub = hub().await;
    // A branch is deleted and made again, and a push to the deleted one arrives last.
    hub.deliver("delete", pushed(branch_ref("key-1"), json!(stamp(2))))
        .await;
    hub.deliver("create", pushed(branch_ref("key-1"), json!(stamp(3))))
        .await;
    let created = hub.branch().await;
    assert_eq!(
        (created.deleted_at, created.commit_id.as_ref()),
        (None, None)
    );

    let late = push("key-1", commit("old", "Old", 1));
    hub.deliver("push", pushed(late, json!(at(1).timestamp())))
        .await;

    assert_eq!(hub.branch().await, created);
    hub.done().await;
}

#[tokio::test]
async fn an_edited_review_does_not_date_the_keys_of_the_pull_request() {
    let hub = hub().await;
    let mut opened = pull("Sign in", 4);
    opened["body"] = json!("KEY-1");
    hub.deliver("pull_request", event("opened", opened.clone()))
        .await;
    // `changes` of this message is about the text of the review.
    let mut edit = review(opened, "kim", "commented", 3);
    edit["action"] = json!("edited");
    edit["changes"] = json!({"body": {"from": "a typo"}});
    hub.deliver("pull_request_review", edit).await;

    assert_eq!(hub.keys().await[0].written_at, at(0));
    hub.done().await;
}

#[tokio::test]
async fn a_merge_is_final() {
    let hub = hub().await;
    let mut merged = pull("KEY-2 Merged", 5);
    merged["state"] = json!("closed");
    merged["merged_at"] = json!(stamp(5));
    hub.deliver("pull_request", event("closed", merged)).await;
    let stored = hub.pull().await;
    let keys = hub.keys().await;

    // A review's snapshot of the same second, taken before the merge.
    hub.deliver(
        "pull_request_review",
        review(pull("KEY-1 Open", 5), "kim", "approved", 5),
    )
    .await;
    hub.deliver("pull_request", event("synchronize", pull("KEY-3", 6)))
        .await;

    let after = hub.pull().await;
    assert_eq!(verdicts(&after), ["kim approved false"]);
    assert_eq!(
        PullRow {
            reviews: json!([]),
            ..after
        },
        stored
    );
    assert_eq!(hub.keys().await, keys);
    hub.done().await;
}

#[tokio::test]
async fn a_key_that_is_added_again_has_the_later_date_in_every_order() {
    let messages = [
        event("opened", pull("KEY-1 KEY-2", 0)),
        edited(pull("KEY-1", 2), "KEY-1 KEY-2"),
        edited(pull("KEY-1 KEY-2", 4), "KEY-1"),
    ];
    for order in [
        [0, 1, 2],
        [0, 2, 1],
        [1, 0, 2],
        [1, 2, 0],
        [2, 0, 1],
        [2, 1, 0],
    ] {
        let hub = hub().await;
        for index in order {
            hub.deliver("pull_request", messages[index].clone()).await;
        }
        let dates: Vec<_> = hub
            .keys()
            .await
            .into_iter()
            .map(|key| (key.number, key.written_at))
            .collect();
        assert_eq!(dates, [(1, at(0)), (2, at(4))], "{order:?}");
        hub.done().await;
    }
}

#[tokio::test]
async fn a_dismissed_approval_does_not_come_back_after_a_comment() {
    let hub = hub().await;
    for (reviewer, states) in [
        ("kim", [("commented", 3), ("dismissed", 2), ("approved", 2)]),
        ("lee", [("dismissed", 2), ("commented", 3), ("approved", 2)]),
        // A decision counts even when a later comment arrived first.
        ("max", [("commented", 6), ("approved", 4), ("commented", 5)]),
    ] {
        for (state, minute) in states {
            hub.deliver(
                "pull_request_review",
                review(pull("Sign in", 3), reviewer, state, minute),
            )
            .await;
        }
    }
    assert_eq!(
        verdicts(&hub.pull().await),
        [
            "kim dismissed false",
            "lee dismissed false",
            "max approved false"
        ]
    );
    hub.done().await;
}

#[tokio::test]
async fn an_error_outside_the_message_postpones_it_and_the_round_goes_on() {
    let hub = hub().await;
    let blocked = hub.send("push", push("key-1", Value::Null)).await;
    sqlx::query("UPDATE github_deliveries SET github_repository_id = 3 WHERE delivery_id = $1")
        .bind(&blocked)
        .execute(&hub.pool)
        .await
        .unwrap();
    let next = hub.send("push", push("key-2", Value::Null)).await;
    sqlx::query(
        "INSERT INTO github_repositories
             (connection_id, workspace_id, github_id, full_name, enabled)
         VALUES ($1, $2, 3, 'example/api', TRUE)",
    )
    .bind(hub.connection)
    .bind(hub.owner.workspace_id)
    .execute(&hub.pool)
    .await
    .unwrap();
    // A worker for which looking at the repository 3 fails.
    let schema = format!("failing_{}", Uuid::new_v4().simple());
    for statement in [
        format!("CREATE SCHEMA {schema}"),
        format!(
            "CREATE FUNCTION {schema}.readable(bigint) RETURNS boolean LANGUAGE plpgsql
             AS $$ BEGIN IF $1 = 3 THEN RAISE EXCEPTION 'not readable'; END IF;
                   RETURN TRUE; END $$"
        ),
        format!(
            "CREATE VIEW {schema}.github_repositories AS
             SELECT * FROM public.github_repositories WHERE {schema}.readable(github_id)"
        ),
    ] {
        sqlx::query(sqlx::AssertSqlSafe(statement))
            .execute(&hub.pool)
            .await
            .unwrap();
    }
    let options: PgConnectOptions = std::env::var("DATABASE_URL").unwrap().parse().unwrap();
    let path = format!("{schema},public");
    let failing = PgPoolOptions::new()
        .max_connections(2)
        .connect_with(options.options([("search_path", path.as_str())]))
        .await
        .unwrap();

    let handled = handle_pending(&failing, Some(hub.owner.workspace_id)).await;
    failing.close().await;
    sqlx::query(sqlx::AssertSqlSafe(format!("DROP SCHEMA {schema} CASCADE")))
        .execute(&hub.pool)
        .await
        .unwrap();

    assert_eq!(handled.unwrap(), 2);
    let row = hub.delivery(&blocked).await;
    assert_eq!(
        (row.handled, row.has_payload, row.attempts),
        (false, true, 1)
    );
    assert_eq!(row.error.as_deref(), Some("database error P0001"));
    assert!(row.pause > 5.0 && row.pause <= 10.0, "{row:?}");
    assert!(hub.delivery(&next).await.handled);
    hub.done().await;
}

#[tokio::test]
async fn a_worker_locks_the_workspace_before_the_connection() {
    let hub = hub().await;
    hub.send("push", push("key-1", Value::Null)).await;
    // As deleting the workspace does first.
    let mut deleting = hub.pool.begin().await.unwrap();
    let holder: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
        .fetch_one(&mut *deleting)
        .await
        .unwrap();
    sqlx::query("SELECT 1 FROM workspaces WHERE id = $1 FOR UPDATE")
        .bind(hub.owner.workspace_id)
        .execute(&mut *deleting)
        .await
        .unwrap();
    let pool = test_pool().await;
    let workspace = hub.owner.workspace_id;
    let worker = tokio::spawn(async move { handle_pending(&pool, Some(workspace)).await.unwrap() });
    wait_until_blocked_by(&hub.pool, holder, 1).await;
    // The waiting worker holds no lock that the deletion needs next.
    sqlx::query("SELECT 1 FROM github_connections WHERE id = $1 FOR UPDATE NOWAIT")
        .bind(hub.connection)
        .execute(&mut *deleting)
        .await
        .unwrap();
    sqlx::query("DELETE FROM workspaces WHERE id = $1")
        .bind(workspace)
        .execute(&mut *deleting)
        .await
        .unwrap();
    deleting.commit().await.unwrap();

    assert_eq!(worker.await.unwrap(), 0);
    hub.done().await;
}

#[tokio::test]
async fn apply_returns_the_keys_that_were_or_are_named() {
    let hub = hub().await;
    let mut connection = hub.pool.acquire().await.unwrap();
    let mut delivery = Delivery {
        workspace: hub.owner.workspace_id,
        repository: hub.repository,
        sequence: 2,
        event: "pull_request".into(),
        payload: event("opened", pull("KEY-1", 1)),
        received_at: at(1),
    };
    let key = |number| IssueKey {
        project_key: "KEY".into(),
        number,
    };
    assert_eq!(apply(&mut connection, &delivery).await.unwrap(), [key(1)]);
    delivery.payload = event("edited", pull("KEY-2", 2));
    assert_eq!(
        apply(&mut connection, &delivery).await.unwrap(),
        [key(1), key(2)]
    );
    delivery.payload = event("edited", pull("KEY-3", 1));
    assert_eq!(apply(&mut connection, &delivery).await.unwrap(), []);

    delivery.event = "push".into();
    delivery.payload = push("KEY-4", commit("abc", "Four", 1));
    assert_eq!(apply(&mut connection, &delivery).await.unwrap(), [key(4)]);
    delivery.sequence = 1;
    assert_eq!(apply(&mut connection, &delivery).await.unwrap(), []);
    drop(connection);
    hub.done().await;
}

#[tokio::test]
async fn a_handled_message_tells_the_issues_it_names() {
    let hub = hub().await;
    let mut notifications = PgListener::connect_with(&hub.pool).await.unwrap();
    notifications.listen("kanbrix_development").await.unwrap();
    hub.deliver("pull_request", event("opened", pull("TST-1 Sign in", 1)))
        .await;

    // Other tests tell about their issues on the same channel.
    let told = tokio::time::timeout(std::time::Duration::from_secs(5), async {
        let issue = hub.owner.issue_id.to_string();
        while notifications.recv().await.unwrap().payload() != issue {}
    })
    .await;
    assert!(told.is_ok(), "no notification arrived");
    hub.done().await;
}

#[tokio::test]
async fn a_failed_notification_does_not_undo_the_message() {
    let hub = hub().await;
    // A worker for which `pg_notify` fails.
    let schema = format!("failing_{}", Uuid::new_v4().simple());
    for statement in [
        format!("CREATE SCHEMA {schema}"),
        format!(
            "CREATE FUNCTION {schema}.pg_notify(text, text) RETURNS void LANGUAGE plpgsql
             AS $$ BEGIN RAISE EXCEPTION 'no notification'; END $$"
        ),
    ] {
        sqlx::query(AssertSqlSafe(statement))
            .execute(&hub.pool)
            .await
            .unwrap();
    }
    let options: PgConnectOptions = std::env::var("DATABASE_URL").unwrap().parse().unwrap();
    let path = format!("{schema},public,pg_catalog");
    let failing = PgPoolOptions::new()
        .max_connections(2)
        .connect_with(options.options([("search_path", path.as_str())]))
        .await
        .unwrap();
    let delivery = hub
        .send("pull_request", event("opened", pull("TST-1 Sign in", 1)))
        .await;

    let handled = handle_pending(&failing, Some(hub.owner.workspace_id)).await;
    failing.close().await;
    sqlx::query(AssertSqlSafe(format!("DROP SCHEMA {schema} CASCADE")))
        .execute(&hub.pool)
        .await
        .unwrap();

    assert_eq!(handled.unwrap(), 1);
    let row = hub.delivery(&delivery).await;
    assert!(row.handled && !row.has_payload, "{row:?}");
    assert_eq!((row.attempts, row.error), (0, None));
    assert_eq!(hub.named().await, ["TST-1 title"]);
    hub.done().await;
}

#[tokio::test]
async fn a_message_of_an_unticked_repository_is_dropped() {
    let hub = hub().await;
    let delivery = hub
        .send("pull_request", event("opened", pull("KEY-1", 1)))
        .await;
    sqlx::query("UPDATE github_repositories SET enabled = FALSE WHERE id = $1")
        .bind(hub.repository)
        .execute(&hub.pool)
        .await
        .unwrap();
    assert_eq!(hub.work().await, 1);

    let row = hub.delivery(&delivery).await;
    assert!(row.handled && !row.has_payload);
    assert!(hub.pulls().await.is_empty());
    assert!(hub.keys().await.is_empty());
    hub.done().await;
}

/// Unticks the repository through the address that the settings use.
async fn untick(app: Router, hub: &Hub) -> impl std::future::Future<Output = Value> {
    let token = hub.owner.token.clone();
    let path = format!(
        "/api/v1/workspaces/{}/integrations/github/{}/repositories/{}",
        hub.owner.workspace_id, hub.connection, hub.repository
    );
    async move {
        json_request(
            &app,
            &token,
            Method::PUT,
            &path,
            json!({"enabled": false}),
            axum::http::StatusCode::OK,
        )
        .await
    }
}

#[tokio::test]
async fn unticking_while_a_message_is_applied_leaves_nothing_behind() {
    let hub = hub().await;
    hub.deliver("push", push("key-1", commit("one", "One", 1)))
        .await;
    hub.send("push", push("key-1", commit("two", "Two", 2)))
        .await;
    // The worker stops at the branch, in the middle of applying the message.
    let mut holding = hub.pool.begin().await.unwrap();
    let holder: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
        .fetch_one(&mut *holding)
        .await
        .unwrap();
    sqlx::query("SELECT 1 FROM github_branches WHERE repository_id = $1 FOR UPDATE")
        .bind(hub.repository)
        .execute(&mut *holding)
        .await
        .unwrap();
    let pool = test_pool().await;
    let workspace = hub.owner.workspace_id;
    let worker = tokio::spawn({
        let pool = pool.clone();
        async move { handle_pending(&pool, Some(workspace)).await.unwrap() }
    });
    wait_until_blocked_by(&hub.pool, holder, 1).await;
    let unticked = tokio::spawn(untick(test_router(test_pool().await), &hub).await);
    wait_until_blocked_by(&hub.pool, holder, 2).await;
    holding.commit().await.unwrap();

    assert_eq!(worker.await.unwrap(), 1);
    unticked.await.unwrap();
    assert!(hub.branches().await.is_empty());
    assert!(hub.keys().await.is_empty());
    hub.done().await;
}

#[tokio::test]
async fn disconnecting_while_a_message_is_applied_leaves_nothing_behind() {
    let hub = hub().await;
    hub.deliver("push", push("key-1", commit("one", "One", 1)))
        .await;
    hub.send("push", push("key-1", commit("two", "Two", 2)))
        .await;
    // The worker stops at the branch, in the middle of applying the message.
    let mut holding = hub.pool.begin().await.unwrap();
    let holder: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
        .fetch_one(&mut *holding)
        .await
        .unwrap();
    sqlx::query("SELECT 1 FROM github_branches WHERE repository_id = $1 FOR UPDATE")
        .bind(hub.repository)
        .execute(&mut *holding)
        .await
        .unwrap();
    let pool = test_pool().await;
    let workspace = hub.owner.workspace_id;
    let worker = tokio::spawn(async move { handle_pending(&pool, Some(workspace)).await.unwrap() });
    wait_until_blocked_by(&hub.pool, holder, 1).await;
    let app = test_router(test_pool().await);
    let token = hub.owner.token.clone();
    let path = format!(
        "/api/v1/workspaces/{}/integrations/github/{}",
        workspace, hub.connection
    );
    let disconnected = tokio::spawn(async move {
        json_request(
            &app,
            &token,
            Method::DELETE,
            &path,
            json!({}),
            axum::http::StatusCode::OK,
        )
        .await
    });
    wait_until_blocked_by(&hub.pool, holder, 2).await;
    holding.commit().await.unwrap();

    assert_eq!(worker.await.unwrap(), 1);
    disconnected.await.unwrap();
    assert!(hub.branches().await.is_empty());
    assert!(hub.keys().await.is_empty());
    hub.done().await;
}

#[tokio::test]
async fn a_worker_locks_the_connection_before_the_repository() {
    let hub = hub().await;
    hub.send("push", push("key-1", Value::Null)).await;
    // As a disconnection does first.
    let mut disconnecting = hub.pool.begin().await.unwrap();
    let holder: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
        .fetch_one(&mut *disconnecting)
        .await
        .unwrap();
    sqlx::query("SELECT 1 FROM github_connections WHERE id = $1 FOR UPDATE")
        .bind(hub.connection)
        .execute(&mut *disconnecting)
        .await
        .unwrap();
    let pool = test_pool().await;
    let workspace = hub.owner.workspace_id;
    let worker = tokio::spawn(async move { handle_pending(&pool, Some(workspace)).await.unwrap() });
    wait_until_blocked_by(&hub.pool, holder, 1).await;
    // The waiting worker holds no lock that the disconnection needs next.
    sqlx::query("SELECT 1 FROM github_repositories WHERE id = $1 FOR UPDATE NOWAIT")
        .bind(hub.repository)
        .execute(&mut *disconnecting)
        .await
        .unwrap();
    sqlx::query("DELETE FROM github_connections WHERE id = $1")
        .bind(hub.connection)
        .execute(&mut *disconnecting)
        .await
        .unwrap();
    disconnecting.commit().await.unwrap();

    assert_eq!(worker.await.unwrap(), 0);
    assert!(hub.branches().await.is_empty());
    hub.done().await;
}

#[tokio::test]
async fn a_busy_repository_holds_up_only_its_own_messages() {
    let hub = hub().await;
    let other: Uuid = sqlx::query_scalar(
        "INSERT INTO github_repositories
             (connection_id, workspace_id, github_id, full_name, enabled)
         VALUES ($1, $2, 3, 'example/api', TRUE) RETURNING id",
    )
    .bind(hub.connection)
    .bind(hub.owner.workspace_id)
    .fetch_one(&hub.pool)
    .await
    .unwrap();
    let first = hub
        .send("push", push("key-1", commit("one", "One", 1)))
        .await;
    let second = hub
        .send("push", push("key-1", commit("two", "Two", 2)))
        .await;
    let elsewhere = hub.send("push", push("key-2", Value::Null)).await;
    sqlx::query("UPDATE github_deliveries SET github_repository_id = 3 WHERE delivery_id = $1")
        .bind(&elsewhere)
        .execute(&hub.pool)
        .await
        .unwrap();
    let mut holding = hub.pool.begin().await.unwrap();
    sqlx::query("SELECT 1 FROM github_repositories WHERE id = $1 FOR UPDATE")
        .bind(hub.repository)
        .execute(&mut *holding)
        .await
        .unwrap();

    // The limit only ends a worker that waits for the held repository.
    let handled = tokio::time::timeout(std::time::Duration::from_secs(10), hub.work())
        .await
        .expect("the worker waited for the busy repository");

    assert_eq!(handled, 1);
    assert!(hub.delivery(&elsewhere).await.handled);
    for delivery in [&first, &second] {
        let row = hub.delivery(delivery).await;
        assert!(
            !row.handled && row.has_payload && row.attempts == 0,
            "{row:?}"
        );
    }
    let stored: i64 =
        sqlx::query_scalar("SELECT count(*) FROM github_branches WHERE repository_id = $1")
            .bind(other)
            .fetch_one(&hub.pool)
            .await
            .unwrap();
    assert_eq!(stored, 1);
    holding.commit().await.unwrap();

    assert_eq!(hub.work().await, 2);
    assert_eq!(hub.branch().await.commit_id.as_deref(), Some("two"));
    hub.done().await;
}

#[tokio::test]
async fn two_workers_handle_each_message_once() {
    let hub = hub().await;
    for number in 0..20 {
        hub.send("push", push(&format!("key-{number}"), Value::Null))
            .await;
    }
    // Both workers wait for the connection, then go on together.
    let mut holding = hub.pool.begin().await.unwrap();
    let holder: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
        .fetch_one(&mut *holding)
        .await
        .unwrap();
    sqlx::query("SELECT 1 FROM github_connections WHERE id = $1 FOR UPDATE")
        .bind(hub.connection)
        .execute(&mut *holding)
        .await
        .unwrap();
    let pool = test_pool().await;
    let workspace = hub.owner.workspace_id;
    let workers = [(); 2].map(|()| {
        let pool = pool.clone();
        tokio::spawn(async move { handle_pending(&pool, Some(workspace)).await.unwrap() })
    });
    wait_until_blocked_by(&hub.pool, holder, 2).await;
    holding.commit().await.unwrap();

    let mut handled = 0;
    for worker in workers {
        handled += worker.await.unwrap();
    }
    assert_eq!(handled, 20);
    assert_eq!(hub.branches().await.len(), 20);
    let failed: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM github_deliveries
         WHERE connection_id = $1 AND (attempts > 0 OR handled_at IS NULL)",
    )
    .bind(hub.connection)
    .fetch_one(&hub.pool)
    .await
    .unwrap();
    assert_eq!(failed, 0);
    hub.done().await;
}

#[tokio::test]
async fn a_message_is_given_up_after_five_failures() {
    let hub = hub().await;
    let mut broken = pull("payload-marker", 1);
    broken.as_object_mut().unwrap().remove("number");
    let delivery = hub.send("pull_request", event("opened", broken)).await;

    for (attempt, pause) in [(1, 10.0), (2, 60.0), (3, 600.0), (4, 3600.0)] {
        assert_eq!(hub.work().await, 1);
        let row = hub.delivery(&delivery).await;
        assert!(!row.handled && row.has_payload);
        assert_eq!(row.attempts, attempt);
        assert_eq!(
            row.error.as_deref(),
            Some("missing field pull_request.number")
        );
        assert!(row.pause > pause - 5.0 && row.pause <= pause, "{row:?}");
        assert_eq!(hub.work().await, 0);
        hub.postpone(&delivery, 0).await;
    }
    assert_eq!(hub.work().await, 1);
    let row = hub.delivery(&delivery).await;
    assert!(row.handled && !row.has_payload);
    assert_eq!(row.attempts, 5);
    assert_eq!(
        row.error.as_deref(),
        Some("missing field pull_request.number")
    );
    assert_eq!(hub.work().await, 0);
    hub.done().await;
}

#[tokio::test]
async fn the_next_attempt_is_timed_by_the_database() {
    let hub = hub().await;
    let mut broken = pull("Sign in", 1);
    broken.as_object_mut().unwrap().remove("number");
    let delivery = hub.send("pull_request", event("opened", broken)).await;
    // A database whose clock is a day ahead of the API's.
    let schema = format!("ahead_{}", Uuid::new_v4().simple());
    for statement in [
        format!("CREATE SCHEMA {schema}"),
        format!(
            "CREATE FUNCTION {schema}.now() RETURNS timestamptz LANGUAGE sql
             AS $$ SELECT pg_catalog.now() + INTERVAL '1 day' $$"
        ),
    ] {
        sqlx::query(sqlx::AssertSqlSafe(statement))
            .execute(&hub.pool)
            .await
            .unwrap();
    }
    let options: PgConnectOptions = std::env::var("DATABASE_URL").unwrap().parse().unwrap();
    let path = format!("{schema},public,pg_catalog");
    let ahead = PgPoolOptions::new()
        .max_connections(2)
        .connect_with(options.options([("search_path", path.as_str())]))
        .await
        .unwrap();

    let handled = handle_pending(&ahead, Some(hub.owner.workspace_id)).await;
    ahead.close().await;
    sqlx::query(sqlx::AssertSqlSafe(format!("DROP SCHEMA {schema} CASCADE")))
        .execute(&hub.pool)
        .await
        .unwrap();

    assert_eq!(handled.unwrap(), 1);
    let pause = hub.delivery(&delivery).await.pause;
    assert!(pause > 86_405.0 && pause <= 86_411.0, "{pause}");
    hub.done().await;
}

#[tokio::test]
async fn a_broken_message_does_not_hold_up_the_next() {
    let hub = hub().await;
    let mut long = pull("payload-marker", 1);
    long["head"]["ref"] = json!("x".repeat(256));
    // The database refuses this commit id after the branch was read.
    let refused = push("main", commit(&"a".repeat(65), "payload-marker", 1));
    let mut bad_date = pull("payload-marker", 1);
    bad_date["updated_at"] = json!("payload-marker");

    let good = hub.send("push", push("key-1", Value::Null)).await;
    let broken = [
        (
            hub.send("pull_request", event("opened", long)).await,
            "too long field pull_request.head.ref",
        ),
        (hub.send("push", refused).await, "database error 22001"),
        (
            hub.send("pull_request", event("opened", bad_date)).await,
            "invalid field pull_request.updated_at",
        ),
        (
            hub.send("create", branch_ref(&"x".repeat(256))).await,
            "too long field ref",
        ),
    ];
    let after = hub.send("push", push("key-2", Value::Null)).await;

    assert_eq!(hub.work().await, 6);
    for delivery in [good, after] {
        let row = hub.delivery(&delivery).await;
        assert!(row.handled && row.error.is_none());
    }
    for (delivery, error) in broken {
        let row = hub.delivery(&delivery).await;
        assert_eq!((row.handled, row.attempts), (false, 1));
        assert_eq!(row.error.as_deref(), Some(error));
    }
    assert_eq!(hub.branches().await.len(), 2);
    assert!(hub.pulls().await.is_empty());
    hub.done().await;
}

#[tokio::test]
async fn a_round_handles_at_most_200_messages() {
    let hub = hub().await;
    sqlx::query(
        "INSERT INTO github_deliveries
             (connection_id, delivery_id, event, github_repository_id, payload)
         SELECT $1, n::text, 'create', $2,
                jsonb_build_object('ref', 'branch-' || n, 'ref_type', 'branch')
         FROM generate_series(1, 300) n",
    )
    .bind(hub.connection)
    .bind(REPOSITORY)
    .execute(&hub.pool)
    .await
    .unwrap();

    assert_eq!(hub.work().await, 200);
    assert_eq!(hub.work().await, 100);
    assert_eq!(hub.work().await, 0);
    assert_eq!(hub.branches().await.len(), 300);
    hub.done().await;
}

#[tokio::test]
async fn handled_messages_are_deleted_after_seven_days() {
    let hub = hub().await;
    let old = hub.send("push", push("a", Value::Null)).await;
    let recent = hub.send("push", push("b", Value::Null)).await;
    let waiting = hub.send("push", push("c", Value::Null)).await;
    for (delivery, days) in [(&old, 8), (&recent, 6)] {
        sqlx::query(
            "UPDATE github_deliveries SET handled_at = NOW() - make_interval(days => $3),
                 payload = NULL
             WHERE connection_id = $1 AND delivery_id = $2",
        )
        .bind(hub.connection)
        .bind(delivery)
        .bind(days)
        .execute(&hub.pool)
        .await
        .unwrap();
    }
    sqlx::query("UPDATE github_deliveries SET received_at = NOW() - INTERVAL '30 days' WHERE connection_id = $1")
        .bind(hub.connection)
        .execute(&hub.pool)
        .await
        .unwrap();

    delete_old(&hub.pool).await.unwrap();

    let mut left: Vec<String> =
        sqlx::query_scalar("SELECT delivery_id FROM github_deliveries WHERE connection_id = $1")
            .bind(hub.connection)
            .fetch_all(&hub.pool)
            .await
            .unwrap();
    left.sort();
    let mut expected = [recent, waiting];
    expected.sort();
    assert_eq!(left, expected);
    hub.done().await;
}
