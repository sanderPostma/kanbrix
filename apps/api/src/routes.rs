use axum::{
    extract::{DefaultBodyLimit, Request},
    http::{header, HeaderName, HeaderValue, Method, StatusCode},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::{get, post},
    Json, Router,
};
use serde_json::json;
use tower_http::cors::{AllowOrigin, CorsLayer};
use tower_http::trace::TraceLayer;
use utoipa::OpenApi;
use utoipa_swagger_ui::SwaggerUi;

use crate::{
    common::state::AppState,
    domain::{
        actions, audit, auth, comments, federation, git, github, issues, labels, notifications,
        packages, projects, sprints, system, workspaces,
    },
};

#[derive(OpenApi)]
#[openapi(
    info(title = "Kanbrix API"),
    paths(system::status::get_status,issues::report::report,issues::deadlines::list,issues::attachments::list,issues::attachments::upload,issues::attachments::download,workspaces::search::search,workspaces::my_work::list,auth::handlers::register,auth::handlers::login,auth::handlers::logout,auth::handlers::me,auth::tokens::list_tokens,auth::tokens::create_token,auth::tokens::revoke_token,auth::password::request_reset,auth::password::confirm_reset,auth::sessions::list_sessions,auth::sessions::revoke_session,auth::sessions::revoke_other_sessions,auth::oidc::config,workspaces::webhooks::list,workspaces::webhooks::create,workspaces::webhooks::update,workspaces::webhooks::delete,workspaces::automations::list,workspaces::automations::create,workspaces::automations::update,workspaces::automations::delete,auth::avatar::upload,auth::avatar::remove,auth::avatar::download,issues::handlers::list_project_issues,issues::handlers::create_issue,issues::handlers::get_issue,issues::handlers::update_issue,issues::handlers::reorder_issue,issues::handlers::delete_issue,issues::handlers::issue_counts,projects::handlers::create_project,projects::handlers::list_workspace_projects,projects::handlers::get_project,projects::handlers::update_project,workspaces::handlers::list_workspaces,workspaces::handlers::create_workspace,workspaces::handlers::get_workspace,workspaces::handlers::update_workspace,workspaces::avatar::upload,workspaces::avatar::remove,workspaces::avatar::download,workspaces::handlers::list_members,workspaces::handlers::update_member_role,workspaces::handlers::transfer_ownership,workspaces::handlers::remove_member,workspaces::handlers::invite_member,workspaces::handlers::accept_invitation,workspaces::handlers::decline_invitation,sprints::handlers::list_project_sprints,sprints::handlers::create_sprint,sprints::handlers::start_sprint,sprints::handlers::complete_sprint,notifications::handlers::list_notifications,notifications::handlers::mark_read,audit::handlers::list_workspace_activity,comments::handlers::list_comments,comments::handlers::create_comment,comments::handlers::update_comment,comments::handlers::delete_comment,issues::live::board,labels::handlers::list_labels,labels::handlers::create_label,labels::handlers::delete_label,labels::handlers::add_labels_to_issue,labels::handlers::get_issue_labels),
    components(
        schemas(
            issues::report::ReportDay,issues::attachments::Attachment,workspaces::search::Hit,issues::handlers::IssueCounts,
            auth::dto::RegisterRequest,
            auth::dto::LoginRequest,
            auth::dto::UserResponse,
            auth::dto::AuthResponse,
            auth::tokens::CreatePersonalAccessTokenRequest,
            auth::tokens::PersonalAccessTokenSummary,
            auth::tokens::CreatePersonalAccessTokenResponse,
            auth::password::PasswordResetRequest,
            auth::password::PasswordResetConfirmRequest,
            auth::password::PasswordResetResponse,
            auth::sessions::SessionSummary,
            auth::oidc::OidcPublicConfig,
            workspaces::webhooks::WebhookDestination,
            workspaces::webhooks::CreateDestination,
            workspaces::webhooks::UpdateDestination,
            workspaces::automations::AutomationRule,
            workspaces::automations::CreateRule,
            workspaces::automations::UpdateRule,
            workspaces::dto::CreateWorkspaceRequest,
            workspaces::dto::UpdateWorkspaceRequest,
            workspaces::dto::WorkspaceResponse,
            workspaces::dto::WorkspaceMemberResponse,
            workspaces::dto::UpdateWorkspaceMemberRoleRequest,
            workspaces::dto::TransferWorkspaceOwnershipRequest,
            workspaces::dto::InviteMemberRequest,
            workspaces::dto::InviteMemberResponse,
            projects::dto::CreateProjectRequest,
            projects::dto::UpdateProjectRequest,
            projects::dto::ProjectResponse,
            projects::dto::StatusSummary,
            issues::dto::CreateIssueRequest,
            issues::dto::UpdateIssueRequest,
            issues::dto::ReorderIssueRequest,
            issues::dto::IssueAssignee,
            issues::dto::IssueResponse,
            comments::dto::CreateCommentRequest,
            comments::dto::UpdateCommentRequest,
            comments::dto::CommentResponse,
            sprints::dto::CreateSprintRequest,
            sprints::dto::SprintResponse,
            notifications::dto::NotificationResponse,
            audit::dto::ActivityLogResponse,
            labels::dto::Label,
            labels::dto::CreateLabelRequest,
            system::status::DatabaseStatus,
            system::status::CacheStatus,
            system::status::SystemStatusResponse
        )
    ),
    tags(
        (name = "auth", description = "Authentication and session management"),
        (name = "realtime", description = "WebSocket real-time board updates"),
        (name = "workspaces", description = "Workspaces and member roles"),
        (name = "projects", description = "Projects and workflow configurations"),
        (name = "issues", description = "Issues, Kanban items, and filters"),
        (name = "comments", description = "Issue discussions and replies"),
        (name = "sprints", description = "Agile sprint planning and execution"),
        (name = "notifications", description = "User notifications"),
        (name = "audit", description = "Workspace activity timeline"),
        (name = "labels", description = "Issue labels for organization and filtering"),
        (name = "system", description = "System health, status, and instance operations")
    )
)]
pub struct ApiDoc;

