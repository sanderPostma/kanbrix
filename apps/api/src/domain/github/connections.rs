//! The connections of a workspace to GitHub and the choice of their repositories.

use std::collections::HashMap;

use axum::{
    extract::{rejection::JsonRejection, Path, State},
    Json,
};
use chrono::{DateTime, TimeDelta, Utc};
use rand::{rngs::OsRng, RngCore};
use serde::{Deserialize, Serialize};
use sqlx::{types::Json as StoredJson, FromRow, PgConnection, Postgres, Transaction};
use uuid::Uuid;

use super::{
    client::{Account, Client, Failure, Listed},
    listing,
};
use crate::{
    common::{auth::AuthenticatedUser, error::AppError, secrets::SecretsKey, state::AppState},
    domain::workspaces::integrations::admin,
};

const MAX_NAME_CHARS: usize = 100;

/// What the two kinds of access tokens start with, and more than GitHub's ever are long.
const FINE_GRAINED_PREFIX: &str = "github_pat_";
const CLASSIC_PREFIX: &str = "ghp_";
const MAX_TOKEN_CHARS: usize = 255;

/// The history that is loaded when nothing else is asked for.
const DEFAULT_MONTHS: i64 = 12;

/// The shortest pause of a connection.
pub(super) const SHORTEST_PAUSE: TimeDelta = TimeDelta::minutes(1);

/// Forgets how far the builds of a repository are read and when they are asked for again.
macro_rules! forget_runs {
    () => {
        "runs_etag = NULL, runs_newest_at = NULL, runs_oldest_at = NULL, runs_history_page = 1,
         runs_done_at = NULL, runs_checked_at = NULL, runs_week_until = NULL,
         runs_week_page = 1, runs_listed_at = NULL, runs_turn_at = NULL, runs_error = NULL,
         runs_attempts = 0, runs_history_attempts = 0,
         runs_history_next_at = NULL, runs_next_at = NULL"
    };
}

/// Forgets how far a repository is loaded and when it is asked again.
macro_rules! forget_sync {
    () => {
        concat!(
            "next_sync_at = NULL, synced_at = NULL, sync_error = NULL, sync_attempts = 0,
             newest_at = NULL, history_from = NULL, history_cursor = NULL, history_done_at = NULL,
             history_loaded = 0, history_restarts = 0, branches_at = NULL,
             branches_pushed_at = NULL, branches_count = NULL, missed_at = NULL, ",
            forget_runs!()
        )
    };
}

macro_rules! repository_columns {
    () => {
        "id, github_id, full_name, private, enabled, url, default_branch, node_id, synced_at,
         sync_error, history_loaded, history_from, history_done_at"
    };
}

macro_rules! connection_columns {
    () => {
        "id, name, webhook_secret, created_at, last_event_at, access_token, token_login,
         token_expires_at, token_error, history_months, elsewhere, paused_until,
         paused_until > NOW() AS pause_runs"
    };
}

#[derive(Serialize)]
pub struct Repository {
    id: Uuid,
    github_id: i64,
    full_name: String,
    private: bool,
    enabled: bool,
    url: String,
    default_branch: String,
    /// `None` for one that is not ticked or that no token reads.
    sync: Option<Sync>,
}

/// How far a repository is loaded with the token.
#[derive(Serialize)]
struct Sync {
    state: &'static str,
    error: Option<String>,
    loaded: i32,
    synced_at: Option<DateTime<Utc>>,
    history_from: Option<DateTime<Utc>>,
}

#[derive(FromRow)]
struct StoredRepository {
    id: Uuid,
    github_id: i64,
    full_name: String,
    private: bool,
    enabled: bool,
    url: String,
    default_branch: String,
    node_id: Option<String>,
    synced_at: Option<DateTime<Utc>>,
    sync_error: Option<String>,
    history_loaded: i32,
    history_from: Option<DateTime<Utc>>,
    history_done_at: Option<DateTime<Utc>>,
}

