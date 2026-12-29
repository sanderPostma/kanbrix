use super::support::*;
use chrono::{DateTime, Duration, Utc};
use kanbrix_api::domain::github::{
    store::{
        page_facts, snapshot_of, store_branches, store_pull_request, BranchState, PullRequestState,
        PullState, Review, Snapshot, Stored, Verdict,
    },
    worker::handle_pending,
};
use serde_json::{json, Value};
use sqlx::PgPool;
use uuid::Uuid;

/// The GitHub id of the ticked repository of a `Hub`.
const REPOSITORY: i64 = 2;

/// A workspace with a connection, one ticked repository and the project `KEY`.
struct Hub {
    pool: PgPool,
    owner: Fixture,
    connection: Uuid,
    repository: Uuid,
}

async fn hub() -> Hub {
    let pool = test_pool().await;
    let owner = fixture(&pool, "Owner").await;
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
    let hub = Hub {
        pool,
        owner,
        connection,
        repository,
    };
    hub.project("KEY").await;
    hub
}

#[derive(Debug, Clone, PartialEq, sqlx::FromRow)]
struct PullRow {
    title: String,
    state: String,
    draft: bool,
    source_branch: String,
    author: String,
    reviews: Value,
    updated_at: DateTime<Utc>,
    merged_at: Option<DateTime<Utc>>,
    head_id: Option<String>,
    head_repository_id: Option<i64>,
    merge_commit_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, sqlx::FromRow)]
struct BranchRow {
    name: String,
    commit_id: Option<String>,
    commit_title: Option<String>,
    first_seen_at: DateTime<Utc>,
    deleted_at: Option<DateTime<Utc>>,
}

impl Hub {
    async fn project(&self, key: &str) {
        sqlx::query("INSERT INTO projects(workspace_id,name,project_key) VALUES($1,$2,$2)")
            .bind(self.owner.workspace_id)
            .bind(key)
            .execute(&self.pool)
            .await
            .unwrap();
    }

    async fn snapshot(&self, pushed_at: Option<DateTime<Utc>>) -> Snapshot {
        let mut connection = self.pool.acquire().await.unwrap();
        snapshot_of(
            &mut connection,
            self.owner.workspace_id,
            self.repository,
            pushed_at,
        )
        .await
        .unwrap()
    }

    async fn store(&self, snapshot: &Snapshot, branches: &[BranchState]) -> Stored {
        let mut transaction = self.pool.begin().await.unwrap();
        let stored = store_branches(&mut transaction, snapshot, branches, true)
            .await
            .unwrap();
        transaction.commit().await.unwrap();
        stored
    }

    /// Stores a list that may lack branches that exist.
    async fn store_part(&self, snapshot: &Snapshot, branches: &[BranchState]) -> Stored {
        let mut transaction = self.pool.begin().await.unwrap();
        let stored = store_branches(&mut transaction, snapshot, branches, false)
            .await
            .unwrap();
        transaction.commit().await.unwrap();
        stored
    }

    /// Asks and stores a whole list of branches at once.
    async fn list(&self, branches: &[BranchState]) -> Stored {
        let snapshot = self.snapshot(None).await;
        self.store(&snapshot, branches).await
    }

    async fn put(&self, snapshot: &Snapshot, pull: &PullRequestState) -> Stored {
        let mut transaction = self.pool.begin().await.unwrap();
        let facts = page_facts(&mut transaction, snapshot).await.unwrap();
        let stored = store_pull_request(&mut transaction, snapshot, &facts, pull)
            .await
            .unwrap();
        transaction.commit().await.unwrap();
        stored
    }

    async fn answer(&self, pull: &PullRequestState) -> Stored {
        let snapshot = self.snapshot(None).await;
        self.put(&snapshot, pull).await
    }

    /// Receives a message without handling it.
    async fn receive(&self, event: &str, payload: Value) {
        sqlx::query(
            "INSERT INTO github_deliveries
                 (connection_id, delivery_id, event, github_repository_id, payload)
             VALUES ($1, $2, $3, $4, $5)",
        )
        .bind(self.connection)
        .bind(Uuid::new_v4().to_string())
        .bind(event)
        .bind(REPOSITORY)
        .bind(payload)
        .execute(&self.pool)
        .await
        .unwrap();
    }

