//! Generic OpenID Connect (authorization code + PKCE) single sign-on.
//!
//! One provider, configured through `OIDC_*` environment variables. When the issuer or client id
//! is missing the feature is disabled: `/config` reports `enabled: false` and the other routes 404.
//!
//! Security properties:
//! * `state` is random, stored only as a SHA-256 hash, single-use, expires after 10 minutes, and is
//!   bound to the initiating browser through an HttpOnly cookie (prevents login CSRF).
//! * `nonce` is verified against the ID token; PKCE (S256) protects the code exchange.
//! * ID tokens are verified against the provider JWKS (asymmetric algorithms only, issuer,
//!   audience, expiry). Email must be present and `email_verified` must be true to link/create.

use std::{
    sync::{Arc, OnceLock},
    time::{Duration, Instant},
};

use axum::{
    extract::{Query, State},
    response::{IntoResponse, Redirect, Response},
    Json,
};
use axum_extra::extract::cookie::{Cookie, CookieJar, SameSite};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use chrono::{Duration as ChronoDuration, Utc};
use jsonwebtoken::{decode, decode_header, Algorithm, DecodingKey, Validation};
use rand::RngCore;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use uuid::Uuid;

use crate::{
    common::{
        auth::{configure_session_cookie, generate_session_token, hash_token, SESSION_COOKIE_NAME},
        error::AppError,
        state::AppState,
    },
    config::AppConfig,
};

const STATE_COOKIE: &str = "kanbrix_oidc_state";
const STATE_COOKIE_PATH: &str = "/api/v1/auth/oidc";
const ID_TOKEN_COOKIE: &str = "kanbrix_oidc_id_token";
const ID_TOKEN_COOKIE_PATH: &str = "/api/v1/auth/logout";
const STATE_TTL_MINUTES: i64 = 10;
const DISCOVERY_TTL: Duration = Duration::from_secs(600);
const ALLOWED_ALGORITHMS: [Algorithm; 9] = [
    Algorithm::RS256,
    Algorithm::RS384,
    Algorithm::RS512,
    Algorithm::PS256,
    Algorithm::PS384,
    Algorithm::PS512,
    Algorithm::ES256,
    Algorithm::ES384,
    Algorithm::EdDSA,
];

/// Failure inside the callback: (short code shown to the frontend, detail for server logs only).
type Fail = (&'static str, String);

fn fail<E: std::fmt::Display>(code: &'static str) -> impl FnOnce(E) -> Fail {
    move |e| (code, e.to_string())
}

#[derive(Debug, Clone)]
pub struct OidcConfig {
    pub issuer: String,
    pub internal_url: Option<String>,
    pub client_id: String,
    pub client_secret: Option<String>,
    pub redirect_uri: String,
    pub scopes: String,
    pub provider_name: Option<String>,
    pub single_logout: bool,
    pub role_sync_workspace_slug: Option<String>,
    pub role_claim: Option<String>,
}

fn env_nonempty(name: &str) -> Option<String> {
    std::env::var(name)
        .ok()
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
}

impl OidcConfig {
    /// Reads `OIDC_*` from the environment. Returns `None` (feature disabled) when the issuer or
    /// client id is not set.
    pub fn from_env(app: &AppConfig) -> Option<Self> {
        let issuer = env_nonempty("OIDC_ISSUER")?;
        let client_id = env_nonempty("OIDC_CLIENT_ID")?;
        let mut scopes =
            env_nonempty("OIDC_SCOPES").unwrap_or_else(|| "openid profile email".into());
        if !scopes.split_whitespace().any(|scope| scope == "openid") {
            scopes = format!("openid {scopes}");
        }
        Some(Self {
            issuer,
            internal_url: env_nonempty("OIDC_INTERNAL_URL"),
            client_id,
            client_secret: env_nonempty("OIDC_CLIENT_SECRET"),
            redirect_uri: env_nonempty("OIDC_REDIRECT_URI").unwrap_or_else(|| {
                format!(
                    "{}/api/v1/auth/oidc/callback",
                    app.client_origin.trim_end_matches('/')
                )
            }),
            scopes,
            provider_name: env_nonempty("OIDC_PROVIDER_NAME"),
            single_logout: env_nonempty("OIDC_SINGLE_LOGOUT")
                .and_then(|v| v.parse().ok())
                .unwrap_or(true),
            role_sync_workspace_slug: env_nonempty("OIDC_ROLE_SYNC_WORKSPACE_SLUG"),
            role_claim: env_nonempty("OIDC_ROLE_CLAIM"),
        })
    }
}

#[derive(Debug, Clone, Deserialize)]
struct Discovery {
    issuer: String,
    authorization_endpoint: String,
    token_endpoint: String,
    jwks_uri: String,
    #[serde(default)]
    end_session_endpoint: Option<String>,
    #[serde(default)]
    token_endpoint_auth_methods_supported: Option<Vec<String>>,
}

/// Rewrites an issuer-prefixed URL to `OIDC_INTERNAL_URL` for server-to-server back-channel calls
/// (e.g. Docker container-to-container Keycloak calls when the browser uses `localhost:8180`).
fn backchannel_url(cfg: &OidcConfig, url: &str) -> String {
    let Some(internal) = cfg.internal_url.as_deref() else {
        return url.to_string();
    };
    let issuer_base = cfg.issuer.trim_end_matches('/');
    let internal_base = internal.trim_end_matches('/');
    if let Some(rest) = url.strip_prefix(issuer_base) {
        if rest.is_empty() || rest.starts_with('/') {
            return format!("{internal_base}{rest}");
        }
    }
    url.to_string()
}

static HTTP: OnceLock<reqwest::Client> = OnceLock::new();
static DISCOVERY: tokio::sync::Mutex<Option<(Instant, String, Arc<Discovery>)>> =
    tokio::sync::Mutex::const_new(None);

fn http() -> &'static reqwest::Client {
    HTTP.get_or_init(|| {
        reqwest::Client::builder()
            .timeout(Duration::from_secs(10))
            .redirect(reqwest::redirect::Policy::none())
            .user_agent("Kanbrix-OIDC/1.0")
            .build()
            .expect("failed to build OIDC HTTP client")
    })
}

