//! The step's copy of long comment threads.
//!
//! A thread that did not come whole with its issue is read from Jira by a background job (see
//! `jobs.rs`) and written in one transaction: the writer deletes the copies of comments that are
//! not in what it is given, so a part of a thread must never reach it. The rows of such threads
//! have `comments_state = 'pending'`; the phase starts after the issues and the sprints, and the
//! thread of one row is read by one job. At most `StepLimits::jobs_per_run` jobs are in progress
//! for a run: a lane counts the live claims and takes a row under a lock that no other lane can
//! take at the same moment.
//!
//! The write takes its locks in the order of the issue phase and of the single comments request:
//! the run `FOR SHARE`, the row `FOR UPDATE`, the project `FOR SHARE`, the issue `FOR NO KEY
//! UPDATE`. The row is the job's own, so nobody else asks for it while it is held, except `cancel`,
//! which takes the run first.
//!
//! After the read and before the write the job asks Jira which project the issue is in: the issue
//! keeps its numeric id when it moves, and its comments then belong to the people of another
//! project. Elsewhere, or when Jira does not say where, nothing is written or deleted and the thread
//! is `failed` with the reason. When the question itself fails, the read has failed.
//!
//! Whatever a thread that was read whole shows to be restricted now is withdrawn in the write of
//! it: the copies of restricted comments and, with their objects after the commit, the copied files
//! that restricted comments may embed. Telling which files needs Jira's list of them: it is asked
//! for before the write, only when a restricted comment embeds a file and the issue has a copied
//! one, and a failure of that request is a failure to read the thread. A file is judged once, by
//! that list and the run's own taken together, and so are the files of the run that are not copied
//! yet. The names of that list are kept with what the comments say about files, for the file
//! phase. When a copy appeared only after the job looked, so that no list was
//! asked for, nothing is written and the thread is read again.
//!
//! What a failure means for a thread, and nothing of the thread changes in any of these cases:
//! - the issue was removed or archived in Kanbrix, Jira no longer has the issue, the thread is over
//!   a limit of the reader, or the database refuses a comment: the thread is `failed` at once, with
//!   a sentence for people and never database text;
//! - Jira refuses the login or rate limits for longer than a job waits: the claim is given back and
//!   nothing is charged;
//! - anything else of Jira: the rules of a row that is read alone, with the same probe, except
//!   that an attempt is always charged with the spacing, and a thread that was charged rests for
//!   the spacing: the claim leaves it alone, so the other threads go first and it comes back
//!   after the spacing (the third attempt fails it). When only resting threads are left the step
//!   answers `busy`. A step that settled a thread does not end with an error because the next
//!   three failed; one in which none worked and three failed in a row does, as an outage of the
//!   endpoint looks;
//! - the database: a deadlock, a lost connection or a timeout is tried again without a charge, and
//!   any other error is counted and fails the thread on the third time.
//!
//! A failed thread never changes the outcome of the issue and never keeps the run open. The files
//! of the issues follow when no thread is left (`files.rs`).
//!
//! A thread that a retry reads again only because a file of its issue failed (`thread_for_files`)
//! writes no comment: its comments were written by an earlier pass, and may carry working links
//! to files by now. It only withdraws what is restricted now, counts that, and derives afresh what
//! the file phase needs from the comments. A comment that Jira does not return stays.

use super::issues::{leave_out_restricted, record_removed_files, remove_restricted_files};
use super::jobs::{self, JobEnd, Waited};
use super::scan::{Step, StepLimits, Unit};
use super::sprints::{trouble_of, Trouble};
use super::store::{
    self, Charge, Phase, StepState, MOVED_SINCE, NO_LONGER_IN_JIRA, PROJECT_UNKNOWN,
};
use crate::common::error::AppError;
use crate::common::quiet;
use crate::domain::workspaces::import_people::{self, MemberIndex};
use crate::domain::workspaces::jira_attachments::{commit_and_delete_copies, SourceAttachment};
use crate::domain::workspaces::jira_content::{
    embeds_restricted_file, lock_active_issue, upsert_comments, withdraw_restricted_comments,
    JiraComment, JiraFetchError,
};
use crate::domain::workspaces::jira_source::JiraSource;
use sqlx::{PgPool, Postgres, Transaction};
use std::time::Duration;
use tokio::time::Instant;
use uuid::Uuid;

