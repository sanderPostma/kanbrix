//! The history of issue keys that changed hands, kept in `issue_key_redirects`.

use chrono::{DateTime, Utc};
use sqlx::PgConnection;
use uuid::Uuid;

use crate::common::error::AppError;

/// Why a key changed hands.
#[derive(Debug, Clone, Copy)]
pub enum KeyChange {
    /// The issue that had the key was moved to another project.
    Moved,
    /// The issue that had the key was given another number.
    Renumbered,
    /// The key was given to an issue, so older references to it do not mean that issue.
    Assigned,
}

impl KeyChange {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Moved => "moved",
            Self::Renumbered => "renumbered",
            Self::Assigned => "assigned",
        }
    }
}

/// Records that `key` changed hands now. `issue_id` is the issue that gave the key up,
/// and `None` for [`KeyChange::Assigned`]. Call it after locking the projects involved.
pub async fn record(
    conn: &mut PgConnection,
    workspace_id: Uuid,
    key: &str,
    issue_id: Option<Uuid>,
    change: KeyChange,
) -> Result<(), AppError> {
    sqlx::query(
        "INSERT INTO issue_key_redirects (workspace_id, old_key, issue_id, reason, created_at)
         VALUES ($1, $2, $3, $4, clock_timestamp())",
    )
    .bind(workspace_id)
    .bind(key)
    .bind(issue_id)
    .bind(change.as_str())
    .execute(conn)
    .await
    .map_err(AppError::DatabaseError)?;
    Ok(())
}

/// Whether a reference to `key`, written at `written_at`, may update `holder`, the issue
/// that has the key now. It may not when the history has a row for the key whose issue is
/// not `holder` and the reference is undated or not later than that row.
pub async fn is_trusted(
    conn: &mut PgConnection,
    workspace_id: Uuid,
    key: &str,
    holder: Uuid,
    written_at: Option<DateTime<Utc>>,
) -> Result<bool, AppError> {
    sqlx::query_scalar(
        "SELECT NOT EXISTS(
             SELECT 1 FROM issue_key_redirects
             WHERE workspace_id = $1 AND old_key = $2
               AND issue_id IS DISTINCT FROM $3
               AND ($4::timestamptz IS NULL OR created_at >= $4)
         )",
    )
    .bind(workspace_id)
    .bind(key)
    .bind(holder)
    .bind(written_at)
    .fetch_one(conn)
    .await
    .map_err(AppError::DatabaseError)
}