impl From<StoredRepository> for Repository {
    fn from(stored: StoredRepository) -> Self {
        let sync = (stored.enabled && stored.node_id.is_some()).then(|| {
            // The history counts as read once a turn has ended after it.
            let read = stored
                .history_done_at
                .is_some_and(|done| stored.synced_at.is_some_and(|synced| synced >= done));
            // Without the branches, the history goes on: its progress is told.
            let loading_beside_it = stored.sync_error.as_deref() == Some("contents") && !read;
            let state = if stored.sync_error.is_some() && !loading_beside_it {
                "error"
            } else if read {
                "ready"
            } else if stored.synced_at.is_none()
                && stored.history_loaded == 0
                && stored.history_done_at.is_none()
            {
                "waiting"
            } else {
                "loading"
            };
            Sync {
                state,
                error: stored.sync_error,
                loaded: stored.history_loaded,
                synced_at: stored.synced_at,
                history_from: stored.history_from,
            }
        });
        Repository {
            id: stored.id,
            github_id: stored.github_id,
            full_name: stored.full_name,
            private: stored.private,
            enabled: stored.enabled,
            url: stored.url,
            default_branch: stored.default_branch,
            sync,
        }
    }
}

#[derive(FromRow)]
struct ConnectedRepository {
    connection_id: Uuid,
    #[sqlx(flatten)]
    repository: StoredRepository,
}

#[derive(FromRow)]
struct StoredConnection {
    id: Uuid,
    name: String,
    webhook_secret: Option<String>,
    created_at: DateTime<Utc>,
    last_event_at: Option<DateTime<Utc>>,
    access_token: Option<String>,
    token_login: Option<String>,
    token_expires_at: Option<DateTime<Utc>>,
    token_error: Option<String>,
    history_months: Option<i16>,
    elsewhere: StoredJson<Vec<String>>,
    paused_until: Option<DateTime<Utc>>,
    /// By the database's clock.
    pause_runs: Option<bool>,
}

#[derive(Serialize)]
pub struct Connection {
    id: Uuid,
    name: String,
    created_at: DateTime<Utc>,
    last_event_at: Option<DateTime<Utc>>,
    webhook: bool,
    /// False when the connection has a webhook and no key is configured or the stored secret
    /// cannot be opened with it: no message of this connection can be checked then.
    secret_readable: bool,
    history_months: Option<i16>,
    elsewhere: Vec<String>,
    token: Option<Token>,
    repositories: Vec<Repository>,
}

/// What is known about the access token; never the token itself.
#[derive(Serialize)]
struct Token {
    login: Option<String>,
    /// `None` when the token cannot be opened.
    kind: Option<&'static str>,
    expires_at: Option<DateTime<Utc>>,
    readable: bool,
    error: Option<String>,
    /// Until when GitHub is not asked; `None` when no pause runs.
    paused_until: Option<DateTime<Utc>>,
}

#[derive(Serialize)]
pub struct Connections {
    connections: Vec<Connection>,
    can_connect: bool,
}

/// A connection and, when a webhook was made for it, what an admin has to enter at GitHub. The
/// secret is never shown again.
#[derive(Serialize)]
pub struct Webhook {
    connection: Connection,
    webhook_url: Option<String>,
    secret: Option<String>,
}

fn yes() -> bool {
    true
}

fn default_months() -> Option<i64> {
    Some(DEFAULT_MONTHS)
}

#[derive(Deserialize)]
pub struct Connect {
    name: String,
    #[serde(default = "yes")]
    webhook: bool,
    token: Option<String>,
    /// `null` is everything.
    #[serde(default = "default_months")]
    history_months: Option<i64>,
}

#[derive(Deserialize)]
pub struct AccessToken {
    token: String,
}

#[derive(Deserialize)]
pub struct History {
    /// `null` is everything; it cannot be left out.
    #[serde(deserialize_with = "Option::deserialize")]
    history_months: Option<i64>,
}

#[derive(Deserialize)]
pub struct Choice {
    enabled: bool,
}

/// What GitHub says about a token that is to be stored.
struct Checked {
    /// When GitHub was asked, by the database's clock.
    asked_at: DateTime<Utc>,
    account: Account,
    listed: Vec<Listed>,
}

fn require_key(state: &AppState) -> Result<&SecretsKey, AppError> {
    state.config.secrets_key.as_ref().ok_or_else(|| {
        AppError::Conflict(
            "Connecting GitHub needs SECRETS_ENCRYPTION_KEY on the server, made with \
             `openssl rand -base64 32`"
                .into(),
        )
    })
}

fn connection_not_found() -> AppError {
    AppError::NotFound("GitHub connection not found".into())
}

fn no_token() -> AppError {
    AppError::Conflict("This connection has no access token".into())
}

/// The place a webhook secret is sealed for.
pub(super) fn secret_context(connection: Uuid) -> String {
    format!("github_connections:{connection}:webhook_secret")
}

