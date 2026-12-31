pub mod github;
pub mod log;
pub mod mock_jira;

use axum::{
    body::{to_bytes, Body},
    http::{header, Method, Request, StatusCode},
    Router,
};
use kanbrix_api::{
    common::{secrets::SecretsKey, state::AppState},
    config::AppConfig,
    routes::create_router,
};
use serde_json::Value;
use sqlx::{postgres::PgPoolOptions, PgPool};
use tower::ServiceExt;
use uuid::Uuid;

/// Tests that point `STORAGE_LOCAL_PATH` at a scratch directory hold this lock
/// (through `ScratchStorage`), because the variable is process-wide.
static ATTACHMENT_STORAGE_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// Unless the environment sets `GIT_REPOS_PATH`, points it at one scratch
/// directory for the whole test process, so that tests do not write repositories
/// into the checkout. The routers of this module call this before they can serve
/// a request; a test that builds its own router and reaches git has to as well.
fn use_scratch_git_repos() {
    static SET: std::sync::Once = std::sync::Once::new();
    SET.call_once(|| {
        if std::env::var_os("GIT_REPOS_PATH").is_none() {
            let root = std::env::temp_dir().join(format!("kanbrix-repos-{}", Uuid::new_v4()));
            std::env::set_var("GIT_REPOS_PATH", root);
        }
    });
}

pub struct Fixture {
    pub user_id: Uuid,
    pub token: String,
    pub workspace_id: Uuid,
    pub issue_id: Uuid,
}

pub async fn test_pool() -> PgPool {
    let url = std::env::var("DATABASE_URL")
        .expect("integration tests require the CI PostgreSQL DATABASE_URL");
    let parsed = reqwest::Url::parse(&url).expect("DATABASE_URL must be a valid PostgreSQL URL");
    assert!(
        parsed.path().trim_start_matches('/').ends_with("_test"),
        "refusing endpoint tests unless DATABASE_URL names a *_test database"
    );
    PgPoolOptions::new()
        .max_connections(4)
        .connect(&url)
        .await
        .expect("CI PostgreSQL test database must be available and migrated")
}

pub fn test_router(pool: PgPool) -> Router {
    test_router_with_backup_admin(pool, None)
}

pub fn test_router_with_backup_admin(pool: PgPool, backup_admin_user_id: Option<Uuid>) -> Router {
    let mut config = test_config();
    config.backup_admin_user_id = backup_admin_user_id;
    test_router_with_config(pool, config)
}

pub fn test_router_with_config(pool: PgPool, config: AppConfig) -> Router {
    use_scratch_git_repos();
    create_router(AppState::new(pool, config))
}

pub fn test_config() -> AppConfig {
    let database_url = std::env::var("DATABASE_URL").expect("DATABASE_URL is set by CI");
    AppConfig {
        app_env: "test".into(),
        server_host: "127.0.0.1".into(),
        server_port: 0,
        client_origin: "http://localhost".into(),
        database_url,
        database_backend: String::new(),
        mariadb_bridge_url: None,
        database_max_connections: 4,
        database_min_connections: 1,
        frontend_static_dir: None,
        metrics_token: None,
        session_ttl_hours: 1,
        cookie_secure: false,
        cookie_same_site: "lax".into(),
        cookie_domain: None,
        rate_limit_per_minute: 10_000,
        auth_rate_limit_per_minute: 10_000,
        trust_proxy: false,
        allow_local_login: true,
        allow_registration: true,
        backup_admin_user_id: None,
        password_reset_workspace_id: None,
        system_email_provider: None,
        system_email_api_key: None,
        system_email_from: None,
        system_email_api_url: None,
        system_email_domain: None,
        secrets_key: Some(
            SecretsKey::parse("dGVzdC1vbmx5LXNlY3JldHMta2V5LTMyLWJ5dGVzISE=").unwrap(),
        ),
        // Nothing listens there: a test that reaches GitHub points this at the fake.
        github_api: "http://127.0.0.1:1".into(),
    }
}

/// The configuration was accepted: the API got as far as the database.
pub const REACHED_DATABASE: &str = "PoolTimedOut";