/// Why a thread is `failed` when its issue is gone from Kanbrix.
const ISSUE_REMOVED: &str = "The issue was removed or archived in Kanbrix after it was imported";
/// Why a thread is `failed` when the database refuses one of its comments.
const REFUSED: &str =
    "Kanbrix cannot store a comment of this issue, so none of its comments were copied";
/// Why a thread is `failed` when storing it failed in an unexpected way three times.
const GAVE_UP: &str =
    "Storing the comments of this issue failed three times, so none of them were copied";
/// A thread fails on this many unexpected failures of the database.
const MAX_ATTEMPTS: i16 = 3;

/// A thread a lane has claimed.
struct Thread {
    seq: i32,
    /// Jira's numeric id of the issue.
    source_id: String,
}

/// What a lane got when it asked for a thread.
enum Claimed {
    Row(Thread),
    /// The run has as many jobs as it may have.
    Full,
    /// No thread can be taken now (none is left, or other jobs hold them).
    Nothing,
    /// The run is not importing (any more).
    NotImporting,
}

/// Takes the next thread whose reading nobody holds, unless the run already has `jobs` jobs: the
/// live claims are counted and the row is taken under one lock per run, so that lanes that ask at
/// the same moment cannot start more jobs than that. The transaction first takes `FOR SHARE` on the
/// run and requires importing, like every claim; the rows are taken with `SKIP LOCKED`, so nothing
/// here waits for a row.
async fn claim_thread(
    pool: &PgPool,
    run_id: Uuid,
    claim: Uuid,
    ttl: Duration,
    jobs: u32,
    spacing: Duration,
) -> Result<Claimed, AppError> {
    let mut tx = pool.begin().await?;
    if !store::share_run(&mut tx, Phase::COMMENTS, run_id).await? {
        return Ok(Claimed::NotImporting);
    }
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1, 0))")
        .bind(format!("import-run-threads:{run_id}"))
        .execute(&mut *tx)
        .await?;
    let live: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM import_run_issues
         WHERE run_id = $1 AND claim IS NOT NULL AND claimed_until > now()
           AND comments_state = 'pending'",
    )
    .bind(run_id)
    .fetch_one(&mut *tx)
    .await?;
    if live >= i64::from(jobs) {
        return Ok(Claimed::Full);
    }
    // The row is chosen in a statement of its own that is run once (`MATERIALIZED`): in the form
    // `WHERE (..) IN (SELECT .. LIMIT n FOR UPDATE SKIP LOCKED)` the choice may be made again for
    // every row that the update looks at, and more rows than `n` are claimed.
    let taken: Option<(i32, String)> = sqlx::query_as(
        "WITH next AS MATERIALIZED (
             SELECT run_id, seq FROM import_run_issues
             WHERE run_id = $1 AND comments_state = 'pending' AND source_issue_id IS NOT NULL
               AND (claimed_until IS NULL OR claimed_until < now())
               AND (attempted_at IS NULL
                    OR attempted_at <= now() - make_interval(secs => $4::float8))
             ORDER BY seq LIMIT 1
             FOR UPDATE SKIP LOCKED)
         UPDATE import_run_issues i
         SET claim = $2, claimed_until = now() + make_interval(secs => $3::float8)
         FROM next
         WHERE i.run_id = next.run_id AND i.seq = next.seq
         RETURNING i.seq, i.source_issue_id",
    )
    .bind(run_id)
    .bind(claim)
    .bind(ttl.as_secs_f64())
    .bind(spacing.as_secs_f64())
    .fetch_optional(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(match taken {
        Some((seq, source_id)) => Claimed::Row(Thread { seq, source_id }),
        None => Claimed::Nothing,
    })
}

