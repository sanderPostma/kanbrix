use super::support::*;
use axum::{
    body::{to_bytes, Body},
    http::{header, HeaderMap, Method, Request, StatusCode},
    Router,
};
use hmac::{Hmac, Mac};
use kanbrix_api::common::secrets::SecretsKey;
use serde_json::{json, Value};
use sha2::Sha256;
use sqlx::{PgPool, Postgres, Transaction};
use tower::ServiceExt;
use uuid::Uuid;

/// A connection as its admin knows it after connecting.
pub(crate) struct Hook {
    pub(crate) id: Uuid,
    pub(crate) secret: String,
}

async fn connect(app: &Router, fx: &Fixture) -> Hook {
    let created = json_request(
        app,
        &fx.token,
        Method::POST,
        &format!("/api/v1/workspaces/{}/integrations/github", fx.workspace_id),
        json!({"name": "Example"}),
        StatusCode::OK,
    )
    .await;
    Hook {
        id: created["connection"]["id"]
            .as_str()
            .unwrap()
            .parse()
            .unwrap(),
        secret: created["secret"].as_str().unwrap().into(),
    }
}

async fn setup() -> (PgPool, Router, Fixture, Hook) {
    let pool = test_pool().await;
    let owner = fixture(&pool, "Owner").await;
    let app = test_router(pool.clone());
    let hook = connect(&app, &owner).await;
    (pool, app, owner, hook)
}

fn sign(secret: &str, body: &[u8]) -> String {
    let mut mac = Hmac::<Sha256>::new_from_slice(secret.as_bytes()).unwrap();
    mac.update(body);
    format!("sha256={}", hex::encode(mac.finalize().into_bytes()))
}

fn address(connection: Uuid) -> String {
    format!("/api/v1/integrations/github/{connection}/events")
}

/// A message as GitHub sends it. A test changes the parts it is about.
pub(crate) struct Message {
    connection: Uuid,
    body: Vec<u8>,
    headers: Vec<(&'static str, String)>,
    with_length: bool,
}

impl Message {
    fn signed(hook: &Hook, event: &str, body: impl Into<Vec<u8>>) -> Self {
        let body = body.into();
        Self {
            connection: hook.id,
            headers: vec![
                ("content-type", "application/json".into()),
                ("x-github-event", event.into()),
                ("x-github-delivery", Uuid::new_v4().to_string()),
                ("x-hub-signature-256", sign(&hook.secret, &body)),
            ],
            body,
            with_length: true,
        }
    }

    pub(crate) fn json(hook: &Hook, event: &str, payload: Value) -> Self {
        Self::signed(hook, event, payload.to_string())
    }

    fn without(mut self, name: &str) -> Self {
        self.headers.retain(|(header, _)| *header != name);
        self
    }

    fn with(mut self, name: &'static str, value: impl Into<String>) -> Self {
        self = self.without(name);
        self.headers.push((name, value.into()));
        self
    }

    async fn send(self, app: &Router) -> (StatusCode, HeaderMap, String) {
        let mut request = Request::builder()
            .method(Method::POST)
            .uri(address(self.connection));
        for (name, value) in self.headers {
            request = request.header(name, value);
        }
        if self.with_length {
            request = request.header(header::CONTENT_LENGTH, self.body.len());
        }
        send(app, request.body(Body::from(self.body)).unwrap()).await
    }

    async fn expect(self, app: &Router, expected: StatusCode) -> String {
        let (status, _, body) = self.send(app).await;
        assert_eq!(status, expected, "{body}");
        body
    }

