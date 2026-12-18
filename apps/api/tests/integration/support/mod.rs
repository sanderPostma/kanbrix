use axum::{
    body::{to_bytes, Body},
    http::{header, Method, Request, StatusCode},
    Router,
};
use kanbrix_api::{common::state::AppState, config::AppConfig, routes::create_router};
use serde_json::Value;
use sqlx::{postgres::PgPoolOptions, PgPool};
use tower::ServiceExt;
use uuid::Uuid;

pub struct Fixture {
    pub user_id: Uuid,
    pub token: String,
    pub workspace_id: Uuid,
    pub issue_id: Uuid,
}

pub async fn test_pool() -> PgPool {
    let url = std::env::var("DATABASE_URL")
        .expect("integration tests require the CI PostgreSQL DATABASE_URL");
    let parsed = reqwest::Url::parse(&url).expect("DATABASE_URL must be a valid PostgreSQL URL");
    assert!(
        parsed.path().trim_start_matches('/').ends_with("_test"),
        "refusing endpoint tests unless DATABASE_URL names a *_test database"
    );
    PgPoolOptions::new()
        .max_connections(4)
        .connect(&url)
        .await
        .expect("CI PostgreSQL test database must be available and migrated")
}

pub fn test_router(pool: PgPool) -> Router {
    test_router_with_backup_admin(pool, None)
}

pub fn test_router_with_backup_admin(pool: PgPool, backup_admin_user_id: Option<Uuid>) -> Router {
    let mut config = test_config();
    config.backup_admin_user_id = backup_admin_user_id;
    test_router_with_config(pool, config)
}

pub fn test_router_with_config(pool: PgPool, config: AppConfig) -> Router {
    create_router(AppState::new(pool, config))
}

pub fn test_config() -> AppConfig {
    let database_url = std::env::var("DATABASE_URL").expect("DATABASE_URL is set by CI");
    AppConfig {
        app_env: "test".into(),
        server_host: "127.0.0.1".into(),
        server_port: 0,
        client_origin: "http://localhost".into(),
        database_url,
        database_max_connections: 4,
        database_min_connections: 1,
        session_ttl_hours: 1,
        cookie_secure: false,
        cookie_same_site: "lax".into(),
        cookie_domain: None,
        rate_limit_per_minute: 10_000,
        auth_rate_limit_per_minute: 10_000,
        trust_proxy: false,
        allow_local_login: true,
        allow_registration: true,
        backup_admin_user_id: None,
        password_reset_workspace_id: None,
        system_email_provider: None,
        system_email_api_key: None,
        system_email_from: None,
        system_email_api_url: None,
        system_email_domain: None,
    }
}

pub async fn json_request(
    app: &Router,
    token: &str,
    method: Method,
    path: &str,
    payload: Value,
    expected: StatusCode,
) -> Value {
    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .method(method)
                .uri(path)
                .header(header::AUTHORIZATION, format!("Bearer {token}"))
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(payload.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    let status = response.status();
    let body = to_bytes(response.into_body(), 64 * 1024).await.unwrap();
    assert_eq!(
        status,
        expected,
        "{path}: {}",
        String::from_utf8_lossy(&body)
    );
    if body.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&body).unwrap()
    }
}

pub async fn fixture(pool: &PgPool, role: &str) -> Fixture {
    let user_id = Uuid::new_v4();
    let token = format!("endpoint-test-{user_id}");
    let workspace_id = Uuid::new_v4();
    let project_id = Uuid::new_v4();
    let status_id = Uuid::new_v4();
    let issue_id = Uuid::new_v4();

    sqlx::query("INSERT INTO users(id,name,email,password_hash) VALUES($1,$2,$3,'test-hash')")
        .bind(user_id)
        .bind("Endpoint Test User")
        .bind(format!("{user_id}@endpoint-test.invalid"))
        .execute(pool)
        .await
        .unwrap();
    add_session(pool, user_id, &token).await;
    sqlx::query("INSERT INTO workspaces(id,name,slug,owner_id) VALUES($1,'Endpoint Test',$2,$3)")
        .bind(workspace_id)
        .bind(format!("endpoint-test-{workspace_id}"))
        .bind(user_id)
        .execute(pool)
        .await
        .unwrap();
    sqlx::query("INSERT INTO workspace_members(workspace_id,user_id,role) VALUES($1,$2,$3)")
        .bind(workspace_id)
        .bind(user_id)
        .bind(role)
        .execute(pool)
        .await
        .unwrap();
    sqlx::query("INSERT INTO projects(id,workspace_id,name,project_key) VALUES($1,$2,'Endpoint Test','TST')")
        .bind(project_id)
        .bind(workspace_id)
        .execute(pool)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO issue_statuses(id,project_id,name,category) VALUES($1,$2,'Open','Todo')",
    )
    .bind(status_id)
    .bind(project_id)
    .execute(pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO project_boards(project_id, name, position, filter_params, is_default, created_by)
         VALUES ($1, 'Board', 1000, '{}'::jsonb, true, $2)",
    )
    .bind(project_id)
    .bind(user_id)
    .execute(pool)
    .await
    .unwrap();
    sqlx::query("INSERT INTO issues(id,project_id,issue_number,title,status_id,reporter_id) VALUES($1,$2,1,'Endpoint test issue',$3,$4)")
        .bind(issue_id)
        .bind(project_id)
        .bind(status_id)
        .bind(user_id)
        .execute(pool)
        .await
        .unwrap();

    Fixture {
        user_id,
        token,
        workspace_id,
        issue_id,
    }
}

/// Waits until at least `waiters` other sessions are blocked by the session with
/// backend pid `holder_pid`, as PostgreSQL itself reports it, so a test can act
/// at the moment a lock is contended instead of sleeping and hoping.
pub async fn wait_until_blocked_by(pool: &PgPool, holder_pid: i32, waiters: i64) {
    for _ in 0..1000 {
        let blocked: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM pg_stat_activity WHERE $1 = ANY(pg_blocking_pids(pid))",
        )
        .bind(holder_pid)
        .fetch_one(pool)
        .await
        .unwrap();
        if blocked >= waiters {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    panic!("{waiters} sessions never became blocked by backend {holder_pid}");
}

pub async fn add_session(pool: &PgPool, user_id: Uuid, token: &str) {
    sqlx::query("INSERT INTO sessions(user_id,token_hash,expires_at) VALUES($1,$2,$3)")
        .bind(user_id)
        .bind(kanbrix_api::common::auth::hash_token(token))
        .bind(chrono::Utc::now() + chrono::Duration::hours(1))
        .execute(pool)
        .await
        .unwrap();
}

pub async fn cleanup(pool: &PgPool, fixtures: &[Fixture]) {
    for fixture in fixtures {
        sqlx::query("DELETE FROM workspaces WHERE id=$1")
            .bind(fixture.workspace_id)
            .execute(pool)
            .await
            .unwrap();
        sqlx::query("DELETE FROM users WHERE id=$1")
            .bind(fixture.user_id)
            .execute(pool)
            .await
            .unwrap();
    }
}
