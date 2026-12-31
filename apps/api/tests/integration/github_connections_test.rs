use super::support::*;
use axum::{
    http::{Method, StatusCode},
    Router,
};
use chrono::{DateTime, Utc};
use kanbrix_api::common::secrets::SecretsKey;
use serde_json::{json, Value};
use sqlx::PgPool;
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
            "id",
            "last_event_at",
            "name",
            "repositories",
            "secret_readable"
        ]
    );
    assert_eq!(connection["name"], "Example");
    assert_eq!(connection["last_event_at"], Value::Null);
    assert_eq!(connection["secret_readable"], true);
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
               "default_branch": "main"})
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
               "default_branch": "main"})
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