    /// Handles the received messages.
    async fn work(&self) {
        handle_pending(&self.pool, Some(self.owner.workspace_id))
            .await
            .unwrap();
        let failed: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM github_deliveries
             WHERE connection_id = $1 AND (handled_at IS NULL OR error IS NOT NULL)",
        )
        .bind(self.connection)
        .fetch_one(&self.pool)
        .await
        .unwrap();
        assert_eq!(failed, 0);
    }

    async fn deliver(&self, event: &str, payload: Value) {
        self.receive(event, payload).await;
        self.work().await;
    }

    async fn pull(&self) -> PullRow {
        sqlx::query_as("SELECT * FROM github_pull_requests WHERE repository_id = $1")
            .bind(self.repository)
            .fetch_one(&self.pool)
            .await
            .unwrap()
    }

    async fn pull_count(&self) -> i64 {
        sqlx::query_scalar("SELECT COUNT(*) FROM github_pull_requests WHERE repository_id = $1")
            .bind(self.repository)
            .fetch_one(&self.pool)
            .await
            .unwrap()
    }

    async fn branches(&self) -> Vec<BranchRow> {
        sqlx::query_as("SELECT * FROM github_branches WHERE repository_id = $1 ORDER BY name")
            .bind(self.repository)
            .fetch_all(&self.pool)
            .await
            .unwrap()
    }

    /// The branches as `name commit`, deleted ones as `name deleted`.
    async fn states(&self) -> Vec<String> {
        self.branches()
            .await
            .into_iter()
            .map(|branch| match branch.deleted_at {
                Some(_) => format!("{} deleted", branch.name),
                None => format!(
                    "{} {}",
                    branch.name,
                    branch.commit_id.unwrap_or_else(|| "-".into())
                ),
            })
            .collect()
    }

    /// The named keys as `item KEY-1 place minute`.
    async fn named(&self) -> Vec<String> {
        let keys: Vec<(String, String, i32, String, DateTime<Utc>)> = sqlx::query_as(
            "SELECT item, project_key, number, place, written_at FROM github_named_keys
             WHERE repository_id = $1 ORDER BY kind, item, project_key, number",
        )
        .bind(self.repository)
        .fetch_all(&self.pool)
        .await
        .unwrap();
        keys.into_iter()
            .map(|(item, project, number, place, written_at)| {
                let minute = (written_at - at(0)).num_minutes();
                format!("{item} {project}-{number} {place} {minute}")
            })
            .collect()
    }

    async fn done(self) {
        cleanup(&self.pool, &[self.owner]).await;
    }
}

fn at(minute: i64) -> DateTime<Utc> {
    "2026-03-01T10:00:00Z".parse::<DateTime<Utc>>().unwrap() + Duration::minutes(minute)
}

fn branch(name: &str, commit: &str) -> BranchState {
    BranchState {
        name: name.into(),
        commit_id: commit.into(),
        commit_title: "Change".into(),
        commit_at: Some(at(1)),
        commit_author: Some("jane".into()),
    }
}

/// Open pull request 7, last changed at `minute`.
fn pull(title: &str, minute: i64) -> PullRequestState {
    PullRequestState {
        number: 7,
        title: title.into(),
        body: String::new(),
        state: PullState::Open,
        draft: false,
        source_branch: "feature/login".into(),
        target_branch: "main".into(),
        author: "jane".into(),
        created_at: at(0),
        updated_at: at(minute),
        merged_at: None,
        head_id: Some("aaa".into()),
        head_repository_id: Some(REPOSITORY),
        merge_commit_id: None,
        reviews: Vec::new(),
        requested: Some(Vec::new()),
    }
}