/// The place an access token is sealed for.
pub(super) fn token_context(connection: Uuid) -> String {
    format!("github_connections:{connection}:access_token")
}

/// 32 random bytes as hex.
fn new_secret() -> String {
    let mut bytes = [0; 32];
    OsRng.fill_bytes(&mut bytes);
    hex::encode(bytes)
}

/// The kind of a token by what it starts with.
fn kind_of(token: &str) -> Option<&'static str> {
    if token.starts_with(FINE_GRAINED_PREFIX) {
        Some("fine_grained")
    } else {
        token.starts_with(CLASSIC_PREFIX).then_some("classic")
    }
}

/// The token as entered, when it has the form of an access token.
fn access_token(entered: &str) -> Result<&str, AppError> {
    let token = entered.trim();
    let formed = token.len() <= MAX_TOKEN_CHARS
        && [FINE_GRAINED_PREFIX, CLASSIC_PREFIX].iter().any(|prefix| {
            token.strip_prefix(prefix).is_some_and(|rest| {
                !rest.is_empty()
                    && rest
                        .bytes()
                        .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
            })
        });
    formed.then_some(token).ok_or_else(|| {
        AppError::BadRequest(
            "Use an access token of GitHub: a fine-grained one starts with github_pat_, a \
             classic one with ghp_"
                .into(),
        )
    })
}

/// The body of a request that can hold a token. What is wrong with another body is not told
/// in the words of its parser, which quote the values.
fn body<T>(payload: Result<Json<T>, JsonRejection>) -> Result<T, AppError> {
    payload.map(|Json(request)| request).map_err(|_| {
        AppError::BadRequest("The request is not in the form that this address expects".into())
    })
}

fn months(asked: Option<i64>) -> Result<Option<i16>, AppError> {
    match asked {
        None => Ok(None),
        Some(3) => Ok(Some(3)),
        Some(12) => Ok(Some(12)),
        Some(_) => Err(AppError::BadRequest(
            "History must be 3 or 12 months, or everything".into(),
        )),
    }
}

fn token_changed() -> AppError {
    AppError::Conflict("The access token was changed meanwhile; try again".into())
}

fn waits() -> AppError {
    AppError::Unavailable("GitHub asks to wait; try again later".into())
}

/// Refuses to ask GitHub with the stored token while it has asked to wait.
fn not_paused(stored: &StoredConnection) -> Result<(), AppError> {
    if stored.pause_runs == Some(true) {
        return Err(waits());
    }
    Ok(())
}

/// Notes on the connection that GitHub asked to wait, unless its token was changed since
/// `sealed` was read.
async fn note_limit(
    state: &AppState,
    id: Uuid,
    sealed: &str,
    failure: &Failure,
) -> Result<(), sqlx::Error> {
    let Failure::Limited { until } = failure else {
        return Ok(());
    };
    // As the worker's pauses: at least a minute, and never a shorter one than runs.
    let until = (*until).max(database_time(state).await? + SHORTEST_PAUSE);
    sqlx::query(
        "UPDATE github_connections SET paused_until = $3
         WHERE id = $1 AND access_token = $2 AND (paused_until IS NULL OR paused_until < $3)",
    )
    .bind(id)
    .bind(sealed)
    .bind(until)
    .execute(&state.pool)
    .await?;
    Ok(())
}

/// What to tell when GitHub does not give what was asked for, in words of Kanbrix only.
fn not_answered(failure: Failure) -> AppError {
    let message = match failure {
        Failure::Refused | Failure::Denied(_) => {
            return AppError::BadRequest("GitHub refused this token".into())
        }
        Failure::Limited { .. } => return waits(),
        Failure::Unavailable => "GitHub does not answer; try again later",
        Failure::Gone | Failure::Moved | Failure::Invalid => {
            "GitHub's answer cannot be read; try again later"
        }
    };
    AppError::Unavailable(message.into())
}

fn client(state: &AppState, token: &str) -> Client {
    Client::new(
        state.github_http.clone(),
        &state.config.github_api,
        token.into(),
    )
}

async fn database_time(state: &AppState) -> Result<DateTime<Utc>, sqlx::Error> {
    sqlx::query_scalar("SELECT NOW()")
        .fetch_one(&state.pool)
        .await
}

/// Asks GitHub about the token. No connection to the database may be held meanwhile.
async fn check(state: &AppState, token: &str, asked_at: DateTime<Utc>) -> Result<Checked, Failure> {
    let client = client(state, token);
    Ok(Checked {
        asked_at,
        account: client.account().await?,
        listed: client.repositories().await?,
    })
}

