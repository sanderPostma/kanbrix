use crate::{common::error::AppError, common::state::AppState};
use axum::{
    extract::{Request, State},
    http::{header, Method},
    middleware::Next,
    response::Response,
};
use std::{
    collections::{hash_map::DefaultHasher, HashMap, VecDeque},
    hash::{Hash, Hasher},
    net::SocketAddr,
    sync::Mutex,
    time::{Duration, Instant},
};

const RATE_LIMIT_SHARDS: usize = 64;
const MAX_KEYS_PER_SHARD: usize = 1024;

type RateLimitShard = Mutex<HashMap<String, VecDeque<Instant>>>;

pub struct RateLimiter {
    shards: Box<[RateLimitShard]>,
}

impl Default for RateLimiter {
    fn default() -> Self {
        let shards = (0..RATE_LIMIT_SHARDS)
            .map(|_| Mutex::new(HashMap::new()))
            .collect::<Vec<_>>()
            .into_boxed_slice();
        Self { shards }
    }
}

impl RateLimiter {
    fn shard_index(&self, key: &str) -> usize {
        let mut hasher = DefaultHasher::new();
        key.hash(&mut hasher);
        (hasher.finish() as usize) % self.shards.len()
    }

    pub fn check(&self, key: &str, limit: u32, window: Duration) -> bool {
        let now = Instant::now();
        let shard_idx = self.shard_index(key);
        let mut map = self.shards[shard_idx]
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        // Bound per-shard memory without locking out new legitimate keys during a flood.
        if map.len() >= MAX_KEYS_PER_SHARD && !map.contains_key(key) {
            map.retain(|_, queue| {
                while queue
                    .front()
                    .is_some_and(|at| now.duration_since(*at) > window)
                {
                    queue.pop_front();
                }
                !queue.is_empty()
            });
            if map.len() >= MAX_KEYS_PER_SHARD {
                if let Some(stalest_key) = map
                    .iter()
                    .min_by_key(|(_, queue)| queue.back().copied())
                    .map(|(k, _)| k.clone())
                {
                    map.remove(&stalest_key);
                }
            }
        }
        let entries = map.entry(key.to_owned()).or_default();
        while entries
            .front()
            .is_some_and(|at| now.duration_since(*at) > window)
        {
            entries.pop_front();
        }
        if entries.len() as u32 >= limit {
            return false;
        }
        entries.push_back(now);
        true
    }
}

pub(crate) fn client_ip(request: &Request, trust_proxy: bool) -> String {
    if trust_proxy {
        // Prefer the right-most X-Forwarded-For entry appended by the trusted proxy
        // before falling back to X-Real-IP, which some proxies do not overwrite.
        if let Some(ip) = request
            .headers()
            .get("x-forwarded-for")
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.rsplit(',').next())
            .map(str::trim)
            .filter(|value| !value.is_empty())
        {
            return ip.to_owned();
        }
        if let Some(ip) = request
            .headers()
            .get("x-real-ip")
            .and_then(|value| value.to_str().ok())
            .map(str::trim)
            .filter(|value| !value.is_empty())
        {
            return ip.to_owned();
        }
    }
    request
        .extensions()
        .get::<axum::extract::ConnectInfo<SocketAddr>>()
        .map(|info| info.0.ip().to_string())
        .unwrap_or_else(|| "unknown".into())
}

fn has_bearer(request: &Request) -> bool {
    request
        .headers()
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| {
            let (scheme, token) = value.split_once(' ').unwrap_or(("", ""));
            scheme.eq_ignore_ascii_case("Bearer") && !token.is_empty()
        })
}

fn normalize_origin(value: &str) -> &str {
    value.trim().trim_end_matches('/')
}

fn is_loopback_origin(value: &str) -> bool {
    let Ok(url) = reqwest::Url::parse(value) else {
        return false;
    };
    matches!(url.scheme(), "http" | "https")
        && matches!(url.host_str(), Some("localhost" | "127.0.0.1" | "[::1]"))
}

/// Browser origins permitted by the configured client allowlist. Development
/// additionally accepts loopback hosts, so Vite may use another local port.
pub fn is_allowed_browser_origin(origin: &str, client_origin: &str, development: bool) -> bool {
    let origin = normalize_origin(origin);
    let configured = client_origin
        .split(',')
        .map(normalize_origin)
        .filter(|value| !value.is_empty());

    configured.clone().any(|value| origin == value) || (development && is_loopback_origin(origin))
}

