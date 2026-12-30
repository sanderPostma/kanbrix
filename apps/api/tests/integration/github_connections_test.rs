use std::time::Duration;

use super::support::{
    github::{Answer, FakeGitHub, Repository, TOKEN},
    log::Log,
    *,
};
use axum::{
    body::Body,
    http::{header, Method, Request, StatusCode},
    Router,
};
use chrono::{DateTime, Utc};
use kanbrix_api::common::secrets::SecretsKey;
use serde_json::{json, Value};
use sqlx::PgPool;
use tower::ServiceExt;
use uuid::Uuid;

fn base(fx: &Fixture) -> String {
    format!("/api/v1/workspaces/{}/integrations/github", fx.workspace_id)
}

async fn connect(app: &Router, fx: &Fixture, name: &str) -> Value {
    json_request(
        app,
        &fx.token,
        Method::POST,
        &base(fx),
        json!({ "name": name }),
        StatusCode::OK,
    )
    .await
}

async fn list(app: &Router, fx: &Fixture) -> Value {
    json_request(
        app,
        &fx.token,
        Method::GET,
        &base(fx),
        Value::Null,
        StatusCode::OK,
    )
    .await
}

fn id_of(created: &Value) -> Uuid {
    created["connection"]["id"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap()
}

fn fields(value: &Value) -> Vec<&str> {
    let mut fields: Vec<&str> = value
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    fields.sort_unstable();
    fields
}

async fn sealed_secret(pool: &PgPool, connection: Uuid) -> String {
    sqlx::query_scalar("SELECT webhook_secret FROM github_connections WHERE id = $1")
        .bind(connection)
        .fetch_one(pool)
        .await
        .unwrap()
}

fn open(sealed: &str, connection: Uuid) -> String {
    test_config()
        .secrets_key
        .unwrap()
        .open(
            sealed,
            &format!("github_connections:{connection}:webhook_secret"),
        )
        .unwrap()
}

/// A repository of the connection with a branch, a pull request, a key named by each, an
/// unhandled and a handled delivery.
async fn repository(
    pool: &PgPool,
    fx: &Fixture,
    connection: Uuid,
    github_id: i64,
    full_name: &str,
) -> Uuid {
    let repository: Uuid = sqlx::query_scalar(
        "INSERT INTO github_repositories
             (connection_id, workspace_id, github_id, full_name, private, default_branch, url,
              enabled)
         VALUES ($1, $2, $3, $4, TRUE, 'main', $5, TRUE) RETURNING id",
    )
    .bind(connection)
    .bind(fx.workspace_id)
    .bind(github_id)
    .bind(full_name)
    .bind(format!("https://github.com/{full_name}"))
    .fetch_one(pool)
    .await
    .unwrap();
    sqlx::query("INSERT INTO github_branches (repository_id, name) VALUES ($1, 'KEY-12')")
        .bind(repository)
        .execute(pool)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO github_pull_requests
             (repository_id, number, title, state, source_branch, target_branch, head_id,
              head_repository_id, merge_commit_id, created_at, updated_at)
         VALUES ($1, 1, 'KEY-12', 'open', 'KEY-12', 'main', NULL, NULL, NULL, NOW(), NOW())",
    )
    .bind(repository)
    .execute(pool)
    .await
    .unwrap();
    for (kind, item) in [("branch", "KEY-12"), ("pull_request", "1")] {
        sqlx::query(
            "INSERT INTO github_named_keys
                 (workspace_id, project_key, number, repository_id, kind, item, place,
                  written_at)
             VALUES ($1, 'KEY', 12, $2, $3, $4, 'branch',
                     CASE WHEN $3 = 'pull_request' THEN NOW() END)",
        )
        .bind(fx.workspace_id)
        .bind(repository)
        .bind(kind)
        .bind(item)
        .execute(pool)
        .await
        .unwrap();
    }
    for handled in [false, true] {
        sqlx::query(
            "INSERT INTO github_deliveries
                 (connection_id, delivery_id, event, github_repository_id, payload, handled_at)
             VALUES ($1, $2, 'push', $3, '{\"ref\": \"refs/heads/KEY-12\"}',
                     CASE WHEN $4 THEN NOW() END)",
        )
        .bind(connection)
        .bind(Uuid::new_v4().to_string())
        .bind(github_id)
        .bind(handled)
        .execute(pool)
        .await
        .unwrap();
    }
    repository
}

async fn correction(pool: &PgPool, fx: &Fixture, repository: &str) {
    sqlx::query(
        "INSERT INTO development_corrections
             (workspace_id, issue_id, source, repository, kind, item, created_by)
         VALUES ($1, $2, 'github', $3, 'pull_request', '1', $4)",
    )
    .bind(fx.workspace_id)
    .bind(fx.issue_id)
    .bind(repository)
    .bind(fx.user_id)
    .execute(pool)
    .await
    .unwrap();
}

async fn count(pool: &PgPool, sql: &'static str, id: Uuid) -> i64 {
    sqlx::query_scalar(sql)
        .bind(id)
        .fetch_one(pool)
        .await
        .unwrap()
}

/// Branches, pull requests and named keys stored for the repository.
async fn stored(pool: &PgPool, repository: Uuid) -> [i64; 3] {
    [
        count(
            pool,
            "SELECT count(*) FROM github_branches WHERE repository_id = $1",
            repository,
        )
        .await,
        count(
            pool,
            "SELECT count(*) FROM github_pull_requests WHERE repository_id = $1",
            repository,
        )
        .await,
        count(
            pool,
            "SELECT count(*) FROM github_named_keys WHERE repository_id = $1",
            repository,
        )
        .await,
    ]
}

/// Payload and handled state of the deliveries of one repository, the unhandled one first.
async fn deliveries(pool: &PgPool, connection: Uuid, github_id: i64) -> Vec<(bool, bool)> {
    sqlx::query_as(
        "SELECT payload IS NOT NULL, handled_at IS NOT NULL FROM github_deliveries
         WHERE connection_id = $1 AND github_repository_id = $2 ORDER BY sequence",
    )
    .bind(connection)
    .bind(github_id)
    .fetch_all(pool)
    .await
    .unwrap()
}

async fn corrections(pool: &PgPool, fx: &Fixture) -> i64 {
    count(
        pool,
        "SELECT count(*) FROM development_corrections WHERE workspace_id = $1",
        fx.workspace_id,
    )
    .await
}

/// Every endpoint of one connection and repository answers `expected`.
async fn refused(
    app: &Router,
    token: &str,
    base: &str,
    connection: Uuid,
    repository: Uuid,
    expected: StatusCode,
) {
    for (method, path, body) in [
        (
            Method::POST,
            format!("{base}/{connection}/secret"),
            Value::Null,
        ),
        (
            Method::PUT,
            format!("{base}/{connection}/repositories/{repository}"),
            json!({"enabled": false}),
        ),
        (Method::DELETE, format!("{base}/{connection}"), Value::Null),
    ] {
        json_request(app, token, method, &path, body, expected).await;
    }
}

#[tokio::test]
async fn connecting_returns_the_secret_once_and_stores_it_sealed() {
    let pool = test_pool().await;
    let owner = fixture(&pool, "Owner").await;
    let app = test_router(pool.clone());

    let created = connect(&app, &owner, "  Example  ").await;
    assert_eq!(fields(&created), ["connection", "secret", "webhook_url"]);
    let id = id_of(&created);
    let secret = created["secret"].as_str().unwrap();
    assert_eq!(secret.len(), 64, "{secret}");
    assert!(secret.chars().all(|c| matches!(c, '0'..='9' | 'a'..='f')));
    assert_eq!(
        created["webhook_url"],
        format!("http://localhost/api/v1/integrations/github/{id}/events")
    );
    let connection = &created["connection"];
    assert_eq!(
        fields(connection),
        [
            "created_at",
            "elsewhere",
            "history_months",
            "id",
            "last_event_at",
            "name",
            "repositories",
            "secret_readable",
            "token",
            "webhook"
        ]
    );
    assert_eq!(connection["name"], "Example");
    assert_eq!(connection["last_event_at"], Value::Null);
    assert_eq!(connection["secret_readable"], true);
    assert_eq!(connection["webhook"], true);
    assert_eq!(connection["token"], Value::Null);
    assert_eq!(connection["history_months"], 12);
    assert_eq!(connection["elsewhere"], json!([]));
    assert_eq!(connection["repositories"], json!([]));

    let sealed = sealed_secret(&pool, id).await;
    assert!(sealed.starts_with("v1:"));
    assert!(!sealed.contains(secret));
    assert_eq!(open(&sealed, id), secret);
    let created_by: Uuid =
        sqlx::query_scalar("SELECT created_by FROM github_connections WHERE id = $1")
            .bind(id)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(created_by, owner.user_id);

    let listed = list(&app, &owner).await;
    assert_eq!(fields(&listed), ["can_connect", "connections"]);
    assert_eq!(listed["can_connect"], true);
    assert_eq!(listed["connections"], json!([connection]));
    let text = listed.to_string();
    assert!(!text.contains(secret) && !text.contains(&sealed), "{text}");

    let second = connect(&app, &owner, "Second").await;
    assert_ne!(second["secret"], created["secret"]);
    assert_eq!(list(&app, &owner).await["connections"][1]["name"], "Second");

    cleanup(&pool, &[owner]).await;
}

#[tokio::test]
async fn the_webhook_address_starts_with_the_first_client_origin() {
    let pool = test_pool().await;
    let owner = fixture(&pool, "Owner").await;
    let mut config = test_config();
    config.client_origin = "https://kanbrix.example.test/, http://localhost:5173".into();
    let app = test_router_with_config(pool.clone(), config);

    let created = connect(&app, &owner, "Example").await;
    assert_eq!(
        created["webhook_url"],
        format!(
            "https://kanbrix.example.test/api/v1/integrations/github/{}/events",
            id_of(&created)
        )
    );

    cleanup(&pool, &[owner]).await;
}

#[tokio::test]
async fn a_new_secret_replaces_the_old_one() {
    let pool = test_pool().await;
    let owner = fixture(&pool, "Admin").await;
    let app = test_router(pool.clone());
    let created = connect(&app, &owner, "Example").await;
    let id = id_of(&created);
    repository(&pool, &owner, id, 1, "example/web").await;

    let renewed = json_request(
        &app,
        &owner.token,
        Method::POST,
        &format!("{}/{id}/secret", base(&owner)),
        Value::Null,
        StatusCode::OK,
    )
    .await;
    assert_eq!(fields(&renewed), ["connection", "secret", "webhook_url"]);
    assert_eq!(renewed["webhook_url"], created["webhook_url"]);
    assert_ne!(renewed["secret"], created["secret"]);
    assert_eq!(
        renewed["connection"]["repositories"][0]["full_name"],
        "example/web"
    );
    let sealed = sealed_secret(&pool, id).await;
    assert_eq!(open(&sealed, id), renewed["secret"].as_str().unwrap());
    let text = list(&app, &owner).await.to_string();
    assert!(!text.contains(renewed["secret"].as_str().unwrap()));
    assert!(!text.contains(&sealed));

    cleanup(&pool, &[owner]).await;
}