/// Everything a job owns. The login is in `jira`, in the memory of the task.
struct ThreadJob {
    pool: PgPool,
    run_id: Uuid,
    claim: Uuid,
    /// The user who asked for the step that started the job: the author of comments whose author
    /// has no account, when nobody started the run.
    caller: Uuid,
    thread: Thread,
    project_id: String,
    run: StepState,
    jira: JiraSource,
    limits: StepLimits,
}

/// What a job tells the step that waits for it.
struct ThreadEnd {
    unit: Result<Unit, AppError>,
    /// Only the project call showed that Jira is up.
    unproven: bool,
    /// The database could not write the thread, or the job ended abnormally.
    comments_failed: bool,
}

impl ThreadEnd {
    fn of(unit: Result<Unit, AppError>) -> Self {
        Self {
            unit,
            unproven: false,
            comments_failed: false,
        }
    }

    fn trouble() -> Self {
        Self {
            unit: Ok(Unit::Failed),
            unproven: false,
            comments_failed: true,
        }
    }
}

impl Step<'_> {
    /// One unit of the threads: claims the next one, reads and writes it in a job, and waits for
    /// it until the step's deadline. `None` when no thread is left.
    pub(super) async fn import_thread(
        &mut self,
        run: &StepState,
    ) -> Result<Option<Unit>, AppError> {
        let project_id = run
            .source_project_id
            .clone()
            .ok_or_else(|| AppError::BadRequest("This run has no Jira project".into()))?;
        let claim = Uuid::new_v4();
        let thread = match claim_thread(
            self.pool,
            self.run_id,
            claim,
            self.limits.claim,
            self.limits.jobs_per_run,
            self.limits.attempt_spacing,
        )
        .await?
        {
            Claimed::NotImporting => return Ok(None),
            Claimed::Full => return Ok(Some(Unit::Busy)),
            Claimed::Nothing => {
                // A thread that was charged an attempt rests for the spacing, and counts as held.
                let (waiting, held) = store::backlog(
                    self.pool,
                    Phase::COMMENTS,
                    self.run_id,
                    Some(self.limits.attempt_spacing),
                )
                .await?;
                if waiting == 0 {
                    store::finish_run(self.pool, self.run_id).await?;
                    // The files come after the threads.
                    return self.import_file(run).await;
                }
                return Ok(Some(if held > 0 { Unit::Busy } else { Unit::Again }));
            }
            Claimed::Row(thread) => thread,
        };
        self.phase = Some(Phase::COMMENTS.name);
        let job = ThreadJob {
            pool: self.pool.clone(),
            run_id: self.run_id,
            claim,
            caller: self.caller,
            thread,
            project_id,
            run: run.clone(),
            jira: self.jira.clone(),
            limits: self.limits.clone(),
        };
        let (pool, run_id, spacing) = (job.pool.clone(), job.run_id, job.limits.attempt_spacing);
        let mut job = jobs::start(
            self.pool.clone(),
            self.run_id,
            async move { read_and_write(&job).await },
            move || crashed(pool, run_id, claim, spacing),
        );
        match jobs::wait_for(&mut job, self.jira_deadline).await {
            Waited::Running => Ok(Some(Unit::Busy)),
            Waited::Crashed(why) => {
                tracing::error!("A comment job of run {} was lost: {why}", self.run_id);
                self.comments_failed = true;
                Ok(Some(Unit::Failed))
            }
            Waited::Ended(end) => {
                self.unproven |= end.unproven;
                self.comments_failed |= end.comments_failed;
                self.content_worked |= matches!(end.unit, Ok(Unit::Done));
                end.unit.map(Some)
            }
        }
    }
}

