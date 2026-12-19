//! The step's import of the sprints of a run.
//!
//! When the last issue has its outcome, one unit writes every sprint of the run and puts every
//! imported issue in its sprint, with `jira_sprints::apply`, once. `apply` writes the sprints as
//! planned, assigns the issues and only then closes the sprints, so it cannot be cut into batches:
//! a run cancelled half-way would leave completed sprints open.
//!
//! The unit is one transaction in a spawned task, like the start of a run, so that a caller that
//! stops waiting does not stop it. The task locks the run (`FOR UPDATE SKIP LOCKED`: a locked run
//! means another lane is doing it), checks again that the run is importing, that the sprints are
//! still to do and that no issue is pending, locks the project, then the issues it may change, then
//! the sprints it writes, and writes. The result is stored in the same transaction, so a cancel
//! (which needs the run lock) either comes before all of it or after all of it.
//!
//! A failure of the unit never undoes an issue and never keeps the run open:
//! - what the data or the workflow refuses fails the sprints at once;
//! - a deadlock, a serialization failure, a lost connection or a timeout is not recorded: the
//!   unit counts as a failure of the step and is tried again;
//! - anything else is logged and counted, and fails the sprints on the third time.

use super::issues::own_reason;
use super::scan::{Step, Unit};
use super::store;
use crate::common::error::AppError;
use crate::common::quiet;
use crate::domain::workspaces::jira_sprints::{
    self, SprintImport, SprintStatus, SprintsSkipped, SyncSprint,
};
use chrono::{DateTime, Utc};
use sqlx::{PgConnection, PgPool};
use std::collections::HashSet;
use uuid::Uuid;

/// Why the sprints failed when one of them cannot be stored.
const REFUSED: &str = "Kanbrix cannot store one of the sprints of Jira, so none were imported. \
                       The issues are not affected.";
/// Why the sprints failed when the unit failed in an unexpected way three times.
const GAVE_UP: &str = "Importing the sprints failed three times, so none were imported. \
                       The issues are not affected.";
/// The sprints fail on this many unexpected failures.
const MAX_ATTEMPTS: i16 = 3;

/// How the task of the unit ended.
enum Ended {
    /// The state of the sprints is settled: `done`, `skipped` or `failed`.
    Settled,
    /// Another lane (or a cancel) holds the run.
    Busy,
    /// There is nothing to do (any more): the run is not importing, the sprints are not pending,
    /// or an issue is pending again.
    NotDue,
    /// The destination was archived: the step ends with this answer and the run keeps its state.
    Refused(AppError),
    /// The unit failed and nothing was recorded, or only an attempt: it is tried again.
    Retry,
}

/// Why the transaction did not commit.
enum Fail {
    /// A sprint cannot be stored; the sprints fail at once.
    Refused,
    Error(AppError),
}

impl From<AppError> for Fail {
    fn from(error: AppError) -> Self {
        Fail::Error(error)
    }
}

impl From<sqlx::Error> for Fail {
    fn from(error: sqlx::Error) -> Self {
        Fail::Error(AppError::DatabaseError(error))
    }
}

/// What a failed transaction means for the unit that ran it: the sprints, or a thread. The
/// classes are shared by every phase that writes in a transaction of its own.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Trouble {
    /// The data or the workflow refuses what was written.
    Refused,
    /// A deadlock, a serialization failure, a lost connection or a timeout: not the unit's fault.
    Passing,
    /// Anything else.
    Unexpected,
}