#[tokio::test]
async fn only_owners_and_admins_manage_connections() {
    let pool = test_pool().await;
    let owner = fixture(&pool, "Owner").await;
    let app = test_router(pool.clone());
    let id = id_of(&connect(&app, &owner, "Example").await);
    let repo = repository(&pool, &owner, id, 1, "example/web").await;
    let sealed = sealed_secret(&pool, id).await;
    let member = fixture(&pool, "Owner").await;
    sqlx::query("INSERT INTO workspace_members(workspace_id,user_id,role) VALUES($1,$2,'Member')")
        .bind(owner.workspace_id)
        .bind(member.user_id)
        .execute(&pool)
        .await
        .unwrap();
    let outsider = fixture(&pool, "Owner").await;

    for role in ["Member", "Viewer", "outsider"] {
        let token = if role == "outsider" {
            &outsider.token
        } else {
            sqlx::query(
                "UPDATE workspace_members SET role=$3 WHERE workspace_id=$1 AND user_id=$2",
            )
            .bind(owner.workspace_id)
            .bind(member.user_id)
            .bind(role)
            .execute(&pool)
            .await
            .unwrap();
            &member.token
        };
        for (method, body) in [
            (Method::GET, Value::Null),
            (Method::POST, json!({"name": "Mine"})),
        ] {
            json_request(
                &app,
                token,
                method,
                &base(&owner),
                body,
                StatusCode::FORBIDDEN,
            )
            .await;
        }
        refused(&app, token, &base(&owner), id, repo, StatusCode::FORBIDDEN).await;
    }
    assert_eq!(sealed_secret(&pool, id).await, sealed);
    assert_eq!(stored(&pool, repo).await, [1, 1, 2]);
    assert_eq!(
        list(&app, &owner).await["connections"]
            .as_array()
            .unwrap()
            .len(),
        1
    );

    cleanup(&pool, &[owner, member, outsider]).await;
}

#[tokio::test]
async fn an_organization_can_keep_admins_from_integrations() {
    let pool = test_pool().await;
    let admin = fixture(&pool, "Admin").await;
    let app = test_router(pool.clone());
    sqlx::query(
        "INSERT INTO configuration_revisions(workspace_id, revision, configuration)
         VALUES($1, 1, '{\"restrictions\": {\"Admin\": [\"manage_integrations\"]}}')",
    )
    .bind(admin.workspace_id)
    .execute(&pool)
    .await
    .unwrap();

    json_request(
        &app,
        &admin.token,
        Method::GET,
        &base(&admin),
        Value::Null,
        StatusCode::FORBIDDEN,
    )
    .await;

    cleanup(&pool, &[admin]).await;
}

#[tokio::test]
async fn a_name_has_1_to_100_characters() {
    let pool = test_pool().await;
    let owner = fixture(&pool, "Owner").await;
    let app = test_router(pool.clone());

    let length = "Name must be 1-100 characters";
    for (name, message) in [
        (String::new(), length),
        ("    ".into(), length),
        ("a".repeat(101), length),
        ("a\u{0}b".into(), "Name must not contain control characters"),
    ] {
        let refused = json_request(
            &app,
            &owner.token,
            Method::POST,
            &base(&owner),
            json!({ "name": name }),
            StatusCode::BAD_REQUEST,
        )
        .await;
        assert_eq!(refused["error"]["message"], message);
    }
    assert_eq!(list(&app, &owner).await["connections"], json!([]));
    let longest = "ü".repeat(100);
    let created = connect(&app, &owner, &format!(" {longest} ")).await;
    assert_eq!(created["connection"]["name"], longest);

    cleanup(&pool, &[owner]).await;
}

#[tokio::test]
async fn without_a_key_nothing_is_connected_and_a_stored_secret_is_not_readable() {
    let pool = test_pool().await;
    let owner = fixture(&pool, "Owner").await;
    let id = id_of(&connect(&test_router(pool.clone()), &owner, "Example").await);
    let sealed = sealed_secret(&pool, id).await;
    let mut config = test_config();
    config.secrets_key = None;
    let app = test_router_with_config(pool.clone(), config);

    let listed = list(&app, &owner).await;
    assert_eq!(listed["can_connect"], false);
    assert_eq!(listed["connections"][0]["secret_readable"], false);
    for (path, body) in [
        (base(&owner), json!({"name": "Second"})),
        (format!("{}/{id}/secret", base(&owner)), Value::Null),
    ] {
        let refused = json_request(
            &app,
            &owner.token,
            Method::POST,
            &path,
            body,
            StatusCode::CONFLICT,
        )
        .await;
        let message = refused["error"]["message"].as_str().unwrap();
        assert!(message.contains("SECRETS_ENCRYPTION_KEY"), "{message}");
    }
    assert_eq!(sealed_secret(&pool, id).await, sealed);
    assert_eq!(
        list(&app, &owner).await["connections"],
        listed["connections"]
    );

    cleanup(&pool, &[owner]).await;
}

#[tokio::test]
async fn a_secret_sealed_with_another_key_is_not_readable() {
    let pool = test_pool().await;
    let owner = fixture(&pool, "Owner").await;
    let mut config = test_config();
    config.secrets_key =
        Some(SecretsKey::parse("AAECAwQFBgcICQoLDA0ODxAREhMUFRYXGBkaGxwdHh8=").unwrap());
    let id = id_of(
        &connect(
            &test_router_with_config(pool.clone(), config),
            &owner,
            "Old",
        )
        .await,
    );
    let app = test_router(pool.clone());
    connect(&app, &owner, "New").await;

    let listed = list(&app, &owner).await;
    assert_eq!(listed["can_connect"], true);
    assert_eq!(listed["connections"][0]["secret_readable"], false);
    assert_eq!(listed["connections"][1]["secret_readable"], true);

    // A new secret makes the connection readable again.
    let renewed = json_request(
        &app,
        &owner.token,
        Method::POST,
        &format!("{}/{id}/secret", base(&owner)),
        Value::Null,
        StatusCode::OK,
    )
    .await;
    assert_eq!(renewed["connection"]["secret_readable"], true);

    cleanup(&pool, &[owner]).await;
}

#[tokio::test]
async fn each_connection_has_its_own_repositories_sorted_by_name() {
    let pool = test_pool().await;
    let owner = fixture(&pool, "Owner").await;
    let app = test_router(pool.clone());
    let first = id_of(&connect(&app, &owner, "First").await);
    let second = id_of(&connect(&app, &owner, "Second").await);
    let web = repository(&pool, &owner, first, 2, "example/web").await;
    repository(&pool, &owner, first, 1, "example/api").await;
    let docs = repository(&pool, &owner, second, 3, "example/docs").await;

    let listed = list(&app, &owner).await;
    let repositories = &listed["connections"][0]["repositories"];
    assert_eq!(repositories[0]["full_name"], "example/api");
    assert_eq!(
        repositories[1],
        json!({"id": web, "github_id": 2, "full_name": "example/web", "private": true,
               "enabled": true, "url": "https://github.com/example/web",
               "default_branch": "main", "sync": null})
    );
    assert_eq!(
        listed["connections"][1]["repositories"][0]["full_name"],
        "example/docs"
    );

    json_request(
        &app,
        &owner.token,
        Method::PUT,
        &format!("{}/{first}/repositories/{docs}", base(&owner)),
        json!({"enabled": false}),
        StatusCode::NOT_FOUND,
    )
    .await;
    assert_eq!(stored(&pool, docs).await, [1, 1, 2]);
    assert_eq!(list(&app, &owner).await, listed);

    cleanup(&pool, &[owner]).await;
}

#[tokio::test]
async fn another_workspaces_connection_is_not_found() {
    let pool = test_pool().await;
    let owner = fixture(&pool, "Owner").await;
    let other = fixture(&pool, "Owner").await;
    let app = test_router(pool.clone());
    let mine = id_of(&connect(&app, &owner, "Mine").await);
    let theirs = id_of(&connect(&app, &other, "Theirs").await);
    let repo = repository(&pool, &other, theirs, 1, "example/web").await;
    let sealed = sealed_secret(&pool, theirs).await;

    refused(
        &app,
        &owner.token,
        &base(&owner),
        theirs,
        repo,
        StatusCode::NOT_FOUND,
    )
    .await;
    // Their repository below a connection of one's own.
    json_request(
        &app,
        &owner.token,
        Method::PUT,
        &format!("{}/{mine}/repositories/{repo}", base(&owner)),
        json!({"enabled": false}),
        StatusCode::NOT_FOUND,
    )
    .await;
    assert_eq!(sealed_secret(&pool, theirs).await, sealed);
    assert_eq!(stored(&pool, repo).await, [1, 1, 2]);
    assert_eq!(
        deliveries(&pool, theirs, 1).await,
        [(true, false), (true, true)]
    );
    let listed = list(&app, &owner).await;
    assert_eq!(listed["connections"].as_array().unwrap().len(), 1);
    assert_eq!(listed["connections"][0]["repositories"], json!([]));

    cleanup(&pool, &[owner, other]).await;
}

#[tokio::test]
async fn unticking_a_repository_removes_its_data_and_keeps_corrections() {
    let pool = test_pool().await;
    let owner = fixture(&pool, "Owner").await;
    let app = test_router(pool.clone());
    let id = id_of(&connect(&app, &owner, "Example").await);
    let web = repository(&pool, &owner, id, 1, "example/web").await;
    let api = repository(&pool, &owner, id, 2, "example/api").await;
    correction(&pool, &owner, "1").await;
    let handled_at = "SELECT handled_at FROM github_deliveries
         WHERE connection_id = $1 AND github_repository_id = 1 AND handled_at IS NOT NULL";
    let handled_before: DateTime<Utc> = sqlx::query_scalar(handled_at)
        .bind(id)
        .fetch_one(&pool)
        .await
        .unwrap();
    let path = format!("{}/{id}/repositories/{web}", base(&owner));
    let put = |enabled: bool| {
        json_request(
            &app,
            &owner.token,
            Method::PUT,
            &path,
            json!({ "enabled": enabled }),
            StatusCode::OK,
        )
    };

    let unticked = put(false).await;
    assert_eq!(
        unticked,
        json!({"id": web, "github_id": 1, "full_name": "example/web", "private": true,
               "enabled": false, "url": "https://github.com/example/web",
               "default_branch": "main", "sync": null})
    );
    assert_eq!(stored(&pool, web).await, [0, 0, 0]);
    // Every message loses its payload; the waiting one counts as dealt with, the handled one
    // keeps its time.
    assert_eq!(
        deliveries(&pool, id, 1).await,
        [(false, true), (false, true)]
    );
    let handled_after: Vec<DateTime<Utc>> = sqlx::query_scalar(handled_at)
        .bind(id)
        .fetch_all(&pool)
        .await
        .unwrap();
    assert!(handled_after.contains(&handled_before), "{handled_after:?}");
    assert_eq!(stored(&pool, api).await, [1, 1, 2]);
    assert_eq!(
        deliveries(&pool, id, 2).await,
        [(true, false), (true, true)]
    );
    assert_eq!(corrections(&pool, &owner).await, 1);
    let listed = list(&app, &owner).await;
    assert_eq!(listed["connections"][0]["repositories"][1], unticked);

    assert_eq!(put(true).await["enabled"], true);

    cleanup(&pool, &[owner]).await;
}