/// What becomes of a thread whose job ended abnormally: the attempt is charged, with the spacing.
async fn crashed(pool: PgPool, run_id: Uuid, claim: Uuid, spacing: Duration) -> ThreadEnd {
    let spaced = Charge::Spaced(spacing);
    if let Err(error) = store::release_claim(&pool, Phase::COMMENTS, run_id, claim, spaced).await {
        // The claim runs out by itself.
        tracing::error!("Charging a thread of run {run_id} failed: {error:?}");
    }
    ThreadEnd::trouble()
}

/// What a job read from Jira.
struct Read {
    comments: Vec<JiraComment>,
    project: Option<String>,
    /// Jira's list of the issue's files: `None` when it was not asked for, `Some(None)` when the
    /// answer held none.
    listed: Option<Option<Vec<SourceAttachment>>>,
}

/// Whether the job's issue has a copied file, which the write may have to remove.
async fn has_copies(job: &ThreadJob) -> Result<bool, AppError> {
    Ok(sqlx::query_scalar(
        "SELECT EXISTS (
             SELECT 1 FROM import_run_issues i
             JOIN attachments a ON a.issue_id = i.issue_id AND a.external_id IS NOT NULL
             WHERE i.run_id = $1 AND i.seq = $2)",
    )
    .bind(job.run_id)
    .bind(job.thread.seq)
    .fetch_one(&job.pool)
    .await?)
}

/// The job: reads the thread, then writes it or settles why it cannot be.
async fn read_and_write(job: &ThreadJob) -> ThreadEnd {
    let copied = match has_copies(job).await {
        Ok(copied) => copied,
        Err(error) => {
            tracing::error!("Reading a thread of run {} failed: {error:?}", job.run_id);
            give_back(job).await;
            return ThreadEnd::trouble();
        }
    };
    let read = jobs::supervise(
        job.limits.job_renewal,
        job.limits.job_total,
        || renew(&job.pool, job.run_id, job.claim, job.limits.claim),
        async {
            let id = &job.thread.source_id;
            let comments = job.jira.comments(id, &job.limits.thread_read).await?;
            // Asked after the read: an issue that had moved by then shows comments that people of
            // another project wrote for that project.
            let project = job.jira.project_of(id).await?;
            let needed = copied
                && not_in_project(project.as_deref(), &job.project_id).is_none()
                && embeds_restricted_file(&comments);
            let listed = if needed {
                Some(job.jira.attachments(id).await?)
            } else {
                None
            };
            Ok::<_, JiraFetchError>(Read {
                comments,
                project,
                listed,
            })
        },
    )
    .await;
    let result = match read {
        // Nothing is written, and the claim is not ours to give back.
        JobEnd::Lost => return ThreadEnd::of(Ok(Unit::Again)),
        JobEnd::TimedOut => Err(JiraFetchError::Timeout),
        JobEnd::Done(result) => result,
    };
    match result {
        Ok(read) => match not_in_project(read.project.as_deref(), &job.project_id) {
            Some(reason) => settle(job, reason).await,
            None => write(job, &read).await,
        },
        Err(error) => read_failed(job, error).await,
    }
}

/// Why nothing more of an issue may be copied, from the project Jira says it is in now: it must be
/// the one of the run.
pub(super) fn not_in_project(now: Option<&str>, of_the_run: &str) -> Option<&'static str> {
    match now {
        None => Some(PROJECT_UNKNOWN),
        Some(project) if project != of_the_run => Some(MOVED_SINCE),
        Some(_) => None,
    }
}

/// Renews the claim of the job's row for `ttl`. `false`: the row is not the job's own any more, or
/// the run is not importing.
async fn renew(pool: &PgPool, run_id: Uuid, claim: Uuid, ttl: Duration) -> Result<bool, AppError> {
    let renewed = sqlx::query(
        "UPDATE import_run_issues
         SET claimed_until = now() + make_interval(secs => $3::float8)
         WHERE run_id = $1 AND claim = $2 AND comments_state = 'pending'
           AND EXISTS (SELECT 1 FROM import_runs WHERE id = $1 AND status = 'importing')",
    )
    .bind(run_id)
    .bind(claim)
    .bind(ttl.as_secs_f64())
    .execute(pool)
    .await?;
    Ok(renewed.rows_affected() > 0)
}

