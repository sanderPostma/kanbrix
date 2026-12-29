use axum::{
    body::Bytes,
    extract::{Path, Query, State},
    http::{header, HeaderMap, HeaderValue, StatusCode},
    response::{IntoResponse, Response},
};
use base64::engine::general_purpose::STANDARD;
use base64::Engine as _;
use serde::Deserialize;
use uuid::Uuid;

use crate::{
    common::{
        auth::{
            hash_token, password_work, verify_password, verify_workspace_membership,
            PERSONAL_ACCESS_TOKEN_PREFIX,
        },
        error::AppError,
        state::AppState,
    },
    domain::git::engine,
};

#[derive(Debug, Deserialize)]
pub struct InfoRefsQuery {
    pub service: String,
}

#[derive(Debug, sqlx::FromRow)]
struct SmartRepoRecord {
    id: Uuid,
    workspace_id: Uuid,
    visibility: String,
    is_archived: bool,
}

#[derive(Debug, sqlx::FromRow)]
struct PatRecord {
    id: Uuid,
    user_id: Uuid,
    scopes: Vec<String>,
}

#[derive(Debug, sqlx::FromRow)]
struct UserPasswordRecord {
    id: Uuid,
    password_hash: Option<String>,
}

#[derive(Debug, sqlx::FromRow)]
struct ProtectionRuleCheck {
    branch_pattern: String,
    require_pr: bool,
    block_deletion: bool,
}

fn unauthorized_basic_response() -> Response {
    let mut response = (StatusCode::UNAUTHORIZED, "Authentication required\n").into_response();
    response.headers_mut().insert(
        header::WWW_AUTHENTICATE,
        HeaderValue::from_static("Basic realm=\"Kanbrix Git\""),
    );
    response
}

async fn resolve_pat_user(
    pool: &sqlx::PgPool,
    token: &str,
    needs_write: bool,
) -> Result<Option<Uuid>, AppError> {
    let token_hash = hash_token(token);
    let Some(pat) = sqlx::query_as::<_, PatRecord>(
        r#"
        SELECT id, user_id, scopes
        FROM personal_access_tokens
        WHERE token_hash = $1
          AND revoked_at IS NULL
          AND (expires_at IS NULL OR expires_at > NOW())
        "#,
    )
    .bind(&token_hash)
    .fetch_optional(pool)
    .await
    .map_err(AppError::DatabaseError)?
    else {
        return Ok(None);
    };

    let has_scope = if needs_write {
        pat.scopes.iter().any(|s| s == "write")
    } else {
        pat.scopes.iter().any(|s| s == "read" || s == "write")
    };
    if !has_scope {
        return Err(AppError::Forbidden(
            "Personal access token lacks required scope for this Git operation".into(),
        ));
    }

    let pool_clone = pool.clone();
    let pat_id = pat.id;
    tokio::spawn(async move {
        let _ = sqlx::query(
            "UPDATE personal_access_tokens SET last_used_at = NOW() WHERE id = $1 AND revoked_at IS NULL",
        )
        .bind(pat_id)
        .execute(&pool_clone)
        .await;
    });

    Ok(Some(pat.user_id))
}