    pub(crate) async fn accepted(self, app: &Router) {
        assert_eq!(self.expect(app, StatusCode::ACCEPTED).await, "{}");
    }
}

async fn send(app: &Router, request: Request<Body>) -> (StatusCode, HeaderMap, String) {
    let response = app.clone().oneshot(request).await.unwrap();
    let status = response.status();
    let headers = response.headers().clone();
    let body = to_bytes(response.into_body(), 64 * 1024).await.unwrap();
    (status, headers, String::from_utf8_lossy(&body).into_owned())
}

fn repository(github_id: i64, full_name: &str) -> Value {
    json!({
        "id": github_id,
        "full_name": full_name,
        "private": true,
        "default_branch": "main",
        "html_url": format!("https://github.com/{full_name}"),
        "url": format!("https://api.github.com/repos/{full_name}"),
        "description": "payload-marker",
    })
}

fn push(github_id: i64, git_ref: &str) -> Value {
    json!({"ref": git_ref, "repository": repository(github_id, "example/web")})
}

#[derive(Debug, PartialEq, sqlx::FromRow)]
struct Stored {
    connection_id: Uuid,
    github_id: i64,
    full_name: String,
    private: bool,
    default_branch: String,
    url: String,
    enabled: bool,
}

async fn repositories(pool: &PgPool, fx: &Fixture) -> Vec<Stored> {
    sqlx::query_as(
        "SELECT connection_id, github_id, full_name, private, default_branch, url, enabled
         FROM github_repositories WHERE workspace_id = $1 ORDER BY github_id",
    )
    .bind(fx.workspace_id)
    .fetch_all(pool)
    .await
    .unwrap()
}

fn unticked(hook: &Hook, github_id: i64, full_name: &str) -> Stored {
    Stored {
        connection_id: hook.id,
        github_id,
        full_name: full_name.into(),
        private: true,
        default_branch: "main".into(),
        url: format!("https://github.com/{full_name}"),
        enabled: false,
    }
}

async fn tick(pool: &PgPool, fx: &Fixture, github_id: i64) {
    let ticked = sqlx::query(
        "UPDATE github_repositories SET enabled = TRUE WHERE workspace_id = $1 AND github_id = $2",
    )
    .bind(fx.workspace_id)
    .bind(github_id)
    .execute(pool)
    .await
    .unwrap();
    assert_eq!(ticked.rows_affected(), 1);
}

/// A connection whose repository 2, `example/web`, is ticked.
async fn with_ticked_repository() -> (PgPool, Router, Fixture, Hook) {
    let (pool, app, owner, hook) = setup().await;
    Message::json(&hook, "push", push(2, "refs/heads/main"))
        .accepted(&app)
        .await;
    tick(&pool, &owner, 2).await;
    (pool, app, owner, hook)
}

async fn events(pool: &PgPool, hook: &Hook) -> Vec<String> {
    sqlx::query_scalar(
        "SELECT event FROM github_deliveries WHERE connection_id = $1 ORDER BY sequence",
    )
    .bind(hook.id)
    .fetch_all(pool)
    .await
    .unwrap()
}

async fn received(pool: &PgPool, hook: &Hook) -> bool {
    sqlx::query_scalar("SELECT last_event_at IS NOT NULL FROM github_connections WHERE id = $1")
        .bind(hook.id)
        .fetch_one(pool)
        .await
        .unwrap()
}

#[tokio::test]
async fn a_ping_registers_its_repository_and_is_not_stored() {
    let (pool, app, owner, hook) = setup().await;
    assert!(!received(&pool, &hook).await);
    let ping = json!({"zen": "Design for failure.", "repository": repository(2, "example/web")});

    Message::json(&hook, "ping", ping.clone())
        .accepted(&app)
        .await;

    assert!(received(&pool, &hook).await);
    assert_eq!(
        repositories(&pool, &owner).await,
        [unticked(&hook, 2, "example/web")]
    );
    tick(&pool, &owner, 2).await;
    Message::json(&hook, "ping", ping).accepted(&app).await;
    assert!(events(&pool, &hook).await.is_empty());
    cleanup(&pool, &[owner]).await;
}

#[tokio::test]
async fn a_ping_of_an_organization_only_records_that_a_message_arrived() {
    let (pool, app, owner, hook) = setup().await;

    let ping = json!({"zen": "Design for failure.", "organization": {"login": "example"}});
    Message::json(&hook, "ping", ping).accepted(&app).await;

    assert!(received(&pool, &hook).await);
    assert_eq!(repositories(&pool, &owner).await, []);
    assert!(events(&pool, &hook).await.is_empty());
    cleanup(&pool, &[owner]).await;
}

#[tokio::test]
async fn a_repository_message_changes_a_ticked_repository_and_is_not_stored() {
    let (pool, app, owner, hook) = with_ticked_repository().await;

    let payload = json!({"action": "renamed", "repository": repository(2, "example/site")});
    Message::json(&hook, "repository", payload)
        .accepted(&app)
        .await;

    assert_eq!(
        repositories(&pool, &owner).await,
        [Stored {
            enabled: true,
            ..unticked(&hook, 2, "example/site")
        }]
    );
    assert!(events(&pool, &hook).await.is_empty());
    cleanup(&pool, &[owner]).await;
}

#[tokio::test]
async fn only_an_address_at_github_is_kept() {
    let (pool, app, owner, hook) = setup().await;
    let message = |url: &str| {
        let mut repository = repository(2, "example/web");
        repository["html_url"] = json!(url);
        Message::json(&hook, "push", json!({"repository": repository}))
    };

    for url in [
        "javascript:alert(1)",
        "http://github.com/example/web",
        "https://github.com.example.test/example/web",
        "https://example.test/https://github.com/",
    ] {
        message("https://github.com/example/web")
            .accepted(&app)
            .await;
        message(url).accepted(&app).await;
        assert_eq!(repositories(&pool, &owner).await[0].url, "", "{url}");
    }
    cleanup(&pool, &[owner]).await;
}

#[tokio::test]
async fn a_missing_or_wrong_signature_is_refused_and_nothing_is_stored() {
    let (pool, app, owner, hook) = with_ticked_repository().await;
    sqlx::query("UPDATE github_connections SET last_event_at = NULL WHERE id = $1")
        .bind(hook.id)
        .execute(&pool)
        .await
        .unwrap();
    // Another name than the stored one, which a message that is taken over would change.
    let body =
        json!({"ref": "refs/heads/next", "repository": repository(2, "example/other")}).to_string();
    let before = repositories(&pool, &owner).await;
    let message = || Message::signed(&hook, "push", body.clone());
    let right = sign(&hook.secret, body.as_bytes());
    let digest = right.strip_prefix("sha256=").unwrap();
    let other = connect(&app, &owner).await;
    let mut changed = message();
    changed.body.push(b' ');

    let refused = [
        message().without("x-hub-signature-256"),
        message().with("x-hub-signature-256", "not a signature"),
        message().with("x-hub-signature-256", sign("wrong", body.as_bytes())),
        message().with("x-hub-signature-256", sign(&other.secret, body.as_bytes())),
        message()
            .without("x-hub-signature-256")
            .with("x-hub-signature", format!("sha1={}", &digest[..40])),
        message().with("x-hub-signature-256", digest),
        message().with(
            "x-hub-signature-256",
            format!("sha256={}", digest.to_uppercase()),
        ),
        changed,
        // The signature is checked before the headers and the body are read.
        Message::signed(&hook, "push", "not json")
            .with("x-hub-signature-256", right.clone())
            .without("x-github-event"),
    ];
    let mut answers = std::collections::HashSet::new();
    for message in refused {
        answers.insert(message.expect(&app, StatusCode::UNAUTHORIZED).await);
    }

    assert_eq!(answers.len(), 1, "{answers:?}");
    assert!(!received(&pool, &hook).await);
    assert_eq!(events(&pool, &hook).await, Vec::<String>::new());
    assert_eq!(repositories(&pool, &owner).await, before);
    cleanup(&pool, &[owner]).await;
}

#[tokio::test]
async fn a_malformed_signature_is_refused_before_the_body_is_read() {
    let (pool, app, owner, hook) = setup().await;
    let digest = "0".repeat(64);

    for header in [
        None,
        Some(format!("sha1={digest}")),
        Some(format!("sha256={}", &digest[1..])),
        Some(format!("sha256={digest}0")),
        Some(format!("sha256={}", "A".repeat(64))),
        Some(format!("sha256={}", "g".repeat(64))),
    ] {
        let mut request = Request::builder()
            .method(Method::POST)
            .uri(address(hook.id));
        if let Some(header) = &header {
            request = request.header("x-hub-signature-256", header);
        }
        // Nothing of this body ever arrives: to read it would end in 408.
        let silent = Body::from_stream(futures_util::stream::pending::<
            Result<Vec<u8>, std::io::Error>,
        >());
        let (status, _, body) = send(&app, request.body(silent).unwrap()).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "{header:?}: {body}");
    }
    assert!(!received(&pool, &hook).await);
    cleanup(&pool, &[owner]).await;
}