/// What a failed read means. A thread that cannot be read as it is fails at once; anything else
/// of Jira follows the rules of a row that is read alone, with the same probe.
async fn read_failed(job: &ThreadJob, error: JiraFetchError) -> ThreadEnd {
    if matches!(
        error,
        JiraFetchError::Http(404, _)
            | JiraFetchError::TooManyComments(_)
            | JiraFetchError::CommentTooLarge
            | JiraFetchError::TextTooLarge
    ) {
        let reason = match error {
            JiraFetchError::Http(..) => NO_LONGER_IN_JIRA.to_string(),
            limit => match AppError::from(limit) {
                AppError::BadRequest(message) => message,
                // Unreachable: the limits of the reader always become a message.
                _ => REFUSED.to_string(),
            },
        };
        return settle(job, &reason).await;
    }
    let started = Instant::now();
    let mut step = Step::new(
        &job.pool,
        job.run_id,
        job.caller,
        &job.jira,
        &job.limits,
        started,
    );
    // The probe asks Jira for at most two requests.
    step.jira_deadline = started + job.jira.request_limit * 2 + Duration::from_secs(1);
    let unit = step
        .fetch_failed(
            Phase::COMMENTS,
            &job.run,
            &job.project_id,
            1,
            job.claim,
            error,
        )
        .await;
    ThreadEnd {
        unit,
        unproven: step.unproven,
        comments_failed: false,
    }
}

/// Records why a thread failed, if the row is still the job's own.
async fn settle(job: &ThreadJob, reason: &str) -> ThreadEnd {
    match fail_thread(&job.pool, job.run_id, job.claim, reason).await {
        Ok(true) => ThreadEnd::of(Ok(Unit::Done)),
        Ok(false) => ThreadEnd::of(Ok(Unit::Again)),
        Err(error) => {
            tracing::error!(
                "Recording the failed thread of run {} failed: {error:?}",
                job.run_id
            );
            ThreadEnd::trouble()
        }
    }
}

/// Marks the thread `failed` with a reason, if the run is importing and the row still carries
/// the claim. The run is locked `FOR SHARE` first, like every write of a lane.
async fn fail_thread(
    pool: &PgPool,
    run_id: Uuid,
    claim: Uuid,
    reason: &str,
) -> Result<bool, AppError> {
    let mut tx = pool.begin().await?;
    if !store::share_run(&mut tx, Phase::COMMENTS, run_id).await? {
        return Ok(false);
    }
    let failed = sqlx::query(
        "UPDATE import_run_issues
         SET comments_state = 'failed', comments_error = $3, claim = NULL, claimed_until = NULL
         WHERE run_id = $1 AND claim = $2 AND comments_state = 'pending'",
    )
    .bind(run_id)
    .bind(claim)
    .bind(reason)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(failed.rows_affected() > 0)
}

/// What became of the write of a thread.
enum Wrote {
    Saved,
    /// The issue is gone from Kanbrix: the thread is `failed`, in the same transaction.
    Removed,
    /// The run is no longer importing, or the row is no longer this job's: nothing was written.
    Discarded,
    /// The issue got a copied file after the job looked for one: nothing was written, and the
    /// thread is read again.
    Again,
}

/// Why the write did not commit.
enum WriteError {
    /// The destination cannot take the comments: the step ends with this answer, after the claim
    /// was given back without a charge.
    Archived(AppError),
    Database(AppError),
}

impl<E: Into<AppError>> From<E> for WriteError {
    fn from(error: E) -> Self {
        WriteError::Database(error.into())
    }
}

