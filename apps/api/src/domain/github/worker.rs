//! Handles the stored messages of GitHub in the background, one message in one transaction.
//! Several processes may do this at the same time.
//!
//! The lock order is the workspace, then the connection, its repository and the delivery.
//! Deleting a workspace, disconnecting and unticking take their locks in the same order. A
//! repository that somebody else has locked is not waited for: its messages stay for the next
//! round, in their order, and the others go on.

use std::time::Duration;

use chrono::{DateTime, TimeDelta, Utc};
use serde_json::Value;
use sqlx::{Acquire, PgConnection, PgPool, Postgres, QueryBuilder, Transaction};
use uuid::Uuid;

use super::apply::{apply, Delivery};
use crate::{
    common::error::AppError,
    domain::development::{keys::IssueKey, notify},
};

/// The most messages of one round.
const ROUND: usize = 200;

/// The seconds until the next attempt, after the first failure, the second and so on. A message
/// that fails once more than this has pauses is given up.
const PAUSES: [u32; 4] = [10, 60, 600, 3600];

#[derive(sqlx::FromRow)]
struct Candidate {
    connection_id: Uuid,
    delivery_id: String,
    github_repository_id: Option<i64>,
    workspace_id: Uuid,
}

/// What came of one candidate.
enum Outcome {
    /// Its message was handled, or an attempt that failed was counted.
    Handled,
    /// Its message is not waiting any more.
    Gone,
    /// Somebody else has its repository locked.
    Busy,
}

#[derive(sqlx::FromRow)]
struct Waiting {
    sequence: i64,
    event: String,
    payload: Option<Value>,
    received_at: DateTime<Utc>,
}

pub async fn run(pool: PgPool) {
    let mut pending = tokio::time::interval(Duration::from_secs(2));
    let mut old = tokio::time::interval(Duration::from_secs(3600));
    pending.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        tokio::select! {
            _ = pending.tick() => if let Err(error) = handle_pending(&pool, None).await {
                tracing::warn!("GitHub message worker failed: {}", describe(&error));
            },
            _ = old.tick() => if let Err(error) = delete_old(&pool).await {
                tracing::warn!("Deleting old GitHub messages failed: {}", describe(&error));
            },
        }
    }
}

/// Handles the messages that are due, oldest first, until none is left or a round is full.
/// `workspace` limits this to the messages of one workspace. Returns how many were handled,
/// failed attempts included.
pub async fn handle_pending(pool: &PgPool, workspace: Option<Uuid>) -> Result<usize, AppError> {
    let mut handled = 0;
    // The repositories that were found locked, by workspace and GitHub's id. Each is left out
    // for the rest of the round, so the round ends.
    let mut busy = Vec::new();
    while handled < ROUND {
        let Some(candidate) = next_candidate(pool, workspace, &busy).await? else {
            break;
        };
        match handle(pool, &candidate).await {
            Ok(Outcome::Handled) => handled += 1,
            Ok(Outcome::Gone) => {}
            Ok(Outcome::Busy) => {
                busy.push((candidate.workspace_id, candidate.github_repository_id));
            }
            // The database answered, so the failure belongs to this message. It must not be
            // picked first again and again and hold up all others.
            Err(
                error @ AppError::DatabaseError(
                    sqlx::Error::Database(_)
                    | sqlx::Error::ColumnDecode { .. }
                    | sqlx::Error::Decode(_),
                ),
            ) => {
                let mut connection = pool.acquire().await?;
                record_failure(&mut connection, &candidate, &describe(&error)).await?;
                handled += 1;
            }
            Err(error) => return Err(error),
        }
    }
    Ok(handled)
}