#[tokio::test]
async fn an_untick_locks_the_workspace_and_then_the_connection_first() {
    let pool = test_pool().await;
    let owner = fixture(&pool, "Owner").await;
    let app = test_router(pool.clone());
    let connection = id_of(&connect(&app, &owner, "Example").await);
    let repository = repository(&pool, &owner, connection, 2, "example/web").await;

    // Deleting the workspace and disconnecting hold these first.
    for (statement, locked) in [
        (
            "SELECT 1 FROM workspaces WHERE id = $1 FOR UPDATE",
            owner.workspace_id,
        ),
        (
            "SELECT 1 FROM github_connections WHERE id = $1 FOR UPDATE",
            connection,
        ),
    ] {
        let mut holding = pool.begin().await.unwrap();
        let holder: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
            .fetch_one(&mut *holding)
            .await
            .unwrap();
        sqlx::query(statement)
            .bind(locked)
            .execute(&mut *holding)
            .await
            .unwrap();
        let app = test_router(test_pool().await);
        let token = owner.token.clone();
        let path = format!("{}/{connection}/repositories/{repository}", base(&owner));
        let untick = tokio::spawn(async move {
            json_request(
                &app,
                &token,
                Method::PUT,
                &path,
                json!({"enabled": false}),
                StatusCode::OK,
            )
            .await
        });
        wait_until_blocked_by(&pool, holder, 1).await;
        // The waiting untick holds no lock that they need next.
        sqlx::query("SELECT 1 FROM github_repositories WHERE id = $1 FOR UPDATE NOWAIT")
            .bind(repository)
            .execute(&mut *holding)
            .await
            .unwrap();
        holding.rollback().await.unwrap();
        untick.await.unwrap();
    }
    cleanup(&pool, &[owner]).await;
}

#[tokio::test]
async fn keys_and_corrections_can_be_about_commits() {
    let pool = test_pool().await;
    let owner = fixture(&pool, "Owner").await;
    let app = test_router(pool.clone());
    let connection = id_of(&connect(&app, &owner, "Example").await);
    let repository = repository(&pool, &owner, connection, 2, "example/web").await;

    sqlx::query(
        "INSERT INTO github_named_keys
             (workspace_id, project_key, number, repository_id, kind, item, place)
         VALUES ($1, 'KEY', 12, $2, 'commit', 'abc', 'commit')",
    )
    .bind(owner.workspace_id)
    .bind(repository)
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO development_corrections
             (workspace_id, issue_id, source, repository, kind, item)
         VALUES ($1, $2, 'github', '2', 'commit', 'abc')",
    )
    .bind(owner.workspace_id)
    .bind(owner.issue_id)
    .execute(&pool)
    .await
    .unwrap();
    cleanup(&pool, &[owner]).await;
}

#[tokio::test]
async fn deleting_a_connection_removes_everything_but_corrections() {
    let pool = test_pool().await;
    let owner = fixture(&pool, "Owner").await;
    let app = test_router(pool.clone());
    let id = id_of(&connect(&app, &owner, "Example").await);
    let kept = id_of(&connect(&app, &owner, "Kept").await);
    let web = repository(&pool, &owner, id, 1, "example/web").await;
    let api = repository(&pool, &owner, kept, 2, "example/api").await;
    correction(&pool, &owner, "1").await;
    let path = format!("{}/{id}", base(&owner));

    let deleted = json_request(
        &app,
        &owner.token,
        Method::DELETE,
        &path,
        Value::Null,
        StatusCode::OK,
    )
    .await;
    assert_eq!(deleted, true);
    assert_eq!(stored(&pool, web).await, [0, 0, 0]);
    assert_eq!(deliveries(&pool, id, 1).await, []);
    assert_eq!(stored(&pool, api).await, [1, 1, 2]);
    assert_eq!(corrections(&pool, &owner).await, 1);
    let listed = list(&app, &owner).await;
    assert_eq!(listed["connections"].as_array().unwrap().len(), 1);
    assert_eq!(listed["connections"][0]["id"], kept.to_string());
    json_request(
        &app,
        &owner.token,
        Method::DELETE,
        &path,
        Value::Null,
        StatusCode::NOT_FOUND,
    )
    .await;

    cleanup(&pool, &[owner]).await;
}

#[tokio::test]
async fn deleting_the_workspace_removes_everything() {
    let pool = test_pool().await;
    let owner = fixture(&pool, "Owner").await;
    let app = test_router(pool.clone());
    let id = id_of(&connect(&app, &owner, "Example").await);
    let web = repository(&pool, &owner, id, 1, "example/web").await;
    correction(&pool, &owner, "1").await;

    sqlx::query("DELETE FROM workspaces WHERE id = $1")
        .bind(owner.workspace_id)
        .execute(&pool)
        .await
        .unwrap();

    assert_eq!(stored(&pool, web).await, [0, 0, 0]);
    assert_eq!(deliveries(&pool, id, 1).await, []);
    assert_eq!(corrections(&pool, &owner).await, 0);
    for sql in [
        "SELECT count(*) FROM github_connections WHERE workspace_id = $1",
        "SELECT count(*) FROM github_repositories WHERE workspace_id = $1",
    ] {
        assert_eq!(count(&pool, sql, owner.workspace_id).await, 0);
    }

    cleanup(&pool, &[owner]).await;
}

#[tokio::test]
async fn deleting_an_issue_removes_its_corrections() {
    let pool = test_pool().await;
    let owner = fixture(&pool, "Owner").await;
    correction(&pool, &owner, "1").await;
    assert_eq!(corrections(&pool, &owner).await, 1);

    sqlx::query("DELETE FROM issues WHERE id = $1")
        .bind(owner.issue_id)
        .execute(&pool)
        .await
        .unwrap();

    assert_eq!(corrections(&pool, &owner).await, 0);

    cleanup(&pool, &[owner]).await;
}

/// A second token of the fake.
const OTHER_TOKEN: &str = "github_pat_other_9876543210";

/// A workspace, its owner and an API that asks a fake GitHub with these repositories.
async fn with_github(repositories: &[(i64, &str)]) -> (PgPool, FakeGitHub, Router, Fixture) {
    let pool = test_pool().await;
    let github = FakeGitHub::start().await;
    for &(id, name) in repositories {
        github.add(Repository::new(id, name));
    }
    let mut config = test_config();
    config.github_api = github.url.clone();
    let app = test_router_with_config(pool.clone(), config);
    let owner = fixture(&pool, "Owner").await;
    (pool, github, app, owner)
}

async fn post(app: &Router, fx: &Fixture, path: &str, body: Value, expected: StatusCode) -> Value {
    let path = format!("{}{path}", base(fx));
    json_request(app, &fx.token, Method::POST, &path, body, expected).await
}

/// The status of an answer whose body is not read: a long one, or one that is not JSON.
async fn status_of(app: &Router, fx: &Fixture, path: &str, body: Value) -> StatusCode {
    let request = Request::builder()
        .method(Method::POST)
        .uri(format!("{}{path}", base(fx)))
        .header(header::AUTHORIZATION, format!("Bearer {}", fx.token))
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(body.to_string()))
        .unwrap();
    app.clone().oneshot(request).await.unwrap().status()
}

async fn connect_token(app: &Router, fx: &Fixture, name: &str) -> Value {
    let body = json!({"name": name, "webhook": false, "token": TOKEN});
    post(app, fx, "", body, StatusCode::OK).await
}

async fn put_token(
    app: &Router,
    fx: &Fixture,
    id: Uuid,
    token: &str,
    expected: StatusCode,
) -> Value {
    let path = format!("{}/{id}/token", base(fx));
    let body = json!({ "token": token });
    json_request(app, &fx.token, Method::PUT, &path, body, expected).await
}

async fn remove(app: &Router, fx: &Fixture, path: &str, expected: StatusCode) -> Value {
    let path = format!("{}/{path}", base(fx));
    json_request(app, &fx.token, Method::DELETE, &path, Value::Null, expected).await
}

async fn refresh(app: &Router, fx: &Fixture, id: Uuid, expected: StatusCode) -> Value {
    let path = format!("/{id}/repositories");
    post(app, fx, &path, Value::Null, expected).await
}

fn names(connection: &Value) -> Vec<&str> {
    connection["repositories"]
        .as_array()
        .unwrap()
        .iter()
        .map(|repository| repository["full_name"].as_str().unwrap())
        .collect()
}

fn named<'a>(connection: &'a Value, name: &str) -> &'a Value {
    connection["repositories"]
        .as_array()
        .unwrap()
        .iter()
        .find(|repository| repository["full_name"] == name)
        .unwrap_or_else(|| panic!("{name} in {connection}"))
}

async fn tick(app: &Router, fx: &Fixture, connection: &Value, name: &str, enabled: bool) -> Value {
    let path = format!(
        "{}/{}/repositories/{}",
        base(fx),
        connection["id"].as_str().unwrap(),
        named(connection, name)["id"].as_str().unwrap()
    );
    let body = json!({ "enabled": enabled });
    json_request(app, &fx.token, Method::PUT, &path, body, StatusCode::OK).await
}

async fn set(pool: &PgPool, connection: Uuid, assignments: &str) {
    let sql = format!("UPDATE github_repositories SET {assignments} WHERE connection_id = $1");
    sqlx::query(sqlx::AssertSqlSafe(sql))
        .bind(connection)
        .execute(pool)
        .await
        .unwrap();
}

/// Whether the repository is due now, and whether the token reads it.
async fn due(pool: &PgPool, fx: &Fixture, name: &str) -> (bool, bool) {
    sqlx::query_as(
        "SELECT COALESCE(next_sync_at <= NOW(), FALSE), node_id IS NOT NULL
         FROM github_repositories WHERE workspace_id = $1 AND full_name = $2",
    )
    .bind(fx.workspace_id)
    .bind(name)
    .fetch_one(pool)
    .await
    .unwrap()
}

/// Whether nothing is left of loading the repositories of the connection.
async fn sync_is_cleared(pool: &PgPool, connection: Uuid) -> bool {
    sqlx::query_scalar(
        "SELECT bool_and(next_sync_at IS NULL AND synced_at IS NULL AND sync_error IS NULL
             AND sync_attempts = 0 AND newest_at IS NULL AND history_from IS NULL
             AND history_cursor IS NULL AND history_done_at IS NULL AND history_loaded = 0
             AND history_restarts = 0
             AND branches_at IS NULL AND branches_pushed_at IS NULL AND branches_count IS NULL
             AND missed_at IS NULL)
         FROM github_repositories WHERE connection_id = $1",
    )
    .bind(connection)
    .fetch_one(pool)
    .await
    .unwrap()
}

