use std::env;
use uuid::Uuid;

#[derive(Clone, Debug)]
pub struct AppConfig {
    pub app_env: String,
    pub server_host: String,
    pub server_port: u16,
    pub client_origin: String,
    pub database_url: String,
    pub database_backend: String,
    pub mariadb_bridge_url: Option<String>,
    pub database_max_connections: u32,
    pub database_min_connections: u32,
    pub frontend_static_dir: Option<String>,
    pub session_ttl_hours: i64,
    pub cookie_secure: bool,
    pub cookie_same_site: String,
    pub cookie_domain: Option<String>,
    pub rate_limit_per_minute: u32,
    pub auth_rate_limit_per_minute: u32,
    pub trust_proxy: bool,
    pub allow_local_login: bool,
    pub backup_admin_user_id: Option<Uuid>,
    pub password_reset_workspace_id: Option<Uuid>,
    pub system_email_provider: Option<String>,
    pub system_email_api_key: Option<String>,
    pub system_email_from: Option<String>,
    pub system_email_api_url: Option<String>,
    pub system_email_domain: Option<String>,
}

impl AppConfig {
    pub fn can_manage_instance_backups(&self, user_id: Uuid) -> bool {
        self.backup_admin_user_id == Some(user_id)
    }

    pub fn is_test(&self) -> bool {
        self.app_env.eq_ignore_ascii_case("test")
    }

    pub fn from_env() -> Self {
        dotenvy::dotenv().ok();

        let app_env = env::var("APP_ENV").unwrap_or_else(|_| "development".to_string());
        let is_production = app_env.eq_ignore_ascii_case("production");

        Self {
            app_env,
            server_host: env::var("SERVER_HOST").unwrap_or_else(|_| "0.0.0.0".to_string()),
            server_port: env::var("SERVER_PORT")
                .unwrap_or_else(|_| "8080".to_string())
                .parse()
                .expect("SERVER_PORT must be a valid port number"),
            client_origin: env::var("CLIENT_ORIGIN")
                .unwrap_or_else(|_| "http://localhost:5173".to_string()),
            database_url: env::var("DATABASE_URL").unwrap_or_else(|_| {
                "postgres://postgres:postgrespassword@localhost:5432/kanbrix".to_string()
            }),
            database_backend: env::var("DB_BACKEND")
                .or_else(|_| env::var("DATABASE_BACKEND"))
                .ok()
                .map(|v| v.trim().to_ascii_lowercase())
                .filter(|v| !v.is_empty())
                .unwrap_or_default(),
            mariadb_bridge_url: env::var("MARIADB_BRIDGE_URL")
                .ok()
                .map(|v| v.trim().to_string())
                .filter(|v| !v.is_empty()),
            database_max_connections: env::var("DATABASE_MAX_CONNECTIONS")
                .unwrap_or_else(|_| "20".to_string())
                .parse()
                .unwrap_or(20)
                .max(1),
            database_min_connections: env::var("DATABASE_MIN_CONNECTIONS")
                .unwrap_or_else(|_| "2".to_string())
                .parse()
                .unwrap_or(2)
                .max(1),
            frontend_static_dir: env::var("FRONTEND_STATIC_DIR")
                .ok()
                .map(|v| v.trim().to_string())
                .filter(|v| !v.is_empty()),
            session_ttl_hours: env::var("SESSION_TTL_HOURS")
                .unwrap_or_else(|_| "168".to_string())
                .parse()
                .unwrap_or(168),
            cookie_secure: env::var("COOKIE_SECURE")
                .ok()
                .and_then(|value| value.trim().parse().ok())
                .unwrap_or(is_production),
            cookie_same_site: env::var("COOKIE_SAME_SITE")
                .unwrap_or_else(|_| "lax".to_string())
                .to_ascii_lowercase(),
            cookie_domain: env::var("COOKIE_DOMAIN")
                .ok()
                .map(|value| value.trim().to_string())
                .filter(|value| !value.is_empty()),
            rate_limit_per_minute: env::var("RATE_LIMIT_PER_MINUTE")
                .unwrap_or_else(|_| "600".to_string())
                .parse()
                .unwrap_or(600)
                .max(1),
            auth_rate_limit_per_minute: env::var("AUTH_RATE_LIMIT_PER_MINUTE")
                .unwrap_or_else(|_| "30".to_string())
                .parse()
                .unwrap_or(30)
                .max(1),
            trust_proxy: env::var("TRUST_PROXY")
                .ok()
                .and_then(|value| value.trim().parse().ok())
                .unwrap_or(false),
            allow_local_login: env::var("AUTH_ALLOW_LOCAL_LOGIN")
                .ok()
                .and_then(|value| value.trim().parse().ok())
                .unwrap_or(true),
            backup_admin_user_id: env::var("KANBRIX_BACKUP_ADMIN_USER_ID")
                .ok()
                .filter(|value| !value.trim().is_empty())
                .map(|value| {
                    value
                        .trim()
                        .parse()
                        .expect("KANBRIX_BACKUP_ADMIN_USER_ID must be a user UUID")
                }),
            password_reset_workspace_id: env::var("KANBRIX_PASSWORD_RESET_WORKSPACE_ID")
                .ok()
                .filter(|value| !value.trim().is_empty())
                .map(|value| {
                    value
                        .trim()
                        .parse()
                        .expect("KANBRIX_PASSWORD_RESET_WORKSPACE_ID must be a workspace UUID")
                }),
            system_email_provider: env::var("SYSTEM_EMAIL_PROVIDER")
                .ok()
                .map(|v| v.trim().to_ascii_lowercase())
                .filter(|v| !v.is_empty()),
            system_email_api_key: env::var("SYSTEM_EMAIL_API_KEY")
                .ok()
                .map(|v| v.trim().to_string())
                .filter(|v| !v.is_empty()),
            system_email_from: env::var("SYSTEM_EMAIL_FROM")
                .ok()
                .map(|v| v.trim().to_string())
                .filter(|v| !v.is_empty()),
            system_email_api_url: env::var("SYSTEM_EMAIL_API_URL")
                .ok()
                .map(|v| v.trim().to_string())
                .filter(|v| !v.is_empty()),
            system_email_domain: env::var("SYSTEM_EMAIL_DOMAIN")
                .ok()
                .map(|v| v.trim().to_string())
                .filter(|v| !v.is_empty()),
        }
    }
}
