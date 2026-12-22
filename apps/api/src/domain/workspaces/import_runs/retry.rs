//! Retrying what failed in a finished import run.
//!
//! A retry gives the work that failed back to the phases that did it, and nothing else: what was
//! created, updated or skipped stays as it is. It only changes rows; the run is worked again by
//! the same start and steps as before (see `start.rs`), which decide the numbers of the issues
//! that go back, and the sprints, afresh.

use super::store::{self, ImportRun};
use crate::common::error::AppError;
use sqlx::PgPool;
use uuid::Uuid;

/// What a person is told when a run that is not finished is retried: one text for each status.
fn not_finished(status: &str) -> &'static str {
    match status {
        "uploading" => {
            "This import is still being uploaded. Only a finished import can be retried."
        }
        "listing" => {
            "This import is still reading the project from Jira. Only a finished import can be retried."
        }
        "scanning" => {
            "This import is still reading its issues from Jira, or was sent back to read them. \
             Only a finished import can be retried."
        }
        "ready" => {
            "This import is ready to start, so what failed is already waiting for it. \
             Start it; only a finished import can be retried."
        }
        "importing" => {
            "This import is still running. Only a finished import can be retried."
        }
        "cancelled" => "This import was stopped and cannot be retried.",
        _ => "Only a finished import can be retried.",
    }
}

/// Gives back the issues, threads and files that failed, and the run to `scanning` when an issue
/// has to be read again from the start, else to `ready`. The caller then starts the run again.
///
/// 409 unless the run is finished, and when nothing failed. Two retries at the same time: the
/// first one changes the status, and the second one finds a run that is not finished.
pub async fn retry_run(pool: &PgPool, ws: Uuid, run_id: Uuid) -> Result<ImportRun, AppError> {
    let mut tx = pool.begin().await?;
    // A lane or another call holds the run for milliseconds; a plan for much longer.
    let run = store::lock_run_briefly(&mut tx, ws, run_id)
        .await?
        .ok_or_else(|| AppError::NotFound("Import run not found".into()))?;
    if run.status != "finished" {
        return Err(AppError::Conflict(not_finished(&run.status).into()));
    }
    let (issues_failed, files_failed): (bool, bool) = sqlx::query_as(
        "SELECT EXISTS (SELECT 1 FROM import_run_issues
                        WHERE run_id = $1 AND (state = 'failed' OR comments_state = 'failed')),
                EXISTS (SELECT 1 FROM import_run_files WHERE run_id = $1 AND state = 'failed')",
    )
    .bind(run_id)
    .fetch_one(&mut *tx)
    .await?;
    if !issues_failed && !files_failed && run.sprints_state != "failed" {
        return Err(AppError::Conflict("Nothing to retry".into()));
    }

    // Lock order: the run (held), its issues by seq, its files by seq and file id.
    //
    // An issue that failed has no key before the scan read it: it is read again from the start.
    // One that failed later has no issue and no number: it waits for the import, which plans
    // its number again. A thread that failed, or an issue with a file that failed, has its thread
    // read again: the comments that were kept for the files are gone since the run finished. A
    // thread that is read again only for a file is marked: a start without files need not read it,
    // and its comments are left as they are. The mark of an earlier retry stays when that read
    // failed: the comments themselves were copied before. It goes when the thread is read, or
    // when a start leaves the files out.
    sqlx::query(
        "WITH mine AS (
             SELECT seq FROM import_run_issues i
             WHERE run_id = $1
               AND (state = 'failed' OR comments_state = 'failed'
                    OR EXISTS (SELECT 1 FROM import_run_files f
                               WHERE f.run_id = $1 AND f.seq = i.seq AND f.state = 'failed'))
             ORDER BY seq FOR UPDATE)
         UPDATE import_run_issues i
         SET state = CASE WHEN i.state <> 'failed' THEN i.state
                          WHEN i.external_id IS NULL THEN 'listed' ELSE 'pending' END,
             reason = CASE WHEN i.state = 'failed' THEN NULL ELSE i.reason END,
             planned_number = CASE WHEN i.state = 'failed' THEN NULL ELSE i.planned_number END,
             requested_number = CASE WHEN i.state = 'failed' THEN NULL ELSE i.requested_number END,
             unknown_source = CASE WHEN i.state = 'failed' THEN false ELSE i.unknown_source END,
             comments_state = CASE WHEN i.state = 'failed' THEN i.comments_state ELSE 'pending' END,
             thread_phase = i.thread_phase OR i.state <> 'failed',
             comments_error = CASE WHEN i.state = 'failed' THEN i.comments_error ELSE NULL END,
             thread_for_files = i.state <> 'failed'
                                AND (i.comments_state = 'done' OR i.thread_for_files),
             attempts = 0, attempted_at = NULL, alone = false,
             claim = NULL, claimed_until = NULL
         FROM mine WHERE i.run_id = $1 AND i.seq = mine.seq",
    )
    .bind(run_id)
    .execute(&mut *tx)
    .await?;
    sqlx::query(
        "WITH mine AS (
             SELECT seq, source_file_id FROM import_run_files
             WHERE run_id = $1 AND state = 'failed'
             ORDER BY seq, source_file_id FOR UPDATE)
         UPDATE import_run_files f
         SET state = 'pending', reason = NULL, checked = false, attempts = 0, attempted_at = NULL,
             claim = NULL, claimed_until = NULL
         FROM mine
         WHERE f.run_id = $1 AND f.seq = mine.seq AND f.source_file_id = mine.source_file_id",
    )
    .bind(run_id)
    .execute(&mut *tx)
    .await?;

    // The sprints are decided again by the start, whatever they were; the count of failures of
    // the unit starts again.
    sqlx::query(
        "UPDATE import_runs
         SET status = CASE WHEN EXISTS (SELECT 1 FROM import_run_issues
                                        WHERE run_id = $1 AND state = 'listed'
                                          AND source_issue_id IS NOT NULL)
                           THEN 'scanning' ELSE 'ready' END,
             finished_at = NULL, sprints_attempts = 0, prepare_error = NULL
         WHERE id = $1",
    )
    .bind(run_id)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    store::run_by_id(pool, run_id).await
}
