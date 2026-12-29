//! The connections of a workspace to GitHub and the choice of their repositories.

use std::collections::HashMap;

use axum::{
    extract::{Path, State},
    Json,
};
use chrono::{DateTime, Utc};
use rand::{rngs::OsRng, RngCore};
use serde::{Deserialize, Serialize};
use sqlx::FromRow;
use uuid::Uuid;

use crate::{
    common::{auth::AuthenticatedUser, error::AppError, secrets::SecretsKey, state::AppState},
    domain::workspaces::integrations::admin,
};

const MAX_NAME_CHARS: usize = 100;

#[derive(Serialize, FromRow)]
pub struct Repository {
    id: Uuid,
    github_id: i64,
    full_name: String,
    private: bool,
    enabled: bool,
    url: String,
    default_branch: String,
}

#[derive(FromRow)]
struct ConnectedRepository {
    connection_id: Uuid,
    #[sqlx(flatten)]
    repository: Repository,
}

#[derive(FromRow)]
struct StoredConnection {
    id: Uuid,
    name: String,
    webhook_secret: String,
    created_at: DateTime<Utc>,
    last_event_at: Option<DateTime<Utc>>,
}

#[derive(Serialize)]
pub struct Connection {
    id: Uuid,
    name: String,
    created_at: DateTime<Utc>,
    last_event_at: Option<DateTime<Utc>>,
    /// False when no key is configured or the stored secret cannot be opened with it: no
    /// message of this connection can be checked then.
    secret_readable: bool,
    repositories: Vec<Repository>,
}

#[derive(Serialize)]
pub struct Connections {
    connections: Vec<Connection>,
    can_connect: bool,
}

/// What an admin has to enter at GitHub. The secret is never shown again.
#[derive(Serialize)]
pub struct Webhook {
    connection: Connection,
    webhook_url: String,
    secret: String,
}

#[derive(Deserialize)]
pub struct Connect {
    name: String,
}

#[derive(Deserialize)]
pub struct Choice {
    enabled: bool,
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

/// The place a webhook secret is sealed for.
pub(super) fn secret_context(connection: Uuid) -> String {
    format!("github_connections:{connection}:webhook_secret")
}

/// 32 random bytes as hex.
fn new_secret() -> String {
    let mut bytes = [0; 32];
    OsRng.fill_bytes(&mut bytes);
    hex::encode(bytes)
}

fn connection_of(
    stored: StoredConnection,
    key: Option<&SecretsKey>,
    repositories: Vec<Repository>,
) -> Connection {
    let secret_readable = key.is_some_and(|key| {
        key.open(&stored.webhook_secret, &secret_context(stored.id))
            .is_ok()
    });
    Connection {
        id: stored.id,
        name: stored.name,
        created_at: stored.created_at,
        last_event_at: stored.last_event_at,
        secret_readable,
        repositories,
    }
}

/// The repositories of each connection of the workspace, sorted by full name.
async fn repositories_of(
    state: &AppState,
    ws: Uuid,
) -> Result<HashMap<Uuid, Vec<Repository>>, AppError> {
    let rows = sqlx::query_as::<_, ConnectedRepository>(
        "SELECT connection_id, id, github_id, full_name, private, enabled, url, default_branch
         FROM github_repositories WHERE workspace_id = $1 ORDER BY full_name, github_id",
    )
    .bind(ws)
    .fetch_all(&state.pool)
    .await?;
    let mut repositories: HashMap<Uuid, Vec<Repository>> = HashMap::new();
    for row in rows {
        repositories
            .entry(row.connection_id)
            .or_default()
            .push(row.repository);
    }
    Ok(repositories)
}

fn webhook_of(
    state: &AppState,
    stored: StoredConnection,
    repositories: Vec<Repository>,
    secret: String,
) -> Json<Webhook> {
    // CLIENT_ORIGIN may list several origins; the first is the public one.
    let origin = state
        .config
        .client_origin
        .split(',')
        .map(|origin| origin.trim().trim_end_matches('/'))
        .find(|origin| !origin.is_empty())
        .unwrap_or_default();
    let webhook_url = format!("{origin}/api/v1/integrations/github/{}/events", stored.id);
    Json(Webhook {
        connection: connection_of(stored, state.config.secrets_key.as_ref(), repositories),
        webhook_url,
        secret,
    })
}

pub async fn list(
    user: AuthenticatedUser,
    State(state): State<AppState>,
    Path(ws): Path<Uuid>,
) -> Result<Json<Connections>, AppError> {
    admin(&state, ws, user.id).await?;
    let stored = sqlx::query_as::<_, StoredConnection>(
        "SELECT id, name, webhook_secret, created_at, last_event_at
         FROM github_connections WHERE workspace_id = $1 ORDER BY created_at, id",
    )
    .bind(ws)
    .fetch_all(&state.pool)
    .await?;
    let key = state.config.secrets_key.as_ref();
    let mut repositories = repositories_of(&state, ws).await?;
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
    Json(request): Json<Connect>,
) -> Result<Json<Webhook>, AppError> {
    admin(&state, ws, user.id).await?;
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
    let id = Uuid::new_v4();
    let secret = new_secret();
    let stored = sqlx::query_as::<_, StoredConnection>(
        "INSERT INTO github_connections (id, workspace_id, name, webhook_secret, created_by)
         VALUES ($1, $2, $3, $4, $5)
         RETURNING id, name, webhook_secret, created_at, last_event_at",
    )
    .bind(id)
    .bind(ws)
    .bind(name)
    .bind(key.seal(&secret, &secret_context(id)))
    .bind(user.id)
    .fetch_one(&state.pool)
    .await?;
    // A new connection has no repositories yet.
    Ok(webhook_of(&state, stored, Vec::new(), secret))
}

pub async fn renew_secret(
    user: AuthenticatedUser,
    State(state): State<AppState>,
    Path((ws, id)): Path<(Uuid, Uuid)>,
) -> Result<Json<Webhook>, AppError> {
    admin(&state, ws, user.id).await?;
    let key = require_key(&state)?;
    let secret = new_secret();
    // Read first: once the new secret is stored, nothing may keep the answer from showing it.
    let repositories = repositories_of(&state, ws)
        .await?
        .remove(&id)
        .unwrap_or_default();
    let stored = sqlx::query_as::<_, StoredConnection>(
        "UPDATE github_connections SET webhook_secret = $3 WHERE workspace_id = $1 AND id = $2
         RETURNING id, name, webhook_secret, created_at, last_event_at",
    )
    .bind(ws)
    .bind(id)
    .bind(key.seal(&secret, &secret_context(id)))
    .fetch_optional(&state.pool)
    .await?
    .ok_or_else(connection_not_found)?;
    Ok(webhook_of(&state, stored, repositories, secret))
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
    // The update comes before the data: it locks the row until the data is gone.
    let chosen = sqlx::query_as::<_, Repository>(
        "UPDATE github_repositories SET enabled = $4
         WHERE workspace_id = $1 AND connection_id = $2 AND id = $3
         RETURNING id, github_id, full_name, private, enabled, url, default_branch",
    )
    .bind(ws)
    .bind(id)
    .bind(repository)
    .bind(choice.enabled)
    .fetch_optional(&mut *transaction)
    .await?
    .ok_or_else(|| AppError::NotFound("GitHub repository not found".into()))?;
    if !choice.enabled {
        for statement in [
            "DELETE FROM github_branches WHERE repository_id = $1",
            "DELETE FROM github_pull_requests WHERE repository_id = $1",
            "DELETE FROM github_named_keys WHERE repository_id = $1",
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
    Ok(Json(chosen))
}