const LOADED: &str = "next_sync_at = NOW() + INTERVAL '1 hour', synced_at = NOW(),
    sync_error = 'failed', sync_attempts = 3, newest_at = NOW(), history_from = NOW(),
    history_cursor = 'c', history_done_at = NOW(), history_loaded = 7, history_restarts = 1, branches_at = NOW(),
    branches_pushed_at = NOW(), branches_count = 2, missed_at = NOW()";

async fn sealed_token(pool: &PgPool, connection: Uuid) -> Option<String> {
    sqlx::query_scalar("SELECT access_token FROM github_connections WHERE id = $1")
        .bind(connection)
        .fetch_one(pool)
        .await
        .unwrap()
}

#[tokio::test]
async fn connecting_with_a_token_lists_its_repositories() {
    let (pool, github, app, owner) = with_github(&[(2, "example/web"), (1, "example/api")]).await;
    github.answer_next(
        Answer::json(json!({"login": "jane-doe"}))
            .header(
                "github-authentication-token-expiration",
                "2027-12-30 12:00:00 UTC",
            )
            .for_path("/user"),
    );

    let body = json!({"name": "Example", "webhook": false, "token": format!(" {TOKEN}\n")});
    let created = post(&app, &owner, "", body, StatusCode::OK).await;

    assert_eq!(created["webhook_url"], Value::Null);
    assert_eq!(created["secret"], Value::Null);
    let connection = &created["connection"];
    assert_eq!(connection["webhook"], false);
    assert_eq!(connection["secret_readable"], true);
    assert_eq!(connection["history_months"], 12);
    assert_eq!(connection["elsewhere"], json!([]));
    assert_eq!(
        connection["token"],
        json!({"login": "jane-doe", "kind": "fine_grained", "expires_at": "2027-12-30T12:00:00Z",
               "readable": true, "error": null, "paused_until": null})
    );
    assert_eq!(names(connection), ["example/api", "example/web"]);
    let web = named(connection, "example/web");
    assert_eq!(web["enabled"], false);
    assert_eq!(web["private"], true);
    assert_eq!(web["url"], "https://github.com/example/web");
    assert_eq!(web["default_branch"], "main");
    assert_eq!(web["sync"], Value::Null);
    assert_eq!(due(&pool, &owner, "example/web").await, (false, true));

    let id = id_of(&created);
    let sealed = sealed_token(&pool, id).await.unwrap();
    let key = test_config().secrets_key.unwrap();
    let context = format!("github_connections:{id}:access_token");
    assert_eq!(key.open(&sealed, &context).unwrap(), TOKEN);
    let listed: bool = sqlx::query_scalar(
        "SELECT listed_at IS NOT NULL AND webhook_secret IS NULL
         FROM github_connections WHERE id = $1",
    )
    .bind(id)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert!(listed);
    let asked: Vec<String> = github.asked().into_iter().map(|asked| asked.path).collect();
    assert_eq!(asked, ["/user", "/user/repos"]);
    assert_eq!(list(&app, &owner).await["connections"], json!([connection]));

    cleanup(&pool, &[owner]).await;
}

#[tokio::test]
async fn a_token_and_a_webhook_go_together() {
    let (pool, _github, app, owner) = with_github(&[]).await;

    let body = json!({"name": "Example", "token": TOKEN, "history_months": null});
    let created = post(&app, &owner, "", body, StatusCode::OK).await;

    assert_eq!(created["secret"].as_str().unwrap().len(), 64);
    assert!(created["webhook_url"].is_string());
    let connection = &created["connection"];
    assert_eq!(connection["webhook"], true);
    assert_eq!(connection["history_months"], Value::Null);
    assert_eq!(connection["token"]["login"], "jane-doe");
    assert_eq!(connection["token"]["expires_at"], Value::Null);
    // A token that waits for approval may read nothing yet.
    assert_eq!(connection["repositories"], json!([]));

    cleanup(&pool, &[owner]).await;
}

#[tokio::test]
async fn what_needs_no_github_is_refused_without_asking_it() {
    let (pool, github, app, owner) = with_github(&[]).await;

    let other_form = "Use an access token of GitHub: a fine-grained one starts with \
                      github_pat_, a classic one with ghp_";
    let months = "History must be 3 or 12 months, or everything";
    for (body, message) in [
        (
            json!({"name": "Example", "webhook": false}),
            "Choose a webhook, an access token or both",
        ),
        (
            json!({"name": "Example", "token": "gho_0123456789"}),
            other_form,
        ),
        (
            json!({"name": "Example", "token": "github_pat_"}),
            other_form,
        ),
        (
            json!({"name": "Example", "token": "github_pat_ab cd"}),
            other_form,
        ),
        (
            json!({"name": "Example", "token": format!("github_pat_{}", "a".repeat(250))}),
            other_form,
        ),
        (
            json!({"name": "Example", "token": TOKEN, "history_months": 6}),
            months,
        ),
    ] {
        let refused = post(&app, &owner, "", body, StatusCode::BAD_REQUEST).await;
        assert_eq!(refused["error"]["message"], message);
    }
    assert_eq!(list(&app, &owner).await["connections"], json!([]));

    let id = id_of(&connect(&app, &owner, "Example").await);
    let refused = put_token(&app, &owner, id, "ghs_0123456789", StatusCode::BAD_REQUEST).await;
    assert_eq!(refused["error"]["message"], other_form);
    let load = format!("/{id}/load");
    let body = json!({"history_months": 1});
    let refused = post(&app, &owner, &load, body, StatusCode::BAD_REQUEST).await;
    assert_eq!(refused["error"]["message"], months);
    let status = status_of(&app, &owner, &load, json!({})).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    let unknown = Uuid::new_v4();
    put_token(&app, &owner, unknown, TOKEN, StatusCode::NOT_FOUND).await;

    let mut config = test_config();
    config.secrets_key = None;
    config.github_api = github.url.clone();
    let keyless = test_router_with_config(pool.clone(), config);
    let body = json!({"name": "Second", "webhook": false, "token": TOKEN});
    let refused = post(&keyless, &owner, "", body, StatusCode::CONFLICT).await;
    let message = refused["error"]["message"].as_str().unwrap();
    assert!(message.contains("SECRETS_ENCRYPTION_KEY"), "{message}");
    put_token(&keyless, &owner, id, TOKEN, StatusCode::CONFLICT).await;

    assert_eq!(github.asked().len(), 0);

    cleanup(&pool, &[owner]).await;
}

#[tokio::test]
async fn what_github_does_not_answer_stores_nothing() {
    let (pool, github, app, owner) = with_github(&[(1, "example/web")]).await;
    let id = id_of(&connect(&app, &owner, "Example").await);

    let refused = "GitHub refused this token";
    let waits = "GitHub asks to wait; try again later";
    let silent = "GitHub does not answer; try again later";
    let unread = "GitHub's answer cannot be read; try again later";
    for (answer, status, message) in [
        (Answer::status(401), StatusCode::BAD_REQUEST, refused),
        (
            Answer::status(403).body("Resource not accessible"),
            StatusCode::BAD_REQUEST,
            refused,
        ),
        (
            Answer::status(429).header("retry-after", 30),
            StatusCode::SERVICE_UNAVAILABLE,
            waits,
        ),
        (
            Answer::status(502).body("secret text of GitHub"),
            StatusCode::SERVICE_UNAVAILABLE,
            silent,
        ),
        (
            Answer::status(200).body("secret text of GitHub"),
            StatusCode::SERVICE_UNAVAILABLE,
            unread,
        ),
    ] {
        for path in ["/user", "/user/repos"] {
            github.answer_next(answer.clone().for_path(path));
            let body = json!({"name": "Second", "webhook": false, "token": TOKEN});
            let answered = post(&app, &owner, "", body, status).await;
            assert_eq!(answered["error"]["message"], message);
            github.answer_next(answer.clone().for_path(path));
            let answered = put_token(&app, &owner, id, TOKEN, status).await;
            assert_eq!(answered["error"]["message"], message);
        }
    }
    let listed = list(&app, &owner).await;
    assert_eq!(listed["connections"].as_array().unwrap().len(), 1);
    assert_eq!(listed["connections"][0]["token"], Value::Null);
    assert_eq!(listed["connections"][0]["repositories"], json!([]));

    cleanup(&pool, &[owner]).await;
}

#[tokio::test]
async fn a_repository_of_another_connection_is_named_elsewhere() {
    let (pool, github, app, owner) = with_github(&[(2, "example/web"), (1, "example/api")]).await;
    let first = id_of(&connect_token(&app, &owner, "First").await);
    github.add(Repository::new(3, "example/docs"));

    let second = connect_token(&app, &owner, "Second").await;
    let connection = &second["connection"];
    assert_eq!(names(connection), ["example/docs"]);
    assert_eq!(
        connection["elsewhere"],
        json!(["example/api", "example/web"])
    );
    let listed = list(&app, &owner).await;
    assert_eq!(
        names(&listed["connections"][0]),
        ["example/api", "example/web"]
    );
    assert_eq!(listed["connections"][0]["id"], first.to_string());

    // Once it is free, it comes over.
    remove(&app, &owner, &first.to_string(), StatusCode::OK).await;
    let refreshed = refresh(&app, &owner, id_of(&second), StatusCode::OK).await;
    assert_eq!(refreshed["elsewhere"], json!([]));
    assert_eq!(
        names(&refreshed),
        ["example/api", "example/docs", "example/web"]
    );

    cleanup(&pool, &[owner]).await;
}

#[tokio::test]
async fn the_list_of_repositories_is_read_again() {
    let (pool, github, app, owner) = with_github(&[
        (1, "example/kept"),
        (2, "example/lost-ticked"),
        (3, "example/lost"),
        (4, "example/renamed"),
    ])
    .await;
    let created = connect_token(&app, &owner, "Example").await;
    let (id, connection) = (id_of(&created), &created["connection"]);
    tick(&app, &owner, connection, "example/kept", true).await;
    tick(&app, &owner, connection, "example/lost-ticked", true).await;
    set(
        &pool,
        id,
        "next_sync_at = NOW() + INTERVAL '1 hour', sync_attempts = 2",
    )
    .await;
    github.remove(2);
    github.remove(3);
    github.change(4, |repository| {
        repository.full_name = "example/new-name".into();
        repository.url = "https://github.com/example/new-name".into();
        repository.private = false;
        repository.default_branch = "develop".into();
    });
    github.add(Repository::new(5, "example/new"));

    let refreshed = refresh(&app, &owner, id, StatusCode::OK).await;

    assert_eq!(
        names(&refreshed),
        [
            "example/kept",
            "example/lost-ticked",
            "example/new",
            "example/new-name"
        ]
    );
    assert_eq!(named(&refreshed, "example/new")["enabled"], false);
    let renamed = named(&refreshed, "example/new-name");
    assert_eq!(renamed["private"], false);
    assert_eq!(renamed["default_branch"], "develop");
    assert_eq!(renamed["url"], "https://github.com/example/new-name");
    let lost = named(&refreshed, "example/lost-ticked");
    assert_eq!(lost["enabled"], true);
    assert_eq!(lost["sync"], Value::Null);
    assert_eq!(
        due(&pool, &owner, "example/lost-ticked").await,
        (false, false)
    );
    // Reading the list changes nothing about when a repository that stays is asked.
    assert_eq!(due(&pool, &owner, "example/kept").await, (false, true));

    // Granted again, it is due at once.
    github.add(Repository::new(2, "example/lost-ticked"));
    refresh(&app, &owner, id, StatusCode::OK).await;
    assert_eq!(
        due(&pool, &owner, "example/lost-ticked").await,
        (true, true)
    );

    cleanup(&pool, &[owner]).await;
}