fn review(reviewer: &str, verdict: Verdict, minute: i64) -> Review {
    Review {
        reviewer: reviewer.into(),
        verdict,
        at: at(minute),
    }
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

fn message(title: &str, action: &str, minute: i64) -> Value {
    json!({"action": action, "pull_request": {
        "number": 7,
        "title": title,
        "state": "open",
        "draft": false,
        "body": null,
        "merged_at": null,
        "head": {"ref": "feature/login", "sha": "aaa", "repo": {"id": REPOSITORY}},
        "base": {"ref": "main"},
        "user": {"login": "jane"},
        "created_at": at(0).to_rfc3339(),
        "updated_at": at(minute).to_rfc3339(),
        "requested_reviewers": [],
    }})
}

fn pushed(mut payload: Value, pushed_at: Option<DateTime<Utc>>) -> Value {
    if let Some(pushed_at) = pushed_at {
        payload["repository"] = json!({"pushed_at": pushed_at.timestamp()});
    }
    payload
}

fn push(name: &str, commit: &str) -> Value {
    json!({
        "ref": format!("refs/heads/{name}"),
        "deleted": false,
        "after": commit,
        "head_commit": {
            "id": commit,
            "message": "Change",
            "timestamp": at(1).to_rfc3339(),
            "author": {"username": "jane"},
        },
    })
}

fn branch_ref(name: &str) -> Value {
    json!({"ref": name, "ref_type": "branch"})
}

fn keys(stored: &Stored) -> Vec<String> {
    let mut keys: Vec<String> = stored
        .keys
        .iter()
        .map(|key| format!("{}-{}", key.project_key, key.number))
        .collect();
    keys.sort();
    keys
}

#[tokio::test]
async fn a_pull_request_of_a_listing_is_stored_with_its_keys() {
    let hub = hub().await;
    let mut listed = pull("KEY-2 Sign in", 3);
    listed.body = "Relates to KEY-3 and NOPE-1".into();
    listed.source_branch = "feature/key-1-login".into();
    listed.draft = true;
    listed.reviews = vec![
        review("kim", Verdict::Approved, 1),
        review("kim", Verdict::Commented, 2),
        review("jane", Verdict::Commented, 2),
    ];
    listed.requested = Some(vec!["lee".into()]);
    let stored = hub.answer(&listed).await;
    assert!(stored.changed);
    assert_eq!(keys(&stored), ["KEY-1", "KEY-2", "KEY-3"]);
    let row = hub.pull().await;
    assert_eq!(
        (row.title.as_str(), row.state.as_str(), row.draft),
        ("KEY-2 Sign in", "open", true)
    );
    assert_eq!(row.head_id.as_deref(), Some("aaa"));
    // The author's own review counts for nothing.
    assert_eq!(verdicts(&row), ["kim approved false", "lee - true"]);
    assert_eq!(
        hub.named().await,
        [
            "7 KEY-1 branch 0",
            "7 KEY-2 title 0",
            "7 KEY-3 description 0"
        ]
    );
    hub.done().await;
}

#[tokio::test]
async fn the_same_answer_twice_changes_nothing() {
    let hub = hub().await;
    let mut listed = pull("KEY-2 Sign in", 3);
    listed.reviews = vec![
        review("kim", Verdict::Commented, 3),
        review("kim", Verdict::Dismissed, 1),
    ];
    listed.requested = Some(vec!["lee".into()]);
    let branches = [branch("key-1-a", "aaa"), branch("main", "bbb")];
    assert!(hub.answer(&listed).await.changed);
    let first = hub.list(&branches).await;
    assert!(first.changed);
    assert_eq!(keys(&first), ["KEY-1"]);
    let (row, rows, named) = (hub.pull().await, hub.branches().await, hub.named().await);

    let again = hub.answer(&listed).await;
    assert!(!again.changed);
    assert_eq!(keys(&again), Vec::<String>::new());
    let again = hub.list(&branches).await;
    assert!(!again.changed);
    assert_eq!(keys(&again), Vec::<String>::new());
    assert_eq!(hub.pull().await, row);
    assert_eq!(hub.branches().await, rows);
    assert_eq!(hub.named().await, named);
    hub.done().await;
}

#[tokio::test]
async fn an_older_answer_adds_only_its_reviews() {
    let hub = hub().await;
    hub.answer(&pull("KEY-2 New", 5)).await;
    let mut older = pull("KEY-1 Old", 4);
    older.requested = Some(vec!["lee".into()]);
    let stored = hub.answer(&older).await;
    assert!(!stored.changed);
    assert_eq!(hub.pull().await.title, "KEY-2 New");

    older.reviews = vec![review("kim", Verdict::Approved, 2)];
    let stored = hub.answer(&older).await;
    assert!(stored.changed);
    assert_eq!(keys(&stored), ["KEY-2"]);
    assert_eq!(hub.pull().await.title, "KEY-2 New");
    assert_eq!(verdicts(&hub.pull().await), ["kim approved false"]);
    assert_eq!(hub.named().await, ["7 KEY-2 title 0"]);
    hub.done().await;
}

#[tokio::test]
async fn a_merge_is_final_for_an_answer() {
    let hub = hub().await;
    let mut merged = pull("Sign in", 2);
    merged.state = PullState::Merged;
    merged.merged_at = Some(at(2));
    merged.merge_commit_id = Some("ccc".into());
    hub.answer(&merged).await;
    let row = hub.pull().await;
    assert_eq!(
        (
            row.state.as_str(),
            row.merged_at,
            row.merge_commit_id.as_deref()
        ),
        ("merged", Some(at(2)), Some("ccc"))
    );
    assert!(!hub.answer(&pull("Sign in", 2)).await.changed);
    assert!(!hub.answer(&pull("Sign in", 9)).await.changed);
    assert_eq!(hub.pull().await, row);
    hub.done().await;
}

#[tokio::test]
async fn an_answer_does_not_reopen_at_the_same_time() {
    let hub = hub().await;
    let mut closed = pull("Sign in", 2);
    closed.state = PullState::Closed;
    // Only a merged one has a merge commit.
    closed.merge_commit_id = Some("trial".into());
    hub.answer(&closed).await;
    assert_eq!(hub.pull().await.merge_commit_id, None);
    assert!(!hub.answer(&pull("Sign in", 2)).await.changed);
    assert_eq!(hub.pull().await.state, "closed");
    assert!(hub.answer(&pull("Sign in", 3)).await.changed);
    assert_eq!(hub.pull().await.state, "open");
    hub.done().await;
}

#[tokio::test]
async fn reviews_are_added_and_the_requested_are_replaced() {
    let hub = hub().await;
    let mut first = pull("Sign in", 1);
    first.reviews = vec![review("kim", Verdict::ChangesRequested, 1)];
    first.requested = Some(vec!["lee".into()]);
    hub.answer(&first).await;

    let mut second = pull("Sign in", 2);
    second.head_id = None;
    second.head_repository_id = None;
    second.reviews = vec![review("sam", Verdict::Approved, 2)];
    second.requested = Some(vec!["kim".into()]);
    hub.answer(&second).await;
    let row = hub.pull().await;
    assert_eq!(
        verdicts(&row),
        ["kim changes_requested true", "sam approved false"]
    );
    // A head that the answer leaves out stays.
    assert_eq!(
        (row.head_id.as_deref(), row.head_repository_id),
        (Some("aaa"), Some(REPOSITORY))
    );
    hub.done().await;
}

#[tokio::test]
async fn an_answer_that_does_not_tell_who_is_requested_keeps_them() {
    let hub = hub().await;
    let mut listed = pull("Sign in", 1);
    listed.requested = Some(vec!["lee".into()]);
    hub.answer(&listed).await;
    listed.requested = None;
    assert!(!hub.answer(&listed).await.changed);
    listed.updated_at = at(2);
    hub.answer(&listed).await;
    assert_eq!(verdicts(&hub.pull().await), ["lee - true"]);
    listed.requested = Some(Vec::new());
    hub.answer(&listed).await;
    assert_eq!(verdicts(&hub.pull().await), Vec::<String>::new());
    hub.done().await;
}

#[tokio::test]
async fn a_key_that_is_new_to_a_stored_pull_request_has_the_date_of_the_change() {
    let hub = hub().await;
    let mut first = pull("KEY-1 KEY-9", 1);
    first.body = "KEY-4".into();
    hub.answer(&first).await;
    // KEY-9 goes, KEY-4 moves to the title, KEY-2 and KEY-3 are new.
    let mut second = pull("KEY-1 KEY-4 KEY-2", 5);
    second.body = "KEY-3".into();
    let stored = hub.answer(&second).await;
    assert_eq!(keys(&stored), ["KEY-1", "KEY-2", "KEY-3", "KEY-4", "KEY-9"]);
    assert_eq!(
        hub.named().await,
        [
            "7 KEY-1 title 0",
            "7 KEY-2 title 5",
            "7 KEY-3 description 5",
            "7 KEY-4 title 0"
        ]
    );
    hub.done().await;
}

#[tokio::test]
async fn a_project_made_later_gets_its_keys_dated_at_creation() {
    let hub = hub().await;
    let mut listed = pull("NEW-2 Sign in", 4);
    listed.source_branch = "new-1-login".into();
    hub.answer(&listed).await;
    hub.list(&[branch("new-3-work", "aaa")]).await;
    assert_eq!(hub.named().await, Vec::<String>::new());

    hub.project("NEW").await;
    let stored = hub.answer(&listed).await;
    assert!(stored.changed);
    assert_eq!(keys(&stored), ["NEW-1", "NEW-2"]);
    let stored = hub.list(&[branch("new-3-work", "aaa")]).await;
    assert!(stored.changed);
    assert_eq!(keys(&stored), ["NEW-3"]);
    assert_eq!(
        hub.named().await,
        [
            "new-3-work NEW-3 branch 1",
            "7 NEW-1 branch 0",
            "7 NEW-2 title 0"
        ]
    );
    hub.done().await;
}

#[tokio::test]
async fn messages_follow_the_same_rules_after_and_before_a_listing() {
    let hub = hub().await;
    hub.deliver("pull_request", message("KEY-1 Message", "opened", 3))
        .await;
    assert!(!hub.answer(&pull("KEY-2 Older answer", 2)).await.changed);
    assert!(hub.answer(&pull("KEY-3 Newer answer", 4)).await.changed);
    hub.deliver("pull_request", message("KEY-4 Late", "edited", 3))
        .await;
    assert_eq!(hub.pull().await.title, "KEY-3 Newer answer");
    assert_eq!(hub.named().await, ["7 KEY-3 title 4"]);
    hub.deliver("pull_request", message("KEY-5 Next", "edited", 6))
        .await;
    assert_eq!(hub.pull().await.title, "KEY-5 Next");
    hub.done().await;
}

#[tokio::test]
async fn bad_values_do_not_fail_a_page() {
    let hub = hub().await;
    let long = "x".repeat(256);
    let mut listed = pull("KEY-1 Nul\0 title", 1);
    listed.author = "a\0".repeat(300);
    listed.reviews = vec![review("ki\0m", Verdict::Approved, 1)];
    listed.requested = Some(vec!["le\0e".into()]);
    listed.head_id = Some("f".repeat(65));
    assert!(hub.answer(&listed).await.changed);
    let row = hub.pull().await;
    assert_eq!(row.title, "KEY-1 Nul title");
    assert_eq!(row.author, "a".repeat(255));
    assert_eq!(row.head_id, None);
    assert_eq!(verdicts(&row), ["kim approved false", "lee - true"]);

    for source in [true, false] {
        let mut skipped = pull("KEY-2", 1);
        skipped.number = 8;
        if source {
            skipped.source_branch = long.clone();
        } else {
            skipped.target_branch = long.clone();
        }
        let stored = hub.answer(&skipped).await;
        assert!(!stored.changed && stored.keys.is_empty());
    }
    assert_eq!(hub.pull_count().await, 1);

    let mut odd = branch("main", "aaa");
    odd.commit_title = "Ti\0tle".into();
    odd.commit_author = Some("é".repeat(300));
    let stored = hub.list(&[branch(&long, "bbb"), odd]).await;
    assert!(stored.changed);
    assert_eq!(hub.states().await, ["main aaa"]);
    assert_eq!(
        hub.branches().await[0].commit_title.as_deref(),
        Some("Title")
    );
    hub.done().await;
}

#[tokio::test]
async fn a_branch_of_a_listing_is_dated_at_its_last_commit() {
    let hub = hub().await;
    let stored = hub.list(&[branch("feature/key-1", "aaa")]).await;
    assert!(stored.changed);
    assert_eq!(keys(&stored), ["KEY-1"]);
    let row = hub.branches().await.remove(0);
    assert_eq!((row.first_seen_at, row.deleted_at), (at(1), None));
    assert_eq!(hub.named().await, ["feature/key-1 KEY-1 branch 1"]);

    // A new commit keeps the first date.
    let mut next = branch("feature/key-1", "bbb");
    next.commit_at = Some(at(5));
    let stored = hub.list(&[next]).await;
    assert!(stored.changed);
    assert_eq!(keys(&stored), ["KEY-1"]);
    assert_eq!(hub.states().await, ["feature/key-1 bbb"]);
    assert_eq!(hub.branches().await[0].first_seen_at, at(1));
    hub.done().await;
}

#[tokio::test]
async fn a_branch_without_a_commit_date_is_dated_when_it_was_asked_for() {
    let hub = hub().await;
    let mut undated = branch("key-1", "aaa");
    undated.commit_at = None;
    let mut snapshot = hub.snapshot(None).await;
    snapshot.asked_at = at(3);
    let stored = hub.store(&snapshot, std::slice::from_ref(&undated)).await;
    assert!(stored.changed);
    assert_eq!(hub.states().await, ["key-1 aaa"]);
    assert_eq!(hub.branches().await[0].first_seen_at, at(3));
    assert_eq!(hub.named().await, ["key-1 KEY-1 branch 3"]);

    // It is there the next time too, and keeps its first date.
    let stored = hub.list(&[undated]).await;
    assert!(!stored.changed);
    assert_eq!(hub.states().await, ["key-1 aaa"]);
    assert_eq!(hub.branches().await[0].first_seen_at, at(3));
    hub.done().await;
}

#[tokio::test]
async fn a_review_by_the_author_of_a_listed_pull_request_is_left_out() {
    let hub = hub().await;
    let mut listed = pull("Bump", 1);
    listed.author = "dependabot[bot]".into();
    listed.reviews = vec![
        review("dependabot[bot]", Verdict::Commented, 1),
        review("kim", Verdict::Approved, 1),
    ];
    hub.answer(&listed).await;
    assert_eq!(verdicts(&hub.pull().await), ["kim approved false"]);
    hub.done().await;
}

#[tokio::test]
async fn an_incomplete_list_deletes_nothing() {
    let hub = hub().await;
    let snapshot = hub.snapshot(Some(at(1))).await;
    hub.store(&snapshot, &[branch("key-1", "aaa"), branch("main", "bbb")])
        .await;
    for name in ["key-1", "main"] {
        hub.receive("delete", pushed(branch_ref(name), Some(at(3))))
            .await;
    }

    let snapshot = hub.snapshot(Some(at(4))).await;
    let stored = hub
        .store_part(&snapshot, &[branch("main", "bbb"), branch("key-2", "ccc")])
        .await;
    assert!(stored.changed);
    assert_eq!(keys(&stored), ["KEY-2"]);
    assert_eq!(hub.states().await, ["key-1 aaa", "key-2 ccc", "main bbb"]);
    // The list says nothing about a branch that it lacks: an older message still counts for it,
    // and not for one that it holds.
    hub.work().await;
    assert_eq!(
        hub.states().await,
        ["key-1 deleted", "key-2 ccc", "main bbb"]
    );
    hub.done().await;
}

/// Title, date and author of the last commit of the only branch.
async fn commit(hub: &Hub) -> (Option<String>, Option<DateTime<Utc>>, Option<String>) {
    sqlx::query_as(
        "SELECT commit_title, commit_at, commit_author FROM github_branches
         WHERE repository_id = $1",
    )
    .bind(hub.repository)
    .fetch_one(&hub.pool)
    .await
    .unwrap()
}

#[tokio::test]
async fn a_listing_keeps_what_is_stored_of_the_same_commit() {
    let hub = hub().await;
    hub.deliver("push", push("main", "aaa")).await;
    let stored = commit(&hub).await;
    // GitHub may cut the title of a listed commit.
    let mut listed = branch("main", "aaa");
    listed.commit_title = "Cha...".into();
    listed.commit_at = Some(at(2));
    listed.commit_author = Some("Jane Doe".into());
    assert!(!hub.list(std::slice::from_ref(&listed)).await.changed);
    assert_eq!(commit(&hub).await, stored);

    listed.commit_id = "bbb".into();
    assert!(hub.list(&[listed]).await.changed);
    assert_eq!(
        commit(&hub).await,
        (Some("Cha...".into()), Some(at(2)), Some("Jane Doe".into()))
    );
    hub.done().await;
}

#[tokio::test]
async fn a_listing_fills_in_a_commit_that_a_push_only_named() {
    let hub = hub().await;
    let mut named = push("main", "aaa");
    named["head_commit"] = Value::Null;
    hub.deliver("push", named).await;
    assert_eq!(commit(&hub).await, (None, None, None));
    assert!(hub.list(&[branch("main", "aaa")]).await.changed);
    assert_eq!(
        commit(&hub).await,
        (Some("Change".into()), Some(at(1)), Some("jane".into()))
    );
    hub.done().await;
}

#[tokio::test]
async fn an_answer_does_not_undo_an_edit_of_the_same_second() {
    let hub = hub().await;
    hub.answer(&pull("KEY-1 First", 3)).await;
    // Asked before the edit, stored after it.
    let snapshot = hub.snapshot(None).await;
    hub.deliver("pull_request", message("KEY-2 Second", "edited", 3))
        .await;
    let stored = hub.put(&snapshot, &pull("KEY-1 First", 3)).await;
    assert!(!stored.changed);
    assert_eq!(hub.pull().await.title, "KEY-2 Second");
    assert_eq!(hub.named().await, ["7 KEY-2 title 0"]);
    // Asked after it, the answer counts.
    assert!(hub.answer(&pull("KEY-3 Third", 3)).await.changed);
    assert_eq!(hub.pull().await.title, "KEY-3 Third");
    hub.done().await;
}

#[tokio::test]
async fn an_answer_does_not_undo_an_edit_of_a_description_of_the_same_second() {
    let hub = hub().await;
    let mut listed = pull("Sign in", 3);
    listed.body = "KEY-1".into();
    hub.answer(&listed).await;
    let snapshot = hub.snapshot(None).await;
    let mut edit = message("Sign in", "edited", 3);
    edit["pull_request"]["body"] = json!("KEY-2");
    hub.deliver("pull_request", edit).await;
    assert!(!hub.put(&snapshot, &listed).await.changed);
    assert_eq!(hub.named().await, ["7 KEY-2 description 0"]);
    hub.done().await;
}

#[tokio::test]
async fn a_branch_that_a_listing_brings_back_is_not_older_than_its_deletion() {
    let hub = hub().await;
    for (name, commit_at, first) in [("key-1", at(1), at(10)), ("key-2", at(20), at(20))] {
        hub.deliver("delete", branch_ref(name)).await;
        sqlx::query(
            "UPDATE github_branches SET deleted_at = $3 WHERE repository_id = $1 AND name = $2",
        )
        .bind(hub.repository)
        .bind(name)
        .bind(at(10))
        .execute(&hub.pool)
        .await
        .unwrap();
        let mut listed = branch(name, "aaa");
        listed.commit_at = Some(commit_at);
        let snapshot = hub.snapshot(None).await;
        hub.store_part(&snapshot, &[listed]).await;
        let branch = hub
            .branches()
            .await
            .into_iter()
            .find(|branch| branch.name == name)
            .unwrap();
        assert_eq!((branch.first_seen_at, branch.deleted_at), (first, None));
    }
    assert_eq!(
        hub.named().await,
        ["key-1 KEY-1 branch 10", "key-2 KEY-2 branch 20"]
    );
    hub.done().await;
}

#[tokio::test]
async fn a_commit_date_in_the_future_dates_a_branch_when_it_was_asked_for() {
    let hub = hub().await;
    let mut listed = branch("key-1", "aaa");
    listed.commit_at = Some(at(100));
    let mut snapshot = hub.snapshot(None).await;
    snapshot.asked_at = at(3);
    hub.store(&snapshot, &[listed]).await;
    assert_eq!(hub.branches().await[0].first_seen_at, at(3));
    assert_eq!(hub.named().await, ["key-1 KEY-1 branch 3"]);
    assert_eq!(commit(&hub).await.1, Some(at(100)));
    hub.done().await;
}

#[tokio::test]
async fn an_incomplete_list_of_a_repository_with_very_many_branches() {
    let hub = hub().await;
    // More than the values that one statement can bind.
    sqlx::query(
        "INSERT INTO github_branches
             (repository_id, name, commit_id, commit_title, commit_at, commit_author)
         SELECT $1, 'work-' || number, 'aaa', 'Change', $2, 'jane'
         FROM generate_series(1, 66000) AS number",
    )
    .bind(hub.repository)
    .bind(at(1))
    .execute(&hub.pool)
    .await
    .unwrap();
    let snapshot = hub.snapshot(Some(at(2))).await;
    assert!(!hub.store_part(&snapshot, &[]).await.changed);
    let listed: Vec<BranchState> = (1..=66000)
        .map(|number| branch(&format!("work-{number}"), "aaa"))
        .collect();
    assert!(!hub.store_part(&snapshot, &listed).await.changed);
    let marked: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM github_branches WHERE repository_id = $1 AND pushed_at = $2",
    )
    .bind(hub.repository)
    .bind(at(2))
    .fetch_one(&hub.pool)
    .await
    .unwrap();
    assert_eq!(marked, 66000);
    hub.done().await;
}