#[tokio::test]
async fn an_unknown_connection_is_answered_like_a_wrong_signature() {
    let (pool, app, owner, hook) = setup().await;
    let payload = push(2, "refs/heads/main");
    let wrong = Message::json(&hook, "push", payload.clone())
        .with("x-hub-signature-256", sign("wrong", b""))
        .expect(&app, StatusCode::UNAUTHORIZED)
        .await;

    let mut unknown = Message::json(&hook, "push", payload);
    unknown.connection = Uuid::new_v4();
    let answer = unknown.expect(&app, StatusCode::UNAUTHORIZED).await;

    assert_eq!(answer, wrong);
    assert_eq!(repositories(&pool, &owner).await, []);
    cleanup(&pool, &[owner]).await;
}

#[tokio::test]
async fn a_message_of_a_deleted_workspace_stores_nothing() {
    let (pool, app, owner, hook) = setup().await;
    cleanup(&pool, &[owner]).await;

    Message::json(&hook, "push", push(2, "refs/heads/main"))
        .expect(&app, StatusCode::UNAUTHORIZED)
        .await;
    assert!(events(&pool, &hook).await.is_empty());
}

#[tokio::test]
async fn from_the_31st_wrong_signature_of_an_address_the_answer_is_429() {
    let pool = test_pool().await;
    let owner = fixture(&pool, "Owner").await;
    let mut config = test_config();
    config.trust_proxy = true;
    let app = test_router_with_config(pool.clone(), config);
    let hook = connect(&app, &owner).await;
    let ping = |address: &str| {
        Message::json(&hook, "ping", json!({})).with("x-forwarded-for", address.to_string())
    };
    let wrong = |address: &str| ping(address).with("x-hub-signature-256", "sha256=00");

    for _ in 0..28 {
        wrong("198.51.100.1")
            .expect(&app, StatusCode::UNAUTHORIZED)
            .await;
    }
    // A signature of the right form that does not fit counts like a malformed one.
    ping("198.51.100.1")
        .with("x-hub-signature-256", sign("wrong", b"{}"))
        .expect(&app, StatusCode::UNAUTHORIZED)
        .await;
    // A missing signature and an unknown connection count as well.
    ping("198.51.100.1")
        .without("x-hub-signature-256")
        .expect(&app, StatusCode::UNAUTHORIZED)
        .await;
    let mut unknown = ping("198.51.100.1");
    unknown.connection = Uuid::new_v4();
    unknown.expect(&app, StatusCode::TOO_MANY_REQUESTS).await;
    wrong("198.51.100.1")
        .expect(&app, StatusCode::TOO_MANY_REQUESTS)
        .await;

    ping("198.51.100.1").accepted(&app).await;
    wrong("198.51.100.2")
        .expect(&app, StatusCode::UNAUTHORIZED)
        .await;
    cleanup(&pool, &[owner]).await;
}