#[tokio::test]
async fn with_a_webhook_a_repository_that_the_token_loses_stays() {
    let (pool, github, app, owner) = with_github(&[(1, "example/web")]).await;
    let body = json!({"name": "Example", "token": TOKEN});
    let created = post(&app, &owner, "", body, StatusCode::OK).await;
    github.remove(1);

    let refreshed = refresh(&app, &owner, id_of(&created), StatusCode::OK).await;

    assert_eq!(names(&refreshed), ["example/web"]);
    assert_eq!(due(&pool, &owner, "example/web").await, (false, false));

    cleanup(&pool, &[owner]).await;
}

#[tokio::test]
async fn a_long_list_is_stored() {
    let (pool, github, app, owner) = with_github(&[]).await;
    for id in 1..=2500 {
        github.add(Repository::new(id, &format!("example/repo-{id:05}")));
    }
    let count_of = "SELECT count(*) FROM github_repositories WHERE connection_id = $1
         AND node_id IS NOT NULL";

    let body = json!({"name": "Example", "webhook": false, "token": TOKEN});
    assert_eq!(status_of(&app, &owner, "", body).await, StatusCode::OK);
    let id: Uuid = sqlx::query_scalar("SELECT id FROM github_connections WHERE workspace_id = $1")
        .bind(owner.workspace_id)
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(count(&pool, count_of, id).await, 2500);

    for repository in 1..=2000 {
        github.remove(repository);
    }
    let path = format!("/{id}/repositories");
    let status = status_of(&app, &owner, &path, Value::Null).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(count(&pool, count_of, id).await, 500);

    cleanup(&pool, &[owner]).await;
}

#[tokio::test]
async fn ticking_makes_a_repository_due_and_unticking_clears_what_was_loaded() {
    let (pool, _github, app, owner) = with_github(&[(1, "example/web")]).await;
    let created = connect_token(&app, &owner, "Example").await;
    let (id, connection) = (id_of(&created), &created["connection"]);

    let ticked = tick(&app, &owner, connection, "example/web", true).await;
    assert_eq!(
        ticked["sync"],
        json!({"state": "waiting", "error": null, "loaded": 0, "synced_at": null,
               "history_from": null})
    );
    assert_eq!(due(&pool, &owner, "example/web").await, (true, true));

    set(&pool, id, LOADED).await;
    let unticked = tick(&app, &owner, connection, "example/web", false).await;
    assert_eq!(unticked["sync"], Value::Null);
    assert!(sync_is_cleared(&pool, id).await);
    assert_eq!(due(&pool, &owner, "example/web").await, (false, true));

    cleanup(&pool, &[owner]).await;
}

#[tokio::test]
async fn a_repository_shows_how_far_it_is_loaded() {
    let (pool, _github, app, owner) = with_github(&[(1, "example/web")]).await;
    let created = connect_token(&app, &owner, "Example").await;
    let (id, connection) = (id_of(&created), &created["connection"]);
    tick(&app, &owner, connection, "example/web", true).await;

    let at = "2026-12-01T10:00:00Z";
    for (assignments, expected) in [
        (
            "history_loaded = 50",
            json!({"state": "loading", "error": null, "loaded": 50, "synced_at": null,
                   "history_from": null}),
        ),
        (
            "history_loaded = 0, synced_at = '2026-12-01T10:00:00Z'",
            json!({"state": "loading", "error": null, "loaded": 0, "synced_at": at,
                   "history_from": null}),
        ),
        (
            "history_done_at = '2026-12-01T09:00:00Z', history_from = '2026-12-01T10:00:00Z'",
            json!({"state": "ready", "error": null, "loaded": 0, "synced_at": at,
                   "history_from": at}),
        ),
        (
            "sync_error = 'contents'",
            json!({"state": "error", "error": "contents", "loaded": 0, "synced_at": at,
                   "history_from": at}),
        ),
    ] {
        set(&pool, id, assignments).await;
        let listed = list(&app, &owner).await;
        let web = named(&listed["connections"][0], "example/web");
        assert_eq!(web["sync"], expected, "{assignments}");
    }

    sqlx::query("UPDATE github_connections SET token_error = 'refused' WHERE id = $1")
        .bind(id)
        .execute(&pool)
        .await
        .unwrap();
    let listed = list(&app, &owner).await;
    assert_eq!(listed["connections"][0]["token"]["error"], "refused");
    // A list that GitHub gives shows that it accepts the token.
    let refreshed = refresh(&app, &owner, id, StatusCode::OK).await;
    assert_eq!(refreshed["token"]["error"], Value::Null);

    cleanup(&pool, &[owner]).await;
}

