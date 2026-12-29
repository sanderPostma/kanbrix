use axum::{
    extract::{DefaultBodyLimit, Path, Query, State},
    http::{header, HeaderMap, HeaderValue, StatusCode},
    response::{IntoResponse, Response},
    routing::{delete, get, post},
    Json, Router,
};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use uuid::Uuid;

use crate::common::{
    auth::{generate_prefixed_token, hash_token, verify_workspace_membership, AuthenticatedUser},
    error::AppError,
    state::AppState,
};

pub const SCIM_TOKEN_PREFIX: &str = "kbx_scim_";

#[derive(Debug, Deserialize)]
pub struct WebFingerQuery {
    pub resource: String,
}

#[derive(Debug, sqlx::FromRow)]
struct PublicRepoActor {
    name: String,
    slug: String,
    description: String,
    workspace_slug: String,
    visibility: String,
}

#[derive(Debug, Serialize, sqlx::FromRow)]
pub struct ScimTokenSummary {
    pub id: Uuid,
    pub workspace_id: Uuid,
    pub name: String,
    pub token_prefix: String,
    pub last_used_at: Option<DateTime<Utc>>,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Serialize)]
pub struct CreateScimTokenResponse {
    pub scim_token: ScimTokenSummary,
    pub token: String,
}

#[derive(Debug, Deserialize)]
pub struct CreateScimTokenRequest {
    pub name: String,
}

#[derive(Debug, Deserialize)]
pub struct ScimCreateUserRequest {
    #[serde(rename = "userName")]
    pub user_name: String,
    #[serde(rename = "displayName")]
    pub display_name: Option<String>,
    pub active: Option<bool>,
}

fn origin_from_headers(headers: &HeaderMap, fallback: &str, trust_proxy: bool) -> String {
    let proto = if trust_proxy {
        headers
            .get("x-forwarded-proto")
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.split(',').next())
            .map(str::trim)
            .filter(|v| matches!(*v, "http" | "https"))
            .unwrap_or("https")
    } else {
        "https"
    };
    let host_header = if trust_proxy {
        headers
            .get("x-forwarded-host")
            .or_else(|| headers.get(header::HOST))
    } else {
        headers.get(header::HOST)
    };
    if let Some(host) = host_header
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.split(',').next())
        .map(str::trim)
        .filter(|v| !v.is_empty())
    {
        return format!("{proto}://{host}");
    }
    fallback
        .split(',')
        .next()
        .unwrap_or("http://localhost:5173")
        .trim_end_matches('/')
        .to_string()
}

const MAX_INBOX_BODY_BYTES: usize = 64 * 1024;
const ALLOWED_INBOX_TYPES: &[&str] = &["Follow", "Undo", "Create", "Like", "Announce", "Offer"];

pub fn well_known_routes() -> Router<AppState> {
    Router::new().route("/.well-known/webfinger", get(webfinger))
}

pub fn activitypub_routes() -> Router<AppState> {
    Router::new()
        .route("/repos/{workspace_slug}/{repo_slug}", get(repo_actor))
        .route(
            "/repos/{workspace_slug}/{repo_slug}/inbox",
            post(repo_inbox).layer(DefaultBodyLimit::max(MAX_INBOX_BODY_BYTES)),
        )
        .route(
            "/repos/{workspace_slug}/{repo_slug}/outbox",
            get(repo_outbox),
        )
}

pub fn workspace_scim_routes() -> Router<AppState> {
    Router::new()
        .route(
            "/{workspace_id}/scim-tokens",
            get(list_scim_tokens).post(create_scim_token),
        )
        .route(
            "/{workspace_id}/scim-tokens/{token_id}",
            delete(delete_scim_token),
        )
}

pub fn scim_v2_routes() -> Router<AppState> {
    Router::new().route("/Users", get(scim_list_users).post(scim_create_user))
}