/// Provider endpoints must be HTTPS (plain HTTP only for loopback hosts or outside production).
fn endpoint_allowed(url: &str, app: &AppConfig) -> bool {
    let Ok(parsed) = reqwest::Url::parse(url) else {
        return false;
    };
    match parsed.scheme() {
        "https" => true,
        "http" => {
            let loopback = matches!(parsed.host_str(), Some("localhost" | "127.0.0.1" | "[::1]"));
            loopback || !app.app_env.eq_ignore_ascii_case("production")
        }
        _ => false,
    }
}

async fn discovery(cfg: &OidcConfig, app: &AppConfig) -> Result<Arc<Discovery>, Fail> {
    let mut cached = DISCOVERY.lock().await;
    if let Some((at, issuer, doc)) = cached.as_ref() {
        if issuer == &cfg.issuer && at.elapsed() < DISCOVERY_TTL {
            return Ok(doc.clone());
        }
    }
    if !endpoint_allowed(&cfg.issuer, app) {
        return Err(("provider_unavailable", "OIDC_ISSUER must use https".into()));
    }
    let discovery_base = cfg
        .internal_url
        .as_deref()
        .unwrap_or(&cfg.issuer)
        .trim_end_matches('/');
    let url = format!("{discovery_base}/.well-known/openid-configuration");
    let response = http()
        .get(&url)
        .send()
        .await
        .and_then(|r| r.error_for_status())
        .map_err(fail("provider_unavailable"))?;
    let doc: Discovery = response
        .json()
        .await
        .map_err(fail("provider_unavailable"))?;
    if doc.issuer.trim_end_matches('/') != cfg.issuer.trim_end_matches('/') {
        return Err((
            "provider_unavailable",
            format!("discovery issuer mismatch: {}", doc.issuer),
        ));
    }
    for endpoint in [
        &doc.authorization_endpoint,
        &doc.token_endpoint,
        &doc.jwks_uri,
    ] {
        if !endpoint_allowed(endpoint, app) {
            return Err((
                "provider_unavailable",
                format!("insecure endpoint in discovery document: {endpoint}"),
            ));
        }
    }
    let doc = Arc::new(doc);
    *cached = Some((Instant::now(), cfg.issuer.clone(), doc.clone()));
    Ok(doc)
}

fn random_hex(bytes: usize) -> String {
    let mut buf = vec![0u8; bytes];
    rand::thread_rng().fill_bytes(&mut buf);
    hex::encode(buf)
}

fn pkce_challenge(verifier: &str) -> String {
    URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()))
}

fn login_url(app: &AppConfig, error: Option<&str>) -> String {
    let base = format!("{}/login", app.client_origin.trim_end_matches('/'));
    match error {
        Some(code) => format!("{base}?sso_error={code}"),
        None => base,
    }
}

fn state_cookie(value: String, app: &AppConfig) -> Cookie<'static> {
    let mut cookie = Cookie::new(STATE_COOKIE, value);
    cookie.set_path(STATE_COOKIE_PATH);
    cookie.set_http_only(true);
    // The provider redirects back with a cross-site top-level GET, so Strict would drop the cookie.
    if app.cookie_same_site == "none" {
        cookie.set_same_site(SameSite::None);
        cookie.set_secure(true);
    } else {
        cookie.set_same_site(SameSite::Lax);
        if app.cookie_secure {
            cookie.set_secure(true);
        }
    }
    cookie
}

fn clear_state_cookie(jar: CookieJar, app: &AppConfig) -> CookieJar {
    let mut cookie = state_cookie(String::new(), app);
    cookie.set_max_age(time::Duration::seconds(0));
    jar.add(cookie)
}