#[tokio::test]
async fn a_renamed_branch() {
    let hub = hub().await;
    hub.list(&[branch("key-1-old", "aaa"), branch("main", "bbb")])
        .await;
    let stored = hub
        .list(&[branch("key-2-new", "aaa"), branch("main", "bbb")])
        .await;
    assert!(stored.changed);
    assert_eq!(keys(&stored), ["KEY-1", "KEY-2"]);
    assert_eq!(
        hub.states().await,
        ["key-1-old deleted", "key-2-new aaa", "main bbb"]
    );
    hub.done().await;
}

#[tokio::test]
async fn a_branch_deleted_on_the_website() {
    let hub = hub().await;
    hub.deliver("push", pushed(push("key-1", "aaa"), Some(at(1))))
        .await;
    // Nothing was pushed, so the push time of the listing is that of the push.
    let snapshot = hub.snapshot(Some(at(1))).await;
    let stored = hub.store(&snapshot, &[]).await;
    assert!(stored.changed);
    assert_eq!(keys(&stored), ["KEY-1"]);
    assert_eq!(hub.states().await, ["key-1 deleted"]);
    let snapshot = hub.snapshot(Some(at(1))).await;
    assert!(!hub.store(&snapshot, &[]).await.changed);

    // Made again on the website: the push time is still the same.
    let snapshot = hub.snapshot(Some(at(1))).await;
    let stored = hub.store(&snapshot, &[branch("key-1", "aaa")]).await;
    assert!(stored.changed);
    assert_eq!(keys(&stored), ["KEY-1"]);
    assert_eq!(hub.states().await, ["key-1 aaa"]);
    hub.done().await;
}