async fn lock_workspace(transaction: &mut PgConnection, ws: Uuid) -> Result<bool, sqlx::Error> {
    let kept: Option<i32> =
        sqlx::query_scalar("SELECT 1 FROM workspaces WHERE id = $1 FOR KEY SHARE")
            .bind(ws)
            .fetch_optional(transaction)
            .await?;
    Ok(kept.is_some())
}

/// Locks the workspace and then its connections, so that changes of them and of their
/// repositories follow one another.
async fn lock_connections(
    transaction: &mut PgConnection,
    ws: Uuid,
) -> Result<Vec<StoredConnection>, AppError> {
    if !lock_workspace(transaction, ws).await? {
        return Err(connection_not_found());
    }
    Ok(sqlx::query_as::<_, StoredConnection>(concat!(
        "SELECT ",
        connection_columns!(),
        " FROM github_connections WHERE workspace_id = $1 ORDER BY id FOR UPDATE"
    ))
    .bind(ws)
    .fetch_all(transaction)
    .await?)
}

/// The connection `id` of the workspace, locked.
async fn locked(
    transaction: &mut PgConnection,
    ws: Uuid,
    id: Uuid,
) -> Result<StoredConnection, AppError> {
    lock_connections(transaction, ws)
        .await?
        .into_iter()
        .find(|connection| connection.id == id)
        .ok_or_else(connection_not_found)
}

/// The connection `id` of the workspace, not locked.
async fn found(
    connection: &mut PgConnection,
    ws: Uuid,
    id: Uuid,
) -> Result<StoredConnection, AppError> {
    sqlx::query_as::<_, StoredConnection>(concat!(
        "SELECT ",
        connection_columns!(),
        " FROM github_connections WHERE workspace_id = $1 AND id = $2"
    ))
    .bind(ws)
    .bind(id)
    .fetch_optional(connection)
    .await?
    .ok_or_else(connection_not_found)
}

fn connection_of(
    stored: StoredConnection,
    key: Option<&SecretsKey>,
    repositories: Vec<Repository>,
) -> Connection {
    let opens =
        |sealed: &str, context: String| key.is_some_and(|k| k.open(sealed, &context).is_ok());
    let secret_readable = stored
        .webhook_secret
        .as_deref()
        .is_none_or(|sealed| opens(sealed, secret_context(stored.id)));
    let token = stored.access_token.as_deref().map(|sealed| {
        let opened = key.and_then(|key| key.open(sealed, &token_context(stored.id)).ok());
        Token {
            login: stored.token_login,
            kind: opened.as_deref().and_then(kind_of),
            expires_at: stored.token_expires_at,
            readable: opened.is_some(),
            error: stored.token_error,
            // Nothing was asked with a token that cannot be opened.
            paused_until: stored
                .paused_until
                .filter(|_| opened.is_some() && stored.pause_runs == Some(true)),
        }
    });
    Connection {
        id: stored.id,
        name: stored.name,
        created_at: stored.created_at,
        last_event_at: stored.last_event_at,
        webhook: stored.webhook_secret.is_some(),
        secret_readable,
        history_months: stored.history_months,
        elsewhere: stored.elsewhere.0,
        token,
        repositories,
    }
}

/// The repositories of each connection of the workspace, sorted by full name.
async fn repositories_of(
    connection: &mut PgConnection,
    ws: Uuid,
) -> Result<HashMap<Uuid, Vec<Repository>>, AppError> {
    let rows = sqlx::query_as::<_, ConnectedRepository>(concat!(
        "SELECT connection_id, ",
        repository_columns!(),
        " FROM github_repositories WHERE workspace_id = $1 ORDER BY full_name, github_id"
    ))
    .bind(ws)
    .fetch_all(connection)
    .await?;
    let mut repositories: HashMap<Uuid, Vec<Repository>> = HashMap::new();
    for row in rows {
        repositories
            .entry(row.connection_id)
            .or_default()
            .push(row.repository.into());
    }
    Ok(repositories)
}

/// The connection as the settings show it.
async fn shown(
    connection: &mut PgConnection,
    state: &AppState,
    ws: Uuid,
    id: Uuid,
) -> Result<Connection, AppError> {
    let stored = found(connection, ws, id).await?;
    let repositories = repositories_of(connection, ws)
        .await?
        .remove(&id)
        .unwrap_or_default();
    Ok(connection_of(
        stored,
        state.config.secrets_key.as_ref(),
        repositories,
    ))
}