fn id_token_cookie(value: String, app: &AppConfig) -> Cookie<'static> {
    let mut cookie = Cookie::new(ID_TOKEN_COOKIE, value);
    cookie.set_path(ID_TOKEN_COOKIE_PATH);
    cookie.set_http_only(true);
    if app.cookie_same_site == "none" {
        cookie.set_same_site(SameSite::None);
        cookie.set_secure(true);
    } else {
        cookie.set_same_site(SameSite::Lax);
        if app.cookie_secure {
            cookie.set_secure(true);
        }
    }
    cookie
}

pub fn clear_id_token_cookie(jar: CookieJar, app: &AppConfig) -> CookieJar {
    let mut cookie = id_token_cookie(String::new(), app);
    cookie.set_max_age(time::Duration::seconds(0));
    jar.add(cookie)
}

/// Builds the IdP RP-Initiated Logout URL if the user has an active OIDC session and
/// single logout is enabled. Returns `None` for local password sessions or when unsupported.
pub async fn build_logout_redirect(app: &AppConfig, jar: &CookieJar) -> Option<String> {
    let id_token = jar
        .get(ID_TOKEN_COOKIE)
        .map(|c| c.value().trim())
        .filter(|v| !v.is_empty())?;
    let cfg = OidcConfig::from_env(app)?;
    if !cfg.single_logout {
        return None;
    }
    let disc = discovery(&cfg, app).await.ok()?;
    let end_session = disc.end_session_endpoint.as_deref()?;
    if !endpoint_allowed(end_session, app) {
        return None;
    }
    let mut url = reqwest::Url::parse(end_session).ok()?;
    let post_logout = login_url(app, None);
    url.query_pairs_mut()
        .append_pair("id_token_hint", id_token)
        .append_pair("client_id", &cfg.client_id)
        .append_pair("post_logout_redirect_uri", &post_logout);
    Some(url.to_string())
}

fn error_redirect(jar: CookieJar, app: &AppConfig, code: &str) -> Response {
    (
        clear_state_cookie(jar, app),
        Redirect::to(&login_url(app, Some(code))),
    )
        .into_response()
}

#[derive(Serialize, utoipa::ToSchema)]
pub struct OidcPublicConfig {
    pub enabled: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub provider_name: Option<String>,
    pub local_login_enabled: bool,
    pub registration_enabled: bool,
}

#[utoipa::path(
    get,
    operation_id = "oidc_config",
    path = "/api/v1/auth/oidc/config",
    responses((status = 200, body = OidcPublicConfig)),
    tag = "auth"
)]
pub async fn config(State(state): State<AppState>) -> Json<OidcPublicConfig> {
    let cfg = OidcConfig::from_env(&state.config);
    let enabled = cfg.is_some();
    let local_login_enabled = state.config.allow_local_login || !enabled;
    Json(OidcPublicConfig {
        enabled,
        provider_name: cfg.and_then(|cfg| cfg.provider_name),
        local_login_enabled,
        registration_enabled: local_login_enabled && state.config.allow_registration,
    })
}

pub async fn start(State(state): State<AppState>, jar: CookieJar) -> Result<Response, AppError> {
    let cfg = OidcConfig::from_env(&state.config)
        .ok_or_else(|| AppError::NotFound("SSO is not configured".into()))?;

    let disc = match discovery(&cfg, &state.config).await {
        Ok(disc) => disc,
        Err((code, detail)) => {
            tracing::warn!("OIDC discovery failed: {detail}");
            return Ok(error_redirect(jar, &state.config, code));
        }
    };

    let oidc_state = random_hex(32);
    let nonce = random_hex(32);
    let verifier = random_hex(32);

    sqlx::query("DELETE FROM oidc_login_states WHERE expires_at < NOW()")
        .execute(&state.pool)
        .await?;
    sqlx::query(
        "INSERT INTO oidc_login_states (state_hash, nonce, code_verifier, expires_at)
         VALUES ($1, $2, $3, $4)",
    )
    .bind(hash_token(&oidc_state))
    .bind(&nonce)
    .bind(&verifier)
    .bind(Utc::now() + ChronoDuration::minutes(STATE_TTL_MINUTES))
    .execute(&state.pool)
    .await?;

    let mut url = reqwest::Url::parse(&disc.authorization_endpoint)
        .map_err(|_| AppError::Internal("Invalid OIDC authorization endpoint".into()))?;
    url.query_pairs_mut()
        .append_pair("response_type", "code")
        .append_pair("client_id", &cfg.client_id)
        .append_pair("redirect_uri", &cfg.redirect_uri)
        .append_pair("scope", &cfg.scopes)
        .append_pair("state", &oidc_state)
        .append_pair("nonce", &nonce)
        .append_pair("code_challenge", &pkce_challenge(&verifier))
        .append_pair("code_challenge_method", "S256");

    let mut cookie = state_cookie(oidc_state, &state.config);
    cookie.set_max_age(time::Duration::minutes(STATE_TTL_MINUTES));
    Ok((jar.add(cookie), Redirect::to(url.as_str())).into_response())
}