pub(super) fn trouble_of(error: &AppError) -> Trouble {
    if own_reason(error).is_some() {
        return Trouble::Refused;
    }
    let AppError::DatabaseError(error) = error else {
        return Trouble::Unexpected;
    };
    match error {
        sqlx::Error::Database(db) => {
            let code = db.code();
            let code = code.as_deref().unwrap_or_default();
            // 40001 serialization failure, 40P01 deadlock, 55P03 lock not available, 57014 query
            // cancelled (a timeout), 08xxx connection exceptions, 57P01 to 57P03 shutdown.
            if matches!(
                code,
                "40001" | "40P01" | "55P03" | "57014" | "57P01" | "57P02" | "57P03"
            ) || code.starts_with("08")
            {
                Trouble::Passing
            } else {
                Trouble::Unexpected
            }
        }
        sqlx::Error::Io(_)
        | sqlx::Error::Tls(_)
        | sqlx::Error::PoolTimedOut
        | sqlx::Error::PoolClosed
        | sqlx::Error::WorkerCrashed => Trouble::Passing,
        _ => Trouble::Unexpected,
    }
}

impl Step<'_> {
    /// The unit for the sprints, when no issue is pending any more and the run still has to do
    /// them. It waits for its task as long as the step's deadline allows; a task that is still at
    /// work then goes on by itself, and the step answers `busy`.
    pub(super) async fn import_sprints(&mut self) -> Result<Unit, AppError> {
        self.phase = Some("sprints");
        let mut task = tokio::spawn(import(self.pool.clone(), self.run_id));
        let ended = match tokio::time::timeout_at(self.jira_deadline, &mut task).await {
            Err(_) => return Ok(Unit::Busy),
            Ok(Ok(ended)) => ended,
            Ok(Err(joined)) => {
                tracing::error!(
                    "Importing the sprints of run {} ended abnormally: {joined}",
                    self.run_id
                );
                self.sprints_failed = true;
                return Ok(Unit::Failed);
            }
        };
        match ended {
            // The task finished the run itself when it settled the sprints.
            Ended::Settled => Ok(Unit::Done),
            Ended::Busy => Ok(Unit::Busy),
            Ended::NotDue => Ok(Unit::Again),
            Ended::Refused(error) => Err(error),
            Ended::Retry => {
                self.sprints_failed = true;
                Ok(Unit::Failed)
            }
        }
    }
}

/// The task: does the unit and, when it settled the sprints, also finishes the run if nothing else
/// is open. No step has to be there for that: a caller that stopped waiting is gone, and the
/// sprints may have been the last open work.
async fn import(pool: PgPool, run_id: Uuid) -> Ended {
    let ended = settle(&pool, run_id).await;
    if matches!(ended, Ended::Settled) {
        if let Err(error) = store::finish_run(&pool, run_id).await {
            tracing::error!("Finishing run {run_id} failed: {error:?}");
        }
    }
    ended
}

/// Runs the transaction and, when it failed, records what the failure means.
async fn settle(pool: &PgPool, run_id: Uuid) -> Ended {
    let error = match write(pool, run_id).await {
        Ok(ended) => return ended,
        Err(Fail::Refused) => {
            tracing::warn!("The sprints of import run {run_id} cannot be stored");
            return record_failure(pool, run_id).await;
        }
        Err(Fail::Error(error)) => error,
    };
    match trouble_of(&error) {
        Trouble::Refused => {
            tracing::warn!("The database refused the sprints of import run {run_id}: {error:?}");
            record_failure(pool, run_id).await
        }
        Trouble::Passing => {
            tracing::warn!("The sprints of import run {run_id} will be tried again: {error:?}");
            Ended::Retry
        }
        Trouble::Unexpected => {
            tracing::error!("Importing the sprints of run {run_id} failed: {error:?}");
            count_attempt(pool, run_id).await
        }
    }
}

/// Fails the sprints at once, if the run still waits for them.
async fn record_failure(pool: &PgPool, run_id: Uuid) -> Ended {
    let recorded = sqlx::query(
        "UPDATE import_runs SET sprints_state = 'failed', sprints_reason = $2, sprints_imported = 0
         WHERE id = $1 AND status = 'importing' AND sprints_state = 'pending'",
    )
    .bind(run_id)
    .bind(REFUSED)
    .execute(pool)
    .await;
    match recorded {
        Ok(done) if done.rows_affected() > 0 => Ended::Settled,
        Ok(_) => Ended::NotDue,
        Err(error) => {
            tracing::error!("Recording the failed sprints of run {run_id} failed: {error:?}");
            Ended::Retry
        }
    }
}