#[tokio::test]
async fn loading_again_starts_the_history_over_and_keeps_the_data() {
    let (pool, _github, app, owner) = with_github(&[(1, "example/web"), (2, "example/api")]).await;
    let created = connect_token(&app, &owner, "Example").await;
    let (id, connection) = (id_of(&created), &created["connection"]);
    tick(&app, &owner, connection, "example/web", true).await;
    let web: Uuid = named(connection, "example/web")["id"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap();
    sqlx::query("INSERT INTO github_branches (repository_id, name) VALUES ($1, 'KEY-12')")
        .bind(web)
        .execute(&pool)
        .await
        .unwrap();
    set(&pool, id, LOADED).await;

    let load = format!("/{id}/load");
    let body = json!({"history_months": 3});
    let loading = post(&app, &owner, &load, body, StatusCode::OK).await;

    assert_eq!(loading["history_months"], 3);
    let sync = &named(&loading, "example/web")["sync"];
    assert_eq!(sync["state"], "loading");
    assert_eq!(sync["loaded"], 0);
    assert_eq!(sync["history_from"], Value::Null);
    let reset: bool = sqlx::query_scalar(
        "SELECT history_cursor IS NULL AND newest_at IS NULL AND history_done_at IS NULL
             AND sync_error IS NULL AND sync_attempts = 0
         FROM github_repositories WHERE id = $1",
    )
    .bind(web)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert!(reset);
    assert_eq!(due(&pool, &owner, "example/web").await, (true, true));
    // One that is not ticked is not asked.
    assert!(!due(&pool, &owner, "example/api").await.0);
    assert_eq!(stored(&pool, web).await, [1, 0, 0]);

    let body = json!({"history_months": null});
    let everything = post(&app, &owner, &load, body, StatusCode::OK).await;
    assert_eq!(everything["history_months"], Value::Null);
    let hooked = id_of(&connect(&app, &owner, "Hooked").await);
    let body = json!({"history_months": 3});
    let load = format!("/{hooked}/load");
    let refused = post(&app, &owner, &load, body, StatusCode::CONFLICT).await;
    assert_eq!(
        refused["error"]["message"],
        "This connection has no access token"
    );
    refresh(&app, &owner, hooked, StatusCode::CONFLICT).await;

    cleanup(&pool, &[owner]).await;
}

#[tokio::test]
async fn a_token_is_added_to_a_webhook_and_replaced() {
    let (pool, github, app, owner) = with_github(&[(1, "example/web")]).await;
    let id = id_of(&connect(&app, &owner, "Example").await);
    let web = repository(&pool, &owner, id, 1, "example/web").await;

    let added = put_token(&app, &owner, id, TOKEN, StatusCode::OK).await;
    assert_eq!(added["webhook"], true);
    assert_eq!(added["token"]["login"], "jane-doe");
    assert_eq!(named(&added, "example/web")["sync"]["state"], "waiting");
    assert_eq!(due(&pool, &owner, "example/web").await, (true, true));

    set(&pool, id, LOADED).await;
    sqlx::query(
        "UPDATE github_connections SET token_error = 'refused', paused_until = NOW()
         WHERE id = $1",
    )
    .bind(id)
    .execute(&pool)
    .await
    .unwrap();
    let before = sealed_token(&pool, id).await;
    github.accept(OTHER_TOKEN);
    let replaced = put_token(&app, &owner, id, OTHER_TOKEN, StatusCode::OK).await;

    assert_eq!(replaced["token"]["error"], Value::Null);
    assert_ne!(sealed_token(&pool, id).await, before);
    // What was loaded stays; the repository is asked at once.
    assert_eq!(named(&replaced, "example/web")["sync"]["state"], "ready");
    assert_eq!(named(&replaced, "example/web")["sync"]["loaded"], 7);
    assert_eq!(due(&pool, &owner, "example/web").await, (true, true));
    assert_eq!(stored(&pool, web).await, [1, 1, 2]);
    let unpaused: bool =
        sqlx::query_scalar("SELECT paused_until IS NULL FROM github_connections WHERE id = $1")
            .bind(id)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert!(unpaused);

    cleanup(&pool, &[owner]).await;
}

#[tokio::test]
async fn a_token_or_a_webhook_is_removed_while_the_other_stays() {
    let (pool, _github, app, owner) = with_github(&[(1, "example/web")]).await;
    let hooked = id_of(&connect(&app, &owner, "Hooked").await);
    let refused = remove(
        &app,
        &owner,
        &format!("{hooked}/webhook"),
        StatusCode::CONFLICT,
    )
    .await;
    assert_eq!(
        refused["error"]["message"],
        "This connection has no access token: disconnect it instead"
    );
    remove(&app, &owner, &hooked.to_string(), StatusCode::OK).await;

    let created = connect_token(&app, &owner, "Example").await;
    let (id, connection) = (id_of(&created), &created["connection"]);
    let (token_path, webhook_path) = (format!("{id}/token"), format!("{id}/webhook"));
    let refused = remove(&app, &owner, &token_path, StatusCode::CONFLICT).await;
    assert_eq!(
        refused["error"]["message"],
        "This connection has no webhook: disconnect it instead"
    );
    tick(&app, &owner, connection, "example/web", true).await;
    let web: Uuid = named(connection, "example/web")["id"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap();
    sqlx::query("INSERT INTO github_branches (repository_id, name) VALUES ($1, 'KEY-12')")
        .bind(web)
        .execute(&pool)
        .await
        .unwrap();

    // A new secret gives a connection a webhook.
    let secret = format!("/{id}/secret");
    let renewed = post(&app, &owner, &secret, Value::Null, StatusCode::OK).await;
    assert_eq!(renewed["connection"]["webhook"], true);
    let unhooked = remove(&app, &owner, &webhook_path, StatusCode::OK).await;
    assert_eq!(unhooked["webhook"], false);
    assert_eq!(unhooked["secret_readable"], true);
    assert_eq!(unhooked["token"]["login"], "jane-doe");

    post(&app, &owner, &secret, Value::Null, StatusCode::OK).await;
    set(&pool, id, LOADED).await;
    sqlx::query(
        "UPDATE github_connections SET token_error = 'refused', elsewhere = '[\"a/b\"]'
         WHERE id = $1",
    )
    .bind(id)
    .execute(&pool)
    .await
    .unwrap();
    let without = remove(&app, &owner, &token_path, StatusCode::OK).await;

    assert_eq!(without["webhook"], true);
    assert_eq!(without["token"], Value::Null);
    assert_eq!(without["elsewhere"], json!([]));
    assert_eq!(named(&without, "example/web")["enabled"], true);
    assert_eq!(named(&without, "example/web")["sync"], Value::Null);
    assert!(sync_is_cleared(&pool, id).await);
    assert_eq!(due(&pool, &owner, "example/web").await, (false, false));
    assert_eq!(stored(&pool, web).await, [1, 0, 0]);
    assert_eq!(sealed_token(&pool, id).await, None);

    cleanup(&pool, &[owner]).await;
}

/// A list of one repository as GitHub gives it.
fn list_of(id: i64, name: &str) -> Answer {
    Answer::json(json!([{
        "id": id, "node_id": format!("R_{id}"), "full_name": name, "private": true,
        "default_branch": "main", "html_url": format!("https://github.com/{name}")
    }]))
}

/// Sends the request and returns once the fake was asked for the list, which it answers late
/// with `answer`.
#[allow(clippy::too_many_arguments)]
async fn during_the_list(
    github: &FakeGitHub,
    answer: Answer,
    app: &Router,
    fx: &Fixture,
    method: Method,
    path: String,
    body: Value,
    expected: StatusCode,
) -> tokio::task::JoinHandle<Value> {
    github.answer_next(answer.for_path("/user/repos").delay(Duration::from_secs(1)));
    let listings = |github: &FakeGitHub| {
        let asked = github.asked();
        asked
            .iter()
            .filter(|asked| asked.path == "/user/repos")
            .count()
    };
    let before = listings(github);
    let (app, token) = (app.clone(), fx.token.clone());
    let path = format!("{}/{path}", base(fx));
    let request =
        tokio::spawn(
            async move { json_request(&app, &token, method, &path, body, expected).await },
        );
    while listings(github) == before {
        assert!(!request.is_finished(), "the list was never asked for");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    request
}

#[tokio::test]
async fn a_list_read_with_a_former_token_is_not_stored() {
    let (pool, github, app, owner) = with_github(&[(1, "example/web")]).await;
    github.accept(OTHER_TOKEN);
    let body = json!({"name": "Example", "token": TOKEN});
    let id = id_of(&post(&app, &owner, "", body, StatusCode::OK).await);
    let changed = "The access token was changed meanwhile; try again";

    for replace in [true, false] {
        put_token(&app, &owner, id, TOKEN, StatusCode::OK).await;
        let path = format!("{id}/repositories");
        let listing = during_the_list(
            &github,
            list_of(9, "example/late"),
            &app,
            &owner,
            Method::POST,
            path,
            Value::Null,
            StatusCode::CONFLICT,
        )
        .await;
        if replace {
            put_token(&app, &owner, id, OTHER_TOKEN, StatusCode::OK).await;
        } else {
            remove(&app, &owner, &format!("{id}/token"), StatusCode::OK).await;
        }
        assert_eq!(listing.await.unwrap()["error"]["message"], changed);
        let listed = list(&app, &owner).await;
        assert_eq!(names(&listed["connections"][0]), ["example/web"]);
    }

    cleanup(&pool, &[owner]).await;
}

#[tokio::test]
async fn disconnecting_while_github_is_asked_stores_nothing() {
    let (pool, github, app, owner) = with_github(&[(1, "example/web")]).await;

    for (method, path, body) in [
        (Method::POST, "repositories", Value::Null),
        (Method::PUT, "token", json!({ "token": TOKEN })),
    ] {
        let id = id_of(&connect_token(&app, &owner, "Example").await);
        let listing = during_the_list(
            &github,
            list_of(9, "example/late"),
            &app,
            &owner,
            method,
            format!("{id}/{path}"),
            body,
            StatusCode::NOT_FOUND,
        )
        .await;
        // Nothing is locked while GitHub is asked.
        remove(&app, &owner, &id.to_string(), StatusCode::OK).await;
        listing.await.unwrap();
        assert_eq!(list(&app, &owner).await["connections"], json!([]));
    }

    cleanup(&pool, &[owner]).await;
}

#[tokio::test]
async fn a_token_that_cannot_be_opened_is_not_readable() {
    let (pool, github, app, owner) = with_github(&[(1, "example/web")]).await;
    let id = id_of(&connect_token(&app, &owner, "Example").await);
    let other_key = SecretsKey::parse("AAECAwQFBgcICQoLDA0ODxAREhMUFRYXGBkaGxwdHh8=").unwrap();
    let asked = github.asked().len();

    for key in [None, Some(other_key)] {
        let mut config = test_config();
        config.secrets_key = key;
        config.github_api = github.url.clone();
        let app = test_router_with_config(pool.clone(), config);
        let listed = list(&app, &owner).await;
        assert_eq!(listed["connections"][0]["token"]["readable"], false);
        assert_eq!(listed["connections"][0]["token"]["kind"], Value::Null);
        assert_eq!(listed["connections"][0]["secret_readable"], true);
        refresh(&app, &owner, id, StatusCode::CONFLICT).await;
    }
    assert_eq!(github.asked().len(), asked);

    cleanup(&pool, &[owner]).await;
}

#[tokio::test]
async fn the_token_is_never_in_an_answer_or_a_log() {
    let log = Log::default();
    let _guard = log.capture(tracing::Level::TRACE);
    let (pool, github, app, owner) = with_github(&[(1, "example/web")]).await;
    let classic = "ghp_classic0123456789";
    let mut answers = Vec::new();

    let created = connect_token(&app, &owner, "Example").await;
    let id = id_of(&created);
    answers.push(created);
    answers.push(put_token(&app, &owner, id, TOKEN, StatusCode::OK).await);
    github.accept(classic);
    answers.push(put_token(&app, &owner, id, classic, StatusCode::OK).await);
    answers.push(refresh(&app, &owner, id, StatusCode::OK).await);
    github.answer_next(Answer::status(401).body(TOKEN));
    answers.push(refresh(&app, &owner, id, StatusCode::BAD_REQUEST).await);
    let body = json!({"history_months": 12});
    let load = format!("/{id}/load");
    answers.push(post(&app, &owner, &load, body, StatusCode::OK).await);
    answers.push(list(&app, &owner).await);
    let sealed = sealed_token(&pool, id).await.unwrap();

    for answer in answers {
        let text = answer.to_string();
        for secret in ["github_pat_", "ghp_", &sealed] {
            assert!(!text.contains(secret), "{text}");
        }
    }
    tracing::info!("the log is captured");
    assert_eq!(log.lines_with("the log is captured").len(), 1);
    for secret in ["github_pat_", "ghp_", &sealed] {
        assert_eq!(log.lines_with(secret), Vec::<String>::new());
    }

    cleanup(&pool, &[owner]).await;
}

#[tokio::test]
async fn a_member_may_not_manage_a_token() {
    let (pool, github, app, owner) = with_github(&[(1, "example/web")]).await;
    let body = json!({"name": "Example", "token": TOKEN});
    let id = id_of(&post(&app, &owner, "", body, StatusCode::OK).await);
    let member = fixture(&pool, "Owner").await;
    sqlx::query("INSERT INTO workspace_members(workspace_id,user_id,role) VALUES($1,$2,'Member')")
        .bind(owner.workspace_id)
        .bind(member.user_id)
        .execute(&pool)
        .await
        .unwrap();
    let other = fixture(&pool, "Owner").await;
    let asked = github.asked().len();
    let before = list(&app, &owner).await;

    let addresses = |base: String| {
        [
            (
                Method::PUT,
                format!("{base}/{id}/token"),
                json!({"token": TOKEN}),
            ),
            (Method::DELETE, format!("{base}/{id}/token"), Value::Null),
            (Method::DELETE, format!("{base}/{id}/webhook"), Value::Null),
            (
                Method::POST,
                format!("{base}/{id}/repositories"),
                Value::Null,
            ),
            (
                Method::POST,
                format!("{base}/{id}/load"),
                json!({"history_months": 3}),
            ),
        ]
    };
    for (method, path, body) in addresses(base(&owner)) {
        json_request(
            &app,
            &member.token,
            method,
            &path,
            body,
            StatusCode::FORBIDDEN,
        )
        .await;
    }
    // Below a workspace of one's own, their connection is not found.
    for (method, path, body) in addresses(base(&other)) {
        json_request(
            &app,
            &other.token,
            method,
            &path,
            body,
            StatusCode::NOT_FOUND,
        )
        .await;
    }
    assert_eq!(github.asked().len(), asked);
    assert_eq!(list(&app, &owner).await, before);

    cleanup(&pool, &[owner, member, other]).await;
}

/// A classic token of the fake.
const CLASSIC_TOKEN: &str = "ghp_0123456789abcdef";

const WAITS: &str = "GitHub asks to wait; try again later";

async fn pause(pool: &PgPool, connection: Uuid, until: Option<DateTime<Utc>>) {
    sqlx::query("UPDATE github_connections SET paused_until = $2 WHERE id = $1")
        .bind(connection)
        .bind(until)
        .execute(pool)
        .await
        .unwrap();
}

/// How many seconds the pause of the connection lasts from now, and its token error.
async fn state_of(pool: &PgPool, connection: Uuid) -> (Option<i64>, Option<String>) {
    let (until, error): (Option<DateTime<Utc>>, Option<String>) =
        sqlx::query_as("SELECT paused_until, token_error FROM github_connections WHERE id = $1")
            .bind(connection)
            .fetch_one(pool)
            .await
            .unwrap();
    (until.map(|until| (until - Utc::now()).num_seconds()), error)
}

#[tokio::test]
async fn a_classic_token_is_accepted() {
    let (pool, github, app, owner) = with_github(&[(1, "example/web")]).await;
    github.accept(CLASSIC_TOKEN);

    let body = json!({"name": "Example", "webhook": false, "token": CLASSIC_TOKEN});
    let created = post(&app, &owner, "", body, StatusCode::OK).await;
    assert_eq!(created["connection"]["token"]["kind"], "classic");
    assert_eq!(names(&created["connection"]), ["example/web"]);
    let id = id_of(&created);

    let replaced = put_token(&app, &owner, id, TOKEN, StatusCode::OK).await;
    assert_eq!(replaced["token"]["kind"], "fine_grained");
    let replaced = put_token(&app, &owner, id, CLASSIC_TOKEN, StatusCode::OK).await;
    assert_eq!(replaced["token"]["kind"], "classic");
    assert!(!replaced.to_string().contains("ghp_"));

    cleanup(&pool, &[owner]).await;
}

#[tokio::test]
async fn a_body_of_another_shape_is_not_quoted() {
    let (pool, github, app, owner) = with_github(&[]).await;
    let id = id_of(&connect(&app, &owner, "Example").await);
    let send = |method: Method, path: String, kind: &'static str, body: String| {
        let request = Request::builder()
            .method(method)
            .uri(format!("{}{path}", base(&owner)))
            .header(header::AUTHORIZATION, format!("Bearer {}", owner.token))
            .header(header::CONTENT_TYPE, kind)
            .body(Body::from(body))
            .unwrap();
        let app = app.clone();
        async move {
            let response = app.oneshot(request).await.unwrap();
            let status = response.status();
            let body = axum::body::to_bytes(response.into_body(), 64 * 1024)
                .await
                .unwrap();
            (status, String::from_utf8_lossy(&body).into_owned())
        }
    };
    let token_path = format!("/{id}/token");
    let json_kind = "application/json";

    for (method, path, kind, body) in [
        // The token where something else belongs, which axum's message would quote.
        (
            Method::POST,
            String::new(),
            json_kind,
            json!({"name": "a", "webhook": TOKEN}).to_string(),
        ),
        (
            Method::POST,
            String::new(),
            json_kind,
            json!({"name": "a", "history_months": TOKEN}).to_string(),
        ),
        (
            Method::POST,
            String::new(),
            json_kind,
            json!(TOKEN).to_string(),
        ),
        (
            Method::PUT,
            token_path.clone(),
            json_kind,
            json!(TOKEN).to_string(),
        ),
        (
            Method::PUT,
            token_path.clone(),
            json_kind,
            format!("{{\"token\": {TOKEN}}}"),
        ),
        (
            Method::PUT,
            token_path.clone(),
            "text/plain",
            TOKEN.to_string(),
        ),
    ] {
        let (status, answer) = send(method, path, kind, body).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{answer}");
        let answer: Value = serde_json::from_str(&answer).expect(&answer);
        assert_eq!(
            answer["error"]["message"],
            "The request is not in the form that this address expects"
        );
    }
    assert_eq!(github.asked().len(), 0);

    cleanup(&pool, &[owner]).await;
}

#[tokio::test]
async fn a_limit_pauses_the_refresh_but_not_a_new_token() {
    let (pool, github, app, owner) = with_github(&[(1, "example/web")]).await;
    github.accept(OTHER_TOKEN);
    let id = id_of(&connect_token(&app, &owner, "Example").await);
    let limit = |seconds: u32| Answer::status(429).header("retry-after", seconds);
    let paused_for = |seconds: std::ops::RangeInclusive<i64>| {
        let pool = pool.clone();
        async move {
            let (until, _) = state_of(&pool, id).await;
            assert!(seconds.contains(&until.unwrap()), "{until:?}");
        }
    };

    github.answer_next(limit(600).for_path("/user/repos"));
    let limited = refresh(&app, &owner, id, StatusCode::SERVICE_UNAVAILABLE).await;
    assert_eq!(limited["error"]["message"], WAITS);
    paused_for(590..=600).await;
    let asked = github.asked().len();
    let refused = refresh(&app, &owner, id, StatusCode::SERVICE_UNAVAILABLE).await;
    assert_eq!(refused["error"]["message"], WAITS);
    assert_eq!(github.asked().len(), asked);

    // A new token is asked about during the pause; a limit for it stores nothing.
    let sealed = sealed_token(&pool, id).await;
    github.answer_next(limit(3000).for_path("/user"));
    let limited = put_token(
        &app,
        &owner,
        id,
        OTHER_TOKEN,
        StatusCode::SERVICE_UNAVAILABLE,
    )
    .await;
    assert_eq!(limited["error"]["message"], WAITS);
    assert_eq!(sealed_token(&pool, id).await, sealed);
    paused_for(590..=600).await;

    put_token(&app, &owner, id, OTHER_TOKEN, StatusCode::OK).await;
    assert_eq!(state_of(&pool, id).await, (None, None));

    // A pause that is over refuses nothing.
    pause(&pool, id, Some(Utc::now() - chrono::TimeDelta::seconds(1))).await;
    refresh(&app, &owner, id, StatusCode::OK).await;

    cleanup(&pool, &[owner]).await;
}

#[tokio::test]
async fn a_refused_refresh_is_noted_on_the_connection() {
    let (pool, github, app, owner) = with_github(&[(1, "example/web")]).await;
    let id = id_of(&connect_token(&app, &owner, "Example").await);

    // A new token that is refused says nothing about the stored one.
    put_token(&app, &owner, id, OTHER_TOKEN, StatusCode::BAD_REQUEST).await;
    assert_eq!(state_of(&pool, id).await, (None, None));

    github.answer_next(Answer::status(401).for_path("/user/repos"));
    refresh(&app, &owner, id, StatusCode::BAD_REQUEST).await;
    let listed = list(&app, &owner).await;
    assert_eq!(listed["connections"][0]["token"]["error"], "refused");

    cleanup(&pool, &[owner]).await;
}

#[tokio::test]
async fn what_github_says_about_a_former_token_is_not_noted() {
    let (pool, github, app, owner) = with_github(&[(1, "example/web")]).await;
    github.accept(OTHER_TOKEN);
    let id = id_of(&connect_token(&app, &owner, "Example").await);

    for (answer, status) in [
        (Answer::status(401), StatusCode::BAD_REQUEST),
        (
            Answer::status(429).header("retry-after", 600),
            StatusCode::SERVICE_UNAVAILABLE,
        ),
    ] {
        put_token(&app, &owner, id, TOKEN, StatusCode::OK).await;
        let path = format!("{id}/repositories");
        let listing = during_the_list(
            &github,
            answer,
            &app,
            &owner,
            Method::POST,
            path,
            Value::Null,
            status,
        )
        .await;
        put_token(&app, &owner, id, OTHER_TOKEN, StatusCode::OK).await;
        listing.await.unwrap();
        assert_eq!(state_of(&pool, id).await, (None, None));
    }

    cleanup(&pool, &[owner]).await;
}

#[tokio::test]
async fn what_a_message_told_during_the_listing_stays() {
    let (pool, github, app, owner) = with_github(&[(1, "example/web")]).await;
    let id = id_of(&connect_token(&app, &owner, "Example").await);
    let after_a_message = "full_name = 'example/newer', private = FALSE,
        default_branch = 'develop', url = 'https://github.com/example/newer',
        last_event_at = NOW()";

    for (method, path, body) in [
        (Method::POST, "repositories", Value::Null),
        (Method::PUT, "token", json!({ "token": TOKEN })),
    ] {
        set(&pool, id, "full_name = 'example/web', node_id = NULL").await;
        let listing = during_the_list(
            &github,
            list_of(1, "example/listed"),
            &app,
            &owner,
            method,
            format!("{id}/{path}"),
            body,
            StatusCode::OK,
        )
        .await;
        set(&pool, id, after_a_message).await;
        let connection = listing.await.unwrap();

        let newer = named(&connection, "example/newer");
        assert_eq!(newer["private"], false);
        assert_eq!(newer["default_branch"], "develop");
        assert_eq!(newer["url"], "https://github.com/example/newer");
        assert!(due(&pool, &owner, "example/newer").await.1);
    }

    // A message from before the list was asked for gives way to it.
    let refreshed = refresh(&app, &owner, id, StatusCode::OK).await;
    let web = named(&refreshed, "example/web");
    assert_eq!(web["private"], true);
    assert_eq!(web["default_branch"], "main");

    cleanup(&pool, &[owner]).await;
}

#[tokio::test]
async fn a_token_tells_until_when_github_is_not_asked() {
    let (pool, _github, app, owner) = with_github(&[(1, "example/web")]).await;
    let id = id_of(&connect_token(&app, &owner, "Example").await);
    let pause = |assignment: &'static str| {
        let (pool, app, owner) = (&pool, &app, &owner);
        async move {
            let sql = format!(
                "UPDATE github_connections SET paused_until = {assignment}
                 WHERE id = $1 RETURNING paused_until"
            );
            let until: Option<DateTime<Utc>> = sqlx::query_scalar(sqlx::AssertSqlSafe(sql))
                .bind(id)
                .fetch_one(pool)
                .await
                .unwrap();
            let listed = list(app, owner).await;
            (
                until,
                listed["connections"][0]["token"]["paused_until"].clone(),
            )
        }
    };

    let (until, told) = pause("NOW() + INTERVAL '10 minutes'").await;
    let told: DateTime<Utc> = told.as_str().unwrap().parse().unwrap();
    assert_eq!(Some(told), until);
    let (_, told) = pause("NOW() - INTERVAL '1 second'").await;
    assert_eq!(told, Value::Null);

    // With a token that cannot be opened, GitHub did not ask for anything.
    pause("NOW() + INTERVAL '10 minutes'").await;
    let mut config = test_config();
    config.secrets_key = None;
    let keyless = test_router_with_config(pool.clone(), config);
    let token = &list(&keyless, &owner).await["connections"][0]["token"];
    assert_eq!(
        (&token["readable"], &token["paused_until"]),
        (&json!(false), &Value::Null)
    );

    cleanup(&pool, &[owner]).await;
}

#[tokio::test]
async fn a_refresh_by_a_person_makes_failed_repositories_due() {
    let (pool, _github, app, owner) = with_github(&[
        (1, "example/api"),
        (2, "example/docs"),
        (3, "example/web"),
        (4, "example/zoo"),
    ])
    .await;
    let created = connect_token(&app, &owner, "Example").await;
    let id = id_of(&created);
    let names = ["example/api", "example/docs", "example/web", "example/zoo"];
    for name in names {
        tick(&app, &owner, &created["connection"], name, true).await;
    }
    let errors = ["gone", "contents", "pull_requests", "failed"];
    for (name, error) in names.into_iter().zip(errors) {
        sqlx::query(
            "UPDATE github_repositories
             SET sync_error = $3, sync_attempts = 3, next_sync_at = NOW() + INTERVAL '1 day'
             WHERE connection_id = $1 AND full_name = $2",
        )
        .bind(id)
        .bind(name)
        .bind(error)
        .execute(&pool)
        .await
        .unwrap();
    }

    refresh(&app, &owner, id, StatusCode::OK).await;

    for name in &names[..3] {
        assert_eq!(due(&pool, &owner, name).await, (true, true), "{name}");
    }
    assert_eq!(due(&pool, &owner, "example/zoo").await, (false, true));
    let left: Vec<(Option<String>, i32)> = sqlx::query_as(
        "SELECT sync_error, sync_attempts FROM github_repositories
         WHERE connection_id = $1 ORDER BY full_name",
    )
    .bind(id)
    .fetch_all(&pool)
    .await
    .unwrap();
    assert_eq!(
        left,
        [(None, 0), (None, 0), (None, 0), (Some("failed".into()), 3)]
    );

    cleanup(&pool, &[owner]).await;
}

#[tokio::test]
async fn a_running_history_is_told_although_branches_may_not_be_read() {
    let (pool, _github, app, owner) = with_github(&[(1, "example/web")]).await;
    let created = connect_token(&app, &owner, "Example").await;
    let id = id_of(&created);
    tick(&app, &owner, &created["connection"], "example/web", true).await;
    let shown = |assignments: &'static str| {
        let (pool, app, owner) = (&pool, &app, &owner);
        async move {
            set(pool, id, assignments).await;
            let listed = list(app, owner).await;
            let sync = &listed["connections"][0]["repositories"][0]["sync"];
            json!([sync["state"], sync["error"], sync["loaded"]])
        }
    };

    let loading = shown("synced_at = NOW(), history_loaded = 7, sync_error = 'contents'").await;
    assert_eq!(loading, json!(["loading", "contents", 7]));
    let done = shown("history_done_at = NOW(), synced_at = NOW()").await;
    assert_eq!(done, json!(["error", "contents", 7]));
    let denied = shown("history_done_at = NULL, sync_error = 'pull_requests'").await;
    assert_eq!(denied, json!(["error", "pull_requests", 7]));

    cleanup(&pool, &[owner]).await;
}