pub async fn webfinger(
    Query(query): Query<WebFingerQuery>,
    headers: HeaderMap,
    State(state): State<AppState>,
) -> Result<Response, AppError> {
    let resource = query.resource.trim();
    let acct = resource
        .strip_prefix("acct:")
        .ok_or_else(|| AppError::BadRequest("Expected acct:<workspace>.<repo>@<host>".into()))?;
    let (local, _domain) = acct
        .split_once('@')
        .ok_or_else(|| AppError::BadRequest("Invalid acct resource".into()))?;
    let (ws_slug, repo_slug) = local
        .split_once('.')
        .ok_or_else(|| AppError::NotFound("Federated repository not found".into()))?;

    let repo = sqlx::query_as::<_, PublicRepoActor>(
        r#"
        SELECT r.name, r.slug, r.description, w.slug AS workspace_slug, r.visibility
        FROM repositories r
        JOIN workspaces w ON w.id = r.workspace_id
        WHERE LOWER(w.slug) = LOWER($1) AND LOWER(r.slug) = LOWER($2)
          AND r.visibility = 'public'
        "#,
    )
    .bind(ws_slug)
    .bind(repo_slug)
    .fetch_optional(&state.pool)
    .await
    .map_err(AppError::DatabaseError)?
    .ok_or_else(|| AppError::NotFound("Public federated repository not found".into()))?;

    let origin = origin_from_headers(
        &headers,
        &state.config.client_origin,
        state.config.trust_proxy,
    );
    let actor_url = format!("{origin}/ap/repos/{}/{}", repo.workspace_slug, repo.slug);

    let payload = json!({
        "subject": resource,
        "links": [
            {
                "rel": "self",
                "type": "application/activity+json",
                "href": actor_url
            }
        ]
    });

    let mut resp = (StatusCode::OK, Json(payload)).into_response();
    resp.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/jrd+json; charset=utf-8"),
    );
    Ok(resp)
}

pub async fn repo_actor(
    Path((workspace_slug, repo_slug)): Path<(String, String)>,
    headers: HeaderMap,
    State(state): State<AppState>,
) -> Result<Response, AppError> {
    let repo = sqlx::query_as::<_, PublicRepoActor>(
        r#"
        SELECT r.name, r.slug, r.description, w.slug AS workspace_slug, r.visibility
        FROM repositories r
        JOIN workspaces w ON w.id = r.workspace_id
        WHERE LOWER(w.slug) = LOWER($1) AND LOWER(r.slug) = LOWER($2)
          AND r.visibility = 'public'
        "#,
    )
    .bind(&workspace_slug)
    .bind(&repo_slug)
    .fetch_optional(&state.pool)
    .await
    .map_err(AppError::DatabaseError)?
    .ok_or_else(|| AppError::NotFound("Public repository actor not found".into()))?;

    let origin = origin_from_headers(
        &headers,
        &state.config.client_origin,
        state.config.trust_proxy,
    );
    let base = format!("{origin}/ap/repos/{}/{}", repo.workspace_slug, repo.slug);
    let actor = json!({
        "@context": [
            "https://www.w3.org/ns/activitystreams",
            "https://forgefed.org/ns"
        ],
        "id": base,
        "type": "Repository",
        "preferredUsername": format!("{}.{}", repo.workspace_slug, repo.slug),
        "name": repo.name,
        "summary": repo.description,
        "inbox": format!("{base}/inbox"),
        "outbox": format!("{base}/outbox"),
        "clone_url": format!("{origin}/git/{}/{}.git", repo.workspace_slug, repo.slug),
        "visibility": repo.visibility
    });

    let mut resp = (StatusCode::OK, Json(actor)).into_response();
    resp.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/activity+json; charset=utf-8"),
    );
    Ok(resp)
}