/// Reads the connection within the transaction and then ends it.
async fn committed(
    mut transaction: Transaction<'_, Postgres>,
    state: &AppState,
    ws: Uuid,
    id: Uuid,
) -> Result<Json<Connection>, AppError> {
    let connection = shown(&mut transaction, state, ws, id).await?;
    transaction.commit().await?;
    Ok(Json(connection))
}

fn webhook_url(state: &AppState, connection: Uuid) -> String {
    // CLIENT_ORIGIN may list several origins; the first is the public one.
    let origin = state
        .config
        .client_origin
        .split(',')
        .map(|origin| origin.trim().trim_end_matches('/'))
        .find(|origin| !origin.is_empty())
        .unwrap_or_default();
    format!("{origin}/api/v1/integrations/github/{connection}/events")
}

pub async fn list(
    user: AuthenticatedUser,
    State(state): State<AppState>,
    Path(ws): Path<Uuid>,
) -> Result<Json<Connections>, AppError> {
    admin(&state, ws, user.id).await?;
    let mut connection = state.pool.acquire().await?;
    let stored = sqlx::query_as::<_, StoredConnection>(concat!(
        "SELECT ",
        connection_columns!(),
        " FROM github_connections WHERE workspace_id = $1 ORDER BY created_at, id"
    ))
    .bind(ws)
    .fetch_all(&mut *connection)
    .await?;
    let key = state.config.secrets_key.as_ref();
    let mut repositories = repositories_of(&mut connection, ws).await?;
    let connections = stored
        .into_iter()
        .map(|connection| {
            let repositories = repositories.remove(&connection.id).unwrap_or_default();
            connection_of(connection, key, repositories)
        })
        .collect();
    Ok(Json(Connections {
        connections,
        can_connect: key.is_some(),
    }))
}

pub async fn create(
    user: AuthenticatedUser,
    State(state): State<AppState>,
    Path(ws): Path<Uuid>,
    payload: Result<Json<Connect>, JsonRejection>,
) -> Result<Json<Webhook>, AppError> {
    admin(&state, ws, user.id).await?;
    let request = body(payload)?;
    let key = require_key(&state)?;
    let name = request.name.trim();
    if name.is_empty() || name.chars().count() > MAX_NAME_CHARS {
        return Err(AppError::BadRequest(format!(
            "Name must be 1-{MAX_NAME_CHARS} characters"
        )));
    }
    if name.chars().any(char::is_control) {
        return Err(AppError::BadRequest(
            "Name must not contain control characters".into(),
        ));
    }
    if !request.webhook && request.token.is_none() {
        return Err(AppError::BadRequest(
            "Choose a webhook, an access token or both".into(),
        ));
    }
    let token = request.token.as_deref().map(access_token).transpose()?;
    let history_months = months(request.history_months)?;
    let checked = match token {
        Some(token) => {
            let asked_at = database_time(&state).await?;
            let checked = check(&state, token, asked_at).await;
            Some((token, checked.map_err(not_answered)?))
        }
        None => None,
    };

    let id = Uuid::new_v4();
    let secret = request.webhook.then(new_secret);
    let mut transaction = state.pool.begin().await?;
    lock_connections(&mut transaction, ws).await?;
    sqlx::query(
        "INSERT INTO github_connections
             (id, workspace_id, name, webhook_secret, history_months, created_by)
         VALUES ($1, $2, $3, $4, $5, $6)",
    )
    .bind(id)
    .bind(ws)
    .bind(name)
    .bind(secret.as_ref().map(|s| key.seal(s, &secret_context(id))))
    .bind(history_months)
    .bind(user.id)
    .execute(&mut *transaction)
    .await?;
    if let Some((token, checked)) = checked {
        keep_token(&mut transaction, key, id, token, &checked.account).await?;
        listing::store(
            &mut transaction,
            ws,
            id,
            request.webhook,
            &checked.listed,
            checked.asked_at,
            false,
        )
        .await?;
    }
    let Json(connection) = committed(transaction, &state, ws, id).await?;
    Ok(Json(Webhook {
        connection,
        webhook_url: secret.as_ref().map(|_| webhook_url(&state, id)),
        secret,
    }))
}