#[tokio::test]
async fn the_sequence_counts_waiting_messages_and_applied_ones() {
    let hub = hub().await;
    assert_eq!(hub.snapshot(None).await.sequence, 0);
    hub.receive("create", branch_ref("main")).await;
    let waiting = hub.snapshot(None).await.sequence;
    assert!(waiting > 0);
    hub.work().await;
    hub.receive("ping", json!({})).await;
    let second = hub.snapshot(None).await.sequence;
    assert!(second > waiting);
    hub.work().await;
    // Handled messages are deleted after a while.
    sqlx::query("DELETE FROM github_deliveries WHERE connection_id = $1")
        .bind(hub.connection)
        .execute(&hub.pool)
        .await
        .unwrap();
    assert_eq!(hub.snapshot(None).await.sequence, waiting);
    hub.done().await;
}

/// When a message is received and handled, seen from a listing that is asked for and stored.
#[derive(Debug, Clone, Copy)]
enum Order {
    ReceivedAppliedAskedStored,
    ReceivedAskedAppliedStored,
    ReceivedAskedStoredApplied,
    AskedReceivedAppliedStored,
    AskedReceivedStoredApplied,
    AskedStoredReceivedApplied,
}

const ORDERS: [Order; 6] = [
    Order::ReceivedAppliedAskedStored,
    Order::ReceivedAskedAppliedStored,
    Order::ReceivedAskedStoredApplied,
    Order::AskedReceivedAppliedStored,
    Order::AskedReceivedStoredApplied,
    Order::AskedStoredReceivedApplied,
];