async fn authenticate_git_request(
    state: &AppState,
    headers: &HeaderMap,
    needs_write: bool,
) -> Result<Option<Uuid>, AppError> {
    let Some(auth_header) = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
    else {
        return Ok(None);
    };

    let Some((scheme, value)) = auth_header.split_once(' ') else {
        return Ok(None);
    };
    let value = value.trim();

    if scheme.eq_ignore_ascii_case("Bearer") && value.starts_with(PERSONAL_ACCESS_TOKEN_PREFIX) {
        return resolve_pat_user(&state.pool, value, needs_write).await;
    }

    if !scheme.eq_ignore_ascii_case("Basic") {
        return Ok(None);
    }

    let Ok(decoded_bytes) = STANDARD.decode(value) else {
        return Ok(None);
    };
    let Ok(decoded) = String::from_utf8(decoded_bytes) else {
        return Ok(None);
    };
    let Some((username, password)) = decoded.split_once(':') else {
        return Ok(None);
    };

    if password.starts_with(PERSONAL_ACCESS_TOKEN_PREFIX) {
        return resolve_pat_user(&state.pool, password, needs_write).await;
    }
    if username.starts_with(PERSONAL_ACCESS_TOKEN_PREFIX) && password.is_empty() {
        return resolve_pat_user(&state.pool, username, needs_write).await;
    }

    let email = username.trim();
    if email.is_empty() || password.is_empty() {
        return Ok(None);
    }

    let Some(user) = sqlx::query_as::<_, UserPasswordRecord>(
        "SELECT id, password_hash FROM users WHERE LOWER(email) = LOWER($1)",
    )
    .bind(email)
    .fetch_optional(&state.pool)
    .await
    .map_err(AppError::DatabaseError)?
    else {
        return Ok(None);
    };

    let Some(hash) = user.password_hash else {
        return Ok(None);
    };
    let password_owned = password.to_string();
    let ok = password_work(move || verify_password(&password_owned, &hash)).await?;
    if ok {
        Ok(Some(user.id))
    } else {
        Ok(None)
    }
}

async fn authorize_git_repo(
    state: &AppState,
    headers: &HeaderMap,
    workspace_slug: &str,
    repo_slug_raw: &str,
    needs_write: bool,
) -> Result<SmartRepoRecord, Response> {
    let repo_slug = match engine::normalize_slug(repo_slug_raw) {
        Ok(s) => s,
        Err(err) => return Err(err.into_response()),
    };

    let repo = match sqlx::query_as::<_, SmartRepoRecord>(
        r#"
        SELECT r.id, r.workspace_id, r.visibility, r.is_archived
        FROM repositories r
        JOIN workspaces w ON w.id = r.workspace_id
        WHERE LOWER(w.slug) = LOWER($1) AND LOWER(r.slug) = LOWER($2)
        "#,
    )
    .bind(workspace_slug)
    .bind(&repo_slug)
    .fetch_optional(&state.pool)
    .await
    {
        Ok(Some(r)) => r,
        Ok(None) => return Err((StatusCode::NOT_FOUND, "Repository not found\n").into_response()),
        Err(err) => return Err(AppError::DatabaseError(err).into_response()),
    };

    if !needs_write && repo.visibility == "public" {
        return Ok(repo);
    }

    let user_id = match authenticate_git_request(state, headers, needs_write).await {
        Ok(Some(uid)) => uid,
        Ok(None) => return Err(unauthorized_basic_response()),
        Err(err) => return Err(err.into_response()),
    };

    let role = match verify_workspace_membership(&state.pool, repo.workspace_id, user_id).await {
        Ok(r) => r,
        Err(err) => return Err(err.into_response()),
    };

    if needs_write {
        if repo.is_archived {
            return Err((
                StatusCode::FORBIDDEN,
                "Repository is archived (read-only)\n",
            )
                .into_response());
        }
        if !role.can_edit_project() {
            return Err((
                StatusCode::FORBIDDEN,
                "Insufficient permissions to push to repository\n",
            )
                .into_response());
        }
    }

    Ok(repo)
}

async fn check_branch_protection(
    pool: &sqlx::PgPool,
    repo_id: Uuid,
    body: &[u8],
) -> Result<(), Response> {
    let updates = engine::parse_receive_pack_updates(body);
    if updates.is_empty() {
        return Ok(());
    }

    let rules = match sqlx::query_as::<_, ProtectionRuleCheck>(
        r#"
        SELECT branch_pattern, require_pr, block_deletion
        FROM branch_protection_rules
        WHERE repository_id = $1
        "#,
    )
    .bind(repo_id)
    .fetch_all(pool)
    .await
    {
        Ok(r) => r,
        Err(err) => return Err(AppError::DatabaseError(err).into_response()),
    };

    if rules.is_empty() {
        return Ok(());
    }

    for update in updates {
        let Some(branch) = update.ref_name.strip_prefix("refs/heads/") else {
            continue;
        };
        let is_delete = update.new_oid.bytes().all(|b| b == b'0');
        for rule in &rules {
            if !engine::branch_matches_pattern(branch, &rule.branch_pattern) {
                continue;
            }
            if is_delete && rule.block_deletion {
                return Err((
                    StatusCode::FORBIDDEN,
                    format!("Branch '{branch}' is protected against deletion\n"),
                )
                    .into_response());
            }
            if rule.require_pr {
                return Err((
                    StatusCode::FORBIDDEN,
                    format!(
                        "Direct pushes to protected branch '{branch}' require a pull request\n"
                    ),
                )
                    .into_response());
            }
        }
    }

    Ok(())
}