async fn keep_token(
    transaction: &mut PgConnection,
    key: &SecretsKey,
    id: Uuid,
    token: &str,
    account: &Account,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "UPDATE github_connections
         SET access_token = $2, token_login = $3, token_expires_at = $4, token_error = NULL,
             paused_until = NULL
         WHERE id = $1",
    )
    .bind(id)
    .bind(key.seal(token, &token_context(id)))
    .bind(&account.login)
    .bind(account.token_expires_at)
    .execute(transaction)
    .await?;
    Ok(())
}

/// Adds a token to a connection or replaces it. Its repositories and what is loaded of them
/// stay.
pub async fn put_token(
    user: AuthenticatedUser,
    State(state): State<AppState>,
    Path((ws, id)): Path<(Uuid, Uuid)>,
    payload: Result<Json<AccessToken>, JsonRejection>,
) -> Result<Json<Connection>, AppError> {
    admin(&state, ws, user.id).await?;
    let request = body(payload)?;
    let key = require_key(&state)?;
    let token = access_token(&request.token)?;
    let former = found(&mut *state.pool.acquire().await?, ws, id)
        .await?
        .access_token;
    // A pause of the connection is the former token's, so a new one is asked about during it.
    let asked_at = database_time(&state).await?;
    let checked = check(&state, token, asked_at).await.map_err(not_answered)?;

    let mut transaction = state.pool.begin().await?;
    let stored = locked(&mut transaction, ws, id).await?;
    // Somebody else has replaced or removed the token meanwhile.
    if stored.access_token != former {
        return Err(token_changed());
    }
    keep_token(&mut transaction, key, id, token, &checked.account).await?;
    let webhook = stored.webhook_secret.is_some();
    let listed = listing::store(
        &mut transaction,
        ws,
        id,
        webhook,
        &checked.listed,
        checked.asked_at,
        true,
    )
    .await?;
    // A newer list is stored, but the former token may have read it: it is due at once.
    if !listed {
        sqlx::query("UPDATE github_connections SET listed_at = NULL WHERE id = $1")
            .bind(id)
            .execute(&mut *transaction)
            .await?;
    }
    // What failed with the former token is tried again at once, and the builds are read anew.
    sqlx::query(concat!(
        "UPDATE github_repositories
         SET next_sync_at = NOW(), sync_error = NULL, sync_attempts = 0, history_restarts = 0,
             branches_at = NULL, ",
        forget_runs!(),
        " WHERE connection_id = $1 AND enabled AND node_id IS NOT NULL"
    ))
    .bind(id)
    .execute(&mut *transaction)
    .await?;
    committed(transaction, &state, ws, id).await
}

/// Removes the token. The repositories and their data stay for the webhook.
pub async fn delete_token(
    user: AuthenticatedUser,
    State(state): State<AppState>,
    Path((ws, id)): Path<(Uuid, Uuid)>,
) -> Result<Json<Connection>, AppError> {
    admin(&state, ws, user.id).await?;
    let mut transaction = state.pool.begin().await?;
    if locked(&mut transaction, ws, id)
        .await?
        .webhook_secret
        .is_none()
    {
        return Err(AppError::Conflict(
            "This connection has no webhook: disconnect it instead".into(),
        ));
    }
    sqlx::query(
        "UPDATE github_connections
         SET access_token = NULL, token_login = NULL, token_expires_at = NULL,
             token_error = NULL, listed_at = NULL, elsewhere = '[]', paused_until = NULL
         WHERE id = $1",
    )
    .bind(id)
    .execute(&mut *transaction)
    .await?;
    sqlx::query(concat!(
        "UPDATE github_repositories SET node_id = NULL, ",
        forget_sync!(),
        " WHERE connection_id = $1"
    ))
    .bind(id)
    .execute(&mut *transaction)
    .await?;
    committed(transaction, &state, ws, id).await
}