/// Starts the real API in an empty directory, with these settings and this `.env` file, and
/// returns what it printed. The database is unreachable, so it stops either way.
pub async fn start_api_with(settings: &[(&str, &str)], env_file: Option<&str>) -> String {
    let directory = std::env::temp_dir().join(format!("kanbrix-start-{}", Uuid::new_v4()));
    std::fs::create_dir(&directory).unwrap();
    if let Some(content) = env_file {
        std::fs::write(directory.join(".env"), content).unwrap();
    }
    let mut command = tokio::process::Command::new(env!("CARGO_BIN_EXE_kanbrix-api"));
    command
        .current_dir(&directory)
        .env(
            "DATABASE_URL",
            "postgres://postgres@127.0.0.1:1/unreachable",
        )
        .env("SERVER_PORT", "0")
        .env_remove("AUTH_ALLOW_REGISTRATION")
        .env_remove("SECRETS_ENCRYPTION_KEY")
        .envs(settings.iter().copied())
        .kill_on_drop(true);
    let output = tokio::time::timeout(std::time::Duration::from_secs(60), command.output()).await;
    std::fs::remove_dir_all(&directory).unwrap();
    let output = output.expect("the API stops by itself").unwrap();
    assert!(!output.status.success());
    String::from_utf8(output.stderr).unwrap()
}

pub async fn json_request(
    app: &Router,
    token: &str,
    method: Method,
    path: &str,
    payload: Value,
    expected: StatusCode,
) -> Value {
    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .method(method)
                .uri(path)
                .header(header::AUTHORIZATION, format!("Bearer {token}"))
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(payload.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    let status = response.status();
    let body = to_bytes(response.into_body(), 64 * 1024).await.unwrap();
    assert_eq!(
        status,
        expected,
        "{path}: {}",
        String::from_utf8_lossy(&body)
    );
    if body.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&body).unwrap()
    }
}

pub async fn fixture(pool: &PgPool, role: &str) -> Fixture {
    let user_id = Uuid::new_v4();
    let token = format!("endpoint-test-{user_id}");
    let workspace_id = Uuid::new_v4();
    let project_id = Uuid::new_v4();
    let status_id = Uuid::new_v4();
    let issue_id = Uuid::new_v4();

    sqlx::query("INSERT INTO users(id,name,email,password_hash) VALUES($1,$2,$3,'test-hash')")
        .bind(user_id)
        .bind("Endpoint Test User")
        .bind(format!("{user_id}@endpoint-test.invalid"))
        .execute(pool)
        .await
        .unwrap();
    add_session(pool, user_id, &token).await;
    sqlx::query("INSERT INTO workspaces(id,name,slug,owner_id) VALUES($1,'Endpoint Test',$2,$3)")
        .bind(workspace_id)
        .bind(format!("endpoint-test-{workspace_id}"))
        .bind(user_id)
        .execute(pool)
        .await
        .unwrap();
    sqlx::query("INSERT INTO workspace_members(workspace_id,user_id,role) VALUES($1,$2,$3)")
        .bind(workspace_id)
        .bind(user_id)
        .bind(role)
        .execute(pool)
        .await
        .unwrap();
    sqlx::query("INSERT INTO projects(id,workspace_id,name,project_key) VALUES($1,$2,'Endpoint Test','TST')")
        .bind(project_id)
        .bind(workspace_id)
        .execute(pool)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO issue_statuses(id,project_id,name,category) VALUES($1,$2,'Open','Todo')",
    )
    .bind(status_id)
    .bind(project_id)
    .execute(pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO project_boards(project_id, name, position, filter_params, is_default, created_by)
         VALUES ($1, 'Board', 1000, '{}'::jsonb, true, $2)",
    )
    .bind(project_id)
    .bind(user_id)
    .execute(pool)
    .await
    .unwrap();
    sqlx::query("INSERT INTO issues(id,project_id,issue_number,title,status_id,reporter_id) VALUES($1,$2,1,'Endpoint test issue',$3,$4)")
        .bind(issue_id)
        .bind(project_id)
        .bind(status_id)
        .bind(user_id)
        .execute(pool)
        .await
        .unwrap();

    Fixture {
        user_id,
        token,
        workspace_id,
        issue_id,
    }
}