#[tokio::test]
async fn an_older_list_does_not_overwrite_a_newer_one() {
    let (pool, github, app, owner) = with_github(&[(1, "example/web")]).await;
    let id = id_of(&connect_token(&app, &owner, "Example").await);
    let path = format!("{id}/repositories");
    let older = during_the_list(
        &github,
        list_of(9, "example/late"),
        &app,
        &owner,
        Method::POST,
        path,
        Value::Null,
        StatusCode::OK,
    )
    .await;
    github.add(Repository::new(2, "example/api"));
    refresh(&app, &owner, id, StatusCode::OK).await;

    // The older one answers with what is there now.
    let answered = older.await.unwrap();
    assert_eq!(names(&answered), ["example/api", "example/web"]);
    let listed = list(&app, &owner).await;
    assert_eq!(
        names(&listed["connections"][0]),
        ["example/api", "example/web"]
    );
    cleanup(&pool, &[owner]).await;
}

#[tokio::test]
async fn a_list_that_was_asked_for_before_a_refusal_ends_it() {
    let (pool, github, app, owner) = with_github(&[(1, "example/web")]).await;
    let id = id_of(&connect_token(&app, &owner, "Example").await);
    let asked_before = during_the_list(
        &github,
        list_of(9, "example/late"),
        &app,
        &owner,
        Method::POST,
        format!("{id}/repositories"),
        Value::Null,
        StatusCode::OK,
    )
    .await;
    github.answer_next(Answer::status(401).for_path("/user/repos"));
    refresh(&app, &owner, id, StatusCode::BAD_REQUEST).await;

    let answered = asked_before.await.unwrap();
    assert_eq!(answered["token"]["error"], Value::Null);
    assert_eq!(names(&answered), ["example/late"]);
    cleanup(&pool, &[owner]).await;
}

