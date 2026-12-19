use axum::{extract::State, http::StatusCode, response::IntoResponse, Json};
use axum_extra::extract::cookie::{Cookie, CookieJar};
use chrono::{Duration, Utc};
use validator::Validate;

use crate::{
    common::{
        auth::{
            configure_session_cookie, generate_session_token, hash_password, hash_token,
            password_work, session_cookie_values, verify_password, AuthenticatedUser,
            LEGACY_SESSION_COOKIE_NAME, SESSION_COOKIE_NAME,
        },
        error::AppError,
        state::AppState,
    },
    domain::auth::{
        dto::{AuthResponse, LoginRequest, RegisterRequest, UserResponse},
        oidc::OidcConfig,
    },
};

#[utoipa::path(post,path="/api/v1/auth/register",request_body=RegisterRequest,responses((status=201,body=AuthResponse)))]
pub async fn register(
    State(state): State<AppState>,
    jar: CookieJar,
    Json(payload): Json<RegisterRequest>,
) -> Result<(CookieJar, impl IntoResponse), AppError> {
    // With open registration off, only invited people can sign up. The invitation is
    // claimed in the same transaction as the account, so an invalid token creates nothing.
    let has_invitation = payload
        .invitation_token
        .as_deref()
        .is_some_and(|token| !token.trim().is_empty());
    if !state.config.allow_registration && !has_invitation {
        return Err(AppError::Forbidden(
            "Registration on this instance is by invitation only.".into(),
        ));
    }
    if !state.config.allow_local_login && OidcConfig::from_env(&state.config).is_some() {
        return Err(AppError::Forbidden(
            "Local registration is disabled. Please sign in with SSO.".into(),
        ));
    }

    payload
        .validate()
        .map_err(|e| AppError::ValidationError(e.to_string()))?;

    let email = payload.email.trim().to_ascii_lowercase();
    let existing: Option<uuid::Uuid> =
        sqlx::query_scalar("SELECT id FROM users WHERE lower(email) = $1")
            .bind(&email)
            .fetch_optional(&state.pool)
            .await
            .map_err(AppError::DatabaseError)?;

    if existing.is_some() {
        return Err(AppError::Conflict(
            "User with this email already exists".into(),
        ));
    }

    let password = payload.password;
    let password_hash = password_work(move || hash_password(&password)).await?;

    let mut tx = state.pool.begin().await.map_err(AppError::DatabaseError)?;

    let user_row = sqlx::query!(
        r#"
        INSERT INTO users (name, email, password_hash)
        VALUES ($1, $2, $3)
        RETURNING id, name, email, avatar_url, created_at
        "#,
        payload.name,
        email,
        password_hash
    )
    .fetch_one(&mut *tx)
    .await
    .map_err(AppError::DatabaseError)?;

    // Create a default workspace for the newly registered user
    let default_slug = format!(
        "{}-{}",
        payload
            .name
            .to_lowercase()
            .chars()
            .filter(|c| c.is_alphanumeric())
            .take(12)
            .collect::<String>(),
        &user_row.id.to_string()[..6]
    );

    let workspace_row = sqlx::query!(
        r#"
        INSERT INTO workspaces (name, slug, owner_id)
        VALUES ($1, $2, $3)
        RETURNING id
        "#,
        format!("{}'s Workspace", payload.name),
        default_slug,
        user_row.id
    )
    .fetch_one(&mut *tx)
    .await
    .map_err(AppError::DatabaseError)?;

    sqlx::query!(
        r#"
        INSERT INTO workspace_members (workspace_id, user_id, role)
        VALUES ($1, $2, 'Owner')
        "#,
        workspace_row.id,
        user_row.id
    )
    .execute(&mut *tx)
    .await
    .map_err(AppError::DatabaseError)?;

    // Create session
    let (token, token_hash) = generate_session_token();
    let expires_at = Utc::now() + Duration::hours(state.config.session_ttl_hours);

    sqlx::query(
        r#"
        INSERT INTO sessions (user_id, token_hash, expires_at)
        VALUES ($1, $2, $3)
        "#,
    )
    .bind(user_row.id)
    .bind(&token_hash)
    .bind(expires_at)
    .execute(&mut *tx)
    .await
    .map_err(AppError::DatabaseError)?;

    if let Some(token) = payload.invitation_token.as_deref() {
        crate::domain::workspaces::handlers::claim_invitation(
            &mut tx,
            user_row.id,
            &user_row.email,
            token,
        )
        .await?;
    }
    tx.commit().await?;

    let mut cookie = Cookie::new(SESSION_COOKIE_NAME, token);
    configure_session_cookie(&mut cookie, &state.config);
    let updated_jar = jar.add(cookie);

    let user_resp = UserResponse {
        id: user_row.id,
        can_manage_instance_backups: state.config.can_manage_instance_backups(user_row.id),
        name: user_row.name,
        email: user_row.email,
        avatar_url: user_row.avatar_url,
        created_at: user_row.created_at,
    };

    Ok((
        updated_jar,
        (
            StatusCode::CREATED,
            Json(AuthResponse {
                user: user_resp,
                joined_workspace_id: None,
            }),
        ),
    ))
}