#[derive(Deserialize)]
pub struct CallbackQuery {
    code: Option<String>,
    state: Option<String>,
    error: Option<String>,
}

pub async fn callback(
    State(state): State<AppState>,
    jar: CookieJar,
    Query(query): Query<CallbackQuery>,
) -> Result<Response, AppError> {
    let cfg = OidcConfig::from_env(&state.config)
        .ok_or_else(|| AppError::NotFound("SSO is not configured".into()))?;

    match complete_login(&state, &cfg, &jar, query).await {
        Ok((token, id_token)) => {
            let mut cookie = Cookie::new(SESSION_COOKIE_NAME, token);
            configure_session_cookie(&mut cookie, &state.config);
            let mut jar = clear_state_cookie(jar.add(cookie), &state.config);
            if cfg.single_logout {
                let mut id_cookie = id_token_cookie(id_token, &state.config);
                id_cookie.set_max_age(time::Duration::hours(state.config.session_ttl_hours));
                jar = jar.add(id_cookie);
            }
            let target = format!(
                "{}/dashboard",
                state.config.client_origin.trim_end_matches('/')
            );
            Ok((jar, Redirect::to(&target)).into_response())
        }
        Err((code, detail)) => {
            tracing::warn!("OIDC login failed ({code}): {detail}");
            Ok(error_redirect(jar, &state.config, code))
        }
    }
}

/// Validates the callback and returns `(session_token, raw_id_token)` for the signed-in user.
async fn complete_login(
    state: &AppState,
    cfg: &OidcConfig,
    jar: &CookieJar,
    query: CallbackQuery,
) -> Result<(String, String), Fail> {
    let returned_state = query
        .state
        .filter(|value| !value.is_empty())
        .ok_or(("invalid_state", "missing state".to_string()))?;
    let state_hash = hash_token(&returned_state);

    // The state must come back in the same browser that started the flow.
    let bound = jar
        .get(STATE_COOKIE)
        .is_some_and(|cookie| hash_token(cookie.value()) == state_hash);
    if !bound {
        return Err(("invalid_state", "state cookie missing or mismatched".into()));
    }

    // Single use: consume the stored state whatever happens next.
    let stored: Option<(String, String)> = sqlx::query_as(
        "DELETE FROM oidc_login_states WHERE state_hash = $1 AND expires_at > NOW()
         RETURNING nonce, code_verifier",
    )
    .bind(&state_hash)
    .fetch_optional(&state.pool)
    .await
    .map_err(fail("server_error"))?;
    let (nonce, verifier) =
        stored.ok_or(("invalid_state", "unknown or expired state".to_string()))?;

    if let Some(error) = query.error {
        return Err((
            "provider_denied",
            format!("provider returned error: {error}"),
        ));
    }
    let code = query
        .code
        .filter(|value| !value.is_empty())
        .ok_or(("invalid_request", "missing authorization code".to_string()))?;

    let disc = discovery(cfg, &state.config).await?;
    let id_token = exchange_code(cfg, &disc, &code, &verifier).await?;
    let claims = verify_id_token(cfg, &disc, &id_token, &nonce).await?;
    let user_id = resolve_user(&state.pool, &disc.issuer, &claims).await?;
    sync_workspace_role(&state.pool, cfg, user_id, &claims).await;

    let (token, token_hash) = generate_session_token();
    sqlx::query("INSERT INTO sessions (user_id, token_hash, expires_at) VALUES ($1, $2, $3)")
        .bind(user_id)
        .bind(&token_hash)
        .bind(Utc::now() + ChronoDuration::hours(state.config.session_ttl_hours))
        .execute(&state.pool)
        .await
        .map_err(fail("server_error"))?;
    Ok((token, id_token))
}

async fn exchange_code(
    cfg: &OidcConfig,
    disc: &Discovery,
    code: &str,
    verifier: &str,
) -> Result<String, Fail> {
    #[derive(Deserialize)]
    struct TokenResponse {
        id_token: Option<String>,
    }

    let mut form = vec![
        ("grant_type", "authorization_code"),
        ("code", code),
        ("redirect_uri", cfg.redirect_uri.as_str()),
        ("code_verifier", verifier),
    ];
    let token_url = backchannel_url(cfg, &disc.token_endpoint);
    let mut request = http().post(&token_url);
    match cfg.client_secret.as_deref() {
        Some(secret) => {
            let methods = disc.token_endpoint_auth_methods_supported.as_deref();
            let basic_only = methods.is_some_and(|m| {
                !m.iter().any(|x| x == "client_secret_post")
                    && m.iter().any(|x| x == "client_secret_basic")
            });
            if basic_only {
                request = request.basic_auth(&cfg.client_id, Some(secret));
            } else {
                form.push(("client_id", cfg.client_id.as_str()));
                form.push(("client_secret", secret));
            }
        }
        None => form.push(("client_id", cfg.client_id.as_str())),
    }

    let response = request
        .form(&form)
        .send()
        .await
        .map_err(fail("token_exchange_failed"))?;
    if !response.status().is_success() {
        return Err((
            "token_exchange_failed",
            format!("token endpoint returned {}", response.status()),
        ));
    }
    let body: TokenResponse = response
        .json()
        .await
        .map_err(fail("token_exchange_failed"))?;
    body.id_token.ok_or((
        "token_exchange_failed",
        "token response had no id_token".to_string(),
    ))
}