/// The oldest message that is due and not of a `busy` repository. Read without a lock and a
/// transaction: most of the time there is nothing to do.
async fn next_candidate(
    pool: &PgPool,
    workspace: Option<Uuid>,
    busy: &[(Uuid, Option<i64>)],
) -> Result<Option<Candidate>, AppError> {
    let mut query = QueryBuilder::new(
        "SELECT d.connection_id, d.delivery_id, d.github_repository_id, c.workspace_id
         FROM github_deliveries d JOIN github_connections c ON c.id = d.connection_id
         WHERE d.handled_at IS NULL AND d.next_attempt_at <= NOW()",
    );
    if let Some(workspace) = workspace {
        query.push(" AND c.workspace_id = ").push_bind(workspace);
    }
    // One condition each, not an array, which the MariaDB bridge does not translate.
    for &(workspace, repository) in busy {
        query
            .push(" AND NOT (c.workspace_id = ")
            .push_bind(workspace)
            .push(" AND d.github_repository_id = ")
            .push_bind(repository)
            .push(")");
    }
    query.push(" ORDER BY d.sequence LIMIT 1");
    Ok(query.build_query_as().fetch_optional(pool).await?)
}

/// Removes the messages that were handled or given up more than seven days ago.
pub async fn delete_old(pool: &PgPool) -> Result<(), AppError> {
    sqlx::query("DELETE FROM github_deliveries WHERE handled_at < NOW() - INTERVAL '7 days'")
        .execute(pool)
        .await?;
    Ok(())
}

async fn handle(pool: &PgPool, candidate: &Candidate) -> Result<Outcome, AppError> {
    let mut transaction = pool.begin().await?;
    // Deleting a workspace locks it before it removes what belongs to it.
    let kept = sqlx::query("SELECT 1 FROM workspaces WHERE id = $1 FOR KEY SHARE")
        .bind(candidate.workspace_id)
        .fetch_optional(&mut *transaction)
        .await?;
    if kept.is_none() {
        return Ok(Outcome::Gone);
    }
    // A disconnection locks the connection before it removes what belongs to it.
    let connected = sqlx::query("SELECT 1 FROM github_connections WHERE id = $1 FOR KEY SHARE")
        .bind(candidate.connection_id)
        .fetch_optional(&mut *transaction)
        .await?;
    if connected.is_none() {
        return Ok(Outcome::Gone);
    }
    let repository: Option<(Uuid, bool)> = sqlx::query_as(
        "SELECT id, enabled FROM github_repositories
         WHERE workspace_id = $1 AND github_id = $2 FOR UPDATE SKIP LOCKED",
    )
    .bind(candidate.workspace_id)
    .bind(candidate.github_repository_id)
    .fetch_optional(&mut *transaction)
    .await?;
    // A locked row is skipped, so it looks like one that does not exist.
    if repository.is_none() {
        let exists = sqlx::query(
            "SELECT 1 FROM github_repositories WHERE workspace_id = $1 AND github_id = $2",
        )
        .bind(candidate.workspace_id)
        .bind(candidate.github_repository_id)
        .fetch_optional(&mut *transaction)
        .await?;
        if exists.is_some() {
            return Ok(Outcome::Busy);
        }
    }
    let waiting: Option<Waiting> = sqlx::query_as(
        "SELECT sequence, event, payload, received_at FROM github_deliveries
         WHERE connection_id = $1 AND delivery_id = $2
           AND handled_at IS NULL AND next_attempt_at <= NOW()
         FOR UPDATE",
    )
    .bind(candidate.connection_id)
    .bind(&candidate.delivery_id)
    .fetch_optional(&mut *transaction)
    .await?;
    let Some(waiting) = waiting else {
        return Ok(Outcome::Gone);
    };

    let ticked = repository.and_then(|(id, enabled)| enabled.then_some(id));
    let failure = match (ticked, waiting.payload) {
        (Some(repository), Some(payload)) => {
            let delivery = Delivery {
                workspace: candidate.workspace_id,
                repository,
                sequence: waiting.sequence,
                event: waiting.event,
                payload,
                received_at: waiting.received_at,
            };
            try_apply(&mut transaction, &delivery).await?
        }
        _ => None,
    };
    match failure {
        Some(error) => {
            record_failure(&mut transaction, candidate, &describe(&error)).await?;
        }
        None => {
            sqlx::query(
                "UPDATE github_deliveries SET handled_at = NOW(), payload = NULL, error = NULL
                 WHERE connection_id = $1 AND delivery_id = $2",
            )
            .bind(candidate.connection_id)
            .bind(&candidate.delivery_id)
            .execute(&mut *transaction)
            .await?;
        }
    }
    transaction.commit().await?;
    Ok(Outcome::Handled)
}