/// Waits until at least `waiters` other sessions are blocked, directly or behind
/// another waiter, by the session with backend pid `holder_pid`, as PostgreSQL
/// itself reports it, so a test can act at the moment a lock is contended instead
/// of sleeping and hoping. (The second waiter for one row queues behind the
/// first, so it is not reported as blocked by the holder itself.)
pub async fn wait_until_blocked_by(pool: &PgPool, holder_pid: i32, waiters: i64) {
    for _ in 0..6000 {
        let blocked: i64 = sqlx::query_scalar(
            "WITH RECURSIVE chain(pid) AS (
                 SELECT pid FROM pg_stat_activity WHERE $1 = ANY(pg_blocking_pids(pid))
                 UNION
                 SELECT a.pid FROM pg_stat_activity a JOIN chain c ON c.pid = ANY(pg_blocking_pids(a.pid))
             )
             SELECT count(*) FROM chain",
        )
        .bind(holder_pid)
        .fetch_one(pool)
        .await
        .unwrap();
        if blocked >= waiters {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    panic!("{waiters} sessions never became blocked by backend {holder_pid}");
}

pub fn keyed_issue(key: &str, title: &str) -> Value {
    serde_json::json!({"external_id": key, "title": title, "status": "Todo",
           "issue_type": "task", "priority": "medium"})
}

/// A project with key `KEY` whose only issue was created in Kanbrix and has number 340.
pub async fn project_with_issue_340(app: &Router, pool: &PgPool, owner: &Fixture) -> Uuid {
    let project = json_request(
        app,
        &owner.token,
        Method::POST,
        &format!("/api/v1/workspaces/{}/projects", owner.workspace_id),
        serde_json::json!({"name": "Collisions", "project_key": "KEY"}),
        StatusCode::CREATED,
    )
    .await;
    let project: Uuid = project["id"].as_str().unwrap().parse().unwrap();
    sqlx::query("UPDATE projects SET issue_counter = 339 WHERE id = $1")
        .bind(project)
        .execute(pool)
        .await
        .unwrap();
    let todo: Uuid = sqlx::query_scalar(
        "SELECT id FROM issue_statuses WHERE project_id = $1 AND category = 'Todo'",
    )
    .bind(project)
    .fetch_one(pool)
    .await
    .unwrap();
    json_request(
        app,
        &owner.token,
        Method::POST,
        &format!("/api/v1/projects/{project}/issues"),
        serde_json::json!({"title": "Created in Kanbrix", "status_id": todo}),
        StatusCode::CREATED,
    )
    .await;
    project
}

pub async fn import_keyed(
    app: &Router,
    owner: &Fixture,
    project: Uuid,
    keep_source_ids: Option<bool>,
    issues: Vec<Value>,
) -> Value {
    let mut body = serde_json::json!({
        "target_project_id": project, "source_id": "jira:collisions",
        "project_name": "Collisions", "project_key": "KEY", "issues": issues,
    });
    if let Some(keep) = keep_source_ids {
        body["keep_source_ids"] = serde_json::json!(keep);
    }
    json_request(
        app,
        &owner.token,
        Method::POST,
        &format!("/api/v1/workspaces/{}/sync/import", owner.workspace_id),
        body,
        StatusCode::OK,
    )
    .await
}

/// Posts `payload` to the Git webhook of the fixture's workspace.
pub async fn webhook(app: &Router, pool: &PgPool, owner: &Fixture, payload: Value) -> Value {
    let token = format!("git-{}", owner.workspace_id);
    sqlx::query(
        "INSERT INTO integration_settings(workspace_id, token_hash) VALUES($1, $2)
         ON CONFLICT (workspace_id) DO NOTHING",
    )
    .bind(owner.workspace_id)
    .bind(kanbrix_api::common::auth::hash_token(&token))
    .execute(pool)
    .await
    .unwrap();
    json_request(
        app,
        &token,
        Method::POST,
        &format!(
            "/api/v1/workspaces/{}/integrations/git-webhook",
            owner.workspace_id
        ),
        payload,
        StatusCode::OK,
    )
    .await
}

/// Makes `branch` from `main` in a Kanbrix repository, one commit ahead with a file of
/// its own, committed at `date` or now.
pub fn push_branch(workspace: Uuid, repository: Uuid, branch: &str, date: Option<&str>) {
    let repo = kanbrix_api::domain::git::engine::repo_disk_path(workspace, repository);
    let blob = git(&repo, &["hash-object", "-w", "--stdin"], branch, None);
    let tree = git(
        &repo,
        &["mktree"],
        &format!("100644 blob {blob}\t{}.txt\n", Uuid::new_v4()),
        None,
    );
    let commit = git(&repo, &["commit-tree", &tree, "-p", "main"], "Work\n", date);
    git(
        &repo,
        &["update-ref", &format!("refs/heads/{branch}"), &commit],
        "",
        None,
    );
}

/// Runs git on a bare repository and returns its trimmed output.
fn git(repo: &std::path::Path, args: &[&str], input: &str, date: Option<&str>) -> String {
    use std::io::Write;

    let mut command = std::process::Command::new("git");
    command
        .arg("--git-dir")
        .arg(repo)
        .args(args)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_AUTHOR_NAME", "Jane Doe")
        .env("GIT_AUTHOR_EMAIL", "jane@example.test")
        .env("GIT_COMMITTER_NAME", "Jane Doe")
        .env("GIT_COMMITTER_EMAIL", "jane@example.test")
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped());
    if let Some(date) = date {
        command
            .env("GIT_AUTHOR_DATE", date)
            .env("GIT_COMMITTER_DATE", date);
    }
    let mut child = command.spawn().unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(input.as_bytes())
        .unwrap();
    let output = child.wait_with_output().unwrap();
    assert!(output.status.success(), "git {args:?} failed");
    String::from_utf8(output.stdout).unwrap().trim().to_string()
}