#[derive(sqlx::FromRow)]
struct LoginRow {
    id: uuid::Uuid,
    name: String,
    email: String,
    password_hash: Option<String>,
    avatar_url: Option<String>,
    created_at: chrono::DateTime<Utc>,
}

#[utoipa::path(post,path="/api/v1/auth/login",request_body=LoginRequest,responses((status=200,body=AuthResponse)))]
pub async fn login(
    State(state): State<AppState>,
    jar: CookieJar,
    Json(payload): Json<LoginRequest>,
) -> Result<(CookieJar, impl IntoResponse), AppError> {
    if !state.config.allow_local_login && OidcConfig::from_env(&state.config).is_some() {
        return Err(AppError::Forbidden(
            "Local email/password login is disabled. Please sign in with SSO.".into(),
        ));
    }

    payload
        .validate()
        .map_err(|e| AppError::ValidationError(e.to_string()))?;

    // Runtime query: `password_hash` is NULL for SSO-only users.
    let email = payload.email.trim().to_ascii_lowercase();
    let user = sqlx::query_as::<_, LoginRow>(
        r#"
        SELECT id, name, email, password_hash, avatar_url, created_at
        FROM users
        WHERE lower(email) = $1
        "#,
    )
    .bind(&email)
    .fetch_optional(&state.pool)
    .await
    .map_err(AppError::DatabaseError)?
    .ok_or_else(|| AppError::Unauthorized("Invalid email or password".into()))?;

    let password = payload.password;
    let attempt = sqlx::query!(
        "UPDATE users SET
        login_attempts = CASE WHEN login_window > now() - interval '1 minute'
                              THEN login_attempts + 1 ELSE 1 END,
        login_window = CASE WHEN login_window > now() - interval '1 minute'
                            THEN login_window ELSE now() END
        WHERE id = $1 AND (login_window IS NULL OR login_window <= now() - interval '1 minute'
                           OR login_attempts < 10)",
        user.id
    )
    .execute(&state.pool)
    .await?;
    if attempt.rows_affected() == 0 {
        return Err(AppError::AuthBusy);
    }
    let hash = user.password_hash.clone();
    let is_valid = password_work(move || match hash {
        Some(hash) => verify_password(&password, &hash),
        // SSO-only account: never valid, but spend the same hashing time as a real check.
        None => hash_password(&password).map(|_| false),
    })
    .await?;
    if !is_valid {
        return Err(AppError::Unauthorized("Invalid email or password".into()));
    }

    let (totp_enabled, totp_secret, recovery_hashes): (bool, Option<String>, Vec<String>) =
        sqlx::query_as(
            "SELECT totp_enabled, totp_secret, totp_recovery_hashes FROM users WHERE id = $1",
        )
        .bind(user.id)
        .fetch_one(&state.pool)
        .await
        .map_err(AppError::DatabaseError)?;

    let mut consumed_recovery_hash: Option<String> = None;
    if totp_enabled {
        let Some(code) = payload
            .totp_code
            .as_deref()
            .map(str::trim)
            .filter(|c| !c.is_empty())
        else {
            return Err(AppError::Unauthorized("MFA_REQUIRED".into()));
        };
        let totp_ok = totp_secret
            .as_deref()
            .is_some_and(|s| super::mfa::verify_totp(s, code, Utc::now().timestamp()));
        if !totp_ok {
            let candidate_hash = crate::common::auth::hash_token(&code.to_ascii_uppercase());
            if recovery_hashes.contains(&candidate_hash) {
                consumed_recovery_hash = Some(candidate_hash);
            } else {
                return Err(AppError::Unauthorized(
                    "Invalid two-factor authentication code".into(),
                ));
            }
        }
    }

    let mut tx = state.pool.begin().await?;
    if let Some(used_hash) = consumed_recovery_hash {
        sqlx::query(
            "UPDATE users SET totp_recovery_hashes = array_remove(totp_recovery_hashes, $1) WHERE id = $2",
        )
        .bind(used_hash)
        .bind(user.id)
        .execute(&mut *tx)
        .await
        .map_err(AppError::DatabaseError)?;
    }

    let (token, token_hash) = generate_session_token();
    let expires_at = Utc::now() + Duration::hours(state.config.session_ttl_hours);

    sqlx::query!(
        r#"
        INSERT INTO sessions (user_id, token_hash, expires_at)
        VALUES ($1, $2, $3)
        "#,
        user.id,
        token_hash,
        expires_at
    )
    .execute(&mut *tx)
    .await
    .map_err(AppError::DatabaseError)?;

    if let Some(token) = payload.invitation_token.as_deref() {
        crate::domain::workspaces::handlers::claim_invitation(&mut tx, user.id, &user.email, token)
            .await?;
    }
    tx.commit().await?;

    let mut cookie = Cookie::new(SESSION_COOKIE_NAME, token);
    configure_session_cookie(&mut cookie, &state.config);
    let updated_jar = jar.add(cookie);

    let user_resp = UserResponse {
        id: user.id,
        can_manage_instance_backups: state.config.can_manage_instance_backups(user.id),
        name: user.name,
        email: user.email,
        avatar_url: user.avatar_url,
        created_at: user.created_at,
    };

    Ok((
        updated_jar,
        (
            StatusCode::OK,
            Json(AuthResponse {
                user: user_resp,
                joined_workspace_id: None,
            }),
        ),
    ))
}