#[tokio::test]
async fn a_body_that_is_not_read_counts_for_the_limit_of_its_address() {
    let pool = test_pool().await;
    let owner = fixture(&pool, "Owner").await;
    let mut config = test_config();
    config.trust_proxy = true;
    let app = test_router_with_config(pool.clone(), config);
    let hook = connect(&app, &owner).await;
    // Of bodies without a length from one address, two are waited for until 408 and the
    // others find no place: 503.
    let requests: Vec<_> = (0..30)
        .map(|_| {
            let request = Request::builder()
                .method(Method::POST)
                .uri(address(hook.id))
                .header("x-forwarded-for", "198.51.100.3")
                .header("x-hub-signature-256", sign(&hook.secret, b"{}"));
            let silent = Body::from_stream(futures_util::stream::pending::<
                Result<Vec<u8>, std::io::Error>,
            >());
            let app = app.clone();
            tokio::spawn(async move { send(&app, request.body(silent).unwrap()).await.0 })
        })
        .collect();
    let mut statuses = std::collections::HashSet::new();
    for request in requests {
        statuses.insert(request.await.unwrap());
    }
    assert_eq!(
        statuses,
        [StatusCode::REQUEST_TIMEOUT, StatusCode::SERVICE_UNAVAILABLE].into()
    );

    Message::json(&hook, "ping", json!({}))
        .with("x-forwarded-for", "198.51.100.3")
        .with("x-hub-signature-256", sign("wrong", b"{}"))
        .expect(&app, StatusCode::TOO_MANY_REQUESTS)
        .await;
    cleanup(&pool, &[owner]).await;
}

#[tokio::test]
async fn signed_messages_are_not_limited() {
    let pool = test_pool().await;
    let owner = fixture(&pool, "Owner").await;
    let hook = connect(&test_router(pool.clone()), &owner).await;
    let mut config = test_config();
    config.rate_limit_per_minute = 1;
    config.auth_rate_limit_per_minute = 1;
    let app = test_router_with_config(pool.clone(), config);

    for _ in 0..200 {
        Message::json(&hook, "ping", json!({})).accepted(&app).await;
    }
    cleanup(&pool, &[owner]).await;
}

#[tokio::test]
async fn an_unticked_repository_keeps_only_its_name_and_address() {
    let (pool, app, owner, hook) = setup().await;

    Message::json(&hook, "push", push(2, "refs/heads/KEY-12"))
        .accepted(&app)
        .await;
    Message::json(
        &hook,
        "pull_request",
        json!({"pull_request": {"title": "KEY-12"}, "repository": repository(3, "example/api")}),
    )
    .accepted(&app)
    .await;

    assert_eq!(
        repositories(&pool, &owner).await,
        [
            unticked(&hook, 2, "example/web"),
            unticked(&hook, 3, "example/api")
        ]
    );
    assert!(events(&pool, &hook).await.is_empty());
    assert!(received(&pool, &hook).await);
    cleanup(&pool, &[owner]).await;
}

#[tokio::test]
async fn messages_of_a_ticked_repository_are_stored_once_per_delivery() {
    let (pool, app, owner, hook) = with_ticked_repository().await;
    let payload = push(2, "refs/heads/KEY-12");
    let delivery = Uuid::new_v4().to_string();

    for _ in 0..2 {
        Message::json(&hook, "push", payload.clone())
            .with("x-github-delivery", delivery.clone())
            .accepted(&app)
            .await;
    }
    for event in [
        "pull_request",
        "pull_request_review",
        "create",
        "delete",
        "workflow_run",
    ] {
        Message::json(&hook, event, payload.clone())
            .with("content-type", "application/json; charset=utf-8")
            .accepted(&app)
            .await;
    }

    assert_eq!(
        events(&pool, &hook).await,
        [
            "push",
            "pull_request",
            "pull_request_review",
            "create",
            "delete",
            "workflow_run"
        ]
    );
    let stored: (String, i64, Value, bool) = sqlx::query_as(
        "SELECT delivery_id, github_repository_id, payload, handled_at IS NULL
         FROM github_deliveries WHERE connection_id = $1 ORDER BY sequence LIMIT 1",
    )
    .bind(hook.id)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(stored, (delivery, 2, payload, true));
    // A message never ticks or unticks.
    assert!(repositories(&pool, &owner).await[0].enabled);
    cleanup(&pool, &[owner]).await;
}