pub async fn add_session(pool: &PgPool, user_id: Uuid, token: &str) {
    sqlx::query("INSERT INTO sessions(user_id,token_hash,expires_at) VALUES($1,$2,$3)")
        .bind(user_id)
        .bind(kanbrix_api::common::auth::hash_token(token))
        .bind(chrono::Utc::now() + chrono::Duration::hours(1))
        .execute(pool)
        .await
        .unwrap();
}

pub async fn cleanup(pool: &PgPool, fixtures: &[Fixture]) {
    for fixture in fixtures {
        sqlx::query("DELETE FROM workspaces WHERE id=$1")
            .bind(fixture.workspace_id)
            .execute(pool)
            .await
            .unwrap();
        sqlx::query("DELETE FROM users WHERE id=$1")
            .bind(fixture.user_id)
            .execute(pool)
            .await
            .unwrap();
    }
}

/// Approves Jira sites (origins) for the fixture's workspace.
pub async fn approve_sites(pool: &PgPool, fx: &Fixture, sites: &[&str]) {
    let sites: Vec<String> = sites.iter().map(|site| site.to_string()).collect();
    sqlx::query(
        "INSERT INTO integration_settings (workspace_id, jira_allowed_origins) VALUES ($1, $2)",
    )
    .bind(fx.workspace_id)
    .bind(&sites)
    .execute(pool)
    .await
    .unwrap();
}

pub async fn mark_imported(pool: &PgPool, fx: &Fixture, key: Option<&str>, source: Option<&str>) {
    sqlx::query("UPDATE issues SET external_id = $2, external_source = $3 WHERE id = $1")
        .bind(fx.issue_id)
        .bind(key)
        .bind(source)
        .execute(pool)
        .await
        .unwrap();
}

/// Fails unless `backend` (the value of `STORAGE_BACKEND`) selects local storage.
pub fn require_local_storage(backend: Option<&str>) -> Result<(), String> {
    match backend.map(str::trim) {
        None | Some("") => Ok(()),
        Some(name) if name.eq_ignore_ascii_case("local") => Ok(()),
        Some(name) => Err(format!(
            "STORAGE_BACKEND={name}: tests that store files only run against local storage, \
             so they never write to a real bucket"
        )),
    }
}

/// Points attachment storage at a scratch directory for the duration of a test,
/// and removes it afterwards. Tests that store files use this and nothing else.
/// It panics first, before anything is written, when `STORAGE_BACKEND` selects
/// anything but local storage.
pub struct ScratchStorage {
    pub root: std::path::PathBuf,
    previous: Option<std::ffi::OsString>,
    _guard: tokio::sync::MutexGuard<'static, ()>,
}

impl ScratchStorage {
    pub async fn new() -> Self {
        if let Err(message) =
            require_local_storage(std::env::var("STORAGE_BACKEND").ok().as_deref())
        {
            panic!("{message}");
        }
        let guard = ATTACHMENT_STORAGE_LOCK.lock().await;
        let root = std::env::temp_dir().join(format!("kanbrix-attachments-{}", Uuid::new_v4()));
        let previous = std::env::var_os("STORAGE_LOCAL_PATH");
        std::env::set_var("STORAGE_LOCAL_PATH", &root);
        Self {
            root,
            previous,
            _guard: guard,
        }
    }
}

impl ScratchStorage {
    /// How many files the scratch storage holds right now.
    pub fn file_count(&self) -> usize {
        fn count(dir: &std::path::Path) -> usize {
            std::fs::read_dir(dir)
                .map(|entries| {
                    entries
                        .flatten()
                        .map(|entry| match entry.path() {
                            path if path.is_dir() => count(&path),
                            _ => 1,
                        })
                        .sum()
                })
                .unwrap_or(0)
        }
        count(&self.root)
    }
}

impl Drop for ScratchStorage {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
        match self.previous.take() {
            Some(previous) => std::env::set_var("STORAGE_LOCAL_PATH", previous),
            None => std::env::remove_var("STORAGE_LOCAL_PATH"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::require_local_storage;

    #[test]
    fn only_local_storage_is_accepted_for_tests_that_write_files() {
        assert_eq!(require_local_storage(None), Ok(()));
        assert_eq!(require_local_storage(Some("")), Ok(()));
        assert_eq!(require_local_storage(Some("local")), Ok(()));
        assert_eq!(require_local_storage(Some(" Local ")), Ok(()));
        for remote in ["s3", "S3", "gcs", "azure", "something-else"] {
            let message = require_local_storage(Some(remote)).unwrap_err();
            assert!(message.contains("STORAGE_BACKEND"), "{message}");
            assert!(message.contains(remote), "{message}");
        }
    }
}