/// Runs a message and a listing against each other in one order, after a listing that knew
/// branch `old` at `aaa`. Returns the states of the branches.
async fn race(
    order: Order,
    event: &str,
    payload: Value,
    listed: &[BranchState],
    pushed_at: Option<DateTime<Utc>>,
) -> Vec<String> {
    use Order::*;
    let hub = hub().await;
    let snapshot = hub.snapshot(pushed_at).await;
    hub.store(&snapshot, &[branch("old", "aaa")]).await;
    if matches!(
        order,
        ReceivedAppliedAskedStored | ReceivedAskedAppliedStored | ReceivedAskedStoredApplied
    ) {
        hub.receive(event, payload.clone()).await;
    }
    if let ReceivedAppliedAskedStored = order {
        hub.work().await;
    }
    let snapshot = hub.snapshot(pushed_at).await;
    match order {
        ReceivedAskedAppliedStored => hub.work().await,
        AskedReceivedAppliedStored => hub.deliver(event, payload.clone()).await,
        AskedReceivedStoredApplied => hub.receive(event, payload.clone()).await,
        _ => {}
    }
    hub.store(&snapshot, listed).await;
    match order {
        ReceivedAskedStoredApplied | AskedReceivedStoredApplied => hub.work().await,
        AskedStoredReceivedApplied => hub.deliver(event, payload).await,
        _ => {}
    }
    let states = hub.states().await;
    hub.done().await;
    states
}