/// Counts an unexpected failure; the third one fails the sprints.
async fn count_attempt(pool: &PgPool, run_id: Uuid) -> Ended {
    let counted: Result<Option<String>, sqlx::Error> = sqlx::query_scalar(
        "UPDATE import_runs
         SET sprints_attempts = sprints_attempts + 1,
             sprints_state = CASE WHEN sprints_attempts + 1 >= $2 THEN 'failed' ELSE sprints_state END,
             sprints_reason = CASE WHEN sprints_attempts + 1 >= $2 THEN $3 ELSE sprints_reason END,
             sprints_imported = CASE WHEN sprints_attempts + 1 >= $2 THEN 0 ELSE sprints_imported END
         WHERE id = $1 AND status = 'importing' AND sprints_state = 'pending'
         RETURNING sprints_state",
    )
    .bind(run_id)
    .bind(MAX_ATTEMPTS)
    .bind(GAVE_UP)
    .fetch_optional(pool)
    .await;
    match counted {
        Ok(Some(state)) if state == "failed" => Ended::Settled,
        Ok(Some(_)) => Ended::Retry,
        Ok(None) => Ended::NotDue,
        Err(error) => {
            tracing::error!("Counting the failed sprints of run {run_id} failed: {error:?}");
            Ended::Retry
        }
    }
}

/// A sprint definition as the scan stored it.
type StoredSprint = (
    String,
    String,
    Option<String>,
    String,
    Option<DateTime<Utc>>,
    Option<DateTime<Utc>>,
);

fn sprint_of(stored: StoredSprint) -> Result<SyncSprint, AppError> {
    let (external_id, name, goal, status, start_date, end_date) = stored;
    let status = match status.as_str() {
        "planned" => SprintStatus::Planned,
        "active" => SprintStatus::Active,
        "completed" => SprintStatus::Completed,
        other => {
            return Err(AppError::Internal(format!(
                "a stored sprint has the status {other}"
            )))
        }
    };
    Ok(SyncSprint {
        external_id,
        name,
        goal,
        status,
        start_date,
        end_date,
    })
}

/// The sprints this source has in the project that Jira has closed and Kanbrix has not: when the
/// unit completes one, its unfinished issues return to the backlog.
async fn ending_sprints(
    conn: &mut PgConnection,
    run_id: Uuid,
    project_id: Uuid,
    source_id: &str,
) -> Result<Vec<Uuid>, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT s.id FROM sprints s
         JOIN import_run_sprints r ON r.run_id = $1 AND r.external_id = s.external_id
         WHERE s.project_id = $2 AND s.external_source = $3
           AND r.status = 'completed' AND s.status <> 'completed'",
    )
    .bind(run_id)
    .bind(project_id)
    .bind(source_id)
    .fetch_all(conn)
    .await
}

/// Locks every issue the unit may change, in id order: those of `ids`, which it places, and those
/// in a sprint it may end, which can lose it. The answer holds the ones that are in the project and
/// not archived now that they are locked, so whatever is decided from them stays true until the
/// commit.
///
/// Issues come before sprints, as for everybody who edits an issue: an edit holds its issue and
/// then asks for the sprint it assigns (trigger `check_new_sprint_assignment`). `NO KEY UPDATE` is
/// the weakest lock that does it. It is the one the assignment takes anyway, so it keeps out every
/// edit, move and archiving; a shared lock would have to be raised to it, and two that share would
/// wait for each other. It lets through the key lock that a new comment, file or history row of
/// the issue needs.
async fn lock_issues(
    conn: &mut PgConnection,
    project_id: Uuid,
    ids: &[Uuid],
    ending: &[Uuid],
) -> Result<HashSet<Uuid>, sqlx::Error> {
    let locked: Vec<Uuid> = sqlx::query_scalar(
        "SELECT id FROM issues
         WHERE project_id = $1 AND archived_at IS NULL
           AND (id = ANY($2) OR sprint_id = ANY($3))
         ORDER BY id FOR NO KEY UPDATE",
    )
    .bind(project_id)
    .bind(ids)
    .bind(ending)
    .fetch_all(conn)
    .await?;
    Ok(locked.into_iter().collect())
}