#[tokio::test]
async fn a_new_name_and_visibility_are_taken_over_at_once() {
    let (pool, app, owner, hook) = setup().await;
    Message::json(&hook, "push", push(2, "refs/heads/main"))
        .accepted(&app)
        .await;

    let mut renamed = repository(2, "example/site");
    renamed["private"] = json!(false);
    renamed["default_branch"] = json!("trunk");
    Message::json(
        &hook,
        "repository",
        json!({"action": "renamed", "repository": renamed}),
    )
    .accepted(&app)
    .await;
    // What a message leaves out stays as it is.
    Message::json(
        &hook,
        "repository",
        json!({"repository": {"id": 2, "full_name": "example/site"}}),
    )
    .accepted(&app)
    .await;

    assert_eq!(
        repositories(&pool, &owner).await,
        [Stored {
            private: false,
            default_branch: "trunk".into(),
            ..unticked(&hook, 2, "example/site")
        }]
    );
    assert!(events(&pool, &hook).await.is_empty());
    cleanup(&pool, &[owner]).await;
}

#[tokio::test]
async fn a_delivery_that_is_already_stored_changes_nothing() {
    let (pool, app, owner, hook) = with_ticked_repository().await;
    let delivery = Uuid::new_v4().to_string();
    let first = || {
        Message::json(&hook, "push", push(2, "refs/heads/KEY-12"))
            .with("x-github-delivery", delivery.clone())
    };
    first().accepted(&app).await;
    Message::json(
        &hook,
        "repository",
        json!({"repository": repository(2, "example/site")}),
    )
    .accepted(&app)
    .await;
    let renamed = repositories(&pool, &owner).await;
    assert_eq!(renamed[0].full_name, "example/site");

    first().accepted(&app).await;

    assert_eq!(repositories(&pool, &owner).await, renamed);
    assert_eq!(events(&pool, &hook).await, ["push"]);
    cleanup(&pool, &[owner]).await;
}

#[tokio::test]
async fn an_unticked_repository_goes_to_the_connection_whose_message_arrives() {
    let (pool, app, owner, first) = setup().await;
    Message::json(&first, "push", push(2, "refs/heads/main"))
        .accepted(&app)
        .await;
    let second = connect(&app, &owner).await;

    Message::json(&second, "push", push(2, "refs/heads/main"))
        .accepted(&app)
        .await;

    assert_eq!(
        repositories(&pool, &owner).await,
        [unticked(&second, 2, "example/web")]
    );
    // Ticked there, its messages are stored for that connection.
    tick(&pool, &owner, 2).await;
    Message::json(&second, "push", push(2, "refs/heads/KEY-12"))
        .accepted(&app)
        .await;
    assert_eq!(events(&pool, &second).await, ["push"]);
    assert!(events(&pool, &first).await.is_empty());
    cleanup(&pool, &[owner]).await;
}

#[tokio::test]
async fn a_ticked_repository_of_another_connection_is_left_alone() {
    let (pool, app, owner, first) = with_ticked_repository().await;
    let second = connect(&app, &owner).await;
    let before = repositories(&pool, &owner).await;

    let payload = json!({"ref": "refs/heads/main", "repository": repository(2, "example/other")});
    Message::json(&second, "push", payload).accepted(&app).await;

    assert_eq!(repositories(&pool, &owner).await, before);
    assert!(events(&pool, &second).await.is_empty());
    assert!(events(&pool, &first).await.is_empty());
    assert!(received(&pool, &second).await);
    cleanup(&pool, &[owner]).await;
}

#[tokio::test]
async fn unused_events_tags_and_messages_without_a_repository_are_not_stored() {
    let (pool, app, owner, hook) = with_ticked_repository().await;
    let tag = |ref_type: &str| json!({"ref": "v1", "ref_type": ref_type, "repository": repository(2, "example/web")});

    for (event, payload) in [
        (
            "issues",
            json!({"repository": repository(9, "example/new")}),
        ),
        ("push", push(2, "refs/tags/v1")),
        ("create", tag("tag")),
        ("delete", tag("tag")),
        ("push", json!({"ref": "refs/heads/main"})),
        ("repository", json!({"repository": null})),
    ] {
        Message::json(&hook, event, payload).accepted(&app).await;
    }
    assert!(events(&pool, &hook).await.is_empty());
    assert_eq!(repositories(&pool, &owner).await.len(), 1);

    Message::json(&hook, "create", tag("branch"))
        .accepted(&app)
        .await;
    assert_eq!(events(&pool, &hook).await, ["create"]);
    cleanup(&pool, &[owner]).await;
}

