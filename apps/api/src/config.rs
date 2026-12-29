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
    pub metrics_token: Option<String>,
    pub session_ttl_hours: i64,
    pub cookie_secure: bool,
    pub cookie_same_site: String,
    pub cookie_domain: Option<String>,
    pub rate_limit_per_minute: u32,
    pub auth_rate_limit_per_minute: u32,
    pub trust_proxy: bool,
    pub allow_local_login: bool,
    /// Open self-registration. When false, only invited people can create a password account.
    pub allow_registration: bool,
    pub backup_admin_user_id: Option<Uuid>,
    pub password_reset_workspace_id: Option<Uuid>,
    pub system_email_provider: Option<String>,
    pub system_email_api_key: Option<String>,
    pub system_email_from: Option<String>,
    pub system_email_api_url: Option<String>,
    pub system_email_domain: Option<String>,
}

/// Reads a switch whose value must not be guessed: only an unset one gets the default, and
/// anything but true or false, in any case, is an error.
fn strict_bool(
    name: &str,
    value: Result<String, env::VarError>,
    default: bool,
) -> Result<bool, String> {
    let raw = match value {
        Ok(raw) => raw,
        Err(env::VarError::NotPresent) => return Ok(default),
        Err(env::VarError::NotUnicode(raw)) => raw.to_string_lossy().into_owned(),
    };
    match raw.trim().to_ascii_lowercase().as_str() {
        "true" => Ok(true),
        "false" => Ok(false),
        _ => {
            // Only its first line: with a missing quote in a .env file, others may follow.
            let shown = raw.lines().next().unwrap_or_default();
            Err(format!("{name} must be true or false, not {shown:?}"))
        }
    }
}

impl AppConfig {
    pub fn can_manage_instance_backups(&self, user_id: Uuid) -> bool {
        self.backup_admin_user_id == Some(user_id)
    }

    pub fn is_test(&self) -> bool {
        self.app_env.eq_ignore_ascii_case("test")
    }

    pub fn from_env() -> Self {
        // Reading a .env file stops at its first broken line; the settings below it stay unset.
        let env_file_broken = dotenvy::dotenv().is_err_and(|error| !error.not_found());
        if env_file_broken && env::var_os("AUTH_ALLOW_REGISTRATION").is_none() {
            // The parse error quotes the line, which may hold a secret, so it is not shown.
            panic!(
                "The .env file cannot be read completely, so AUTH_ALLOW_REGISTRATION is unknown. \
                 Correct the file or its permissions, or set AUTH_ALLOW_REGISTRATION in the \
                 environment."
            );
        }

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
            metrics_token: env::var("METRICS_TOKEN")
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
            allow_registration: strict_bool(
                "AUTH_ALLOW_REGISTRATION",
                env::var("AUTH_ALLOW_REGISTRATION"),
                true,
            )
            .unwrap_or_else(|message| panic!("{message}")),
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

#[cfg(test)]
mod tests {
    use super::strict_bool;
    use std::env::VarError;

    fn registration(value: Option<&str>) -> Result<bool, String> {
        let value = value.map(str::to_owned).ok_or(VarError::NotPresent);
        strict_bool("AUTH_ALLOW_REGISTRATION", value, true)
    }

    #[test]
    fn an_unset_switch_has_its_default() {
        assert_eq!(registration(None), Ok(true));
        let unset = Err(VarError::NotPresent);
        assert_eq!(strict_bool("SWITCH", unset, false), Ok(false));
    }

    #[test]
    fn true_and_false_are_read_in_any_case() {
        for value in ["true", "TRUE", "True", " true "] {
            assert_eq!(registration(Some(value)), Ok(true), "{value:?}");
        }
        for value in ["false", "FALSE", "False", " false\n"] {
            assert_eq!(registration(Some(value)), Ok(false), "{value:?}");
        }
    }

    #[test]
    fn anything_else_is_refused_and_named_in_the_message() {
        for value in ["", " ", "flase", "no", "0", "off", "\"false\""] {
            let message = registration(Some(value)).unwrap_err();
            assert!(
                message.starts_with("AUTH_ALLOW_REGISTRATION must be true or false"),
                "{message}"
            );
            assert!(message.contains(&format!("{value:?}")), "{message}");
        }
    }

    #[test]
    fn the_message_shows_one_line_of_the_value() {
        // A missing quote in a .env file can make the lines below part of the value.
        let message = registration(Some("false\nOTHER_KEY=secret")).unwrap_err();
        assert!(message.contains("\"false\""), "{message}");
        assert!(!message.contains("secret"), "{message}");
    }
}