/// Writes the thread and settles the row.
async fn write(job: &ThreadJob, read: &Read) -> ThreadEnd {
    match try_write(job, read).await {
        Ok(Wrote::Saved | Wrote::Removed) => ThreadEnd::of(Ok(Unit::Done)),
        Ok(Wrote::Discarded) => ThreadEnd::of(Ok(Unit::Again)),
        Ok(Wrote::Again) => {
            give_back(job).await;
            ThreadEnd::of(Ok(Unit::Again))
        }
        Err(WriteError::Archived(error)) => {
            give_back(job).await;
            ThreadEnd::of(Err(error))
        }
        Err(WriteError::Database(error)) => match trouble_of(&error) {
            Trouble::Refused => {
                tracing::warn!(
                    "The database refused the thread of run {}: {error:?}",
                    job.run_id
                );
                settle(job, REFUSED).await
            }
            Trouble::Passing => {
                tracing::warn!(
                    "The thread of run {} will be tried again: {error:?}",
                    job.run_id
                );
                give_back(job).await;
                ThreadEnd::trouble()
            }
            Trouble::Unexpected => {
                tracing::error!("Writing a thread of run {} failed: {error:?}", job.run_id);
                count_attempt(job).await
            }
        },
    }
}

/// Gives the claim back, charging nothing.
async fn give_back(job: &ThreadJob) {
    if let Err(error) = store::release_claim(
        &job.pool,
        Phase::COMMENTS,
        job.run_id,
        job.claim,
        Charge::No,
    )
    .await
    {
        // The claim runs out by itself.
        tracing::error!(
            "Giving back the claim of run {} failed: {error:?}",
            job.run_id
        );
    }
}