/// Locks the sprints the unit writes, after the issues: from here on nobody can put an issue in
/// one. An issue that entered an ending sprint while the unit waited for its locks is locked now,
/// without waiting, because a wait would turn the order around: when somebody holds it, the unit
/// fails as with a deadlock and is tried again.
async fn lock_sprints(
    conn: &mut PgConnection,
    run_id: Uuid,
    project_id: Uuid,
    source_id: &str,
    ending: &[Uuid],
    locked: &HashSet<Uuid>,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "SELECT s.id FROM sprints s
         JOIN import_run_sprints r ON r.run_id = $1 AND r.external_id = s.external_id
         WHERE s.project_id = $2 AND s.external_source = $3
         ORDER BY s.id FOR NO KEY UPDATE OF s",
    )
    .bind(run_id)
    .bind(project_id)
    .bind(source_id)
    .execute(&mut *conn)
    .await?;
    let inside: Vec<Uuid> = sqlx::query_scalar(
        "SELECT id FROM issues
         WHERE project_id = $1 AND archived_at IS NULL AND sprint_id = ANY($2)",
    )
    .bind(project_id)
    .bind(ending)
    .fetch_all(&mut *conn)
    .await?;
    let entered: Vec<Uuid> = inside
        .into_iter()
        .filter(|id| !locked.contains(id))
        .collect();
    if !entered.is_empty() {
        sqlx::query(
            "SELECT id FROM issues WHERE id = ANY($1) ORDER BY id FOR NO KEY UPDATE NOWAIT",
        )
        .bind(&entered)
        .execute(conn)
        .await?;
    }
    Ok(())
}