pub async fn repo_inbox(
    Path((workspace_slug, repo_slug)): Path<(String, String)>,
    State(state): State<AppState>,
    Json(activity): Json<Value>,
) -> Result<StatusCode, AppError> {
    let repo_id: Uuid = sqlx::query_scalar(
        r#"
        SELECT r.id
        FROM repositories r
        JOIN workspaces w ON w.id = r.workspace_id
        WHERE LOWER(w.slug) = LOWER($1) AND LOWER(r.slug) = LOWER($2)
          AND r.visibility = 'public'
        "#,
    )
    .bind(&workspace_slug)
    .bind(&repo_slug)
    .fetch_optional(&state.pool)
    .await
    .map_err(AppError::DatabaseError)?
    .ok_or_else(|| AppError::NotFound("Public repository not found".into()))?;

    let activity_type = activity
        .get("type")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|t| ALLOWED_INBOX_TYPES.contains(t))
        .ok_or_else(|| AppError::BadRequest("Unsupported ActivityPub activity type".into()))?
        .to_string();
    let actor_uri = activity
        .get("actor")
        .and_then(Value::as_str)
        .ok_or_else(|| AppError::BadRequest("ActivityPub actor URI is required".into()))?
        .trim()
        .to_string();

    if actor_uri.len() > 512 {
        return Err(AppError::BadRequest("Actor URI is too long".into()));
    }
    let parsed_actor = reqwest::Url::parse(&actor_uri)
        .map_err(|_| AppError::BadRequest("Invalid actor URI".into()))?;
    let allow_http =
        state.config.is_test() || state.config.app_env.eq_ignore_ascii_case("development");
    let scheme_ok =
        parsed_actor.scheme() == "https" || (allow_http && parsed_actor.scheme() == "http");
    if !scheme_ok
        || parsed_actor.host_str().is_none()
        || !parsed_actor.username().is_empty()
        || parsed_actor.password().is_some()
    {
        return Err(AppError::BadRequest("Invalid actor URI".into()));
    }

    if activity_type == "Follow" {
        let inbox_uri = format!("{}/inbox", actor_uri.trim_end_matches('/'));
        let _ = sqlx::query(
            r#"
            INSERT INTO federation_followers (repository_id, actor_uri, inbox_uri)
            VALUES ($1, $2, $3)
            ON CONFLICT (repository_id, actor_uri) DO NOTHING
            "#,
        )
        .bind(repo_id)
        .bind(&actor_uri)
        .bind(&inbox_uri)
        .execute(&state.pool)
        .await;
    } else if activity_type == "Undo" {
        let _ = sqlx::query(
            "DELETE FROM federation_followers WHERE repository_id = $1 AND actor_uri = $2",
        )
        .bind(repo_id)
        .bind(&actor_uri)
        .execute(&state.pool)
        .await;
    }

    sqlx::query(
        r#"
        INSERT INTO federation_activities (repository_id, direction, activity_type, actor_uri, payload)
        VALUES ($1, 'inbound', $2, $3, $4)
        "#,
    )
    .bind(repo_id)
    .bind(&activity_type)
    .bind(&actor_uri)
    .bind(&activity)
    .execute(&state.pool)
    .await
    .map_err(AppError::DatabaseError)?;

    Ok(StatusCode::ACCEPTED)
}

pub async fn repo_outbox(
    Path((workspace_slug, repo_slug)): Path<(String, String)>,
    headers: HeaderMap,
    State(state): State<AppState>,
) -> Result<Response, AppError> {
    let repo_id: Uuid = sqlx::query_scalar(
        r#"
        SELECT r.id
        FROM repositories r
        JOIN workspaces w ON w.id = r.workspace_id
        WHERE LOWER(w.slug) = LOWER($1) AND LOWER(r.slug) = LOWER($2)
          AND r.visibility = 'public'
        "#,
    )
    .bind(&workspace_slug)
    .bind(&repo_slug)
    .fetch_optional(&state.pool)
    .await
    .map_err(AppError::DatabaseError)?
    .ok_or_else(|| AppError::NotFound("Public repository not found".into()))?;

    let items: Vec<Value> = sqlx::query_scalar(
        r#"
        SELECT payload
        FROM federation_activities
        WHERE repository_id = $1
        ORDER BY created_at DESC
        LIMIT 30
        "#,
    )
    .bind(repo_id)
    .fetch_all(&state.pool)
    .await
    .map_err(AppError::DatabaseError)?;

    let origin = origin_from_headers(
        &headers,
        &state.config.client_origin,
        state.config.trust_proxy,
    );
    let outbox = json!({
        "@context": "https://www.w3.org/ns/activitystreams",
        "id": format!("{origin}/ap/repos/{workspace_slug}/{repo_slug}/outbox"),
        "type": "OrderedCollection",
        "totalItems": items.len(),
        "orderedItems": items
    });

    let mut resp = (StatusCode::OK, Json(outbox)).into_response();
    resp.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/activity+json; charset=utf-8"),
    );
    Ok(resp)
}