#[derive(Debug, Deserialize)]
struct IdClaims {
    sub: String,
    nonce: Option<String>,
    azp: Option<String>,
    aud: Value,
    email: Option<String>,
    email_verified: Option<Value>,
    name: Option<String>,
    preferred_username: Option<String>,
    #[serde(flatten)]
    extra: serde_json::Map<String, Value>,
}

impl IdClaims {
    fn email_verified(&self) -> bool {
        match &self.email_verified {
            Some(Value::Bool(value)) => *value,
            Some(Value::String(value)) => value.eq_ignore_ascii_case("true"),
            _ => false,
        }
    }
}

async fn verify_id_token(
    cfg: &OidcConfig,
    disc: &Discovery,
    id_token: &str,
    expected_nonce: &str,
) -> Result<IdClaims, Fail> {
    let jwks_url = backchannel_url(cfg, &disc.jwks_uri);
    let jwks: Value = http()
        .get(&jwks_url)
        .send()
        .await
        .and_then(|r| r.error_for_status())
        .map_err(fail("invalid_id_token"))?
        .json()
        .await
        .map_err(fail("invalid_id_token"))?;
    let claims = validate_id_token(id_token, &jwks, &disc.issuer, &cfg.client_id)?;
    if claims.nonce.as_deref() != Some(expected_nonce) {
        return Err(("invalid_id_token", "nonce mismatch".into()));
    }
    Ok(claims)
}

/// Verifies signature, issuer, audience and expiry of an ID token against a JWKS document.
fn validate_id_token(
    id_token: &str,
    jwks: &Value,
    issuer: &str,
    client_id: &str,
) -> Result<IdClaims, Fail> {
    let header = decode_header(id_token).map_err(fail("invalid_id_token"))?;
    if !ALLOWED_ALGORITHMS.contains(&header.alg) {
        return Err((
            "invalid_id_token",
            format!("unsupported algorithm {:?}", header.alg),
        ));
    }

    let keys: Vec<&Value> = jwks
        .get("keys")
        .and_then(Value::as_array)
        .map(|keys| keys.iter().collect())
        .unwrap_or_default();
    let candidates: Vec<&Value> = match header.kid.as_deref() {
        Some(kid) => keys
            .into_iter()
            .filter(|key| key.get("kid").and_then(Value::as_str) == Some(kid))
            .collect(),
        None => keys
            .into_iter()
            .filter(|key| key.get("use").and_then(Value::as_str) != Some("enc"))
            .collect(),
    };
    let key = match candidates.as_slice() {
        [key] => *key,
        [] => return Err(("invalid_id_token", "no matching signing key".into())),
        _ => return Err(("invalid_id_token", "ambiguous signing key".into())),
    };
    let jwk: jsonwebtoken::jwk::Jwk =
        serde_json::from_value(key.clone()).map_err(fail("invalid_id_token"))?;
    let decoding_key = DecodingKey::from_jwk(&jwk).map_err(fail("invalid_id_token"))?;

    let mut validation = Validation::new(header.alg);
    validation.set_audience(&[client_id]);
    validation.set_issuer(&[issuer]);
    validation.set_required_spec_claims(&["exp", "iss", "aud", "sub"]);
    validation.leeway = 60;
    let claims = decode::<IdClaims>(id_token, &decoding_key, &validation)
        .map_err(fail("invalid_id_token"))?
        .claims;

    // Enforce strict numeric types on `exp` and `nbf` (defense against CVE-2026-25537
    // type-confusion where a malformed non-integer `nbf` could bypass validation).
    validate_time_claims(&claims.extra, Utc::now().timestamp(), 60)?;

    // With several audiences the authorized party must be this client (OIDC Core 3.1.3.7).
    let multiple_audiences = claims.aud.as_array().is_some_and(|aud| aud.len() > 1);
    if multiple_audiences && claims.azp.as_deref() != Some(client_id) {
        return Err(("invalid_id_token", "azp does not match client id".into()));
    }
    Ok(claims)
}