pub fn create_router(state: AppState) -> Router {
    let client_origin = state.config.client_origin.clone();
    let development = state.config.app_env.eq_ignore_ascii_case("development");
    let frontend_static_dir = state.config.frontend_static_dir.clone();
    let cors = CorsLayer::new()
        .allow_origin(AllowOrigin::predicate(move |origin, _request_parts| {
            origin.to_str().is_ok_and(|value| {
                crate::common::security::is_allowed_browser_origin(
                    value,
                    &client_origin,
                    development,
                )
            })
        }))
        .allow_methods([
            Method::GET,
            Method::POST,
            Method::PATCH,
            Method::PUT,
            Method::DELETE,
            Method::OPTIONS,
        ])
        .allow_headers([header::CONTENT_TYPE, header::AUTHORIZATION, header::COOKIE])
        .allow_credentials(true);

    let api_v1 = Router::new()
        .nest("/auth", auth::routes())
        .nest("/auth", git::ssh_key_routes())
        .nest("/oauth", auth::oauth_provider::session_routes())
        .nest("/workspaces", workspaces::routes())
        .nest("/workspaces", projects::workspace_routes())
        .nest("/workspaces", audit::routes())
        .nest("/workspaces", actions::workspace_routes())
        .nest("/workspaces", packages::workspace_routes())
        .nest("/workspaces", federation::workspace_scim_routes())
        .nest("/invitations", workspaces::invitation_routes())
        .merge(labels::routes())
        .nest("/projects", projects::routes())
        .nest("/projects", git::project_routes())
        .nest("/projects", issues::project_routes())
        .nest("/projects", sprints::project_routes())
        .nest("/repositories", git::repository_routes())
        .nest("/repositories", actions::repository_routes())
        .nest("/runners", actions::runner_protocol_routes())
        .nest("/packages", packages::protocol_routes())
        .nest("/scim/v2", federation::scim_v2_routes())
        .nest("/forms", projects::public_form_routes())
        .nest("/public/docs", projects::public_doc_routes())
        .nest("/public/roadmap", projects::public_roadmap_routes())
        .nest(
            "/public/inbound-email",
            projects::public_inbound_email_routes(),
        )
        .nest("/issues", issues::routes())
        .nest("/issues", comments::routes())
        .nest("/sprints", sprints::routes())
        .nest("/notifications", notifications::routes())
        .nest("/system", system::routes());

    let oauth_cors = CorsLayer::new()
        .allow_origin(tower_http::cors::Any)
        .allow_methods([Method::GET, Method::POST, Method::OPTIONS])
        .allow_headers([header::CONTENT_TYPE, header::AUTHORIZATION]);

    let well_known_oauth = Router::new()
        .route(
            "/.well-known/oauth-authorization-server",
            get(auth::oauth_provider::authorization_server_metadata),
        )
        .route(
            "/.well-known/oauth-authorization-server/mcp",
            get(auth::oauth_provider::authorization_server_metadata),
        )
        .nest("/api/v1/oauth", auth::oauth_provider::protocol_routes())
        .layer(middleware::from_fn_with_state(
            state.clone(),
            crate::common::security::protect,
        ))
        .layer(middleware::from_fn(security_headers))
        .layer(TraceLayer::new_for_http())
        .layer(oauth_cors);

    let git_smart_http = Router::new()
        .nest("/git", git::smart_http_routes())
        .merge(packages::oci_v2_routes())
        .merge(federation::well_known_routes())
        .nest("/ap", federation::activitypub_routes())
        .layer(middleware::from_fn_with_state(
            state.clone(),
            crate::common::security::rate_limit_protocol,
        ))
        .layer(middleware::from_fn(security_headers))
        .layer(TraceLayer::new_for_http());

    // GitHub signs its messages. They arrive without an origin and many from one address, so
    // neither `protect` nor a limit on all requests applies; the handler limits refused ones.
    let github_webhooks = Router::new()
        .route(
            "/api/v1/integrations/github/{connection}/events",
            post(github::receive::receive)
                .layer(DefaultBodyLimit::max(github::receive::MAX_BODY_BYTES)),
        )
        .layer(middleware::from_fn(security_headers))
        .layer(TraceLayer::new_for_http());

    let router = Router::new()
        .route("/health", get(health_check))
        .route("/ready", get(ready_check))
        .route("/metrics", get(system::status::get_metrics))
        .nest("/api/v1", api_v1)
        .merge(SwaggerUi::new("/swagger-ui").url("/api/v1/openapi.json", ApiDoc::openapi()))
        .layer(middleware::from_fn_with_state(
            state.clone(),
            crate::common::security::protect,
        ))
        .layer(middleware::from_fn(security_headers))
        .layer(TraceLayer::new_for_http())
        .layer(cors)
        .merge(well_known_oauth)
        .merge(git_smart_http)
        .merge(github_webhooks)
        .with_state(state);

    if let Some(static_dir) = frontend_static_dir {
        let index_path = std::path::PathBuf::from(&static_dir).join("index.html");
        let static_router = Router::new()
            .fallback_service(
                tower_http::services::ServeDir::new(static_dir)
                    .fallback(tower_http::services::ServeFile::new(index_path)),
            )
            .layer(middleware::from_fn(reject_unknown_api_paths))
            .layer(middleware::from_fn(security_headers));
        router.fallback_service(static_router)
    } else {
        router
    }
}