pub async fn list_scim_tokens(
    auth_user: AuthenticatedUser,
    Path(workspace_id): Path<Uuid>,
    State(state): State<AppState>,
) -> Result<Json<Vec<ScimTokenSummary>>, AppError> {
    let role = verify_workspace_membership(&state.pool, workspace_id, auth_user.id).await?;
    if !role.can_manage_workspace() {
        return Err(AppError::Forbidden(
            "Only workspace admins and owners can view SCIM tokens".into(),
        ));
    }
    let rows = sqlx::query_as::<_, ScimTokenSummary>(
        r#"
        SELECT id, workspace_id, name, token_prefix, last_used_at, created_at
        FROM scim_tokens
        WHERE workspace_id = $1
        ORDER BY created_at DESC
        "#,
    )
    .bind(workspace_id)
    .fetch_all(&state.pool)
    .await
    .map_err(AppError::DatabaseError)?;
    Ok(Json(rows))
}

pub async fn create_scim_token(
    auth_user: AuthenticatedUser,
    Path(workspace_id): Path<Uuid>,
    State(state): State<AppState>,
    Json(payload): Json<CreateScimTokenRequest>,
) -> Result<(StatusCode, Json<CreateScimTokenResponse>), AppError> {
    let role = verify_workspace_membership(&state.pool, workspace_id, auth_user.id).await?;
    if !role.can_manage_workspace() {
        return Err(AppError::Forbidden(
            "Only workspace admins and owners can create SCIM tokens".into(),
        ));
    }
    let name = payload.name.trim();
    if name.is_empty() || name.len() > 120 {
        return Err(AppError::ValidationError(
            "SCIM token name must be 1 to 120 characters".into(),
        ));
    }
    let (token, token_hash) = generate_prefixed_token(SCIM_TOKEN_PREFIX, 28);
    let token_prefix: String = token.chars().take(16).collect();

    let scim_token = sqlx::query_as::<_, ScimTokenSummary>(
        r#"
        INSERT INTO scim_tokens (workspace_id, name, token_hash, token_prefix, created_by)
        VALUES ($1, $2, $3, $4, $5)
        RETURNING id, workspace_id, name, token_prefix, last_used_at, created_at
        "#,
    )
    .bind(workspace_id)
    .bind(name)
    .bind(&token_hash)
    .bind(&token_prefix)
    .bind(auth_user.id)
    .fetch_one(&state.pool)
    .await
    .map_err(AppError::DatabaseError)?;

    Ok((
        StatusCode::CREATED,
        Json(CreateScimTokenResponse { scim_token, token }),
    ))
}

pub async fn delete_scim_token(
    auth_user: AuthenticatedUser,
    Path((workspace_id, token_id)): Path<(Uuid, Uuid)>,
    State(state): State<AppState>,
) -> Result<StatusCode, AppError> {
    let role = verify_workspace_membership(&state.pool, workspace_id, auth_user.id).await?;
    if !role.can_manage_workspace() {
        return Err(AppError::Forbidden(
            "Only workspace admins and owners can delete SCIM tokens".into(),
        ));
    }
    let res = sqlx::query("DELETE FROM scim_tokens WHERE id = $1 AND workspace_id = $2")
        .bind(token_id)
        .bind(workspace_id)
        .execute(&state.pool)
        .await
        .map_err(AppError::DatabaseError)?;
    if res.rows_affected() == 0 {
        return Err(AppError::NotFound("SCIM token not found".into()));
    }
    Ok(StatusCode::NO_CONTENT)
}