/// Removes the webhook: its messages are answered like those of an unknown connection.
pub async fn delete_webhook(
    user: AuthenticatedUser,
    State(state): State<AppState>,
    Path((ws, id)): Path<(Uuid, Uuid)>,
) -> Result<Json<Connection>, AppError> {
    admin(&state, ws, user.id).await?;
    let mut transaction = state.pool.begin().await?;
    if locked(&mut transaction, ws, id)
        .await?
        .access_token
        .is_none()
    {
        return Err(AppError::Conflict(
            "This connection has no access token: disconnect it instead".into(),
        ));
    }
    sqlx::query("UPDATE github_connections SET webhook_secret = NULL WHERE id = $1")
        .bind(id)
        .execute(&mut *transaction)
        .await?;
    // No message tells of changes any more: what was to be asked later is asked soon.
    sqlx::query(
        "UPDATE github_repositories SET next_sync_at = NOW() + INTERVAL '5 minutes'
         WHERE connection_id = $1 AND enabled AND node_id IS NOT NULL AND sync_error IS NULL
           AND next_sync_at > NOW() + INTERVAL '5 minutes'",
    )
    .bind(id)
    .execute(&mut *transaction)
    .await?;
    // The builds too: an hour after they were read is when messages make them due. Any other
    // time is a pause, which stays.
    sqlx::query(
        "UPDATE github_repositories
         SET runs_event_at = NULL,
             runs_next_at = CASE
                 WHEN runs_next_at = runs_listed_at + INTERVAL '1 hour'
                 THEN LEAST(runs_next_at, NOW() + INTERVAL '5 minutes')
                 ELSE runs_next_at END
         WHERE connection_id = $1",
    )
    .bind(id)
    .execute(&mut *transaction)
    .await?;
    committed(transaction, &state, ws, id).await
}

/// Reads the token's list of repositories again.
pub async fn refresh(
    user: AuthenticatedUser,
    State(state): State<AppState>,
    Path((ws, id)): Path<(Uuid, Uuid)>,
) -> Result<Json<Connection>, AppError> {
    admin(&state, ws, user.id).await?;
    let former = found(&mut *state.pool.acquire().await?, ws, id).await?;
    not_paused(&former)?;
    let sealed = former.access_token.ok_or_else(no_token)?;
    let token = require_key(&state)?
        .open(&sealed, &token_context(id))
        .map_err(|_| {
            AppError::Conflict("The stored access token cannot be read; replace it".into())
        })?;
    let asked_at = database_time(&state).await?;
    let listed = match client(&state, &token).repositories().await {
        Ok(listed) => listed,
        Err(failure) => {
            note_limit(&state, id, &sealed, &failure).await?;
            if failure == Failure::Refused {
                sqlx::query(
                    "UPDATE github_connections SET token_error = 'refused', listed_at = NOW()
                     WHERE id = $1 AND access_token = $2",
                )
                .bind(id)
                .bind(&sealed)
                .execute(&state.pool)
                .await?;
            }
            return Err(not_answered(failure));
        }
    };

    let mut transaction = state.pool.begin().await?;
    let stored = locked(&mut transaction, ws, id).await?;
    // A list that a former token read is not stored.
    if stored.access_token.as_ref() != Some(&sealed) {
        return Err(token_changed());
    }
    let webhook = stored.webhook_secret.is_some();
    // When a list that was asked for later is stored, the answer shows that one.
    if listing::store(&mut transaction, ws, id, webhook, &listed, asked_at, true).await? {
        // A pause that runs now began after the question, which is not asked during one.
        sqlx::query("UPDATE github_connections SET token_error = NULL WHERE id = $1")
            .bind(id)
            .execute(&mut *transaction)
            .await?;
    }
    committed(transaction, &state, ws, id).await
}

/// Loads the history of all ticked repositories again. What is stored stays.
pub async fn load(
    user: AuthenticatedUser,
    State(state): State<AppState>,
    Path((ws, id)): Path<(Uuid, Uuid)>,
    Json(request): Json<History>,
) -> Result<Json<Connection>, AppError> {
    admin(&state, ws, user.id).await?;
    let history_months = months(request.history_months)?;
    let mut transaction = state.pool.begin().await?;
    if locked(&mut transaction, ws, id)
        .await?
        .access_token
        .is_none()
    {
        return Err(no_token());
    }
    sqlx::query("UPDATE github_connections SET history_months = $2 WHERE id = $1")
        .bind(id)
        .bind(history_months)
        .execute(&mut *transaction)
        .await?;
    sqlx::query(concat!(
        "UPDATE github_repositories
         SET history_cursor = NULL, newest_at = NULL, history_done_at = NULL,
             history_from = NULL, history_loaded = 0, history_restarts = 0, sync_error = NULL, sync_attempts = 0,
             next_sync_at = CASE WHEN node_id IS NOT NULL THEN NOW() END, ",
        forget_runs!(),
        " WHERE connection_id = $1 AND enabled"
    ))
    .bind(id)
    .execute(&mut *transaction)
    .await?;
    committed(transaction, &state, ws, id).await
}