fn validate_time_claims(
    extra: &serde_json::Map<String, Value>,
    now: i64,
    leeway: i64,
) -> Result<(), Fail> {
    if let Some(exp_val) = extra.get("exp") {
        let Some(exp) = exp_val.as_i64() else {
            return Err(("invalid_id_token", "exp claim must be an integer".into()));
        };
        if now > exp.saturating_add(leeway) {
            return Err(("invalid_id_token", "id_token is expired".into()));
        }
    }
    if let Some(nbf_val) = extra.get("nbf") {
        let Some(nbf) = nbf_val.as_i64() else {
            return Err(("invalid_id_token", "nbf claim must be an integer".into()));
        };
        if nbf > now.saturating_add(leeway) {
            return Err(("invalid_id_token", "id_token is not yet valid".into()));
        }
    }
    Ok(())
}

fn display_name(claims: &IdClaims, email: &str) -> String {
    let name = claims
        .name
        .as_deref()
        .or(claims.preferred_username.as_deref())
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| email.split('@').next().unwrap_or(email).to_owned());
    name.chars().take(255).collect()
}

/// Finds or creates the Kanbrix user for the verified identity.
async fn resolve_user(pool: &sqlx::PgPool, issuer: &str, claims: &IdClaims) -> Result<Uuid, Fail> {
    let mut tx = pool.begin().await.map_err(fail("server_error"))?;

    let linked: Option<Uuid> = sqlx::query_scalar(
        "SELECT user_id FROM oidc_identities WHERE issuer = $1 AND subject = $2",
    )
    .bind(issuer)
    .bind(&claims.sub)
    .fetch_optional(&mut *tx)
    .await
    .map_err(fail("server_error"))?;
    if let Some(user_id) = linked {
        tx.commit().await.map_err(fail("server_error"))?;
        return Ok(user_id);
    }

    // First sign-in for this identity: link or create by verified email.
    let email = claims
        .email
        .as_deref()
        .map(|value| value.trim().to_lowercase())
        .filter(|value| !value.is_empty())
        .ok_or(("email_required", "id_token has no email claim".to_string()))?;
    if !claims.email_verified() {
        return Err((
            "email_not_verified",
            format!("email not verified for subject {}", claims.sub),
        ));
    }
    if email.len() > 255 || !email.contains('@') {
        return Err(("email_required", "invalid email claim".into()));
    }

    let existing: Option<Uuid> =
        sqlx::query_scalar("SELECT id FROM users WHERE lower(email) = $1 FOR UPDATE")
            .bind(&email)
            .fetch_optional(&mut *tx)
            .await
            .map_err(fail("server_error"))?;

    let user_id = match existing {
        Some(user_id) => {
            let other_identity: Option<Uuid> = sqlx::query_scalar(
                "SELECT id FROM oidc_identities WHERE user_id = $1 AND issuer = $2",
            )
            .bind(user_id)
            .bind(issuer)
            .fetch_optional(&mut *tx)
            .await
            .map_err(fail("server_error"))?;
            if other_identity.is_some() {
                return Err((
                    "account_conflict",
                    "user already linked to another subject".into(),
                ));
            }
            user_id
        }
        None => create_user(&mut tx, claims, &email).await?,
    };

    sqlx::query("INSERT INTO oidc_identities (user_id, issuer, subject) VALUES ($1, $2, $3)")
        .bind(user_id)
        .bind(issuer)
        .bind(&claims.sub)
        .execute(&mut *tx)
        .await
        .map_err(fail("server_error"))?;
    tx.commit().await.map_err(fail("server_error"))?;
    Ok(user_id)
}

/// Creates a password-less user plus a default workspace, mirroring password registration.
async fn create_user(
    tx: &mut sqlx::PgConnection,
    claims: &IdClaims,
    email: &str,
) -> Result<Uuid, Fail> {
    let name = display_name(claims, email);
    let user_id: Uuid = sqlx::query_scalar(
        "INSERT INTO users (name, email, password_hash) VALUES ($1, $2, NULL) RETURNING id",
    )
    .bind(&name)
    .bind(email)
    .fetch_one(&mut *tx)
    .await
    .map_err(fail("server_error"))?;

    let slug = format!(
        "{}-{}",
        name.to_lowercase()
            .chars()
            .filter(|c| c.is_alphanumeric())
            .take(12)
            .collect::<String>(),
        &user_id.to_string()[..6]
    );
    let workspace_id: Uuid = sqlx::query_scalar(
        "INSERT INTO workspaces (name, slug, owner_id) VALUES ($1, $2, $3) RETURNING id",
    )
    .bind(format!("{name}'s Workspace"))
    .bind(slug)
    .bind(user_id)
    .fetch_one(&mut *tx)
    .await
    .map_err(fail("server_error"))?;
    sqlx::query(
        "INSERT INTO workspace_members (workspace_id, user_id, role) VALUES ($1, $2, 'Owner')",
    )
    .bind(workspace_id)
    .bind(user_id)
    .execute(&mut *tx)
    .await
    .map_err(fail("server_error"))?;
    Ok(user_id)
}

fn push_string_roles(value: Option<&Value>, out: &mut Vec<String>) {
    match value {
        Some(Value::Array(items)) => {
            for item in items {
                if let Some(role) = item.as_str() {
                    out.push(role.to_string());
                }
            }
        }
        Some(Value::String(role)) => {
            for part in role.split(|c: char| c == ',' || c.is_whitespace()) {
                if !part.is_empty() {
                    out.push(part.to_string());
                }
            }
        }
        _ => {}
    }
}