#[tokio::test]
async fn a_new_token_whose_list_is_older_has_the_list_read_again() {
    let (pool, github, app, owner) = with_github(&[(1, "example/web")]).await;
    github.accept(OTHER_TOKEN);
    let id = id_of(&connect_token(&app, &owner, "Example").await);
    let older = during_the_list(
        &github,
        list_of(9, "example/late"),
        &app,
        &owner,
        Method::PUT,
        format!("{id}/token"),
        json!({ "token": OTHER_TOKEN }),
        StatusCode::OK,
    )
    .await;
    refresh(&app, &owner, id, StatusCode::OK).await;
    let answered = older.await.unwrap();
    assert_eq!(names(&answered), ["example/web"]);
    let due: bool =
        sqlx::query_scalar("SELECT listed_at IS NULL FROM github_connections WHERE id = $1")
            .bind(id)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert!(due);
    cleanup(&pool, &[owner]).await;
}

#[tokio::test]
async fn a_token_that_changed_while_the_new_one_is_checked_stays() {
    let (pool, github, app, owner) = with_github(&[(1, "example/web")]).await;
    github.accept(OTHER_TOKEN);
    let body = json!({"name": "Example", "token": TOKEN});
    let id = id_of(&post(&app, &owner, "", body, StatusCode::OK).await);
    let changed = "The access token was changed meanwhile; try again";

    for replace in [true, false] {
        put_token(&app, &owner, id, TOKEN, StatusCode::OK).await;
        let late = during_the_list(
            &github,
            list_of(9, "example/late"),
            &app,
            &owner,
            Method::PUT,
            format!("{id}/token"),
            json!({ "token": TOKEN }),
            StatusCode::CONFLICT,
        )
        .await;
        let meanwhile = if replace {
            put_token(&app, &owner, id, OTHER_TOKEN, StatusCode::OK).await;
            sealed_token(&pool, id).await
        } else {
            remove(&app, &owner, &format!("{id}/token"), StatusCode::OK).await;
            None
        };
        assert_eq!(late.await.unwrap()["error"]["message"], changed);
        assert_eq!(sealed_token(&pool, id).await, meanwhile);
    }
    cleanup(&pool, &[owner]).await;
}

/// Seconds for which the connection is paused.
async fn paused_for(pool: &PgPool, connection: Uuid) -> i64 {
    sqlx::query_scalar(
        "SELECT EXTRACT(EPOCH FROM paused_until - NOW())::bigint
         FROM github_connections WHERE id = $1",
    )
    .bind(connection)
    .fetch_one(pool)
    .await
    .unwrap()
}

#[tokio::test]
async fn a_limit_on_a_refresh_lasts_a_minute_and_shortens_no_pause() {
    let (pool, github, app, owner) = with_github(&[(1, "example/web")]).await;
    let id = id_of(&connect_token(&app, &owner, "Example").await);
    let limit = |seconds: i64| {
        Answer::status(429)
            .for_path("/user/repos")
            .header("retry-after", seconds)
    };
    github.answer_next(limit(0));
    refresh(&app, &owner, id, StatusCode::SERVICE_UNAVAILABLE).await;
    let pause = paused_for(&pool, id).await;
    assert!((55..=60).contains(&pause), "{pause}");

    // A longer pause begins while GitHub is asked.
    sqlx::query("UPDATE github_connections SET paused_until = NULL WHERE id = $1")
        .bind(id)
        .execute(&pool)
        .await
        .unwrap();
    github.answer_next(limit(5).delay(Duration::from_secs(1)));
    let before = github.asked().len();
    let (app_of, token, path) = (
        app.clone(),
        owner.token.clone(),
        format!("{}/{id}/repositories", base(&owner)),
    );
    let asking = tokio::spawn(async move {
        json_request(
            &app_of,
            &token,
            Method::POST,
            &path,
            Value::Null,
            StatusCode::SERVICE_UNAVAILABLE,
        )
        .await
    });
    while github.asked().len() == before {
        assert!(!asking.is_finished(), "the list was never asked for");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    sqlx::query(
        "UPDATE github_connections SET paused_until = NOW() + INTERVAL '1 hour' WHERE id = $1",
    )
    .bind(id)
    .execute(&pool)
    .await
    .unwrap();
    asking.await.unwrap();
    assert!(paused_for(&pool, id).await > 3000);
    cleanup(&pool, &[owner]).await;
}

#[tokio::test]
async fn a_refused_refresh_counts_as_the_try_of_the_day() {
    let (pool, github, app, owner) = with_github(&[(1, "example/web")]).await;
    let id = id_of(&connect_token(&app, &owner, "Example").await);
    sqlx::query(
        "UPDATE github_connections SET listed_at = NOW() - INTERVAL '2 days' WHERE id = $1",
    )
    .bind(id)
    .execute(&pool)
    .await
    .unwrap();
    github.answer_next(Answer::status(401));
    refresh(&app, &owner, id, StatusCode::BAD_REQUEST).await;
    let (error, lately): (Option<String>, bool) = sqlx::query_as(
        "SELECT token_error, listed_at > NOW() - INTERVAL '1 minute'
         FROM github_connections WHERE id = $1",
    )
    .bind(id)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!((error.as_deref(), lately), (Some("refused"), true));
    cleanup(&pool, &[owner]).await;
}

#[tokio::test]
async fn a_repository_is_ready_once_a_turn_ended_after_the_history() {
    let (pool, _github, app, owner) = with_github(&[(1, "example/web")]).await;
    let created = connect_token(&app, &owner, "Example").await;
    let id = id_of(&created);
    tick(&app, &owner, &created["connection"], "example/web", true).await;
    for (assignments, state) in [
        (
            "synced_at = NOW() - INTERVAL '1 minute', history_done_at = NOW()",
            "loading",
        ),
        ("history_done_at = NOW(), synced_at = NULL", "loading"),
        ("synced_at = NOW(), history_done_at = NOW()", "ready"),
    ] {
        set(&pool, id, assignments).await;
        let listed = list(&app, &owner).await;
        let sync = &listed["connections"][0]["repositories"][0]["sync"];
        assert_eq!(sync["state"], state, "{assignments}");
    }
    cleanup(&pool, &[owner]).await;
}

#[tokio::test]
async fn without_the_webhook_a_repository_is_asked_within_five_minutes() {
    let (pool, _github, app, owner) =
        with_github(&[(1, "example/api"), (2, "example/docs"), (3, "example/web")]).await;
    let body = json!({"name": "Example", "token": TOKEN});
    let created = post(&app, &owner, "", body, StatusCode::OK).await;
    let id = id_of(&created);
    for name in ["example/api", "example/docs", "example/web"] {
        tick(&app, &owner, &created["connection"], name, true).await;
    }
    for (name, assignments) in [
        ("example/api", "next_sync_at = NOW() + INTERVAL '1 hour'"),
        (
            "example/docs",
            "next_sync_at = NOW() + INTERVAL '1 day', sync_error = 'gone'",
        ),
        ("example/web", "next_sync_at = NOW() + INTERVAL '1 minute'"),
    ] {
        let sql = format!(
            "UPDATE github_repositories SET {assignments}
             WHERE connection_id = $1 AND full_name = $2"
        );
        sqlx::query(sqlx::AssertSqlSafe(sql))
            .bind(id)
            .bind(name)
            .execute(&pool)
            .await
            .unwrap();
    }
    remove(&app, &owner, &format!("{id}/webhook"), StatusCode::OK).await;

    let waits: Vec<i64> = sqlx::query_scalar(
        "SELECT EXTRACT(EPOCH FROM next_sync_at - NOW())::bigint
         FROM github_repositories WHERE connection_id = $1 ORDER BY full_name",
    )
    .bind(id)
    .fetch_all(&pool)
    .await
    .unwrap();
    assert!((290..=300).contains(&waits[0]), "{waits:?}");
    assert!(waits[1] > 3600 && waits[2] <= 60, "{waits:?}");
    cleanup(&pool, &[owner]).await;
}

#[tokio::test]
async fn messages_of_a_repository_are_found_by_an_index() {
    let pool = test_pool().await;
    let columns: Option<String> = sqlx::query_scalar(
        "SELECT indexdef FROM pg_indexes WHERE indexname = 'github_deliveries_repository_idx'",
    )
    .fetch_optional(&pool)
    .await
    .unwrap();
    assert!(columns
        .is_some_and(|index| index.contains("(connection_id, github_repository_id, sequence)")));
}