async fn reject_unknown_api_paths(request: Request, next: Next) -> Response {
    let path = request.uri().path();
    if path == "/api" || path.starts_with("/api/") {
        return crate::common::error::AppError::NotFound("API endpoint not found".into())
            .into_response();
    }
    next.run(request).await
}

async fn security_headers(request: Request, next: Next) -> Response {
    let mut response = next.run(request).await;
    let headers = response.headers_mut();
    headers
        .entry(header::X_CONTENT_TYPE_OPTIONS)
        .or_insert(HeaderValue::from_static("nosniff"));
    headers
        .entry(header::X_FRAME_OPTIONS)
        .or_insert(HeaderValue::from_static("DENY"));
    headers
        .entry(HeaderName::from_static("referrer-policy"))
        .or_insert(HeaderValue::from_static("strict-origin-when-cross-origin"));
    response
}

async fn health_check() -> impl IntoResponse {
    (
        StatusCode::OK,
        Json(json!({
            "status": "ok",
            "service": "kanbrix-api",
            "timestamp": chrono::Utc::now()
        })),
    )
}

async fn ready_check(
    axum::extract::State(state): axum::extract::State<AppState>,
) -> impl IntoResponse {
    match sqlx::query("SELECT 1").execute(&state.pool).await {
        Ok(_) => (
            StatusCode::OK,
            Json(json!({
                "status": "ready",
                "database": "connected"
            })),
        ),
        Err(_) => (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(json!({
                "status": "unhealthy",
                "database": "unavailable"
            })),
        ),
    }
}
#[cfg(test)]
mod http_tests {
    use super::*;
    use axum::{body::Body, http::Request};
    use tower::ServiceExt;
    #[test]
    fn openapi_operation_ids_are_unique() {
        let spec = serde_json::to_value(ApiDoc::openapi()).unwrap();
        let mut operation_ids = std::collections::HashSet::new();
        for path in spec["paths"].as_object().unwrap().values() {
            for operation in path.as_object().unwrap().values() {
                if let Some(id) = operation["operationId"].as_str() {
                    assert!(operation_ids.insert(id), "Duplicate operation ID: {id}");
                }
            }
        }
    }

    fn router() -> Router {
        let pool = sqlx::postgres::PgPoolOptions::new()
            .connect_lazy("postgres://localhost/kanbrix_test")
            .unwrap();
        create_router(AppState::new(pool, crate::config::AppConfig::from_env()))
    }
    #[tokio::test]
    async fn health_returns_ok_without_database() {
        let response = router()
            .oneshot(
                Request::builder()
                    .uri("/health")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(
            response
                .headers()
                .get(header::X_CONTENT_TYPE_OPTIONS)
                .unwrap(),
            "nosniff"
        );
        assert_eq!(
            response.headers().get(header::X_FRAME_OPTIONS).unwrap(),
            "DENY"
        );
        assert_eq!(
            response.headers().get("referrer-policy").unwrap(),
            "strict-origin-when-cross-origin"
        );
    }
    #[tokio::test]
    async fn anonymous_feature_requests_require_authentication() {
        let app = router();
        let id = uuid::Uuid::nil();
        for path in [
            format!("/api/v1/issues/{id}/attachments"),
            format!("/api/v1/projects/{id}/report"),
            format!("/api/v1/workspaces/{id}/search?q=test"),
        ] {
            let res = app
                .clone()
                .oneshot(Request::builder().uri(path).body(Body::empty()).unwrap())
                .await
                .unwrap();
            assert_eq!(res.status(), StatusCode::UNAUTHORIZED);
        }
    }
}