#[tokio::test]
async fn a_signed_message_needs_its_headers_and_a_json_object() {
    let (pool, app, owner, hook) = with_ticked_repository().await;
    let message = || Message::json(&hook, "push", push(2, "refs/heads/main"));
    let long = "x".repeat(65);

    for refused in [
        message().without("x-github-event"),
        message().without("x-github-delivery"),
        message().with("x-github-event", ""),
        message().with("x-github-event", long.clone()),
        message().with("x-github-delivery", long.clone()),
        Message::signed(&hook, "push", "not json"),
        Message::signed(&hook, "push", "[1]"),
        Message::signed(&hook, "push", ""),
    ] {
        refused.expect(&app, StatusCode::BAD_REQUEST).await;
    }
    for refused in [
        Message::signed(&hook, "push", "payload=%7B%7D")
            .with("content-type", "application/x-www-form-urlencoded"),
        message().without("content-type"),
    ] {
        let answer = refused
            .expect(&app, StatusCode::UNSUPPORTED_MEDIA_TYPE)
            .await;
        assert!(answer.contains("application/json"), "{answer}");
        assert!(answer.contains("settings"), "{answer}");
    }
    assert!(events(&pool, &hook).await.is_empty());

    message()
        .with("x-github-delivery", "x".repeat(64))
        .accepted(&app)
        .await;
    assert_eq!(events(&pool, &hook).await, ["push"]);
    cleanup(&pool, &[owner]).await;
}

#[tokio::test]
async fn text_that_the_database_cannot_hold_is_refused() {
    let (pool, app, owner, hook) = with_ticked_repository().await;
    let mut payload = push(2, "refs/heads/main");
    payload["head_commit"] = json!({"message": "payload-marker\u{0}"});

    let answer = Message::json(&hook, "push", payload)
        .expect(&app, StatusCode::BAD_REQUEST)
        .await;

    assert!(!answer.contains("payload-marker"), "{answer}");
    assert!(events(&pool, &hook).await.is_empty());
    cleanup(&pool, &[owner]).await;
}

#[tokio::test]
async fn a_body_has_at_most_25_mb() {
    let (pool, app, owner, hook) = setup().await;
    let limit = 25 * 1024 * 1024;
    let body = |length: usize| {
        let mut body = b"{}".to_vec();
        body.resize(length, b' ');
        body
    };

    Message::signed(&hook, "push", body(limit))
        .accepted(&app)
        .await;
    Message::signed(&hook, "push", body(limit + 1))
        .expect(&app, StatusCode::PAYLOAD_TOO_LARGE)
        .await;
    cleanup(&pool, &[owner]).await;
}

#[tokio::test]
async fn a_secret_that_cannot_be_opened_is_reported_as_unavailable() {
    let (pool, _, owner, hook) = setup().await;
    let mut without_key = test_config();
    without_key.secrets_key = None;
    let mut other_key = test_config();
    other_key.secrets_key =
        Some(SecretsKey::parse("b3RoZXItdGVzdC1vbmx5LXNlY3JldHMta2V5LTMyLi4=").unwrap());
    let sealed: String =
        sqlx::query_scalar("SELECT webhook_secret FROM github_connections WHERE id = $1")
            .bind(hook.id)
            .fetch_one(&pool)
            .await
            .unwrap();

    for config in [without_key, other_key] {
        let app = test_router_with_config(pool.clone(), config);
        let answer = Message::json(&hook, "push", push(2, "refs/heads/main"))
            .expect(&app, StatusCode::SERVICE_UNAVAILABLE)
            .await;
        for secret in [&hook.secret, &sealed] {
            assert!(!answer.contains(secret.as_str()), "{answer}");
        }
        let mut unknown = Message::json(&hook, "ping", json!({}));
        unknown.connection = Uuid::new_v4();
        unknown.expect(&app, StatusCode::UNAUTHORIZED).await;
    }

    assert!(!received(&pool, &hook).await);
    assert_eq!(repositories(&pool, &owner).await, []);
    cleanup(&pool, &[owner]).await;
}

#[tokio::test]
async fn an_untick_at_the_same_moment_leaves_nothing_behind() {
    let (pool, app, owner, hook) = with_ticked_repository().await;
    // As unticking does it: the repository row is changed first and stays locked until the
    // transaction ends.
    let mut untick = pool.begin().await.unwrap();
    let holder: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
        .fetch_one(&mut *untick)
        .await
        .unwrap();
    sqlx::query("UPDATE github_repositories SET enabled = FALSE WHERE workspace_id = $1")
        .bind(owner.workspace_id)
        .execute(&mut *untick)
        .await
        .unwrap();

    let message = Message::json(&hook, "push", push(2, "refs/heads/KEY-12"));
    let sent = tokio::spawn({
        let app = app.clone();
        async move { message.accepted(&app).await }
    });
    wait_until_blocked_by(&pool, holder, 1).await;
    untick.commit().await.unwrap();
    sent.await.unwrap();

    assert!(events(&pool, &hook).await.is_empty());
    cleanup(&pool, &[owner]).await;
}