/// Counts an unexpected failure of the database; the third one fails the thread. The claim is
/// given back in the same statement.
async fn count_attempt(job: &ThreadJob) -> ThreadEnd {
    let counted: Result<Option<String>, AppError> = async {
        let mut tx = job.pool.begin().await?;
        if !store::share_run(&mut tx, Phase::COMMENTS, job.run_id).await? {
            return Ok(None);
        }
        let state = sqlx::query_scalar(
            "UPDATE import_run_issues
             SET attempts = attempts + 1, claim = NULL, claimed_until = NULL,
                 comments_state = CASE WHEN attempts + 1 >= $3 THEN 'failed' ELSE comments_state END,
                 comments_error = CASE WHEN attempts + 1 >= $3 THEN $4 ELSE comments_error END
             WHERE run_id = $1 AND claim = $2 AND comments_state = 'pending'
             RETURNING comments_state",
        )
        .bind(job.run_id)
        .bind(job.claim)
        .bind(MAX_ATTEMPTS)
        .bind(GAVE_UP)
        .fetch_optional(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(state)
    }
    .await;
    match counted {
        Ok(Some(state)) if state == "failed" => ThreadEnd::of(Ok(Unit::Done)),
        Ok(Some(_)) => ThreadEnd::trouble(),
        Ok(None) => ThreadEnd::of(Ok(Unit::Again)),
        Err(error) => {
            tracing::error!(
                "Counting the failed thread of run {} failed: {error:?}",
                job.run_id
            );
            ThreadEnd::trouble()
        }
    }
}

/// The files of the issue as the run listed them with it; none when the run imports no files.
async fn run_list(
    tx: &mut Transaction<'_, Postgres>,
    run_id: Uuid,
    seq: i32,
) -> Result<Vec<SourceAttachment>, AppError> {
    let rows: Vec<(String, String, i64, Option<String>)> = sqlx::query_as(
        "SELECT source_file_id, filename, size, mime_type FROM import_run_files
         WHERE run_id = $1 AND seq = $2 ORDER BY position",
    )
    .bind(run_id)
    .bind(seq)
    .fetch_all(&mut **tx)
    .await?;
    Ok(rows
        .into_iter()
        .map(|(id, filename, size, mime_type)| SourceAttachment {
            id,
            filename,
            size,
            mime_type,
        })
        .collect())
}

/// The transaction: run `FOR SHARE` (importing), the row `FOR UPDATE` with the job's claim, the
/// project and the issue as `lock_active_issue` takes them, the comments, and the state of the
/// row.
async fn try_write(job: &ThreadJob, read: &Read) -> Result<Wrote, WriteError> {
    let comments = &read.comments;
    let members = import_people::workspace_members(&job.pool, job.run.workspace_id).await?;
    let index = MemberIndex::new(&members);
    let mut tx = quiet::begin(&job.pool).await?;
    if !store::share_run(&mut tx, Phase::COMMENTS, job.run_id).await? {
        return Ok(Wrote::Discarded);
    }
    let row: Option<(Option<Uuid>, bool)> = sqlx::query_as(
        "SELECT issue_id, thread_for_files FROM import_run_issues
         WHERE run_id = $1 AND seq = $2 AND claim = $3 AND comments_state = 'pending'
         FOR UPDATE",
    )
    .bind(job.run_id)
    .bind(job.thread.seq)
    .bind(job.claim)
    .fetch_optional(&mut *tx)
    .await?;
    let Some((issue_id, only_for_files)) = row else {
        return Ok(Wrote::Discarded);
    };
    let (project, started_by): (Option<Uuid>, Option<Uuid>) =
        sqlx::query_as("SELECT project_id, started_by FROM import_runs WHERE id = $1")
            .bind(job.run_id)
            .fetch_one(&mut *tx)
            .await?;
    // A destination that was archived stops the import and fails no thread: it can be restored.
    if let Some(project) = project {
        let archived: Option<bool> = sqlx::query_scalar(
            "SELECT archived_at IS NOT NULL FROM projects WHERE id = $1 FOR SHARE",
        )
        .bind(project)
        .fetch_optional(&mut *tx)
        .await?;
        match archived {
            None => return Ok(Wrote::Discarded),
            Some(true) => return Err(WriteError::Archived(store::archived_destination())),
            Some(false) => {}
        }
    }
    let locked = match issue_id {
        Some(issue) => lock_active_issue(&mut tx, job.run.workspace_id, issue)
            .await
            .map(|()| issue),
        None => Err(AppError::NotFound("Issue not found".into())),
    };
    let issue_id = match locked {
        Ok(issue) => issue,
        Err(AppError::NotFound(_)) => {
            sqlx::query(
                "UPDATE import_run_issues
                 SET comments_state = 'failed', comments_error = $3,
                     claim = NULL, claimed_until = NULL
                 WHERE run_id = $1 AND seq = $2 AND claim = $4",
            )
            .bind(job.run_id)
            .bind(job.thread.seq)
            .bind(ISSUE_REMOVED)
            .bind(job.claim)
            .execute(&mut *tx)
            .await?;
            tx.commit().await?;
            return Ok(Wrote::Removed);
        }
        Err(error) => return Err(error.into()),
    };
    // Judged as they are now, under the lock of the issue.
    let copies = super::issues::copies_of(&mut tx, issue_id).await?;
    if read.listed.is_none() && !copies.is_empty() && embeds_restricted_file(comments) {
        return Ok(Wrote::Again);
    }
    let mut counts = if only_for_files {
        // The thread is read again only because a file of the issue failed. Its comments were
        // written by an earlier pass and may carry working links to files by now: none is
        // written, and only what is restricted now is withdrawn.
        withdraw_restricted_comments(&mut tx, issue_id, comments).await?
    } else {
        upsert_comments(
            &mut tx,
            issue_id,
            started_by.unwrap_or(job.caller),
            &index,
            comments,
        )
        .await?
    };
    // The list the job read, and with it the run's own, when the run has one.
    let fresh = read.listed.as_ref().and_then(Option::as_deref);
    let own = run_list(&mut tx, job.run_id, job.thread.seq).await?;
    // Without either there is no list, and the strict fallback applies.
    let lists: Vec<&[SourceAttachment]> = fresh
        .into_iter()
        .chain((!own.is_empty()).then_some(own.as_slice()))
        .collect();
    let removed = remove_restricted_files(&mut tx, issue_id, &lists, &mut counts).await?;
    record_removed_files(&mut tx, job.run_id, job.thread.seq, &removed).await?;
    let mut facts = super::issues::comment_files(&counts);
    if let Some(fresh) = fresh {
        super::files::keep_fresh_list(&mut facts, fresh);
    }
    if !lists.is_empty() {
        let comment_files = super::files::comment_files_from(Some(&facts));
        leave_out_restricted(
            &mut tx,
            job.run_id,
            job.thread.seq,
            &lists,
            &copies,
            &comment_files,
        )
        .await?;
    }
    let restricted = i32::try_from(counts.restricted).unwrap_or(i32::MAX);
    if only_for_files {
        // The count of the earlier pass stands where this account sees fewer.
        sqlx::query(
            "UPDATE import_run_issues
             SET comments_state = 'done', comments_error = NULL, thread_for_files = false,
                 restricted_comments = GREATEST(restricted_comments, $6),
                 comment_files = $4::jsonb, comments_reader = $5,
                 attempts = 0, attempted_at = NULL, alone = false,
                 claim = NULL, claimed_until = NULL
             WHERE run_id = $1 AND seq = $2 AND claim = $3",
        )
        .bind(job.run_id)
        .bind(job.thread.seq)
        .bind(job.claim)
        .bind(facts.to_string())
        .bind(job.jira.reader(job.run_id))
        .bind(restricted)
        .execute(&mut *tx)
        .await?;
    } else {
        sqlx::query(
            "UPDATE import_run_issues
             SET comments_state = 'done', comments_error = NULL, restricted_comments = $4,
                 comment_files = $5::jsonb, removed_comments = $6, empty_comments = $7,
                 comments_reader = $8,
                 thread_for_files = false, attempts = 0, attempted_at = NULL, alone = false,
                 claim = NULL, claimed_until = NULL
             WHERE run_id = $1 AND seq = $2 AND claim = $3",
        )
        .bind(job.run_id)
        .bind(job.thread.seq)
        .bind(job.claim)
        .bind(restricted)
        .bind(facts.to_string())
        .bind(i32::try_from(counts.removed).unwrap_or(i32::MAX))
        .bind(i32::try_from(counts.empty).unwrap_or(i32::MAX))
        .bind(job.jira.reader(job.run_id))
        .execute(&mut *tx)
        .await?;
    }
    commit_and_delete_copies(tx, removed.into_keys()).await?;
    Ok(Wrote::Saved)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_sentences_of_a_failed_thread_say_what_happened_and_hold_no_database_text() {
        for text in [ISSUE_REMOVED, REFUSED, GAVE_UP] {
            assert!(!text.is_empty());
            assert!(!text.contains("violates") && !text.contains("SQL") && !text.contains("0x"));
        }
        assert!(REFUSED.contains("cannot store"));
        assert!(GAVE_UP.contains("three times"));
    }

    #[test]
    fn a_thread_read_gives_each_request_thirty_seconds_and_waits_five_minutes_in_all() {
        let read = StepLimits::default().thread_read;
        assert_eq!(read.request_timeout, Some(Duration::from_secs(30)));
        assert_eq!(read.max_waits, 10);
        assert_eq!(read.max_wait_secs, 60);
        assert_eq!(read.total_wait_secs, 300);
    }

    #[test]
    fn a_thread_the_reader_refuses_fails_with_the_message_of_the_reader() {
        for error in [
            JiraFetchError::TooManyComments(10_000),
            JiraFetchError::CommentTooLarge,
            JiraFetchError::TextTooLarge,
        ] {
            let message = match AppError::from(error) {
                AppError::BadRequest(message) => message,
                other => panic!("{other:?}"),
            };
            assert!(
                message.contains("none of its comments were copied"),
                "{message}"
            );
        }
    }
}