#[utoipa::path(post,path="/api/v1/auth/logout",responses((status=204)))]
pub async fn logout(
    State(state): State<AppState>,
    jar: CookieJar,
    headers: axum::http::HeaderMap,
) -> Result<(CookieJar, impl IntoResponse), AppError> {
    let bearer = headers
        .get(axum::http::header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .and_then(parse_bearer_token);
    let cookie_tokens = session_cookie_values(&jar);
    let cookie_refs: Vec<&str> = cookie_tokens.iter().map(String::as_str).collect();
    for token_hash in session_token_hashes(&cookie_refs, bearer) {
        sqlx::query!(
            "UPDATE sessions SET revoked_at = NOW() WHERE token_hash = $1",
            token_hash
        )
        .execute(&state.pool)
        .await?;
    }

    let redirect_url = super::oidc::build_logout_redirect(&state.config, &jar).await;

    let mut updated_jar = super::oidc::clear_id_token_cookie(jar, &state.config);
    for name in [SESSION_COOKIE_NAME, LEGACY_SESSION_COOKIE_NAME] {
        let mut removal_cookie = Cookie::new(name, "");
        configure_session_cookie(&mut removal_cookie, &state.config);
        removal_cookie.set_max_age(time::Duration::seconds(0));
        updated_jar = updated_jar.add(removal_cookie);
    }

    if let Some(redirect_url) = redirect_url {
        return Ok((
            updated_jar,
            (
                StatusCode::OK,
                Json(serde_json::json!({ "redirect_url": redirect_url })),
            )
                .into_response(),
        ));
    }

    Ok((updated_jar, StatusCode::NO_CONTENT.into_response()))
}

fn parse_bearer_token(header: &str) -> Option<&str> {
    let (scheme, token) = header.split_once(' ')?;
    (scheme.eq_ignore_ascii_case("Bearer") && !token.is_empty()).then_some(token)
}

fn session_token_hashes(cookies: &[&str], bearer: Option<&str>) -> Vec<String> {
    let mut tokens = Vec::with_capacity(cookies.len() + 1);
    for cookie in cookies {
        let hash = hash_token(cookie);
        if !tokens.contains(&hash) {
            tokens.push(hash);
        }
    }
    if let Some(bearer) = bearer {
        let hash = hash_token(bearer);
        if !tokens.contains(&hash) {
            tokens.push(hash);
        }
    }
    tokens
}

#[cfg(test)]
mod logout_tests {
    use super::{parse_bearer_token, session_token_hashes};
    use crate::common::auth::hash_token;

    #[test]
    fn bearer_scheme_is_case_insensitive() {
        assert_eq!(parse_bearer_token("bEaReR token"), Some("token"));
        assert_eq!(parse_bearer_token("Basic token"), None);
        assert_eq!(parse_bearer_token("Bearer "), None);
    }

    #[test]
    fn logout_hashes_each_presented_session() {
        assert_eq!(
            session_token_hashes(&["cookie-token"], Some("bearer-token")),
            vec![hash_token("cookie-token"), hash_token("bearer-token")]
        );
        assert_eq!(session_token_hashes(&[], None), Vec::<String>::new());
    }

    #[test]
    fn logout_hashes_cookie_and_bearer_tokens_for_revocation() {
        assert_eq!(
            session_token_hashes(&["cookie-token"], None),
            vec![hash_token("cookie-token")]
        );
        assert_eq!(
            session_token_hashes(&[], Some("bearer-token")),
            vec![hash_token("bearer-token")]
        );
    }

    #[test]
    fn logout_hashes_current_and_legacy_cookies() {
        assert_eq!(
            session_token_hashes(&["new", "legacy"], Some("new")),
            vec![hash_token("new"), hash_token("legacy")]
        );
    }
}

#[utoipa::path(get,path="/api/v1/auth/me",responses((status=200,body=UserResponse)))]
pub async fn me(
    auth_user: AuthenticatedUser,
    State(state): State<AppState>,
) -> Result<Json<UserResponse>, AppError> {
    let user = sqlx::query!(
        r#"
        SELECT id, name, email, avatar_url, created_at
        FROM users
        WHERE id = $1
        "#,
        auth_user.id
    )
    .fetch_one(&state.pool)
    .await
    .map_err(AppError::DatabaseError)?;

    Ok(Json(UserResponse {
        id: user.id,
        can_manage_instance_backups: state.config.can_manage_instance_backups(user.id),
        name: user.name,
        email: user.email,
        avatar_url: user.avatar_url,
        created_at: user.created_at,
    }))
}