/// Locks the repository rows of the workspace in a transaction of its own, and gives its
/// backend pid.
async fn hold_repositories(pool: &PgPool, fx: &Fixture) -> (Transaction<'static, Postgres>, i32) {
    let mut holder = pool.begin().await.unwrap();
    let pid = sqlx::query_scalar("SELECT pg_backend_pid()")
        .fetch_one(&mut *holder)
        .await
        .unwrap();
    sqlx::query("SELECT id FROM github_repositories WHERE workspace_id = $1 FOR UPDATE")
        .bind(fx.workspace_id)
        .fetch_all(&mut *holder)
        .await
        .unwrap();
    (holder, pid)
}

#[tokio::test]
async fn disconnecting_while_a_message_is_stored_does_not_deadlock() {
    let (pool, app, owner, hook) = with_ticked_repository().await;
    let (holder, pid) = hold_repositories(&pool, &owner).await;
    let message = Message::json(&hook, "push", push(2, "refs/heads/KEY-12"));
    let sent = tokio::spawn({
        let app = app.clone();
        async move { message.send(&app).await }
    });
    wait_until_blocked_by(&pool, pid, 1).await;
    let disconnected = tokio::spawn({
        let (pool, id) = (pool.clone(), hook.id);
        async move {
            sqlx::query("DELETE FROM github_connections WHERE id = $1")
                .bind(id)
                .execute(&pool)
                .await
        }
    });
    wait_until_blocked_by(&pool, pid, 2).await;
    holder.commit().await.unwrap();

    let (status, _, body) = sent.await.unwrap();
    assert_eq!(status, StatusCode::ACCEPTED, "{body}");
    assert_eq!(disconnected.await.unwrap().unwrap().rows_affected(), 1);
    assert!(events(&pool, &hook).await.is_empty());
    cleanup(&pool, &[owner]).await;
}

#[tokio::test]
async fn a_connection_deleted_while_its_message_arrives_is_like_an_unknown_one() {
    let (pool, app, owner, hook) = with_ticked_repository().await;
    let mut disconnect = pool.begin().await.unwrap();
    let pid: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
        .fetch_one(&mut *disconnect)
        .await
        .unwrap();
    sqlx::query("DELETE FROM github_connections WHERE id = $1")
        .bind(hook.id)
        .execute(&mut *disconnect)
        .await
        .unwrap();

    let message = Message::json(&hook, "push", push(2, "refs/heads/KEY-12"));
    let sent = tokio::spawn({
        let app = app.clone();
        async move { message.send(&app).await }
    });
    wait_until_blocked_by(&pool, pid, 1).await;
    disconnect.commit().await.unwrap();

    let (status, _, body) = sent.await.unwrap();
    assert_eq!(status, StatusCode::UNAUTHORIZED, "{body}");
    assert_eq!(repositories(&pool, &owner).await, []);
    cleanup(&pool, &[owner]).await;
}

#[tokio::test]
async fn deleting_the_workspace_while_a_message_is_stored_does_not_deadlock() {
    let (pool, app, owner, hook) = with_ticked_repository().await;
    // As deleting the workspace does: its row is locked first, and then what belongs to it.
    let mut deleting = pool.begin().await.unwrap();
    let pid: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
        .fetch_one(&mut *deleting)
        .await
        .unwrap();
    sqlx::query("SELECT 1 FROM workspaces WHERE id = $1 FOR UPDATE")
        .bind(owner.workspace_id)
        .execute(&mut *deleting)
        .await
        .unwrap();
    // A repository that is not known yet: its new row refers to the workspace.
    let message = Message::json(&hook, "push", push(3, "refs/heads/KEY-12"));
    let sent = tokio::spawn({
        let app = app.clone();
        async move { message.send(&app).await }
    });
    wait_until_blocked_by(&pool, pid, 1).await;

    sqlx::query("DELETE FROM workspaces WHERE id = $1")
        .bind(owner.workspace_id)
        .execute(&mut *deleting)
        .await
        .unwrap();
    deleting.commit().await.unwrap();

    let (status, _, body) = sent.await.unwrap();
    assert_eq!(status, StatusCode::UNAUTHORIZED, "{body}");
    assert!(events(&pool, &hook).await.is_empty());
    cleanup(&pool, &[owner]).await;
}

#[tokio::test]
async fn a_message_without_a_content_length_is_accepted() {
    let (pool, app, owner, hook) = setup().await;
    let mut message = Message::json(&hook, "push", push(2, "refs/heads/main"));
    message.with_length = false;

    message.accepted(&app).await;

    assert_eq!(repositories(&pool, &owner).await.len(), 1);
    cleanup(&pool, &[owner]).await;
}