fn origin_matches_host(request: &Request, candidate: &str, trust_proxy: bool) -> bool {
    let Ok(url) = reqwest::Url::parse(candidate) else {
        return false;
    };
    let Some(origin_host) = url.host_str() else {
        return false;
    };
    let origin_authority = match url.port() {
        Some(port) => format!("{origin_host}:{port}"),
        None => origin_host.to_owned(),
    };
    let request_host = if trust_proxy {
        request
            .headers()
            .get("x-forwarded-host")
            .or_else(|| request.headers().get(header::HOST))
    } else {
        request.headers().get(header::HOST)
    }
    .and_then(|v| v.to_str().ok())
    .and_then(|v| v.split(',').next())
    .map(str::trim)
    .filter(|v| !v.is_empty());
    let Some(host) = request_host else {
        return false;
    };
    if !origin_authority.eq_ignore_ascii_case(host) {
        // Also compare host without default ports (80/443)
        let default_port = match url.scheme() {
            "https" => Some(443),
            "http" => Some(80),
            _ => None,
        };
        let normalized_host = match default_port {
            Some(p) => host.strip_suffix(&format!(":{p}")).unwrap_or(host),
            None => host,
        };
        if !origin_host.eq_ignore_ascii_case(normalized_host) {
            return false;
        }
    }
    if trust_proxy {
        if let Some(proto) = request
            .headers()
            .get("x-forwarded-proto")
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.split(',').next())
            .map(str::trim)
            .filter(|v| !v.is_empty())
        {
            return url.scheme().eq_ignore_ascii_case(proto);
        }
    }
    true
}

#[cfg(test)]
fn origin_matches(request: &Request, client_origin: &str) -> bool {
    origin_matches_env(request, client_origin, false, false)
}

fn origin_matches_env(
    request: &Request,
    client_origin: &str,
    development: bool,
    trust_proxy: bool,
) -> bool {
    let matches_allowed = |candidate: &str| {
        if is_allowed_browser_origin(candidate, client_origin, development) {
            return true;
        }
        origin_matches_host(request, candidate, trust_proxy)
    };

    if let Some(origin) = request
        .headers()
        .get(header::ORIGIN)
        .and_then(|value| value.to_str().ok())
    {
        return matches_allowed(origin);
    }
    if let Some(referer) = request
        .headers()
        .get(header::REFERER)
        .and_then(|value| value.to_str().ok())
    {
        if let Ok(url) = reqwest::Url::parse(referer) {
            let ref_origin = url.origin().ascii_serialization();
            if ref_origin != "null" && matches_allowed(&ref_origin) {
                return true;
            }
        }
        return client_origin.split(',').map(normalize_origin).any(|a| {
            referer == a
                || referer
                    .strip_prefix(a)
                    .is_some_and(|rest| rest.starts_with('/'))
        });
    }
    // Non-browser clients (CLI tools, scripts, API tests) omit both Origin and Referer.
    true
}

fn is_auth_path(path: &str) -> bool {
    matches!(
        path,
        "/api/v1/auth/login"
            | "/api/v1/auth/register"
            | "/api/v1/auth/password-reset"
            | "/api/v1/auth/password-reset/confirm"
            | "/api/v1/oauth/register"
            | "/api/v1/oauth/token"
            | "/api/v1/oauth/revoke"
    ) || (path.starts_with("/api/v1/auth/oidc/") && path != "/api/v1/auth/oidc/config")
}

fn is_public_oauth_protocol_path(path: &str) -> bool {
    matches!(
        path,
        "/api/v1/oauth/register" | "/api/v1/oauth/token" | "/api/v1/oauth/revoke"
    )
}

pub async fn protect(
    State(state): State<AppState>,
    request: Request,
    next: Next,
) -> Result<Response, AppError> {
    let path = request.uri().path().to_owned();
    let method = request.method().clone();
    let ip = client_ip(&request, state.config.trust_proxy);
    let window = Duration::from_secs(60);

    let auth_path = is_auth_path(&path);
    let limit = if auth_path {
        state.config.auth_rate_limit_per_minute
    } else {
        state.config.rate_limit_per_minute
    };
    let bucket = if auth_path {
        format!("auth:{ip}")
    } else {
        format!("api:{ip}")
    };
    if !state.rate_limiter.check(&bucket, limit, window) {
        return Err(AppError::AuthBusy);
    }

    let mutating = matches!(
        method,
        Method::POST | Method::PUT | Method::PATCH | Method::DELETE
    );
    if mutating
        && !state.config.is_test()
        && !has_bearer(&request)
        && !is_public_oauth_protocol_path(&path)
        && !origin_matches_env(
            &request,
            &state.config.client_origin,
            state.config.app_env.eq_ignore_ascii_case("development"),
            state.config.trust_proxy,
        )
    {
        return Err(AppError::Forbidden("Cross-site request blocked".into()));
    }

    Ok(next.run(request).await)
}