/// Counts a failed attempt of a message that is still due: it is tried again later, or given
/// up and loses its content.
async fn record_failure(
    connection: &mut PgConnection,
    candidate: &Candidate,
    error: &str,
) -> Result<(), AppError> {
    // The next attempt is timed by the database's clock, which also says when it is due.
    let stored: Option<(i32, DateTime<Utc>)> = sqlx::query_as(
        "SELECT attempts, NOW() FROM github_deliveries
         WHERE connection_id = $1 AND delivery_id = $2
           AND handled_at IS NULL AND next_attempt_at <= NOW()",
    )
    .bind(candidate.connection_id)
    .bind(&candidate.delivery_id)
    .fetch_optional(&mut *connection)
    .await?;
    let Some((attempts, now)) = stored else {
        return Ok(());
    };
    // The time is worked out here: the MariaDB bridge translates neither arrays nor
    // `make_interval`.
    let next_attempt_at = usize::try_from(attempts)
        .ok()
        .and_then(|failed_before| PAUSES.get(failed_before))
        .map(|&seconds| now + TimeDelta::seconds(seconds.into()));
    let given_up = next_attempt_at.is_none();
    // `attempts` is compared, so that a failure that another worker counted is not counted again.
    let counted = sqlx::query(
        "UPDATE github_deliveries SET
             error = $3,
             handled_at = CASE WHEN $4 THEN NOW() END,
             payload = CASE WHEN NOT $4 THEN payload END,
             next_attempt_at = COALESCE($5, next_attempt_at),
             attempts = attempts + 1
         WHERE connection_id = $1 AND delivery_id = $2 AND attempts = $6
           AND handled_at IS NULL AND next_attempt_at <= NOW()",
    )
    .bind(candidate.connection_id)
    .bind(&candidate.delivery_id)
    .bind(error)
    .bind(given_up)
    .bind(next_attempt_at)
    .bind(attempts)
    .execute(connection)
    .await?;
    if counted.rows_affected() > 0 {
        tracing::warn!(
            connection = %candidate.connection_id,
            delivery = %candidate.delivery_id,
            given_up,
            "A GitHub message failed: {error}"
        );
    }
    Ok(())
}

/// Applies the message inside a savepoint, so that a failure leaves nothing of it behind and
/// the transaction can still record it.
async fn try_apply(
    transaction: &mut Transaction<'_, Postgres>,
    delivery: &Delivery,
) -> Result<Option<AppError>, AppError> {
    let mut savepoint = transaction.begin().await?;
    match apply(&mut savepoint, delivery).await {
        Ok(keys) => {
            savepoint.commit().await?;
            tell(transaction, delivery.workspace, &keys).await?;
            Ok(None)
        }
        Err(error) => {
            savepoint.rollback().await?;
            Ok(Some(error))
        }
    }
}

/// Tells the open windows about the issues of the keys when the transaction commits. A failure
/// is logged and costs only that: it happens inside a savepoint, so the message stays applied.
pub(super) async fn tell(
    transaction: &mut Transaction<'_, Postgres>,
    workspace: Uuid,
    keys: &[IssueKey],
) -> Result<(), AppError> {
    let mut savepoint = transaction.begin().await?;
    match notify(&mut savepoint, workspace, keys).await {
        Ok(()) => savepoint.commit().await?,
        Err(error) => {
            savepoint.rollback().await?;
            tracing::warn!(
                "Telling open windows about a change on GitHub failed: {}",
                describe(&error)
            );
        }
    }
    Ok(())
}

/// What is stored and logged about a failure. It names the kind of failure and never holds
/// text of a message, which a database error could quote.
pub(super) fn describe(error: &AppError) -> String {
    match error {
        // `apply` words these from the names of fields only.
        AppError::BadRequest(kind) => kind.clone(),
        AppError::DatabaseError(sqlx::Error::Database(database)) => {
            format!("database error {}", database.code().unwrap_or_default())
        }
        AppError::DatabaseError(_) => "database error".into(),
        _ => "internal error".into(),
    }
}