/// Extracts the highest-privilege Kanbrix workspace role from Keycloak/OIDC ID token claims.
/// Checks custom `OIDC_ROLE_CLAIM` (if set), `roles`, `realm_access.roles`,
/// `resource_access.<client_id>.roles`, and `groups`.
fn resolve_workspace_role(claims: &IdClaims, cfg: &OidcConfig) -> Option<&'static str> {
    let mut raw_roles = Vec::new();
    if let Some(custom) = cfg.role_claim.as_deref() {
        push_string_roles(claims.extra.get(custom), &mut raw_roles);
    }
    push_string_roles(claims.extra.get("roles"), &mut raw_roles);
    push_string_roles(
        claims
            .extra
            .get("realm_access")
            .and_then(|v| v.get("roles")),
        &mut raw_roles,
    );
    push_string_roles(
        claims
            .extra
            .get("resource_access")
            .and_then(|v| v.get(&cfg.client_id))
            .and_then(|v| v.get("roles")),
        &mut raw_roles,
    );
    push_string_roles(claims.extra.get("groups"), &mut raw_roles);

    let mut best: Option<(u8, &'static str)> = None;
    for raw in raw_roles {
        let normalized = raw.trim().trim_start_matches('/').to_ascii_lowercase();
        let candidate = match normalized.as_str() {
            "kanbrix-owner" | "owner" => Some((4, "Owner")),
            "kanbrix-admin" | "admin" => Some((3, "Admin")),
            "kanbrix-member" | "member" => Some((2, "Member")),
            "kanbrix-viewer" | "viewer" => Some((1, "Viewer")),
            _ => None,
        };
        if let Some((rank, role)) = candidate {
            if best.is_none_or(|(best_rank, _)| rank > best_rank) {
                best = Some((rank, role));
            }
        }
    }
    best.map(|(_, role)| role)
}