/// Rate-limiting middleware for non-browser protocol endpoints (`/git/*`, `/v2/*`,
/// `/ap/*`, `/.well-known/*`). Applies stricter auth limits to Git credential checks
/// and ActivityPub inbox ingestion without applying browser CSRF origin checks.
pub async fn rate_limit_protocol(
    State(state): State<AppState>,
    request: Request,
    next: Next,
) -> Result<Response, AppError> {
    let path = request.uri().path();
    let ip = client_ip(&request, state.config.trust_proxy);
    let window = Duration::from_secs(60);

    let strict = (path.starts_with("/git/")
        && request.headers().contains_key(header::AUTHORIZATION))
        || (path.starts_with("/ap/") && path.ends_with("/inbox"));
    let limit = if strict {
        state.config.auth_rate_limit_per_minute
    } else {
        state.config.rate_limit_per_minute
    };
    let bucket = if strict {
        format!("proto_auth:{ip}")
    } else {
        format!("proto:{ip}")
    };
    if !state.rate_limiter.check(&bucket, limit, window) {
        return Err(AppError::AuthBusy);
    }

    Ok(next.run(request).await)
}

#[cfg(test)]
mod tests {
    use super::{origin_matches, RateLimiter};
    use axum::{body::Body, extract::Request, http::header};
    use std::time::Duration;

    fn post_with_header(name: Option<header::HeaderName>, value: Option<&str>) -> Request {
        let mut builder = Request::builder()
            .method("POST")
            .uri("/api/v1/auth/register");
        if let (Some(name), Some(value)) = (name, value) {
            builder = builder.header(name, value);
        }
        builder.body(Body::empty()).unwrap()
    }

    #[test]
    fn rate_limiter_blocks_after_limit() {
        let limiter = RateLimiter::default();
        assert!(limiter.check("ip", 2, Duration::from_secs(60)));
        assert!(limiter.check("ip", 2, Duration::from_secs(60)));
        assert!(!limiter.check("ip", 2, Duration::from_secs(60)));
    }

    #[test]
    fn origin_matches_checks_origin_and_referer_headers() {
        let client = "http://localhost:5173";
        assert!(origin_matches(&post_with_header(None, None), client));
        assert!(origin_matches(
            &post_with_header(Some(header::ORIGIN), Some(client)),
            client
        ));
        assert!(!origin_matches(
            &post_with_header(Some(header::ORIGIN), Some("https://evil.example")),
            client
        ));
        assert!(!origin_matches(
            &post_with_header(Some(header::ORIGIN), Some("null")),
            client
        ));
        assert!(origin_matches(
            &post_with_header(Some(header::REFERER), Some("http://localhost:5173/login")),
            client
        ));
        assert!(!origin_matches(
            &post_with_header(
                Some(header::REFERER),
                Some("http://localhost:5173.evil.test/")
            ),
            client
        ));
    }

    #[test]
    fn origin_matches_allows_loopback_in_dev_and_same_host() {
        assert!(super::origin_matches_env(
            &post_with_header(Some(header::ORIGIN), Some("http://127.0.0.1:4173")),
            "http://localhost:5173/",
            true,
            false
        ));
        assert!(!super::origin_matches_env(
            &post_with_header(Some(header::ORIGIN), Some("http://127.0.0.1:4173")),
            "http://localhost:5173/",
            false,
            false
        ));
        let same_host = Request::builder()
            .method("POST")
            .uri("/api/v1/auth/login")
            .header(header::ORIGIN, "https://board.example.com")
            .header(header::HOST, "board.example.com")
            .header("x-forwarded-proto", "https")
            .body(Body::empty())
            .unwrap();
        assert!(super::origin_matches_env(
            &same_host,
            "http://localhost:5173",
            false,
            true
        ));
        let spoofed_forwarded_host = Request::builder()
            .method("POST")
            .uri("/api/v1/auth/login")
            .header(header::ORIGIN, "https://evil.example")
            .header(header::HOST, "board.example.com")
            .header("x-forwarded-host", "evil.example")
            .body(Body::empty())
            .unwrap();
        assert!(!super::origin_matches_env(
            &spoofed_forwarded_host,
            "http://localhost:5173",
            false,
            false
        ));
    }

    #[test]
    fn client_ip_prefers_forwarded_for_over_real_ip_when_trust_proxy() {
        let req = Request::builder()
            .uri("/api/v1/auth/login")
            .header("x-real-ip", "203.0.113.99")
            .header("x-forwarded-for", "198.51.100.1, 198.51.100.2")
            .body(Body::empty())
            .unwrap();
        assert_eq!(super::client_ip(&req, true), "198.51.100.2");
        assert_eq!(super::client_ip(&req, false), "unknown");
    }

    #[test]
    fn browser_origin_allowlist_preserves_production_boundaries() {
        assert!(super::is_allowed_browser_origin(
            "http://localhost:4173",
            "http://localhost:5173",
            true
        ));
        assert!(!super::is_allowed_browser_origin(
            "http://localhost:4173",
            "http://localhost:5173",
            false
        ));
        assert!(!super::is_allowed_browser_origin(
            "https://evil.example",
            "http://localhost:5173",
            true
        ));
    }
}