/// The transaction.
async fn write(pool: &PgPool, run_id: Uuid) -> Result<Ended, Fail> {
    let mut tx = quiet::begin(pool).await?;
    let Some(run) = store::lock_run_unless_busy(&mut tx, run_id).await? else {
        // Asked in the transaction that is open: a second connection may not be there to ask with.
        let exists: bool =
            sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM import_runs WHERE id = $1)")
                .bind(run_id)
                .fetch_one(&mut *tx)
                .await?;
        return Ok(if exists { Ended::Busy } else { Ended::NotDue });
    };
    if run.status != "importing" || run.sprints_state != "pending" {
        return Ok(Ended::NotDue);
    }
    let open: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM import_run_issues WHERE run_id = $1 AND state = 'pending')",
    )
    .bind(run_id)
    .fetch_one(&mut *tx)
    .await?;
    if open {
        return Ok(Ended::NotDue);
    }
    let (Some(project_id), Some(source_id)) = (run.project_id, run.source_id.as_deref()) else {
        return Err(
            AppError::Internal("an importing run has no destination or no source".into()).into(),
        );
    };
    // The project is locked for the whole transaction: nobody archives it, imports into it,
    // changes its workflow, takes a number or completes a sprint in it while the sprints are
    // placed. It keeps out neither a new sprint nor the start of one: people's own sprints carry no
    // id of Jira, so nothing here looks at them, and who starts a sprint of Jira waits for its row
    // once this unit has locked or written it. The lock leaves the key of the project alone (`NO
    // KEY UPDATE`), so that the history row of an issue that people edit meanwhile, which
    // references the project, does not wait for this transaction while this one waits for the
    // issue.
    let archived: Option<bool> = sqlx::query_scalar(
        "SELECT archived_at IS NOT NULL FROM projects WHERE id = $1 FOR NO KEY UPDATE",
    )
    .bind(project_id)
    .fetch_optional(&mut *tx)
    .await?;
    match archived {
        None => return Ok(Ended::NotDue),
        Some(true) => return Ok(Ended::Refused(store::archived_destination())),
        Some(false) => {}
    }

    let stored: Vec<StoredSprint> = sqlx::query_as(
        "SELECT external_id, name, goal, status, start_date, end_date FROM import_run_sprints
         WHERE run_id = $1 ORDER BY seq, external_id COLLATE \"C\"",
    )
    .bind(run_id)
    .fetch_all(&mut *tx)
    .await?;
    let sprints = stored
        .into_iter()
        .map(sprint_of)
        .collect::<Result<Vec<_>, _>>()?;
    // The single import refuses the whole request when a sprint cannot be stored.
    if jira_sprints::validate(Some(source_id), &sprints).is_err() {
        return Err(Fail::Refused);
    }
    // A run that did its sprints before (a retry gave a few issues back) only places those
    // issues, in the sprints that exist; the sprints themselves are left as they are.
    let partial: bool = sqlx::query_scalar("SELECT sprints_partial FROM import_runs WHERE id = $1")
        .bind(run_id)
        .fetch_one(&mut *tx)
        .await?;
    // Every issue that was imported and whose sprints are known, and that no unit has placed yet.
    let mut issues: Vec<(Uuid, Vec<String>)> = sqlx::query_as(
        "SELECT issue_id, sprint_ids FROM import_run_issues
         WHERE run_id = $1 AND state IN ('created', 'updated') AND NOT sprints_placed
           AND issue_id IS NOT NULL AND sprint_ids IS NOT NULL
         ORDER BY seq",
    )
    .bind(run_id)
    .fetch_all(&mut *tx)
    .await?;
    let ids: Vec<Uuid> = issues.iter().map(|(id, _)| *id).collect();
    let ending = if partial {
        // No sprint that exists is ended, and one that is made here holds only what is placed.
        Vec::new()
    } else {
        ending_sprints(&mut tx, run_id, project_id, source_id).await?
    };
    let locked = lock_issues(&mut tx, project_id, &ids, &ending).await?;
    if !partial {
        lock_sprints(&mut tx, run_id, project_id, source_id, &ending, &locked).await?;
    }
    // One that was deleted, archived or moved to another project is people's now.
    issues.retain(|(id, _)| locked.contains(id));
    let placed: Vec<(Uuid, &[String])> = issues
        .iter()
        .map(|(id, sprint_ids)| (*id, sprint_ids.as_slice()))
        .collect();
    let SprintImport { imported, skipped } = if partial {
        jira_sprints::place(&mut tx, project_id, source_id, &sprints, &placed).await?
    } else {
        jira_sprints::apply(&mut tx, project_id, source_id, &sprints, &placed).await?
    };
    if skipped.is_none() {
        let ids: Vec<Uuid> = placed.iter().map(|(id, _)| *id).collect();
        sqlx::query(
            "UPDATE import_run_issues SET sprints_placed = true
             WHERE run_id = $1 AND issue_id = ANY($2)",
        )
        .bind(run_id)
        .bind(&ids)
        .execute(&mut *tx)
        .await?;
    }

    // The permission was decided when the run started; only the project can have changed.
    let (state, reason) = match skipped {
        None => ("done", None),
        Some(SprintsSkipped::Disabled) => ("skipped", Some(SprintsSkipped::Disabled.reason())),
        Some(SprintsSkipped::Forbidden) => ("skipped", Some(SprintsSkipped::Forbidden.reason())),
    };
    sqlx::query(
        "UPDATE import_runs
         SET sprints_state = $2, sprints_reason = $3,
             sprints_imported = CASE WHEN $5 THEN sprints_imported + $4 ELSE $4 END
         WHERE id = $1",
    )
    .bind(run_id)
    .bind(state)
    .bind(reason)
    .bind(i32::try_from(imported).unwrap_or(i32::MAX))
    .bind(partial)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(Ended::Settled)
}