pub async fn info_refs(
    Path((workspace_slug, repo_slug)): Path<(String, String)>,
    Query(query): Query<InfoRefsQuery>,
    headers: HeaderMap,
    State(state): State<AppState>,
) -> Response {
    let needs_write = match query.service.as_str() {
        "git-upload-pack" => false,
        "git-receive-pack" => true,
        _ => return (StatusCode::BAD_REQUEST, "Unsupported git service\n").into_response(),
    };

    let repo = match authorize_git_repo(&state, &headers, &workspace_slug, &repo_slug, needs_write)
        .await
    {
        Ok(r) => r,
        Err(resp) => return resp,
    };

    let disk_path = engine::repo_disk_path(repo.workspace_id, repo.id);
    if !tokio::fs::try_exists(&disk_path).await.unwrap_or(false) {
        return (StatusCode::NOT_FOUND, "Bare repository missing on disk\n").into_response();
    }

    let payload = match engine::smart_http_info_refs(&disk_path, &query.service).await {
        Ok(bytes) => bytes,
        Err(err) => return err.into_response(),
    };

    let mut response = (StatusCode::OK, payload).into_response();
    let resp_headers = response.headers_mut();
    if let Ok(ct) = HeaderValue::from_str(&format!("application/x-{}-advertisement", query.service))
    {
        resp_headers.insert(header::CONTENT_TYPE, ct);
    }
    resp_headers.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("no-cache, max-age=0, must-revalidate"),
    );
    response
}

pub async fn upload_pack(
    Path((workspace_slug, repo_slug)): Path<(String, String)>,
    headers: HeaderMap,
    State(state): State<AppState>,
    body: Bytes,
) -> Response {
    let repo = match authorize_git_repo(&state, &headers, &workspace_slug, &repo_slug, false).await
    {
        Ok(r) => r,
        Err(resp) => return resp,
    };

    let disk_path = engine::repo_disk_path(repo.workspace_id, repo.id);
    let payload = match engine::smart_http_rpc(&disk_path, "git-upload-pack", &body).await {
        Ok(bytes) => bytes,
        Err(err) => return err.into_response(),
    };

    let mut response = (StatusCode::OK, payload).into_response();
    response.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/x-git-upload-pack-result"),
    );
    response
}

pub async fn receive_pack(
    Path((workspace_slug, repo_slug)): Path<(String, String)>,
    headers: HeaderMap,
    State(state): State<AppState>,
    body: Bytes,
) -> Response {
    let repo = match authorize_git_repo(&state, &headers, &workspace_slug, &repo_slug, true).await {
        Ok(r) => r,
        Err(resp) => return resp,
    };

    if let Err(resp) = check_branch_protection(&state.pool, repo.id, &body).await {
        return resp;
    }

    let disk_path = engine::repo_disk_path(repo.workspace_id, repo.id);
    let payload = match engine::smart_http_rpc(&disk_path, "git-receive-pack", &body).await {
        Ok(bytes) => bytes,
        Err(err) => return err.into_response(),
    };

    let pool = state.pool.clone();
    let repo_id = repo.id;
    let disk_path_clone = disk_path.clone();
    tokio::spawn(async move {
        let size = engine::compute_dir_size_bytes(disk_path_clone).await;
        let _ = sqlx::query(
            "UPDATE repositories SET size_bytes = $1, updated_at = NOW() WHERE id = $2",
        )
        .bind(size)
        .bind(repo_id)
        .execute(&pool)
        .await;
    });

    let mut response = (StatusCode::OK, payload).into_response();
    response.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/x-git-receive-pack-result"),
    );
    response
}