/// Optionally synchronizes the user's membership role in `OIDC_ROLE_SYNC_WORKSPACE_SLUG`
/// based on Keycloak/OIDC role claims. Never demotes the workspace's `owner_id`.
async fn sync_workspace_role(
    pool: &sqlx::PgPool,
    cfg: &OidcConfig,
    user_id: Uuid,
    claims: &IdClaims,
) {
    let Some(slug) = cfg.role_sync_workspace_slug.as_deref() else {
        return;
    };
    let Some(role) = resolve_workspace_role(claims, cfg) else {
        return;
    };
    let workspace: Option<(Uuid, Uuid)> =
        match sqlx::query_as("SELECT id, owner_id FROM workspaces WHERE slug = $1")
            .bind(slug)
            .fetch_optional(pool)
            .await
        {
            Ok(row) => row,
            Err(err) => {
                tracing::warn!("OIDC role sync failed to query workspace '{slug}': {err}");
                return;
            }
        };
    let Some((workspace_id, owner_id)) = workspace else {
        tracing::warn!("OIDC role sync skipped: workspace slug '{slug}' not found");
        return;
    };
    let effective_role = if owner_id == user_id { "Owner" } else { role };
    if let Err(err) = sqlx::query(
        "INSERT INTO workspace_members (workspace_id, user_id, role)
         VALUES ($1, $2, $3)
         ON CONFLICT (workspace_id, user_id) DO UPDATE SET role = EXCLUDED.role",
    )
    .bind(workspace_id)
    .bind(user_id)
    .bind(effective_role)
    .execute(pool)
    .await
    {
        tracing::warn!("OIDC role sync failed to update membership in '{slug}': {err}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use jsonwebtoken::{encode, EncodingKey, Header};

    fn app(env: &str) -> AppConfig {
        let mut config = AppConfig::from_env();
        config.app_env = env.into();
        config.client_origin = "https://kanbrix.example/".into();
        config
    }

    #[test]
    fn pkce_challenge_matches_rfc7636_vector() {
        assert_eq!(
            pkce_challenge("dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk"),
            "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM"
        );
    }

    #[test]
    fn endpoints_must_be_https_in_production() {
        let prod = app("production");
        assert!(endpoint_allowed("https://idp.example/token", &prod));
        assert!(endpoint_allowed("http://localhost:8081/token", &prod));
        assert!(!endpoint_allowed("http://idp.example/token", &prod));
        assert!(!endpoint_allowed("javascript:alert(1)", &prod));
        assert!(endpoint_allowed(
            "http://idp.example/token",
            &app("development")
        ));
    }

    #[test]
    fn login_redirect_uses_client_origin() {
        let config = app("production");
        assert_eq!(
            login_url(&config, Some("invalid_state")),
            "https://kanbrix.example/login?sso_error=invalid_state"
        );
    }

    #[test]
    fn email_verified_accepts_bool_and_string() {
        let claims = |value: Option<Value>| IdClaims {
            sub: "s".into(),
            nonce: None,
            azp: None,
            aud: Value::Null,
            email: None,
            email_verified: value,
            name: None,
            preferred_username: None,
            extra: serde_json::Map::new(),
        };
        assert!(claims(Some(Value::Bool(true))).email_verified());
        assert!(claims(Some(Value::String("true".into()))).email_verified());
        assert!(!claims(Some(Value::Bool(false))).email_verified());
        assert!(!claims(None).email_verified());
    }

    #[test]
    fn symmetric_algorithms_are_rejected() {
        #[derive(Serialize)]
        struct Claims {
            sub: &'static str,
            aud: &'static str,
            iss: &'static str,
            exp: usize,
        }
        let token = encode(
            &Header::new(Algorithm::HS256),
            &Claims {
                sub: "s",
                aud: "client",
                iss: "https://idp",
                exp: usize::MAX / 2,
            },
            &EncodingKey::from_secret(b"secret"),
        )
        .unwrap();
        let jwks = serde_json::json!({ "keys": [{ "kty": "oct", "k": "c2VjcmV0" }] });
        let err = validate_id_token(&token, &jwks, "https://idp", "client").unwrap_err();
        assert_eq!(err.0, "invalid_id_token");
        assert!(err.1.contains("unsupported algorithm"));
    }

    #[test]
    fn time_claims_reject_type_confusion_and_immature_nbf() {
        let mut string_nbf = serde_json::Map::new();
        string_nbf.insert("nbf".into(), Value::String("99999999999".into()));
        let err = validate_time_claims(&string_nbf, 1_700_000_000, 60).unwrap_err();
        assert_eq!(err.0, "invalid_id_token");
        assert!(err.1.contains("nbf"));

        let mut future_nbf = serde_json::Map::new();
        future_nbf.insert("nbf".into(), serde_json::json!(1_700_000_500));
        let err = validate_time_claims(&future_nbf, 1_700_000_000, 60).unwrap_err();
        assert_eq!(err.0, "invalid_id_token");

        let mut string_exp = serde_json::Map::new();
        string_exp.insert("exp".into(), Value::String("never".into()));
        let err = validate_time_claims(&string_exp, 1_700_000_000, 60).unwrap_err();
        assert_eq!(err.0, "invalid_id_token");

        let mut valid = serde_json::Map::new();
        valid.insert("exp".into(), serde_json::json!(1_700_001_000));
        valid.insert("nbf".into(), serde_json::json!(1_699_999_900));
        assert!(validate_time_claims(&valid, 1_700_000_000, 60).is_ok());
    }

    #[test]
    fn backchannel_url_rewrites_issuer_prefix() {
        let cfg = OidcConfig {
            issuer: "http://localhost:8180/realms/kanbrix".into(),
            internal_url: Some("http://keycloak:8080/realms/kanbrix".into()),
            client_id: "kanbrix".into(),
            client_secret: None,
            redirect_uri: "http://localhost:5173/api/v1/auth/oidc/callback".into(),
            scopes: "openid profile email".into(),
            provider_name: Some("Keycloak".into()),
            single_logout: true,
            role_sync_workspace_slug: None,
            role_claim: None,
        };
        assert_eq!(
            backchannel_url(
                &cfg,
                "http://localhost:8180/realms/kanbrix/protocol/openid-connect/token"
            ),
            "http://keycloak:8080/realms/kanbrix/protocol/openid-connect/token"
        );
        assert_eq!(
            backchannel_url(&cfg, "https://other.example/token"),
            "https://other.example/token"
        );
    }

    #[test]
    fn resolve_workspace_role_picks_highest_keycloak_role() {
        let cfg = OidcConfig {
            issuer: "https://auth.example/realms/kanbrix".into(),
            internal_url: None,
            client_id: "kanbrix".into(),
            client_secret: None,
            redirect_uri: "https://kanbrix.example/api/v1/auth/oidc/callback".into(),
            scopes: "openid profile email".into(),
            provider_name: Some("Keycloak".into()),
            single_logout: true,
            role_sync_workspace_slug: Some("engineering".into()),
            role_claim: None,
        };
        let claims: IdClaims = serde_json::from_value(serde_json::json!({
            "sub": "u1",
            "aud": "kanbrix",
            "realm_access": { "roles": ["default-roles-kanbrix", "kanbrix-viewer"] },
            "resource_access": { "kanbrix": { "roles": ["kanbrix-admin"] } }
        }))
        .unwrap();
        assert_eq!(resolve_workspace_role(&claims, &cfg), Some("Admin"));

        let group_claims: IdClaims = serde_json::from_value(serde_json::json!({
            "sub": "u2",
            "aud": "kanbrix",
            "groups": ["/kanbrix-member"]
        }))
        .unwrap();
        assert_eq!(resolve_workspace_role(&group_claims, &cfg), Some("Member"));
    }
}
