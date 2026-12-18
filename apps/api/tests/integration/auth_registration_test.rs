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