fn asked_first(order: Order) -> bool {
    matches!(
        order,
        Order::AskedReceivedAppliedStored
            | Order::AskedReceivedStoredApplied
            | Order::AskedStoredReceivedApplied
    )
}

/// Checks every order, with and without a push time that the message and the listing share. A
/// message received before the listing was asked for gives way to it, a later one counts.
async fn during_a_listing(
    event: &str,
    payload: Value,
    listed_before: &[BranchState],
    listed_after: &[BranchState],
    listing_wins: &[&str],
    message_wins: &[&str],
) {
    for order in ORDERS {
        for pushed_at in [None, Some(at(1))] {
            let (listed, expected) = if asked_first(order) {
                (listed_after, message_wins)
            } else {
                (listed_before, listing_wins)
            };
            let states = race(
                order,
                event,
                pushed(payload.clone(), pushed_at),
                listed,
                pushed_at,
            )
            .await;
            assert_eq!(states, expected, "{order:?} {pushed_at:?}");
        }
    }
}

#[tokio::test]
async fn a_message_during_the_listing_wins_for_create() {
    during_a_listing(
        "create",
        branch_ref("new"),
        &[branch("new", "ccc"), branch("old", "aaa")],
        &[branch("old", "aaa")],
        &["new ccc", "old aaa"],
        &["new -", "old aaa"],
    )
    .await;
}

