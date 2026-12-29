use std::time::Instant;

use axum::{
    extract::State,
    http::{header, HeaderMap, HeaderValue, StatusCode},
    response::{IntoResponse, Response},
    Json,
};
use chrono::{DateTime, Utc};
use serde::Serialize;
use utoipa::ToSchema;

use crate::common::{
    auth::{hash_token, AuthenticatedUser},
    db::DatabaseBackend,
    error::AppError,
    state::AppState,
};

#[derive(Debug, Serialize, ToSchema)]
pub struct DatabaseStatus {
    pub status: &'static str,
    pub backend: &'static str,
    pub latency_ms: u64,
    pub pool_size: u32,
    pub idle_connections: usize,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct CacheStatus {
    pub status: &'static str,
    pub backend: &'static str,
    pub memory_entries: usize,
    pub file_entries: usize,
    pub hits: u64,
    pub misses: u64,
    pub estimated_memory_bytes: usize,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct SystemStatusResponse {
    pub status: &'static str,
    pub checked_at: DateTime<Utc>,
    pub uptime_seconds: u64,
    pub api_version: &'static str,
    pub environment: String,
    pub storage_backend: String,
    pub realtime_subscribers: usize,
    pub database: DatabaseStatus,
    pub cache: CacheStatus,
}

#[utoipa::path(
    get,
    path = "/api/v1/system/status",
    responses((status = 200, body = SystemStatusResponse)),
    tag = "system"
)]
pub async fn get_status(
    _auth_user: AuthenticatedUser,
    State(state): State<AppState>,
) -> Result<Json<SystemStatusResponse>, AppError> {
    let db_start = Instant::now();
    let db_ok = sqlx::query("SELECT 1").execute(&state.pool).await.is_ok();
    let db_latency_ms = db_start.elapsed().as_millis() as u64;

    let cache_status = state.cache.status().await;
    let overall = if db_ok && cache_status != "degraded" {
        "operational"
    } else {
        "degraded"
    };

    let storage_backend = std::env::var("STORAGE_BACKEND")
        .ok()
        .map(|v| v.trim().to_ascii_lowercase())
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| "local".to_string());

    let explicit_backend = if state.config.database_backend.is_empty() {
        None
    } else {
        Some(state.config.database_backend.as_str())
    };
    let db_backend = DatabaseBackend::detect(explicit_backend, &state.config.database_url);
    let cache_stats = state.cache.stats();

    Ok(Json(SystemStatusResponse {
        status: overall,
        checked_at: Utc::now(),
        uptime_seconds: state.started_at.elapsed().as_secs(),
        api_version: env!("CARGO_PKG_VERSION"),
        environment: state.config.app_env.clone(),
        storage_backend,
        realtime_subscribers: state.events.receiver_count(),
        database: DatabaseStatus {
            status: if db_ok { "connected" } else { "unavailable" },
            backend: db_backend.as_str(),
            latency_ms: db_latency_ms,
            pool_size: state.pool.size(),
            idle_connections: state.pool.num_idle(),
        },
        cache: CacheStatus {
            status: cache_status,
            backend: state.cache.backend_name(),
            memory_entries: cache_stats.entries,
            file_entries: cache_stats.file_entries,
            hits: cache_stats.hits,
            misses: cache_stats.misses,
            estimated_memory_bytes: cache_stats.estimated_memory_bytes,
        },
    }))
}

fn constant_time_eq(a: &str, b: &str) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (x, y) in a.bytes().zip(b.bytes()) {
        diff |= x ^ y;
    }
    diff == 0
}

pub async fn get_metrics(headers: HeaderMap, State(state): State<AppState>) -> Response {
    if let Some(expected) = state.config.metrics_token.as_deref() {
        let provided = headers
            .get(header::AUTHORIZATION)
            .and_then(|v| v.to_str().ok())
            .and_then(|v| {
                let (scheme, token) = v.split_once(' ')?;
                (scheme.eq_ignore_ascii_case("Bearer") && !token.is_empty()).then_some(token)
            });
        let authorized = provided
            .is_some_and(|token| constant_time_eq(&hash_token(token), &hash_token(expected)));
        if !authorized {
            return (StatusCode::UNAUTHORIZED, "Metrics authentication required").into_response();
        }
    }

    let db_up = i32::from(sqlx::query("SELECT 1").execute(&state.pool).await.is_ok());
    let uptime = state.started_at.elapsed().as_secs();
    let pool_size = state.pool.size();
    let pool_idle = state.pool.num_idle();
    let subscribers = state.events.receiver_count();
    let cache_stats = state.cache.stats();
    let cache_entries = cache_stats.entries;
    let cache_file_entries = cache_stats.file_entries;
    let cache_hits = cache_stats.hits;
    let cache_misses = cache_stats.misses;
    let cache_mem_bytes = cache_stats.estimated_memory_bytes;

    let body = format!(
        "# HELP kanbrix_uptime_seconds Process uptime in seconds.\n\
         # TYPE kanbrix_uptime_seconds gauge\n\
         kanbrix_uptime_seconds {uptime}\n\
         # HELP kanbrix_db_up Whether the configured database responded to SELECT 1.\n\
         # TYPE kanbrix_db_up gauge\n\
         kanbrix_db_up {db_up}\n\
         # HELP kanbrix_db_pool_size Total database connections in the pool.\n\
         # TYPE kanbrix_db_pool_size gauge\n\
         kanbrix_db_pool_size {pool_size}\n\
         # HELP kanbrix_db_pool_idle Idle database connections in the pool.\n\
         # TYPE kanbrix_db_pool_idle gauge\n\
         kanbrix_db_pool_idle {pool_idle}\n\
         # HELP kanbrix_realtime_subscribers Active WebSocket board subscribers.\n\
         # TYPE kanbrix_realtime_subscribers gauge\n\
         kanbrix_realtime_subscribers {subscribers}\n\
         # HELP kanbrix_cache_entries Active metadata entries in the native in-memory cache.\n\
         # TYPE kanbrix_cache_entries gauge\n\
         kanbrix_cache_entries {cache_entries}\n\
         # HELP kanbrix_cache_file_entries Active file entries in the native in-memory cache.\n\
         # TYPE kanbrix_cache_file_entries gauge\n\
         kanbrix_cache_file_entries {cache_file_entries}\n\
         # HELP kanbrix_cache_hits_total Total in-memory cache hits.\n\
         # TYPE kanbrix_cache_hits_total counter\n\
         kanbrix_cache_hits_total {cache_hits}\n\
         # HELP kanbrix_cache_misses_total Total in-memory cache misses.\n\
         # TYPE kanbrix_cache_misses_total counter\n\
         kanbrix_cache_misses_total {cache_misses}\n\
         # HELP kanbrix_cache_memory_bytes Estimated memory usage of the in-memory cache in bytes.\n\
         # TYPE kanbrix_cache_memory_bytes gauge\n\
         kanbrix_cache_memory_bytes {cache_mem_bytes}\n"
    );

    (
        StatusCode::OK,
        [(
            header::CONTENT_TYPE,
            HeaderValue::from_static("text/plain; version=0.0.4; charset=utf-8"),
        )],
        body,
    )
        .into_response()
}
