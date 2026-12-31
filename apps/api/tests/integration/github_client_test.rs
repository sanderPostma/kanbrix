//! The client for GitHub's API, against the fake GitHub.

use std::time::Duration;

use chrono::{DateTime, TimeDelta, Utc};
use kanbrix_api::domain::github::client::{
    http_client, Answer as Told, Client, Failure, Limits, Part, PullRequestStatus, Review,
    ReviewState, RunAnswer, RunFilter,
};
use serde_json::{json, Value};

use crate::support::github::{Answer, FakeGitHub, Query, Repository, TOKEN};

fn client(github: &FakeGitHub) -> Client {
    Client::new(http_client().unwrap(), &github.url, TOKEN.into())
}

fn time(text: &str) -> DateTime<Utc> {
    text.parse().unwrap()
}

async fn fake_with(repository: Repository) -> (FakeGitHub, Client) {
    let github = FakeGitHub::start().await;
    github.add(repository);
    let client = client(&github);
    (github, client)
}

fn web() -> Repository {
    Repository::new(1, "example/web")
}

fn pull_request(number: i64) -> Value {
    json!({
        "number": number,
        "title": format!("KEY-{number} change"),
        "body": "Closes KEY-2",
        "state": "OPEN",
        "isDraft": false,
        "headRefName": "feature/KEY-1",
        "baseRefName": "main",
        "headRefOid": "aaa111",
        "headRepository": {"databaseId": 1},
        "mergeCommit": null,
        "author": {"__typename": "User", "login": "jane-doe"},
        "createdAt": "2026-11-01T10:00:00Z",
        "updatedAt": "2026-11-02T10:00:00Z",
        "mergedAt": null,
        "latestReviews": {"nodes": []},
        "latestOpinionatedReviews": {"nodes": []},
        "reviewRequests": {"nodes": []},
    })
}

fn branch(name: &str, author: Value) -> Value {
    json!({
        "name": name,
        "target": {
            "oid": "bbb222",
            "message": "KEY-1 start\n\nWhy it starts.",
            "committedDate": "2026-11-01T10:00:00+02:00",
            "author": author,
        },
    })
}

/// Every call of the client, for what must hold for each.
async fn every_call(client: &Client, github: &FakeGitHub, answer: fn() -> Answer) -> Vec<Failure> {
    let mut failures = Vec::new();
    github.answer_next(answer());
    failures.push(client.account().await.unwrap_err());
    github.answer_next(answer());
    failures.push(client.repositories().await.unwrap_err());
    github.answer_next(answer());
    failures.push(client.overview("R_1").await.unwrap_err());
    github.answer_next(answer());
    failures.push(client.pull_requests("R_1", None, 50).await.unwrap_err());
    github.answer_next(answer());
    failures.push(client.branches("R_1", None).await.unwrap_err());
    failures
}

#[tokio::test]
async fn lists_all_pages() {
    let github = FakeGitHub::start().await;
    for id in 1..=230 {
        github.add(Repository::new(id, &format!("example/repository-{id}")));
    }
    let listed = client(&github).repositories().await.unwrap();

    assert_eq!(listed.len(), 230);
    let last = &listed[229];
    assert_eq!(
        (last.id, last.node_id.as_str(), last.full_name.as_str()),
        (230, "R_230", "example/repository-230")
    );
    assert!(last.private);
    assert_eq!(last.default_branch, "main");
    assert_eq!(last.url, "https://github.com/example/repository-230");

    let asked = github.asked();
    let queries: Vec<&str> = asked.iter().map(|asked| asked.query.as_str()).collect();
    assert_eq!(
        queries,
        [
            "per_page=100&page=1",
            "per_page=100&page=2",
            "per_page=100&page=3"
        ]
    );
    for asked in &asked {
        assert_eq!(asked.method.as_str(), "GET");
        assert_eq!(asked.headers["user-agent"], "Kanbrix");
        assert_eq!(asked.headers["accept"], "application/vnd.github+json");
        assert_eq!(asked.headers["x-github-api-version"], "2022-11-28");
    }
}