#[tokio::test]
async fn a_message_during_the_listing_wins_for_push() {
    during_a_listing(
        "push",
        push("old", "bbb"),
        &[branch("old", "ccc")],
        &[branch("old", "aaa")],
        &["old ccc"],
        &["old bbb"],
    )
    .await;
}

#[tokio::test]
async fn a_message_during_the_listing_wins_over_a_list_without_the_branch() {
    for order in ORDERS {
        for pushed_at in [None, Some(at(1))] {
            // As after a delete message, a branch that the listing deleted comes back only by a
            // newer push time, where there is one. The next listing that holds it brings it back.
            let too_late = matches!(
                order,
                Order::AskedReceivedStoredApplied | Order::AskedStoredReceivedApplied
            ) && pushed_at.is_some();
            let expected = if asked_first(order) && !too_late {
                ["old bbb"]
            } else {
                ["old deleted"]
            };
            let payload = pushed(push("old", "bbb"), pushed_at);
            let states = race(order, "push", payload, &[], pushed_at).await;
            assert_eq!(states, expected, "{order:?} {pushed_at:?}");
        }
    }
}

#[tokio::test]
async fn a_message_during_the_listing_wins_for_delete() {
    during_a_listing(
        "delete",
        branch_ref("old"),
        &[branch("old", "ccc")],
        &[branch("old", "aaa")],
        &["old ccc"],
        &["old deleted"],
    )
    .await;
}

#[tokio::test]
async fn the_push_time_counts_before_the_order_of_arrival() {
    for order in ORDERS {
        // A push that the listing does not know yet.
        let listed = [branch("old", "aaa")];
        let hub_states = race(
            order,
            "push",
            pushed(push("old", "bbb"), Some(at(9))),
            &listed,
            Some(at(5)),
        )
        .await;
        assert_eq!(hub_states, ["old bbb"], "newer {order:?}");
        // A push that was delivered late.
        let listed = [branch("old", "ccc")];
        let hub_states = race(
            order,
            "push",
            pushed(push("old", "bbb"), Some(at(3))),
            &listed,
            Some(at(5)),
        )
        .await;
        assert_eq!(hub_states, ["old ccc"], "late {order:?}");
    }
}

#[tokio::test]
async fn an_unchanged_branch_of_a_listing_still_refuses_older_messages() {
    let hub = hub().await;
    let snapshot = hub.snapshot(Some(at(1))).await;
    hub.store(&snapshot, &[branch("main", "aaa")]).await;
    // Deleted and made again after other pushes, and listed before the deletion is handled.
    hub.receive("delete", pushed(branch_ref("main"), Some(at(3))))
        .await;
    let snapshot = hub.snapshot(Some(at(4))).await;
    let stored = hub.store(&snapshot, &[branch("main", "aaa")]).await;
    assert!(!stored.changed);
    hub.work().await;
    assert_eq!(hub.states().await, ["main aaa"]);
    hub.done().await;
}

#[tokio::test]
async fn a_push_time_of_a_listing_far_ahead_is_ignored() {
    let hub = hub().await;
    let snapshot = hub.snapshot(Some(Utc::now() + Duration::days(30))).await;
    hub.store(&snapshot, &[branch("main", "aaa")]).await;
    assert_eq!(hub.states().await, ["main aaa"]);
    hub.deliver("push", pushed(push("main", "bbb"), Some(at(1))))
        .await;
    assert_eq!(hub.states().await, ["main bbb"]);
    hub.done().await;
}

#[tokio::test]
async fn two_thousand_branches_are_stored_quickly() {
    let hub = hub().await;
    let mut branches: Vec<BranchState> = (0..2000)
        .map(|number| branch(&format!("feature/key-{}", number + 1), "aaa"))
        .collect();
    let started = std::time::Instant::now();
    assert_eq!(hub.list(&branches).await.keys.len(), 2000);
    let first = started.elapsed();
    assert_eq!(hub.branches().await.len(), 2000);

    let started = std::time::Instant::now();
    let snapshot = hub.snapshot(Some(at(9))).await;
    assert!(!hub.store(&snapshot, &branches).await.changed);
    let unchanged = started.elapsed();

    branches[7].commit_id = "bbb".into();
    let started = std::time::Instant::now();
    assert_eq!(keys(&hub.list(&branches).await), ["KEY-8"]);
    let one = started.elapsed();
    for elapsed in [first, unchanged, one] {
        // One statement for each batch, not for each branch, stays far below this.
        assert!(elapsed.as_secs() < 15, "{elapsed:?}");
    }
    hub.done().await;
}
