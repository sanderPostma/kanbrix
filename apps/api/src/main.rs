use kanbrix_api::{
    common::{
        db::{resolve_pool_url, DatabaseBackend},
        state::AppState,
    },
    config::AppConfig,
    domain, routes,
};
use sqlx::postgres::PgPoolOptions;
use std::net::SocketAddr;
use tracing_subscriber::{layer::SubscriberExt, util::SubscriberInitExt};

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let config = AppConfig::from_env();

    tracing_subscriber::registry()
        .with(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "kanbrix_api=debug,tower_http=debug".into()),
        )
        .with(tracing_subscriber::fmt::layer())
        .init();

    tracing::info!(
        "Starting Kanbrix API v{} in {} mode",
        env!("CARGO_PKG_VERSION"),
        config.app_env
    );

    let explicit_backend = if config.database_backend.is_empty() {
        None
    } else {
        Some(config.database_backend.as_str())
    };
    let (db_backend, pool_url) = resolve_pool_url(
        explicit_backend,
        &config.database_url,
        config.mariadb_bridge_url.as_deref(),
    )
    .map_err(|msg| {
        tracing::error!("{msg}");
        std::io::Error::new(std::io::ErrorKind::InvalidInput, msg)
    })?;

    let pool = PgPoolOptions::new()
        .max_connections(config.database_max_connections)
        .min_connections(
            config
                .database_min_connections
                .min(config.database_max_connections),
        )
        .acquire_timeout(std::time::Duration::from_secs(5))
        .connect(&pool_url)
        .await
        .map_err(|e| {
            tracing::error!("Failed to connect to {}: {:?}", db_backend.as_str(), e);
            e
        })?;

    let skip_migrations = std::env::var("SKIP_MIGRATIONS")
        .ok()
        .is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes"));
    if skip_migrations {
        tracing::info!(
            "Connected to {} (SKIP_MIGRATIONS enabled).",
            db_backend.as_str()
        );
    } else {
        tracing::info!(
            "Connected to {}. Running database migrations...",
            db_backend.as_str()
        );

        // Run migrations
        sqlx::migrate!("./migrations")
            .run(&pool)
            .await
            .map_err(|e| {
                tracing::error!("Failed to apply migrations: {:?}", e);
                e
            })?;

        tracing::info!("Database migrations applied successfully.");
    }

    tokio::spawn(domain::workspaces::integrations::run(pool.clone()));
    tokio::spawn(domain::workspaces::automations::run(pool.clone()));
    tokio::spawn(domain::projects::recurring::run(pool.clone()));
    tokio::spawn(domain::system::backup::run(pool.clone(), pool_url.clone()));
    tokio::spawn(domain::github::worker::run(pool.clone()));
    tokio::spawn(domain::github::sync::run(pool.clone(), config.clone()));
    let state = AppState::new(pool, config.clone());
    tracing::info!("Cache backend active: {}", state.cache.backend_name());
    {
        let cache = state.cache.clone();
        tokio::spawn(async move {
            let mut interval = tokio::time::interval(std::time::Duration::from_secs(60));
            interval.tick().await;
            loop {
                interval.tick().await;
                let _ = cache.purge_expired();
            }
        });
    }
    if db_backend == DatabaseBackend::Postgres {
        tokio::spawn(kanbrix_api::common::live::listen(
            state.pool.clone(),
            state.events.clone(),
        ));
    } else {
        tracing::info!(
            "Running over {} — using in-process WebSocket broadcast for live board updates.",
            db_backend.as_str()
        );
    }
    let app = routes::create_router(state);

    let addr: SocketAddr = format!("{}:{}", config.server_host, config.server_port).parse()?;
    tracing::info!("Listening on http://{}", addr);
    tracing::info!(
        "OpenAPI documentation available at http://{}/swagger-ui",
        addr
    );

    let listener = tokio::net::TcpListener::bind(addr).await?;

    axum::serve(
        listener,
        app.into_make_service_with_connect_info::<SocketAddr>(),
    )
    .with_graceful_shutdown(shutdown_signal())
    .await?;

    Ok(())
}

async fn shutdown_signal() {
    let ctrl_c = async {
        tokio::signal::ctrl_c()
            .await
            .expect("failed to install Ctrl+C handler");
    };

    #[cfg(unix)]
    let terminate = async {
        tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
            .expect("failed to install signal handler")
            .recv()
            .await;
    };

    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();

    tokio::select! {
        _ = ctrl_c => {},
        _ = terminate => {},
    }

    tracing::info!("Shutdown signal received, shutting down gracefully");
}
