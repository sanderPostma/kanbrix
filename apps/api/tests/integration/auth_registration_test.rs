use super::support::{
    cleanup, fixture, json_request, test_config, test_pool, test_router_with_config,
};
use axum::http::{Method, StatusCode};
use kanbrix_api::common::auth::hash_token;
use serde_json::json;
use uuid::Uuid;

fn invite_only_router(pool: sqlx::PgPool) -> axum::Router {
    let mut config = test_config();
    config.allow_registration = false;
    test_router_with_config(pool, config)
}

async fn user_exists(pool: &sqlx::PgPool, email: &str) -> bool {
    sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM users WHERE email = $1)")
        .bind(email)
        .fetch_one(pool)
        .await
        .unwrap()
}

async fn delete_user(pool: &sqlx::PgPool, email: &str) {
    sqlx::query("DELETE FROM workspaces WHERE owner_id IN (SELECT id FROM users WHERE email = $1)")
        .bind(email)
        .execute(pool)
        .await
        .unwrap();
    sqlx::query("DELETE FROM users WHERE email = $1")
        .bind(email)
        .execute(pool)
        .await
        .unwrap();
}

#[tokio::test]
async fn closed_registration_is_advertised_and_refuses_uninvited_sign_up() {
    let pool = test_pool().await;
    let app = invite_only_router(pool.clone());

    let config = json_request(
        &app,
        "",
        Method::GET,
        "/api/v1/auth/oidc/config",
        json!(null),
        StatusCode::OK,
    )
    .await;
    assert_eq!(config["local_login_enabled"], true);
    assert_eq!(config["registration_enabled"], false);

    let email = format!("uninvited-{}@example.com", Uuid::new_v4());
    let refused = json_request(
        &app,
        "",
        Method::POST,
        "/api/v1/auth/register",
        json!({"name": "Uninvited", "email": email, "password": "SecurePassword123!"}),
        StatusCode::FORBIDDEN,
    )
    .await;
    assert!(
        refused.to_string().contains("by invitation only"),
        "{refused}"
    );
    assert!(!user_exists(&pool, &email).await);
}

#[tokio::test]
async fn closed_registration_accepts_a_valid_invitation_and_rejects_a_forged_one() {
    let pool = test_pool().await;
    let owner = fixture(&pool, "Owner").await;
    let app = invite_only_router(pool.clone());
    let email = format!("invited-{}@example.com", Uuid::new_v4());
    let token = format!("invite-{}", Uuid::new_v4());
    sqlx::query(
        "INSERT INTO workspace_invitations (workspace_id, email, role, token_hash, expires_at)
         VALUES ($1, $2, 'Member', $3, NOW() + INTERVAL '1 day')",
    )
    .bind(owner.workspace_id)
    .bind(&email)
    .bind(hash_token(&token))
    .execute(&pool)
    .await
    .unwrap();

    let forged = json_request(
        &app,
        "",
        Method::POST,
        "/api/v1/auth/register",
        json!({"name": "Invited", "email": email, "password": "SecurePassword123!",
               "invitation_token": "not-the-token"}),
        StatusCode::BAD_REQUEST,
    )
    .await;
    assert!(forged.to_string().contains("unavailable"), "{forged}");
    assert!(
        !user_exists(&pool, &email).await,
        "a rejected invitation must not leave an account"
    );

    json_request(
        &app,
        "",
        Method::POST,
        "/api/v1/auth/register",
        json!({"name": "Invited", "email": email, "password": "SecurePassword123!",
               "invitation_token": token}),
        StatusCode::CREATED,
    )
    .await;
    assert!(user_exists(&pool, &email).await);

    delete_user(&pool, &email).await;
    cleanup(&pool, &[owner]).await;
}

/// Starts the real API in an empty directory, with this setting and this `.env` file, and
/// returns what it printed. The database is unreachable, so it stops either way.
async fn start_api(allow_registration: Option<&str>, env_file: Option<&str>) -> String {
    let directory = std::env::temp_dir().join(format!("kanbrix-start-{}", Uuid::new_v4()));
    std::fs::create_dir(&directory).unwrap();
    if let Some(content) = env_file {
        std::fs::write(directory.join(".env"), content).unwrap();
    }
    let mut command = tokio::process::Command::new(env!("CARGO_BIN_EXE_kanbrix-api"));
    command
        .current_dir(&directory)
        .env(
            "DATABASE_URL",
            "postgres://postgres@127.0.0.1:1/unreachable",
        )
        .env("SERVER_PORT", "0")
        .env_remove("AUTH_ALLOW_REGISTRATION")
        .kill_on_drop(true);
    if let Some(value) = allow_registration {
        command.env("AUTH_ALLOW_REGISTRATION", value);
    }
    let output = tokio::time::timeout(std::time::Duration::from_secs(60), command.output()).await;
    std::fs::remove_dir_all(&directory).unwrap();
    let output = output.expect("the API stops by itself").unwrap();
    assert!(!output.status.success());
    String::from_utf8(output.stderr).unwrap()
}

/// The configuration was accepted: the API got as far as the database.
const REACHED_DATABASE: &str = "PoolTimedOut";

#[tokio::test]
async fn the_api_does_not_start_with_an_unreadable_registration_setting() {
    const REFUSAL: &str = "AUTH_ALLOW_REGISTRATION must be true or false";
    let (typo, empty, readable) = tokio::join!(
        start_api(Some("flase"), None),
        start_api(Some(""), None),
        start_api(Some("FALSE"), None),
    );
    for stderr in [typo, empty] {
        assert!(stderr.contains(REFUSAL), "{stderr}");
        assert!(!stderr.contains(REACHED_DATABASE), "{stderr}");
    }
    assert!(readable.contains(REACHED_DATABASE), "{readable}");
}

#[tokio::test]
async fn the_api_does_not_guess_the_registration_setting_when_the_env_file_is_broken() {
    // Reading stops at the first broken line, so the setting below it is never seen.
    let broken = "SYSTEM_EMAIL_API_KEY=not for the log\nAUTH_ALLOW_REGISTRATION=false\n";
    let (unknown, set_in_environment, good_file) = tokio::join!(
        start_api(None, Some(broken)),
        start_api(Some("false"), Some(broken)),
        start_api(None, Some("AUTH_ALLOW_REGISTRATION=false\n")),
    );
    assert!(unknown.contains("AUTH_ALLOW_REGISTRATION"), "{unknown}");
    assert!(unknown.contains(".env"), "{unknown}");
    assert!(!unknown.contains(REACHED_DATABASE), "{unknown}");
    assert!(!unknown.contains("not for the log"), "{unknown}");
    for stderr in [set_in_environment, good_file] {
        assert!(stderr.contains(REACHED_DATABASE), "{stderr}");
    }
}