/// Makes a new webhook secret, also for a connection that has no webhook yet.
pub async fn renew_secret(
    user: AuthenticatedUser,
    State(state): State<AppState>,
    Path((ws, id)): Path<(Uuid, Uuid)>,
) -> Result<Json<Webhook>, AppError> {
    admin(&state, ws, user.id).await?;
    let key = require_key(&state)?;
    let secret = new_secret();
    let mut transaction = state.pool.begin().await?;
    locked(&mut transaction, ws, id).await?;
    sqlx::query("UPDATE github_connections SET webhook_secret = $2 WHERE id = $1")
        .bind(id)
        .bind(key.seal(&secret, &secret_context(id)))
        .execute(&mut *transaction)
        .await?;
    let Json(connection) = committed(transaction, &state, ws, id).await?;
    Ok(Json(Webhook {
        connection,
        webhook_url: Some(webhook_url(&state, id)),
        secret: Some(secret),
    }))
}

/// Removes the connection and all that is stored for it. Corrections stay.
pub async fn delete(
    user: AuthenticatedUser,
    State(state): State<AppState>,
    Path((ws, id)): Path<(Uuid, Uuid)>,
) -> Result<Json<bool>, AppError> {
    admin(&state, ws, user.id).await?;
    let deleted = sqlx::query("DELETE FROM github_connections WHERE workspace_id = $1 AND id = $2")
        .bind(ws)
        .bind(id)
        .execute(&state.pool)
        .await?;
    if deleted.rows_affected() == 0 {
        return Err(connection_not_found());
    }
    Ok(Json(true))
}

/// Ticks or unticks a repository. Unticking removes what is stored about it, but not the
/// corrections.
pub async fn choose_repository(
    user: AuthenticatedUser,
    State(state): State<AppState>,
    Path((ws, id, repository)): Path<(Uuid, Uuid, Uuid)>,
    Json(choice): Json<Choice>,
) -> Result<Json<Repository>, AppError> {
    admin(&state, ws, user.id).await?;
    let mut transaction = state.pool.begin().await?;
    // The workspace and then the connection are locked first, in the order in which deleting
    // them takes its locks.
    sqlx::query("SELECT 1 FROM workspaces WHERE id = $1 FOR KEY SHARE")
        .bind(ws)
        .execute(&mut *transaction)
        .await?;
    sqlx::query(
        "SELECT 1 FROM github_connections WHERE id = $1 AND workspace_id = $2 FOR KEY SHARE",
    )
    .bind(id)
    .bind(ws)
    .execute(&mut *transaction)
    .await?;
    // The update comes before the data: it locks the row until the data is gone. A ticked
    // repository that the token reads is due at once.
    let chosen = sqlx::query_as::<_, StoredRepository>(concat!(
        "UPDATE github_repositories
         SET enabled = $4, next_sync_at = CASE WHEN $4 AND node_id IS NOT NULL THEN NOW() END
         WHERE workspace_id = $1 AND connection_id = $2 AND id = $3
         RETURNING ",
        repository_columns!()
    ))
    .bind(ws)
    .bind(id)
    .bind(repository)
    .bind(choice.enabled)
    .fetch_optional(&mut *transaction)
    .await?
    .ok_or_else(|| AppError::NotFound("GitHub repository not found".into()))?;
    if !choice.enabled {
        sqlx::query(concat!(
            "UPDATE github_repositories SET ",
            forget_sync!(),
            " WHERE id = $1"
        ))
        .bind(repository)
        .execute(&mut *transaction)
        .await?;
        for statement in [
            "DELETE FROM github_branches WHERE repository_id = $1",
            "DELETE FROM github_pull_requests WHERE repository_id = $1",
            "DELETE FROM github_named_keys WHERE repository_id = $1",
            "DELETE FROM github_runs WHERE repository_id = $1",
        ] {
            sqlx::query(statement)
                .bind(repository)
                .execute(&mut *transaction)
                .await?;
        }
        // No message keeps its content. A waiting one has nothing left to handle then.
        sqlx::query(
            "UPDATE github_deliveries
             SET payload = NULL, handled_at = COALESCE(handled_at, NOW())
             WHERE connection_id = $1 AND github_repository_id = $2 AND payload IS NOT NULL",
        )
        .bind(id)
        .bind(chosen.github_id)
        .execute(&mut *transaction)
        .await?;
    }
    transaction.commit().await?;
    Ok(Json(chosen.into()))
}