#[tokio::test]
async fn the_address_answers_like_the_rest_of_the_api() {
    let (pool, app, owner, hook) = setup().await;
    let request = |method: Method, path: String| {
        Request::builder()
            .method(method)
            .uri(path)
            .header(header::ORIGIN, "http://localhost")
            .body(Body::empty())
            .unwrap()
    };

    let (status, headers, _) = send(&app, request(Method::GET, address(hook.id))).await;
    assert_eq!(status, StatusCode::METHOD_NOT_ALLOWED);
    assert_eq!(headers[header::X_CONTENT_TYPE_OPTIONS], "nosniff");
    let other = format!("{}/more", address(hook.id));
    let (status, _, _) = send(&app, request(Method::POST, other)).await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    let (status, headers, _) = send(&app, request(Method::POST, address(hook.id))).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert_eq!(headers[header::X_FRAME_OPTIONS], "DENY");
    assert!(!headers.contains_key(header::ACCESS_CONTROL_ALLOW_ORIGIN));
    cleanup(&pool, &[owner]).await;
}

#[tokio::test]
async fn a_connection_without_a_webhook_is_answered_like_an_unknown_one() {
    let (pool, app, owner, hook) = setup().await;
    sqlx::query("UPDATE github_connections SET webhook_secret = NULL WHERE id = $1")
        .bind(hook.id)
        .execute(&pool)
        .await
        .unwrap();
    let payload = push(2, "refs/heads/main");
    let mut unknown = Message::json(&hook, "push", payload.clone());
    unknown.connection = Uuid::new_v4();
    let expected = unknown.expect(&app, StatusCode::UNAUTHORIZED).await;

    for secret in [hook.secret.as_str(), &"0".repeat(64)] {
        let body = payload.to_string();
        let answer = Message::signed(&hook, "push", body.clone())
            .with("x-hub-signature-256", sign(secret, body.as_bytes()))
            .expect(&app, StatusCode::UNAUTHORIZED)
            .await;
        assert_eq!(answer, expected);
    }

    assert_eq!(repositories(&pool, &owner).await, []);
    assert!(!received(&pool, &hook).await);
    cleanup(&pool, &[owner]).await;
}

/// Whether the repository has the time of a message, which is then taken away.
async fn heard(pool: &PgPool, fx: &Fixture, github_id: i64) -> bool {
    let heard = sqlx::query_scalar(
        "SELECT last_event_at IS NOT NULL FROM github_repositories
         WHERE workspace_id = $1 AND github_id = $2",
    )
    .bind(fx.workspace_id)
    .bind(github_id)
    .fetch_one(pool)
    .await
    .unwrap();
    sqlx::query("UPDATE github_repositories SET last_event_at = NULL WHERE workspace_id = $1")
        .bind(fx.workspace_id)
        .execute(pool)
        .await
        .unwrap();
    heard
}

#[tokio::test]
async fn every_accepted_message_sets_the_time_of_its_repository() {
    let (pool, app, owner, hook) = setup().await;
    let about = json!({"repository": repository(2, "example/web")});
    Message::json(&hook, "ping", about.clone())
        .accepted(&app)
        .await;
    assert!(heard(&pool, &owner, 2).await);
    Message::json(&hook, "push", push(2, "refs/heads/main"))
        .accepted(&app)
        .await;
    assert!(heard(&pool, &owner, 2).await);

    tick(&pool, &owner, 2).await;
    for git_ref in ["refs/heads/main", "refs/tags/v1"] {
        Message::json(&hook, "push", push(2, git_ref))
            .accepted(&app)
            .await;
        assert!(heard(&pool, &owner, 2).await, "{git_ref}");
    }
    // A message of another connection is not one for a ticked repository.
    let second = connect(&app, &owner).await;
    Message::json(&second, "ping", about).accepted(&app).await;
    assert!(!heard(&pool, &owner, 2).await);

    cleanup(&pool, &[owner]).await;
}

#[tokio::test]
async fn a_message_of_another_connection_does_not_take_what_a_token_reads() {
    let (pool, app, owner, first) = setup().await;
    let message = || push(2, "refs/heads/main");
    Message::json(&first, "push", message())
        .accepted(&app)
        .await;
    sqlx::query("UPDATE github_repositories SET node_id = 'R_2' WHERE workspace_id = $1")
        .bind(owner.workspace_id)
        .execute(&pool)
        .await
        .unwrap();
    let second = connect(&app, &owner).await;
    let before = repositories(&pool, &owner).await;

    let payload = json!({"ref": "refs/heads/main", "repository": repository(2, "example/other")});
    Message::json(&second, "push", payload).accepted(&app).await;

    assert_eq!(repositories(&pool, &owner).await, before);
    let node: Option<String> =
        sqlx::query_scalar("SELECT node_id FROM github_repositories WHERE workspace_id = $1")
            .bind(owner.workspace_id)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(node.as_deref(), Some("R_2"));
    assert!(events(&pool, &second).await.is_empty());

    cleanup(&pool, &[owner]).await;
}