#[tokio::test]
async fn a_refused_token() {
    let github = FakeGitHub::start().await;
    let client = Client::new(
        http_client().unwrap(),
        &github.url,
        "github_pat_revoked".into(),
    );
    assert_eq!(client.account().await.unwrap_err(), Failure::Refused);
    assert_eq!(client.repositories().await.unwrap_err(), Failure::Refused);
    assert_eq!(client.overview("R_1").await.unwrap_err(), Failure::Refused);

    // A 403 without a sign of a limit.
    let failures = every_call(&client, &github, || {
        Answer::status(403).body(r#"{"message":"Resource not accessible"}"#)
    })
    .await;
    assert_eq!(failures, vec![Failure::Refused; 5]);

    // A token that cannot be sent at all.
    let client = Client::new(http_client().unwrap(), &github.url, "github_pat_\n".into());
    assert_eq!(client.account().await.unwrap_err(), Failure::Refused);
}

/// The time the client says to wait until, as seconds from now.
fn wait(failure: Failure) -> i64 {
    let Failure::Limited { until } = failure else {
        panic!("not limited: {failure:?}");
    };
    (until - Utc::now() + TimeDelta::milliseconds(500)).num_seconds()
}

#[tokio::test]
async fn waits_as_long_as_github_says() {
    let (github, client) = fake_with(web()).await;
    let reset = || (Utc::now() + TimeDelta::seconds(900)).timestamp();

    for status in [429, 403] {
        github.answer_next(Answer::status(status).header("retry-after", 120));
        let seconds = wait(client.account().await.unwrap_err());
        assert!((118..=120).contains(&seconds), "{seconds}");
    }

    github.answer_next(
        Answer::status(403)
            .header("x-ratelimit-remaining", 0)
            .header("x-ratelimit-reset", reset()),
    );
    let seconds = wait(client.repositories().await.unwrap_err());
    assert!((897..=900).contains(&seconds), "{seconds}");

    github.answer_next(
        Answer::graphql_error("RATE_LIMITED", &[], Value::Null)
            .header("x-ratelimit-remaining", 0)
            .header("x-ratelimit-reset", reset()),
    );
    let seconds = wait(client.branches("R_1", None).await.unwrap_err());
    assert!((897..=900).contains(&seconds), "{seconds}");

    // A reset says nothing while requests are left, as for a secondary limit.
    let answers = [
        Answer::status(429),
        Answer::status(403)
            .body(r#"{"message":"You have exceeded a secondary rate limit."}"#)
            .header("x-ratelimit-remaining", 4000)
            .header("x-ratelimit-reset", reset()),
        Answer::graphql_error("RATE_LIMITED", &[], Value::Null),
    ];
    for answer in answers {
        github.answer_next(answer);
        let seconds = wait(client.overview("R_1").await.unwrap_err());
        assert!((58..=60).contains(&seconds), "{seconds}");
    }
}

#[tokio::test]
async fn a_missing_permission_names_the_part() {
    let (github, client) = fake_with(web()).await;

    github.answer_next(Answer::graphql_error(
        "FORBIDDEN",
        &["node", "pullRequests"],
        Value::Null,
    ));
    assert_eq!(
        client.pull_requests("R_1", None, 50).await.unwrap_err(),
        Failure::Denied(Part::PullRequests)
    );

    github.answer_next(Answer::graphql_error(
        "FORBIDDEN",
        &["node", "refs"],
        json!({"node": {"refs": null}}),
    ));
    assert_eq!(
        client.branches("R_1", None).await.unwrap_err(),
        Failure::Denied(Part::Contents)
    );
}

#[tokio::test]
async fn a_missing_scope_names_the_part() {
    let (github, client) = fake_with(web()).await;
    let missing = |path: &[&str]| Answer::graphql_error("INSUFFICIENT_SCOPES", path, Value::Null);

    // GitHub names no path for a scope, so the query says which part it is about.
    for path in [&["node", "pullRequests"][..], &[]] {
        github.answer_next(missing(path));
        assert_eq!(
            client.pull_requests("R_1", None, 50).await.unwrap_err(),
            Failure::Denied(Part::PullRequests),
            "{path:?}"
        );
    }
    for path in [&["node", "refs"][..], &[]] {
        github.answer_next(missing(path));
        assert_eq!(
            client.branches("R_1", None).await.unwrap_err(),
            Failure::Denied(Part::Contents),
            "{path:?}"
        );
    }
    github.answer_next(missing(&[]));
    assert_eq!(
        client.overview("R_1").await.unwrap_err(),
        Failure::Denied(Part::Contents)
    );
}

#[tokio::test]
async fn a_missing_scope_for_an_optional_field_is_passed_over() {
    let (github, client) = fake_with(web()).await;
    github.answer_next(Answer::graphql_error(
        "INSUFFICIENT_SCOPES",
        &["node", "refs"],
        json!({"node": {
            "nameWithOwner": "example/web",
            "url": "https://github.com/example/web",
            "isPrivate": false,
            "pushedAt": null,
            "defaultBranchRef": null,
            "refs": null,
        }}),
    ));
    assert_eq!(client.overview("R_1").await.unwrap().branches, None);
}

#[tokio::test]
async fn the_overview_needs_no_permission_for_contents() {
    let (github, client) = fake_with(web()).await;
    github.answer_next(Answer::graphql_error(
        "FORBIDDEN",
        &["node", "refs"],
        json!({"node": {
            "nameWithOwner": "example/web",
            "url": "https://github.com/example/web",
            "isPrivate": false,
            "pushedAt": null,
            "defaultBranchRef": null,
            "refs": null,
        }}),
    ));
    let overview = client.overview("R_1").await.unwrap();
    assert_eq!(overview.full_name, "example/web");
    assert_eq!(
        (
            overview.branches,
            overview.default_branch,
            overview.pushed_at
        ),
        (None, None, None)
    );
}

#[tokio::test]
async fn a_reviewer_the_token_may_not_see_is_left_out() {
    let mut repository = web();
    let mut node = pull_request(1);
    node["reviewRequests"] = json!({"nodes": [{"requestedReviewer": null}]});
    repository.pull_requests.push(node.clone());
    let (github, client) = fake_with(repository).await;
    github.answer_next(Answer::graphql_error(
        "FORBIDDEN",
        &[
            "node",
            "pullRequests",
            "nodes",
            "0",
            "reviewRequests",
            "nodes",
            "0",
            "requestedReviewer",
        ],
        json!({"node": {"pullRequests": {
            "pageInfo": {"hasNextPage": false, "endCursor": "1"},
            "nodes": [node],
        }}}),
    ));
    let page = client.pull_requests("R_1", None, 50).await.unwrap();
    assert_eq!(page.items.len(), 1);
    assert_eq!(page.items[0].requested, Some(Vec::new()));
}

#[tokio::test]
async fn a_repository_that_is_gone() {
    let (github, client) = fake_with(web()).await;
    assert_eq!(client.overview("R_2").await.unwrap_err(), Failure::Gone);
    assert_eq!(
        client.branches("R_2", None).await.unwrap_err(),
        Failure::Gone
    );

    // Without an error, and an id of something that is no repository.
    for node in [Value::Null, json!({})] {
        github.answer_next(Answer::json(json!({"data": {"node": node}})));
        assert_eq!(
            client.pull_requests("R_1", None, 50).await.unwrap_err(),
            Failure::Gone
        );
    }
}

#[tokio::test]
async fn a_redirect_is_not_followed() {
    let (github, client) = fake_with(web()).await;
    let elsewhere = format!("{}/user", github.url);
    github.answer_next(Answer::status(307).header("location", elsewhere));
    assert_eq!(client.account().await.unwrap_err(), Failure::Invalid);
    github.answer_next(Answer::status(302).header("location", "/user"));
    assert_eq!(client.overview("R_1").await.unwrap_err(), Failure::Invalid);
    assert_eq!(github.asked().len(), 2);
}

#[tokio::test]
async fn an_answer_over_20_mb_is_refused() {
    let (github, client) = fake_with(web()).await;
    const LIMIT: usize = 20 * 1024 * 1024;

    // An answer that is read as it is, to show where the limit lies.
    let account = r#"{"login":"jane-doe"}"#;
    github.answer_next(
        Answer::status(200).body(format!("{account}{}", " ".repeat(LIMIT - account.len()))),
    );
    assert_eq!(client.account().await.unwrap().login, "jane-doe");

    github.answer_next(Answer::status(200).body(format!(
        "{account}{}",
        " ".repeat(LIMIT - account.len() + 1)
    )));
    assert_eq!(client.account().await.unwrap_err(), Failure::Invalid);

    // Without a content length, and much longer: it is not read to its end.
    github.answer_next(Answer::status(200).stream(usize::MAX / 2));
    assert_eq!(client.account().await.unwrap_err(), Failure::Invalid);
}

#[tokio::test]
async fn no_error_holds_the_token_or_the_answer() {
    let (github, client) = fake_with(web()).await;
    assert!(!format!("{client:?}").contains("github_pat"), "{client:?}");

    let mut failures = Vec::new();
    for answer in [
        (|| Answer::status(401).body(format!("{TOKEN} secret title"))) as fn() -> Answer,
        || Answer::status(403).body(format!("{TOKEN} secret title")),
        || Answer::status(200).body(format!("{TOKEN} secret title")),
        || Answer::json(json!({"errors": [{"message": format!("{TOKEN} secret title")}]})),
        || Answer::json(json!({"login": 1, "data": {"node": {"secret title": TOKEN}}})),
        || Answer::status(500).body(format!("{TOKEN} secret title")),
    ] {
        failures.extend(every_call(&client, &github, answer).await);
    }
    for failure in failures {
        let shown = format!("{failure} {failure:?}");
        assert!(!shown.contains("github_pat"), "{shown}");
        assert!(!shown.contains("secret"), "{shown}");
    }
}

#[tokio::test]
async fn reads_the_expiry_when_github_tells_it() {
    let (github, client) = fake_with(web()).await;
    let account = client.account().await.unwrap();
    assert_eq!(account.login, "jane-doe");
    assert_eq!(account.token_expires_at, None);

    for (told, expected) in [
        ("2026-12-30 12:00:00 UTC", Some("2026-12-30T12:00:00Z")),
        ("2026-12-30 12:00:00 +0200", Some("2026-12-30T10:00:00Z")),
        ("2026-12-30 12:00:00 -04:00", Some("2026-12-30T16:00:00Z")),
        ("2026-12-30", None),
        ("never", None),
    ] {
        github.answer_next(
            Answer::json(json!({"login": "jane-doe"}))
                .header("github-authentication-token-expiration", told),
        );
        let account = client.account().await.unwrap();
        assert_eq!(account.token_expires_at, expected.map(time), "{told}");
    }
}

#[tokio::test]
async fn keeps_the_limits_of_the_last_answer() {
    let (github, client) = fake_with(web()).await;
    assert_eq!(client.limits(), Limits::default());
    github.answer_next(
        Answer::json(json!({"login": "jane-doe"}))
            .header("x-ratelimit-limit", 5000)
            .header("x-ratelimit-remaining", 4999)
            .header("x-ratelimit-reset", 1_798_632_000),
    );
    client.account().await.unwrap();
    assert_eq!(
        client.limits(),
        Limits {
            remaining: Some(4999),
            limit: Some(5000),
            resets_at: DateTime::from_timestamp(1_798_632_000, 0),
        }
    );
    github.set_limits(60, 59, 1_798_635_600);
    client.account().await.unwrap();
    assert_eq!(
        client.limits(),
        Limits {
            remaining: Some(59),
            limit: Some(60),
            resets_at: DateTime::from_timestamp(1_798_635_600, 0),
        }
    );
}

#[tokio::test]
async fn reads_pull_requests_page_by_page() {
    let mut repository = web();
    let mut first = pull_request(2);
    first["state"] = json!("MERGED");
    first["isDraft"] = json!(true);
    first["mergeCommit"] = json!({"oid": "ccc333"});
    first["mergedAt"] = json!("2026-11-03T10:00:00Z");
    let review = |login: &str, state: &str, at: Value| json!({"author": {"login": login}, "state": state, "submittedAt": at});
    let approved = review("john", "APPROVED", json!("2026-11-02T08:00:00Z"));
    let commented = review("john", "COMMENTED", json!("2026-11-02T09:00:00Z"));
    first["latestReviews"] = json!({"nodes": [
        commented,
        review("kim", "PENDING", Value::Null),
        {"author": null, "state": "APPROVED", "submittedAt": "2026-11-02T08:00:00Z"},
    ]});
    first["latestOpinionatedReviews"] = json!({"nodes": [approved, commented]});
    first["reviewRequests"] = json!({"nodes": [
        {"requestedReviewer": {"__typename": "User", "login": "lee"}},
        {"requestedReviewer": {"__typename": "Team"}},
        {"requestedReviewer": null},
    ]});
    repository.pull_requests = vec![first, pull_request(1)];
    let (github, client) = fake_with(repository).await;

    let page = client.pull_requests("R_1", None, 1).await.unwrap();
    let pull = &page.items[0];
    assert_eq!(
        (pull.number, pull.title.as_str(), pull.body.as_str()),
        (2, "KEY-2 change", "Closes KEY-2")
    );
    assert_eq!(pull.status, PullRequestStatus::Merged);
    assert!(pull.draft);
    assert_eq!(
        (pull.head_branch.as_str(), pull.base_branch.as_str()),
        ("feature/KEY-1", "main")
    );
    assert_eq!(pull.head_commit, "aaa111");
    assert_eq!(pull.head_repository, Some(1));
    assert_eq!(pull.merge_commit.as_deref(), Some("ccc333"));
    assert_eq!(pull.author.as_deref(), Some("jane-doe"));
    assert_eq!(pull.created_at, time("2026-11-01T10:00:00Z"));
    assert_eq!(pull.updated_at, time("2026-11-02T10:00:00Z"));
    assert_eq!(pull.merged_at, Some(time("2026-11-03T10:00:00Z")));
    // Both lists together, each review once, the older first.
    assert_eq!(
        pull.reviews,
        [
            Review {
                author: "john".into(),
                state: ReviewState::Approved,
                submitted_at: time("2026-11-02T08:00:00Z"),
            },
            Review {
                author: "john".into(),
                state: ReviewState::Commented,
                submitted_at: time("2026-11-02T09:00:00Z"),
            },
        ]
    );
    assert_eq!(pull.requested.as_deref(), Some(&["lee".to_owned()][..]));

    let next = client
        .pull_requests("R_1", page.next.as_deref(), 1)
        .await
        .unwrap();
    assert_eq!(next.items[0].number, 1);
    assert_eq!(next.items[0].status, PullRequestStatus::Open);
    assert_eq!(next.next, None);

    let asked = github.asked();
    assert_eq!(asked[0].method.as_str(), "POST");
    assert_eq!(asked[0].path, "/graphql");
    assert_eq!(asked[0].headers["user-agent"], "Kanbrix");
    let query = asked[0].body["query"].as_str().unwrap();
    assert!(query.contains("orderBy: {field: UPDATED_AT, direction: DESC}"));
}

#[tokio::test]
async fn a_deleted_author_and_fork() {
    let mut repository = web();
    let mut node = pull_request(1);
    node["author"] = Value::Null;
    node["headRepository"] = Value::Null;
    repository.pull_requests.push(node);
    let (_github, client) = fake_with(repository).await;

    let page = client.pull_requests("R_1", None, 50).await.unwrap();
    assert_eq!(page.items[0].author, None);
    assert_eq!(page.items[0].head_repository, None);
}

#[tokio::test]
async fn reads_the_overview_and_the_branches() {
    let mut repository = web();
    repository.branches = (0..101)
        .map(|number| branch(&format!("feature/{number:03}"), Value::Null))
        .collect();
    repository.branches[0] = branch(
        "a-main",
        json!({"name": "Jane Doe", "user": {"login": "jane-doe"}}),
    );
    repository.branches[1] = branch("b-by-name", json!({"name": "Jane Doe", "user": null}));
    // Deleted while the list was read.
    repository.branches[2] = json!({"name": "c-deleted", "target": null});
    let (_github, client) = fake_with(repository).await;

    let overview = client.overview("R_1").await.unwrap();
    assert_eq!(overview.full_name, "example/web");
    assert_eq!(overview.url, "https://github.com/example/web");
    assert!(overview.private);
    assert_eq!(overview.default_branch.as_deref(), Some("main"));
    assert_eq!(overview.pushed_at, Some(time("2026-12-01T10:00:00Z")));
    assert_eq!(overview.branches, Some(101));

    let page = client.branches("R_1", None).await.unwrap();
    assert_eq!(page.items.len(), 99);
    let main = &page.items[0];
    assert_eq!(
        (
            main.name.as_str(),
            main.commit.as_str(),
            main.headline.as_str()
        ),
        ("a-main", "bbb222", "KEY-1 start")
    );
    assert_eq!(main.committed_at, Some(time("2026-11-01T08:00:00Z")));
    assert_eq!(main.author.as_deref(), Some("jane-doe"));
    assert_eq!(page.items[1].author.as_deref(), Some("Jane Doe"));
    assert_eq!(page.items[2].author, None);

    let rest = client.branches("R_1", page.next.as_deref()).await.unwrap();
    assert_eq!(rest.items.len(), 1);
    assert_eq!(rest.next, None);
}

#[tokio::test]
async fn a_public_address_from_another_host_is_dropped() {
    let mut repository = web();
    repository.url = "https://github.com.example.test/example/web".into();
    let (_github, client) = fake_with(repository).await;

    assert_eq!(client.repositories().await.unwrap()[0].url, "");
    assert_eq!(client.overview("R_1").await.unwrap().url, "");
}

#[tokio::test]
async fn a_github_that_does_not_answer_is_unavailable() {
    let (github, client) = fake_with(web()).await;
    for status in [500, 502, 504] {
        github.answer_next(Answer::status(status));
        assert_eq!(client.account().await.unwrap_err(), Failure::Unavailable);
    }

    let http = reqwest::Client::builder()
        .timeout(Duration::from_millis(100))
        .build()
        .unwrap();
    let impatient = Client::new(http, &github.url, TOKEN.into());
    github.answer_next(Answer::status(200).delay(Duration::from_secs(5)));
    assert_eq!(impatient.account().await.unwrap_err(), Failure::Unavailable);

    // Nothing listens on port 1.
    let nobody = Client::new(http_client().unwrap(), "http://127.0.0.1:1", TOKEN.into());
    assert_eq!(nobody.account().await.unwrap_err(), Failure::Unavailable);
}

#[tokio::test]
async fn an_answer_in_another_shape_is_invalid() {
    let (github, client) = fake_with(web()).await;
    let failures = every_call(&client, &github, || Answer::status(200).body("<html>")).await;
    assert_eq!(failures, vec![Failure::Invalid; 5]);
    let failures = every_call(&client, &github, || Answer::status(404)).await;
    assert_eq!(failures, vec![Failure::Invalid; 5]);

    // An error that the client does not know, though data came with it.
    github.answer_next(Answer::graphql_error(
        "SOMETHING",
        &["node", "pullRequests"],
        json!({"node": {"pullRequests": {
            "pageInfo": {"hasNextPage": false, "endCursor": null},
            "nodes": [],
        }}}),
    ));
    assert_eq!(
        client.pull_requests("R_1", None, 50).await.unwrap_err(),
        Failure::Invalid
    );

    // More to come, but no cursor to ask for it.
    github.answer_next(Answer::json(json!({"data": {"node": {"refs": {
        "totalCount": 1,
        "pageInfo": {"hasNextPage": true, "endCursor": null},
        "nodes": [],
    }}}})));
    assert_eq!(
        client.branches("R_1", None).await.unwrap_err(),
        Failure::Invalid
    );
}

/// An error of GraphQL without a type, as a time-out gives.
fn untyped_error(message: &str) -> Answer {
    Answer::json(json!({"data": null, "errors": [{"message": message}]}))
}

fn empty_list() -> Value {
    json!({"totalCount": 0, "pageInfo": {"hasNextPage": false, "endCursor": null}, "nodes": []})
}

#[tokio::test]
async fn a_limit_inside_a_200_answer_is_a_wait() {
    let (github, client) = fake_with(web()).await;
    let reset = (Utc::now() + TimeDelta::seconds(900)).timestamp();
    let denied = || Answer::graphql_error("FORBIDDEN", &["node", "pullRequests"], Value::Null);
    for (answer, expected) in [
        (Answer::graphql_error("RATE_LIMIT", &[], Value::Null), 60),
        (denied().header("retry-after", 120), 120),
        (
            denied()
                .header("x-ratelimit-remaining", 0)
                .header("x-ratelimit-reset", reset),
            900,
        ),
        (untyped_error("API rate limit exceeded for this token."), 60),
        (
            Answer::graphql_error("SOMETHING", &["node"], Value::Null).header("retry-after", 30),
            30,
        ),
    ] {
        github.answer_next(answer);
        let seconds = wait(client.pull_requests("R_1", None, 50).await.unwrap_err());
        assert!(
            (expected - 3..=expected).contains(&seconds),
            "{seconds} instead of {expected}"
        );
    }
}

#[tokio::test]
async fn an_error_inside_an_item_does_not_block_the_page() {
    let (github, client) = fake_with(web()).await;
    let data = json!({"node": {"pullRequests": {
        "pageInfo": {"hasNextPage": false, "endCursor": null},
        "nodes": [pull_request(1)],
    }}});
    for field in [
        "mergeCommit",
        "author",
        "latestReviews",
        "latestOpinionatedReviews",
        "reviewRequests",
        "requestedReviewer",
        "headRepository",
    ] {
        for kind in ["FORBIDDEN", "NOT_FOUND"] {
            let path = ["node", "pullRequests", "nodes", "0", field, "below"];
            github.answer_next(Answer::graphql_error(kind, &path, data.clone()));
            let page = client.pull_requests("R_1", None, 50).await;
            assert_eq!(page.expect(field).items.len(), 1, "{kind} {field}");
        }
    }

    let data = json!({"node": {"refs": {
        "totalCount": 1,
        "pageInfo": {"hasNextPage": false, "endCursor": null},
        "nodes": [branch("main", Value::Null)],
    }}});
    for field in ["author", "user"] {
        for kind in ["FORBIDDEN", "NOT_FOUND"] {
            let path = ["node", "refs", "nodes", "0", "target", field];
            github.answer_next(Answer::graphql_error(kind, &path, data.clone()));
            let page = client.branches("R_1", None).await;
            assert_eq!(page.expect(field).items.len(), 1, "{kind} {field}");
        }
    }
}

#[tokio::test]
async fn an_error_on_a_whole_item_is_a_missing_permission() {
    let (github, client) = fake_with(web()).await;
    github.answer_next(Answer::graphql_error(
        "FORBIDDEN",
        &["node", "pullRequests", "nodes", "0"],
        Value::Null,
    ));
    assert_eq!(
        client.pull_requests("R_1", None, 50).await.unwrap_err(),
        Failure::Denied(Part::PullRequests)
    );
    github.answer_next(Answer::graphql_error(
        "FORBIDDEN",
        &["node", "refs", "nodes", "0"],
        Value::Null,
    ));
    assert_eq!(
        client.branches("R_1", None).await.unwrap_err(),
        Failure::Denied(Part::Contents)
    );
}

#[tokio::test]
async fn an_unreadable_pull_request_is_left_out() {
    let mut repository = web();
    let mut broken = pull_request(2);
    broken["title"] = Value::Null;
    let mut unknown = pull_request(3);
    unknown["state"] = json!("DRAFTED");
    repository.pull_requests = vec![pull_request(1), broken, unknown];
    let (_github, client) = fake_with(repository).await;

    let page = client.pull_requests("R_1", None, 50).await.unwrap();
    let numbers: Vec<i64> = page.items.iter().map(|pull| pull.number).collect();
    assert_eq!(numbers, [1]);
}

#[tokio::test]
async fn a_branch_is_kept_whatever_its_date_and_headline() {
    let mut repository = web();
    repository.branches = vec![
        json!({"name": "a", "target": {
            "oid": "bbb222", "message": null, "committedDate": "+12026-01-01T00:00:00Z broken",
        }}),
        json!({"name": "b", "target": {"oid": "ccc333"}}),
    ];
    let (_github, client) = fake_with(repository).await;

    let page = client.branches("R_1", None).await.unwrap();
    let branches: Vec<_> = page
        .items
        .iter()
        .map(|branch| {
            (
                branch.name.as_str(),
                branch.headline.as_str(),
                branch.committed_at,
            )
        })
        .collect();
    assert_eq!(branches, [("a", "", None), ("b", "", None)]);
}

#[tokio::test]
async fn a_branch_that_cannot_be_read_fails_the_page() {
    let (github, client) = fake_with(web()).await;
    for node in [
        Value::Null,
        json!({"name": "a"}),
        json!({"name": "a", "target": {}}),
        json!({"target": null}),
    ] {
        github.answer_next(Answer::json(json!({"data": {"node": {"refs": {
            "totalCount": 1,
            "pageInfo": {"hasNextPage": false, "endCursor": null},
            "nodes": [node.clone()],
        }}}})));
        let page = client.branches("R_1", None).await;
        assert_eq!(
            page.map(|page| page.items.len()),
            Err(Failure::Invalid),
            "{node}"
        );
    }
}

#[tokio::test]
async fn bots_are_named_as_in_messages() {
    let mut repository = web();
    let mut node = pull_request(1);
    node["author"] = json!({"__typename": "Bot", "login": "dependabot"});
    node["latestReviews"] = json!({"nodes": [{
        "author": {"__typename": "Bot", "login": "checker[bot]"},
        "state": "COMMENTED",
        "submittedAt": "2026-11-02T09:00:00Z",
    }]});
    node["reviewRequests"] = json!({"nodes": [
        {"requestedReviewer": {"__typename": "Bot", "login": "reviewer"}},
        {"requestedReviewer": {"__typename": "User", "login": "lee"}},
    ]});
    repository.pull_requests.push(node);
    repository.branches.push(branch(
        "main",
        json!({"name": "A bot", "user": {"login": "dependabot"}}),
    ));
    let (github, client) = fake_with(repository).await;

    let page = client.pull_requests("R_1", None, 50).await.unwrap();
    let pull = &page.items[0];
    assert_eq!(pull.author.as_deref(), Some("dependabot[bot]"));
    assert_eq!(pull.reviews[0].author, "checker[bot]");
    assert_eq!(pull.requested.as_ref().unwrap(), &["reviewer[bot]", "lee"]);

    // The author of a commit is a user of GitHub.
    let branches = client.branches("R_1", None).await.unwrap();
    assert_eq!(branches.items[0].author.as_deref(), Some("dependabot"));

    let asked = github.asked();
    let query = asked[0].body["query"].as_str().unwrap();
    assert_eq!(query.matches("author { __typename login }").count(), 3);
    assert!(query.contains("... on Bot { login }"), "{query}");
}

#[tokio::test]
async fn an_error_without_a_type_or_too_heavy_is_unavailable() {
    let (github, client) = fake_with(web()).await;
    for answer in [
        untyped_error("Something went wrong while executing your query."),
        Answer::graphql_error("RESOURCE_LIMITS_EXCEEDED", &[], Value::Null),
        Answer::graphql_error("MAX_NODE_LIMIT_EXCEEDED", &[], Value::Null),
    ] {
        github.answer_next(answer);
        assert_eq!(
            client.pull_requests("R_1", None, 50).await.unwrap_err(),
            Failure::Unavailable
        );
    }
}

#[tokio::test]
async fn an_empty_list_may_be_null() {
    let (github, client) = fake_with(web()).await;
    let mut list = empty_list();
    list["nodes"] = Value::Null;
    github.answer_next(Answer::json(json!({"data": {"node": {"refs": list}}})));
    assert!(client.branches("R_1", None).await.unwrap().items.is_empty());

    let mut node = pull_request(1);
    node["latestReviews"] = json!({"nodes": null});
    let mut list = empty_list();
    list["nodes"] = json!([node]);
    github.answer_next(Answer::json(
        json!({"data": {"node": {"pullRequests": list}}}),
    ));
    let page = client.pull_requests("R_1", None, 50).await.unwrap();
    assert_eq!(page.items.len(), 1);
}

#[tokio::test]
async fn a_repository_on_two_pages_counts_once() {
    let (github, client) = fake_with(web()).await;
    let listed = |id: i64| {
        json!({
            "id": id,
            "node_id": format!("R_{id}"),
            "full_name": format!("example/{id}"),
            "private": false,
            "default_branch": "main",
            "html_url": format!("https://github.com/example/{id}"),
        })
    };
    let next = "<https://api.github.com/user/repos?page=2>; rel=\"next\"";
    github.answer_next(Answer::json(json!([listed(1), listed(2)])).header("link", next));
    github.answer_next(Answer::json(json!([listed(2), listed(3)])));
    let repositories = client.repositories().await.unwrap();
    let ids: Vec<i64> = repositories.iter().map(|listed| listed.id).collect();
    assert_eq!(ids, [1, 2, 3]);
}

#[tokio::test]
async fn every_branch_page_tells_the_total() {
    let mut repository = web();
    repository.branches = (0..150)
        .map(|number| branch(&format!("feature/{number:03}"), Value::Null))
        .collect();
    repository.pull_requests.push(pull_request(1));
    let (github, client) = fake_with(repository).await;

    let first = client.branches("R_1", None).await.unwrap();
    assert_eq!((first.total, first.items.len()), (Some(150), 100));

    // A deleted branch shifts the next page, which skips one: the total tells.
    github.change(1, |repository| {
        repository.branches.remove(0);
    });
    let rest = client.branches("R_1", first.next.as_deref()).await.unwrap();
    assert_eq!((rest.total, rest.items.len()), (Some(149), 49));
    assert_eq!(rest.items[0].name, "feature/101");

    let pulls = client.pull_requests("R_1", None, 50).await.unwrap();
    assert_eq!(pulls.total, None);
}

// What later tests rely on the fake for.

#[tokio::test]
async fn the_fake_pages_pull_requests_by_their_change() {
    let mut repository = web();
    repository.pull_requests = [1, 2, 3]
        .map(|number| {
            let mut node = pull_request(number);
            node["updatedAt"] = json!(format!("2026-11-0{number}T10:00:00Z"));
            node
        })
        .to_vec();
    let (github, client) = fake_with(repository).await;

    let first = client.pull_requests("R_1", None, 2).await.unwrap();
    let numbers: Vec<i64> = first.items.iter().map(|pull| pull.number).collect();
    assert_eq!(numbers, [3, 2]);

    // A change of one that was given already moves no other to the next page or past it.
    github.change(1, |repository| {
        repository.pull_requests[1]["updatedAt"] = json!("2026-11-09T10:00:00Z");
    });
    let rest = client
        .pull_requests("R_1", first.next.as_deref(), 2)
        .await
        .unwrap();
    let numbers: Vec<i64> = rest.items.iter().map(|pull| pull.number).collect();
    assert_eq!((numbers, rest.next), (vec![1], None));
}

#[tokio::test]
async fn the_fake_changes_removes_and_ties_answers() {
    let (github, client) = fake_with(web()).await;
    github.add(Repository::new(2, "example/api"));

    // Without a branch there is no default branch.
    let overview = client.overview("R_1").await.unwrap();
    assert_eq!(overview.default_branch, None);
    assert_eq!(client.limits().remaining, Some(4999));

    github.change(1, |repository| {
        repository.full_name = "example/site".into();
        repository.private = false;
        repository.default_branch = "trunk".into();
        repository.pushed_at = None;
        repository.branches.push(branch("trunk", Value::Null));
    });
    let overview = client.overview("R_1").await.unwrap();
    assert_eq!(
        (
            overview.full_name.as_str(),
            overview.private,
            overview.pushed_at
        ),
        ("example/site", false, None)
    );
    assert_eq!(overview.default_branch.as_deref(), Some("trunk"));

    github.answer_next(Answer::status(500).for_node("R_2"));
    github.answer_next(Answer::status(502).for_query(Query::Branches));
    github.answer_next(Answer::status(401).for_path("/user"));
    assert!(client.overview("R_1").await.is_ok());
    assert!(client.pull_requests("R_1", None, 50).await.is_ok());
    assert_eq!(client.account().await.unwrap_err(), Failure::Refused);
    assert_eq!(
        client.overview("R_2").await.unwrap_err(),
        Failure::Unavailable
    );
    assert_eq!(
        client.branches("R_1", None).await.unwrap_err(),
        Failure::Unavailable
    );

    github.remove(2);
    assert_eq!(client.overview("R_2").await.unwrap_err(), Failure::Gone);
}

#[tokio::test]
async fn branches_that_are_not_listed_are_no_empty_page() {
    let (github, client) = fake_with(web()).await;
    let mut list = empty_list();
    list["nodes"] = Value::Null;
    list["totalCount"] = json!(3);
    github.answer_next(Answer::json(json!({"data": {"node": {"refs": list}}})));
    let page = client.branches("R_1", None).await;
    assert_eq!(page.map(|page| page.items.len()), Err(Failure::Invalid));
}

#[tokio::test]
async fn reviewers_that_github_does_not_tell_are_unknown() {
    let mut repository = web();
    let mut untold = pull_request(1);
    untold["reviewRequests"] = Value::Null;
    repository.pull_requests = vec![untold, pull_request(2)];
    let (_github, client) = fake_with(repository).await;

    let page = client.pull_requests("R_1", None, 50).await.unwrap();
    let requested: Vec<_> = page
        .items
        .iter()
        .map(|pull| (pull.number, pull.requested.clone()))
        .collect();
    assert_eq!(requested, [(2, Some(Vec::new())), (1, None)]);
}

#[tokio::test]
async fn a_page_counts_what_it_left_out() {
    let (github, client) = fake_with(web()).await;
    let mut broken = pull_request(2);
    broken["title"] = Value::Null;
    let mut list = empty_list();
    list["nodes"] = json!([pull_request(1), broken, null]);
    github.answer_next(Answer::json(
        json!({"data": {"node": {"pullRequests": list}}}),
    ));
    let page = client.pull_requests("R_1", None, 50).await.unwrap();
    assert_eq!((page.items.len(), page.skipped), (1, 2));

    assert_eq!(client.branches("R_1", None).await.unwrap().skipped, 0);
}

#[tokio::test]
async fn a_headline_is_the_whole_first_line_of_the_message() {
    let line = format!("{} KEY-7", "a long description of the change".repeat(3));
    let mut repository = web();
    repository.branches = ["\n\nBody KEY-8", "\r\nBody", ""]
        .iter()
        .enumerate()
        .map(|(number, rest)| {
            let mut node = branch(&number.to_string(), Value::Null);
            node["target"]["message"] = json!(format!("{line}{rest}"));
            node
        })
        .collect();
    let (github, client) = fake_with(repository).await;

    let page = client.branches("R_1", None).await.unwrap();
    let headlines: Vec<&str> = page
        .items
        .iter()
        .map(|branch| branch.headline.as_str())
        .collect();
    assert_eq!(headlines, [&line, &line, &line]);
    let asked = github.asked();
    let query = asked[0].body["query"].as_str().unwrap();
    assert!(!query.contains("messageHeadline"), "{query}");
}

#[tokio::test]
async fn the_longer_of_the_two_waits_counts() {
    let (github, client) = fake_with(web()).await;
    let reset = |seconds| (Utc::now() + TimeDelta::seconds(seconds)).timestamp();
    for (retry_after, window, waited) in [(60, 900, 900), (900, 60, 900)] {
        github.answer_next(
            Answer::status(403)
                .header("retry-after", retry_after)
                .header("x-ratelimit-remaining", 0)
                .header("x-ratelimit-reset", reset(window)),
        );
        let seconds = wait(client.account().await.unwrap_err());
        assert!((waited - 3..=waited).contains(&seconds), "{seconds}");
    }
}

#[tokio::test]
async fn a_page_that_leads_to_itself_is_invalid() {
    let (github, client) = fake_with(web()).await;
    let page = |field: &str| {
        let list = json!({
            "totalCount": 1, "pageInfo": {"hasNextPage": true, "endCursor": "same"},
            "nodes": [],
        });
        Answer::json(json!({"data": {"node": {field: list}}}))
    };
    github.answer_next(page("pullRequests"));
    let failure = client.pull_requests("R_1", Some("same"), 50).await;
    assert_eq!(failure.unwrap_err(), Failure::Invalid);
    github.answer_next(page("refs"));
    let failure = client.branches("R_1", Some("same")).await;
    assert_eq!(failure.unwrap_err(), Failure::Invalid);
    github.answer_next(page("pullRequests"));
    assert!(client.pull_requests("R_1", Some("other"), 50).await.is_ok());
}

fn run_of(status: &str, conclusion: Value) -> Value {
    json!({
        "id": 11, "workflow_id": 5, "name": "CI", "display_title": "Change", "run_number": 3,
        "run_attempt": 2, "event": "push", "head_branch": "main",
        "head_repository": {"id": 1}, "head_sha": "aaa111", "status": status,
        "conclusion": conclusion, "created_at": "2026-11-01T10:00:00Z",
        "repository": {"id": 1},
        "run_started_at": "2026-11-01T10:01:00Z", "updated_at": "2026-11-01T10:02:00Z",
    })
}

async fn runs(client: &Client, etag: Option<&str>) -> Result<Told<Vec<RunAnswer>>, Failure> {
    client
        .runs("example/web", 50, &RunFilter::default(), etag)
        .await
}

#[tokio::test]
async fn reads_runs_and_knows_when_nothing_changed() {
    let mut repository = web();
    repository.runs = vec![run_of("completed", json!("success"))];
    let (github, client) = fake_with(repository).await;

    let Told::Changed {
        value,
        skipped,
        etag,
        more,
    } = runs(&client, None).await.unwrap()
    else {
        panic!("changed");
    };

    let expected = RunAnswer {
        id: 11,
        workflow_id: 5,
        workflow: "CI".into(),
        title: Some("Change".into()),
        number: 3,
        attempt: 2,
        event: "push".into(),
        branch: Some("main".into()),
        head_repository: Some(1),
        repository: Some(1),
        commit: "aaa111".into(),
        state: "success",
        created_at: time("2026-11-01T10:00:00Z"),
        started_at: Some(time("2026-11-01T10:01:00Z")),
        updated_at: time("2026-11-01T10:02:00Z"),
    };
    assert_eq!((value, skipped, more), (vec![expected.clone()], 0, false));
    let again = runs(&client, etag.as_deref()).await.unwrap();
    assert!(matches!(again, Told::Unchanged));
    assert_eq!(client.run("example/web", 11).await.unwrap(), expected);
    let filter = RunFilter {
        page: 2,
        from: Some(time("2026-10-01T00:00:00Z")),
        until: Some(time("2026-11-01T00:00:00Z")),
    };
    client.runs("example/web", 50, &filter, None).await.unwrap();
    let asked = github.asked();
    assert_eq!(
        asked[3].query,
        "per_page=50&page=2&exclude_pull_requests=true\
         &created=2026-10-01T00%3A00%3A00Z..2026-11-01T00%3A00%3A00Z"
    );
    assert!(asked.iter().all(|asked| asked.method.as_str() == "GET"));
}

#[tokio::test]
async fn gives_each_run_one_of_eight_states() {
    let cases = [
        ("queued", json!(null), "queued"),
        ("requested", json!(null), "queued"),
        ("waiting", json!(null), "queued"),
        ("pending", json!(null), "queued"),
        ("in_progress", json!(null), "running"),
        ("completed", json!("success"), "success"),
        ("completed", json!("failure"), "failure"),
        ("completed", json!("timed_out"), "failure"),
        ("completed", json!("startup_failure"), "failure"),
        ("completed", json!("cancelled"), "cancelled"),
        ("completed", json!("skipped"), "skipped"),
        ("completed", json!("neutral"), "neutral"),
        ("completed", json!("stale"), "neutral"),
        ("completed", json!("action_required"), "action_required"),
        ("completed", json!("something_new"), "neutral"),
        ("completed", json!(null), "neutral"),
        ("something_new", json!(null), "neutral"),
    ];
    let mut repository = web();
    repository.runs = vec![run_of("queued", json!(null))];
    let (github, client) = fake_with(repository).await;
    for (status, conclusion, state) in cases {
        github.change(1, |web| web.runs = vec![run_of(status, conclusion.clone())]);
        let read = client.run("example/web", 11).await.unwrap();
        assert_eq!(read.state, state, "{status} {conclusion}");
    }
}

#[tokio::test]
async fn a_missing_permission_for_actions_is_not_a_refused_token() {
    let (github, client) = fake_with(web()).await;
    // Whether a hidden list is one that the token may not see is for the caller to say.
    for (status, expected) in [(403, Failure::Denied(Part::Actions)), (404, Failure::Gone)] {
        github.answer_next(Answer::status(status));
        let failure = runs(&client, None).await.unwrap_err();
        assert_eq!(failure, expected, "{status}");
    }
    github.answer_next(Answer::status(403).header("retry-after", 30));
    let limited = runs(&client, None).await.unwrap_err();
    assert!(matches!(limited, Failure::Limited { .. }), "{limited:?}");
    github.answer_next(Answer::status(404));
    assert_eq!(
        client.run("example/web", 9).await.unwrap_err(),
        Failure::Gone
    );
    github.answer_next(Answer::status(401));
    assert_eq!(runs(&client, None).await.unwrap_err(), Failure::Refused);
    // A 304 to a question without an ETag answers nothing.
    github.answer_next(Answer::status(304));
    assert_eq!(runs(&client, None).await.unwrap_err(), Failure::Invalid);
}

#[tokio::test]
async fn a_name_that_is_not_of_a_repository_is_not_asked_for() {
    let (github, client) = fake_with(web()).await;
    for name in [
        "example",
        "example/web/more",
        "example/..",
        "../web",
        "a/b?c",
    ] {
        let failure = client
            .runs(name, 50, &RunFilter::default(), None)
            .await
            .unwrap_err();
        assert_eq!(failure, Failure::Invalid, "{name}");
    }
    assert!(github.asked().is_empty());
}

#[tokio::test]
async fn the_link_of_a_page_of_runs_says_whether_there_is_another() {
    let (github, client) = fake_with(web()).await;
    let body = json!({"workflow_runs": [run_of("queued", json!(null))]});
    let next = "<https://api.github.com/next>; rel=\"next\"";
    github.answer_next(Answer::json(body).header("link", next));

    let answer = runs(&client, None).await.unwrap();

    assert!(matches!(answer, Told::Changed { more: true, .. }));
}

#[tokio::test]
async fn the_kind_of_a_limit_follows_from_what_was_asked() {
    let (github, client) = fake_with(web()).await;
    client.overview("R_1").await.unwrap();
    assert!(!client.limits_are_of_rest());
    // An answer that does not name the kind, as behind some proxies.
    github.answer_next(Answer::json(json!([])));
    client.repository_page(1).await.unwrap();
    assert!(client.limits_are_of_rest());
    github.answer_next(Answer::json(json!({"data": {"node": null}})));
    client.overview("R_1").await.unwrap_err();
    assert!(!client.limits_are_of_rest());
}

#[tokio::test]
async fn a_redirect_of_the_runs_says_that_the_repository_moved() {
    let (github, client) = fake_with(web()).await;
    for status in [301, 307] {
        let moved = Answer::status(status).header("location", "https://example.test/");
        github.answer_next(moved.clone());
        let list = runs(&client, None).await.unwrap_err();
        github.answer_next(moved);
        let one = client.run("example/web", 1).await.unwrap_err();
        for failure in [list, one] {
            assert_eq!(failure.to_string(), "GitHub has moved the repository");
        }
    }
}
