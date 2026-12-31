//! Integration tests for attachment endpoints
//!
//! These tests verify file upload, download, and listing functionality
//! for the attachments feature.

use axum::{
    body::Body,
    http::{Request, StatusCode},
};
use kanbrix_api::{common::state::AppState, config::AppConfig, routes::create_router};
use tower::ServiceExt;
use uuid::Uuid;

#[tokio::test]
async fn anonymous_cannot_list_attachments() {
    let app = build_test_router();

    let issue_id = Uuid::nil();
    let response = app
        .oneshot(
            Request::builder()
                .uri(format!("/api/v1/issues/{issue_id}/attachments"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn anonymous_cannot_upload_attachments() {
    let app = build_test_router();

    let issue_id = Uuid::nil();
    let response = app
        .oneshot(
            Request::builder()
                .uri(format!("/api/v1/issues/{issue_id}/attachments"))
                .method("POST")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn anonymous_cannot_download_attachments() {
    let app = build_test_router();

    let issue_id = Uuid::nil();
    let attachment_id = Uuid::nil();
    let response = app
        .oneshot(
            Request::builder()
                .uri(format!(
                    "/api/v1/issues/{issue_id}/attachments/{attachment_id}"
                ))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
}

// Helper function to build test router
fn build_test_router() -> axum::Router {
    let pool = sqlx::postgres::PgPoolOptions::new()
        .connect_lazy("postgres://localhost/kanbrix_test")
        .expect("valid lazy test database URL");
    let config = AppConfig {
        app_env: "test".into(),
        server_host: "127.0.0.1".into(),
        server_port: 0,
        client_origin: "http://localhost".into(),
        database_url: "postgres://localhost/kanbrix_test".into(),
        database_backend: String::new(),
        mariadb_bridge_url: None,
        database_max_connections: 4,
        database_min_connections: 1,
        frontend_static_dir: None,
        metrics_token: None,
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
        secrets_key: None,
        github_api: "http://127.0.0.1:1".into(),
    };
    create_router(AppState::new(pool, config))
}