async fn authenticate_scim(pool: &sqlx::PgPool, headers: &HeaderMap) -> Result<Uuid, AppError> {
    let raw = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.split_once(' '))
        .filter(|(scheme, tok)| {
            scheme.eq_ignore_ascii_case("Bearer") && tok.starts_with(SCIM_TOKEN_PREFIX)
        })
        .map(|(_, tok)| tok.trim())
        .ok_or_else(|| AppError::Unauthorized("Missing or invalid SCIM Bearer token".into()))?;

    let token_hash = hash_token(raw);
    let row: Option<(Uuid, Uuid)> =
        sqlx::query_as("SELECT id, workspace_id FROM scim_tokens WHERE token_hash = $1")
            .bind(&token_hash)
            .fetch_optional(pool)
            .await
            .map_err(AppError::DatabaseError)?;
    let (token_id, workspace_id) =
        row.ok_or_else(|| AppError::Unauthorized("Unknown SCIM token".into()))?;

    let _ = sqlx::query("UPDATE scim_tokens SET last_used_at = NOW() WHERE id = $1")
        .bind(token_id)
        .execute(pool)
        .await;
    Ok(workspace_id)
}

pub async fn scim_list_users(
    headers: HeaderMap,
    State(state): State<AppState>,
) -> Result<Json<Value>, AppError> {
    let workspace_id = authenticate_scim(&state.pool, &headers).await?;
    let members: Vec<(Uuid, String, String, String)> = sqlx::query_as(
        r#"
        SELECT u.id, u.email, u.name, wm.role
        FROM workspace_members wm
        JOIN users u ON u.id = wm.user_id
        WHERE wm.workspace_id = $1
        ORDER BY u.name ASC
        "#,
    )
    .bind(workspace_id)
    .fetch_all(&state.pool)
    .await
    .map_err(AppError::DatabaseError)?;

    let resources: Vec<Value> = members
        .into_iter()
        .map(|(id, email, name, role)| {
            json!({
                "schemas": ["urn:ietf:params:scim:schemas:core:2.0:User"],
                "id": id.to_string(),
                "userName": email,
                "displayName": name,
                "active": true,
                "roles": [{ "value": role }]
            })
        })
        .collect();

    Ok(Json(json!({
        "schemas": ["urn:ietf:params:scim:api:messages:2.0:ListResponse"],
        "totalResults": resources.len(),
        "Resources": resources
    })))
}

pub async fn scim_create_user(
    headers: HeaderMap,
    State(state): State<AppState>,
    Json(payload): Json<ScimCreateUserRequest>,
) -> Result<(StatusCode, Json<Value>), AppError> {
    let workspace_id = authenticate_scim(&state.pool, &headers).await?;
    let email = payload.user_name.trim().to_ascii_lowercase();
    if email.is_empty() || !email.contains('@') {
        return Err(AppError::ValidationError(
            "SCIM userName must be a valid email address".into(),
        ));
    }
    let display_name = payload
        .display_name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(&email)
        .to_string();

    let user_id: Uuid =
        match sqlx::query_scalar::<_, Uuid>("SELECT id FROM users WHERE LOWER(email) = LOWER($1)")
            .bind(&email)
            .fetch_optional(&state.pool)
            .await
            .map_err(AppError::DatabaseError)?
        {
            Some(existing) => existing,
            None => sqlx::query_scalar(
                r#"
            INSERT INTO users (email, name, password_hash)
            VALUES ($1, $2, NULL)
            RETURNING id
            "#,
            )
            .bind(&email)
            .bind(&display_name)
            .fetch_one(&state.pool)
            .await
            .map_err(AppError::DatabaseError)?,
        };

    if payload.active.unwrap_or(true) {
        sqlx::query(
            r#"
            INSERT INTO workspace_members (workspace_id, user_id, role)
            VALUES ($1, $2, 'Member')
            ON CONFLICT (workspace_id, user_id) DO NOTHING
            "#,
        )
        .bind(workspace_id)
        .bind(user_id)
        .execute(&state.pool)
        .await
        .map_err(AppError::DatabaseError)?;
    }

    Ok((
        StatusCode::CREATED,
        Json(json!({
            "schemas": ["urn:ietf:params:scim:schemas:core:2.0:User"],
            "id": user_id.to_string(),
            "userName": email,
            "displayName": display_name,
            "active": payload.active.unwrap_or(true)
        })),
    ))
}