#[cfg(test)]
mod tests {
    use super::*;
    use sqlx::error::{DatabaseError, ErrorKind};
    use std::borrow::Cow;
    use std::error::Error;
    use std::fmt;

    #[derive(Debug)]
    struct Refusal {
        code: &'static str,
        constraint: Option<&'static str>,
    }

    impl fmt::Display for Refusal {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            write!(f, "database text that nobody may see ({})", self.code)
        }
    }

    impl Error for Refusal {}

    impl DatabaseError for Refusal {
        fn message(&self) -> &str {
            "database text that nobody may see"
        }
        fn code(&self) -> Option<Cow<'_, str>> {
            Some(Cow::Borrowed(self.code))
        }
        fn constraint(&self) -> Option<&str> {
            self.constraint
        }
        fn as_error(&self) -> &(dyn Error + Send + Sync + 'static) {
            self
        }
        fn as_error_mut(&mut self) -> &mut (dyn Error + Send + Sync + 'static) {
            self
        }
        fn into_error(self: Box<Self>) -> Box<dyn Error + Send + Sync + 'static> {
            self
        }
        fn kind(&self) -> ErrorKind {
            ErrorKind::Other
        }
    }

    fn refused(code: &'static str, constraint: Option<&'static str>) -> AppError {
        AppError::DatabaseError(sqlx::Error::Database(Box::new(Refusal {
            code,
            constraint,
        })))
    }

    #[test]
    fn what_the_data_or_the_workflow_refuses_fails_the_sprints_at_once() {
        for code in [
            "22001", "22P02", "23502", "23503", "23505", "23514", "P0001",
        ] {
            assert_eq!(trouble_of(&refused(code, None)), Trouble::Refused, "{code}");
        }
        assert_eq!(
            trouble_of(&refused("XX000", Some("issue_transition"))),
            Trouble::Refused
        );
    }

    #[test]
    fn a_deadlock_a_lost_connection_or_a_timeout_is_not_the_sprints_fault() {
        for code in [
            "40001", "40P01", "55P03", "57014", "57P01", "57P02", "57P03", "08000", "08006",
            "08003",
        ] {
            assert_eq!(trouble_of(&refused(code, None)), Trouble::Passing, "{code}");
        }
        for error in [
            sqlx::Error::PoolTimedOut,
            sqlx::Error::PoolClosed,
            sqlx::Error::WorkerCrashed,
            sqlx::Error::Io(std::io::ErrorKind::ConnectionReset.into()),
        ] {
            assert_eq!(
                trouble_of(&AppError::DatabaseError(error)),
                Trouble::Passing
            );
        }
    }

    #[test]
    fn anything_else_is_unexpected_and_counted() {
        for code in ["42P01", "42703", "XX000", "25P02", "53100"] {
            assert_eq!(
                trouble_of(&refused(code, None)),
                Trouble::Unexpected,
                "{code}"
            );
        }
        assert_eq!(
            trouble_of(&AppError::DatabaseError(sqlx::Error::RowNotFound)),
            Trouble::Unexpected
        );
        assert_eq!(
            trouble_of(&AppError::Internal("x".into())),
            Trouble::Unexpected
        );
    }

    #[test]
    fn the_sentences_for_people_carry_nothing_of_the_database() {
        for text in [REFUSED, GAVE_UP] {
            assert!(!text.to_lowercase().contains("sql"));
            assert!(!text.contains("constraint"));
            assert!(text.ends_with("The issues are not affected."));
        }
    }

    #[test]
    fn a_stored_sprint_becomes_the_sprint_the_import_writes() {
        let sprint = sprint_of((
            "7".into(),
            "Sprint 7".into(),
            None,
            "completed".into(),
            None,
            None,
        ))
        .unwrap();
        assert_eq!(sprint.status, SprintStatus::Completed);
        assert!(sprint_of(("7".into(), "x".into(), None, "other".into(), None, None)).is_err());
    }
}
