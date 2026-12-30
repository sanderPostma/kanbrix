use crate::config::AppConfig;
use sqlx::PgPool;
use std::sync::Arc;
use std::time::Instant;
use tokio::sync::Semaphore;

/// The most lists of branches that git makes at a time for the development of issues.
pub const BRANCH_LISTINGS: usize = 8;

#[derive(Clone)]
pub struct AppState {
    pub cache: super::cache::Cache,
    pub events: tokio::sync::broadcast::Sender<super::live::LiveEvent>,
    pub presence: Arc<super::live::PresenceRegistry>,
    pub pool: PgPool,
    pub config: Arc<AppConfig>,
    /// The HTTP client for GitHub's API; it follows no redirect.
    pub github_http: reqwest::Client,
    pub rate_limiter: Arc<super::security::RateLimiter>,
    /// Places for listing the branches of a repository while an issue is read, for the whole
    /// server.
    pub branch_listings: Arc<Semaphore>,
    pub started_at: Instant,
}

impl AppState {
    pub fn new(pool: PgPool, config: AppConfig) -> Self {
        Self {
            cache: super::cache::Cache::from_env(),
            events: tokio::sync::broadcast::channel(512).0,
            presence: Arc::new(super::live::PresenceRegistry::default()),
            pool,
            config: Arc::new(config),
            github_http: crate::domain::github::client::http_client()
                .expect("the HTTP client for GitHub can be built"),
            rate_limiter: Arc::new(super::security::RateLimiter::default()),
            branch_listings: Arc::new(Semaphore::new(BRANCH_LISTINGS)),
            started_at: Instant::now(),
        }
    }
}
