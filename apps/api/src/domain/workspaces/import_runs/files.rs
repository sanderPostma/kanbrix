//! The step's copy of files.
//!
//! The files of an issue are rows of `import_run_files`, written with the issue. The phase starts
//! when no issue, sprint or thread is open: the comments of an issue decide which of its files may
//! be copied (`comment_files`), and a file that restricted comments embed must not be.
//!
//! **Without a download.** A first look at every file settles what needs no request to Jira, a
//! batch of rows at a time and without a job: the issue is gone from Kanbrix (`failed`), the issue
//! has the file already (`done`, and the issue is linked again), its comments could not be read
//! (`failed`), restricted comments embed it (`left_out`), its id is invalid or it is too large
//! (`failed`). What is left is marked `checked` and waits for a download. A re-import of a project
//! whose files are all there so needs no download and no job.
//!
//! **Download.** One file is one background job (`jobs.rs`), at most `StepLimits::file_jobs_per_run`
//! for a run, counted under a lock of their own. The job downloads with the client that the route
//! made for the step, then checks that its claim is still its own and the run still importing,
//! stores the file with the code of the request that copies the files of one issue, links the
//! placeholders of the issue and only then marks the row `done`. After a crash the claim runs out
//! and the file is tried again: when its copy was committed the next try finds it on the issue, so
//! it is linked and done, and otherwise it is downloaded again. The unique key of the copies of a
//! file on an issue stops a second copy for good. What no later try repairs is storage: bytes that
//! were written before the crash, or whose commit nobody could confirm, stay there without a row.
//! A job that panics is charged an attempt (see `jobs::start`).
//!
//! **What is asked of Jira before a download.** The comments that decide about a file may have been
//! read by another Jira account (`comments_reader`), which sees other restricted comments. The job
//! then reads them with its own login as well, and copies the file only if what either account saw
//! allows it: each decision leaves out what it knows to be restricted or cannot tell apart.
//! What that account's read says about files is not stored, so two accounts that work at the same
//! time do not change what the other decides by. The first look needs none of this: it leaves files out, and never lets one through
//! without a job. Last, the job asks which project the issue is in now, as the threads do: a file
//! of an issue that moved is not copied. No other request tells it: the one for the content names
//! no issue.
//!
//! What that read shows to be restricted is withdrawn at once, as far as it is known: the copies
//! of restricted comments, the copied files that they may embed and the files of the issue that
//! still wait, with the counts of the run. A file is judged once, by the run's list of the issue's
//! files and the one Jira gives now taken together; the copies are judged as they
//! are when the issue is locked. An account that sees no restricted comment withdraws nothing.
//!
//! **Linking.** Placeholders are linked with the full list of the files of the issue, in Jira's
//! order, whatever became of each file, and the files that are stored are read after the issue is
//! locked: whatever the order in which the files arrive, the last one to be linked sees them all.
//! A file that is counted as copied because the issue had it already says so: `done` means "it is
//! on the issue".
//!
//! **Failures.** Nothing of Jira's text is kept. 404 and other refusals of one file fail it at
//! once; 401 and 403 are told apart by the probe of the scan (if the login still works it is this
//! file, else nothing is charged and the step answers that the login is refused); 429 gives the
//! file back and the step says how long to wait; a timeout, a 5xx and a network failure are
//! charged to the file with the spacing, whatever the probe shows (reading an issue says nothing
//! of a download), and the third one fails it with the words of that error. A storage failure
//! counts the same way and ends as "Could not store the file". The database follows the classes
//! of the threads.
//!
//! **Resting.** A file that was charged rests for the spacing: the claim leaves it alone, so the
//! other files go first and it comes back after the spacing. When only resting files are left the
//! step answers `busy` and asks Jira nothing. A step that settled a file does not end with an
//! error because the next three failed; one in which none worked and three failed in a row does,
//! as an outage of the downloads looks.

use super::comments::not_in_project;
use super::issues::{
    copies_of, leave_out_restricted, record_removed_files, remove_restricted_files,
};
use super::jobs::{self, JobEnd, Waited};
use super::scan::{classify, clean, Fault, Held, Proof, Step, StepLimits, Unit};
use super::sprints::{trouble_of, Trouble};
use super::store::{
    self, FileGuard, Phase, StepState, MOVED_SINCE, NO_LONGER_IN_JIRA, PROJECT_UNKNOWN,
};
use crate::common::error::AppError;
use crate::common::quiet::Writes;
use crate::domain::issues::attachments::MAX_BYTES;
use crate::domain::workspaces::jira_attachments::{
    before_download, commit_and_delete_copies, download_failure, is_partial, listing_problem,
    relink_placeholders, store_downloaded, Before, CommentFiles, Restriction, SourceAttachment,
    PARTIAL_TEXT, STORE_FAILED,
};
use crate::domain::workspaces::jira_content::{
    embeds_restricted_file, lock_active_issue, withdraw_restricted_comments, JiraComment,
    JiraFetchError,
};
use crate::domain::workspaces::jira_source::JiraSource;
use serde_json::Value;
use sqlx::PgPool;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::time::Duration;
use tokio::time::Instant;
use uuid::Uuid;

/// Why a file is `failed` when its issue is gone from Kanbrix.
pub(super) const ISSUE_REMOVED: &str =
    "The issue was removed or archived in Kanbrix after it was imported";
/// Why a file is `failed` when the comments of its issue could not be read.
pub(super) const THREAD_UNREAD: &str =
    "The comments of this issue could not be read, so its files were not copied";
/// Why a file is `left_out`.
pub(super) const LEFT_OUT: &str = "Embedded in a restricted comment, so it was not copied";
/// Why a file is `failed` when the database could not link it three times.
const LINK_FAILED: &str =
    "The file was copied, but its place in the text of the issue could not be linked";
/// Why a file is `failed` when the task that copied it ended abnormally three times.
const JOB_STOPPED: &str = "Copying the file stopped unexpectedly";
/// A file fails on this many charged attempts.
const MAX_ATTEMPTS: i16 = 3;

/// What an issue says about each of its files.
pub(super) struct IssueFacts {
    /// The issue in Kanbrix, when there is one.
    pub issue_id: Option<Uuid>,
    /// The issue is in Kanbrix, in an active project of the workspace, and not archived.
    pub active: bool,
    /// Why the comments were not read, so that nobody knows which files restricted comments embed.
    pub thread_unread: Option<String>,
    /// Jira's numeric id of the issue.
    pub source_id: String,
    /// The account `comment_files` comes from (see `JiraSource::reader`).
    pub reader: Option<String>,
    /// The files the issue has from Jira already, as (Jira id, stored name).
    pub copies: Vec<(String, String)>,
    /// Every file of the issue in Jira's order, whatever became of it.
    pub listed: Vec<SourceAttachment>,
    /// The names in the list the thread job read later, when it read one: it may hold files and
    /// names that `listed` does not.
    pub fresh: Vec<SourceAttachment>,
    pub comment_files: CommentFiles,
}

impl IssueFacts {
    /// Which of the issue's files restricted comments leave out: built once for all of them.
    pub(super) fn restriction(&self) -> Restriction<'_> {
        Restriction::of_lists(
            &[&self.listed, &self.fresh],
            &self.copies,
            &self.comment_files,
        )
    }
}

/// What is decided about a file before anything is downloaded.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Fate {
    /// The issue has the file: it is linked again and done.
    Found,
    LeftOut,
    Refused(String),
    Download,
}

/// The decision, in this order: the issue is gone, Jira's list gave the file no usable id, the issue
/// has the file, the comments were not read, and then the checks of the request that copies the
/// files of one issue.
pub(super) fn decide(
    file: &SourceAttachment,
    issue: &IssueFacts,
    restriction: &Restriction<'_>,
    max_bytes: usize,
) -> Fate {
    if !issue.active {
        return Fate::Refused(ISSUE_REMOVED.into());
    }
    // A fact about the entry in Jira's list, whatever the comments say.
    if let Some(problem) = listing_problem(&file.id) {
        return Fate::Refused(problem.into());
    }
    if issue.copies.iter().any(|(id, _)| *id == file.id) {
        return Fate::Found;
    }
    if let Some(reason) = &issue.thread_unread {
        return Fate::Refused(reason.clone());
    }
    match before_download(file, restriction, false, max_bytes) {
        Before::Known => Fate::Found,
        Before::LeftOut => Fate::LeftOut,
        Before::Refused(reason) => Fate::Refused(reason),
        Before::Download => Fate::Download,
    }
}

/// What the file phase needs from the comments of an issue, as the issue phase stored it.
pub(super) fn comment_files_from(stored: Option<&Value>) -> CommentFiles {
    let names = |key: &str| -> Vec<String> {
        stored
            .and_then(|value| value.get(key))
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|name| name.as_str().map(str::to_owned))
            .collect()
    };
    CommentFiles {
        restricted: names("restricted_files"),
        also_public: names("restricted_files_also_public"),
        restricted_unnamed: stored
            .and_then(|value| value.get("restricted_unnamed"))
            .and_then(Value::as_bool)
            .unwrap_or(false),
        public: names("public_files"),
    }
}

/// Keeps the ids and names of the list a thread job read with what its comments say about files.
pub(super) fn keep_fresh_list(facts: &mut Value, fresh: &[SourceAttachment]) {
    facts["listed"] = fresh
        .iter()
        .map(|file| serde_json::json!([file.id, clean(&file.filename)]))
        .collect();
}

/// The list kept by `keep_fresh_list`, as far as a name is judged by it.
fn fresh_list_from(stored: Option<&Value>) -> Vec<SourceAttachment> {
    stored
        .and_then(|value| value.get("listed"))
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|file| {
            Some(SourceAttachment {
                id: file.get(0)?.as_str()?.to_owned(),
                filename: file.get(1)?.as_str()?.to_owned(),
                size: 0,
                mime_type: None,
            })
        })
        .collect()
}

/// What a failed store means for the file.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum StoreFate {
    /// The issue is gone from Kanbrix.
    Removed,
    /// The run was stopped, or the file is not the writer's any more: nothing was stored.
    Stopped,
    /// The issue has the file already (a copy of it was stored by another try).
    AlreadyThere,
    /// The database refuses the file: it fails at once.
    Refused,
    /// A deadlock, a lost connection, a timeout: not the file's fault, tried again.
    Passing,
    /// Anything else, storage included: counted, the third one fails the file.
    Unexpected,
}

pub(super) fn store_fate(error: &AppError) -> StoreFate {
    match error {
        AppError::NotFound(_) => StoreFate::Removed,
        AppError::ImportStopped => StoreFate::Stopped,
        AppError::DatabaseError(sqlx::Error::Database(db))
            if db.code().as_deref() == Some("23505") =>
        {
            StoreFate::AlreadyThere
        }
        other => match trouble_of(other) {
            Trouble::Refused => StoreFate::Refused,
            Trouble::Passing => StoreFate::Passing,
            Trouble::Unexpected => StoreFate::Unexpected,
        },
    }
}

// ---- the database --------------------------------------------------------------------------------

/// A file row, by the issue it belongs to and Jira's id.
type Key = (i32, String);

/// Whether the file with this claim is still open and its run still importing: a probe that is not
/// told so has been cancelled or taken over, and must not call Jira.
pub(super) async fn claim_is_ours(
    pool: &PgPool,
    run_id: Uuid,
    claim: Uuid,
) -> Result<bool, AppError> {
    Ok(sqlx::query_scalar(
        "SELECT EXISTS (
             SELECT 1 FROM import_run_files f JOIN import_runs r ON r.id = f.run_id
             WHERE f.run_id = $1 AND f.claim = $2 AND f.state = 'pending' AND r.status = 'importing')",
    )
    .bind(run_id)
    .bind(claim)
    .fetch_one(pool)
    .await?)
}

/// Takes up to `limit` files that nobody has looked at, in order, for the first look. The
/// transaction first takes `FOR SHARE` on the run and requires importing; rows are taken with
/// `SKIP LOCKED`, so nothing here waits for a row.
async fn claim_unchecked(
    pool: &PgPool,
    run_id: Uuid,
    claim: Uuid,
    ttl: Duration,
    limit: usize,
) -> Result<Vec<Key>, AppError> {
    let mut tx = pool.begin().await?;
    if !store::share_run(&mut tx, Phase::ISSUES, run_id).await? {
        return Ok(Vec::new());
    }
    // The rows are chosen in a statement of their own that is run once (`MATERIALIZED`): in the
    // form `WHERE (..) IN (SELECT .. LIMIT n FOR UPDATE SKIP LOCKED)` the choice may be made again
    // for every row that the update looks at, and more rows than `n` are claimed.
    let rows: Vec<Key> = sqlx::query_as(
        "WITH next AS MATERIALIZED (
             SELECT run_id, seq, source_file_id FROM import_run_files
             WHERE run_id = $1 AND state = 'pending' AND NOT checked
               AND (claimed_until IS NULL OR claimed_until < now())
             ORDER BY seq, position LIMIT $4
             FOR UPDATE SKIP LOCKED)
         UPDATE import_run_files f
         SET claim = $2, claimed_until = now() + make_interval(secs => $3::float8)
         FROM next
         WHERE f.run_id = next.run_id AND f.seq = next.seq
           AND f.source_file_id = next.source_file_id
         RETURNING f.seq, f.source_file_id",
    )
    .bind(run_id)
    .bind(claim)
    .bind(ttl.as_secs_f64())
    .bind(i64::try_from(limit.max(1)).unwrap_or(i64::MAX))
    .fetch_all(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(rows)
}

/// What a lane got when it asked for a file to download.
enum Claimed {
    Row(Key),
    /// The run has as many downloads as it may have.
    Full,
    /// No file can be taken now (none is left, or other jobs hold them).
    Nothing,
    /// The run is not importing (any more).
    NotImporting,
}

/// Takes the next file that was looked at and that nobody holds, unless the run already has
/// `jobs` downloads: the live claims are counted and the row taken under one lock per run, so that
/// lanes that ask at the same moment cannot start more than that.
async fn claim_file(
    pool: &PgPool,
    run_id: Uuid,
    claim: Uuid,
    ttl: Duration,
    jobs: u32,
    spacing: Duration,
) -> Result<Claimed, AppError> {
    let mut tx = pool.begin().await?;
    if !store::share_run(&mut tx, Phase::ISSUES, run_id).await? {
        return Ok(Claimed::NotImporting);
    }
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1, 0))")
        .bind(format!("import-run-files:{run_id}"))
        .execute(&mut *tx)
        .await?;
    let live: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM import_run_files
         WHERE run_id = $1 AND state = 'pending' AND checked
           AND claim IS NOT NULL AND claimed_until > now()",
    )
    .bind(run_id)
    .fetch_one(&mut *tx)
    .await?;
    if live >= i64::from(jobs) {
        return Ok(Claimed::Full);
    }
    let taken: Option<Key> = sqlx::query_as(
        "WITH next AS MATERIALIZED (
             SELECT run_id, seq, source_file_id FROM import_run_files
             WHERE run_id = $1 AND state = 'pending' AND checked
               AND (claimed_until IS NULL OR claimed_until < now())
               AND (attempted_at IS NULL
                    OR attempted_at <= now() - make_interval(secs => $4::float8))
             ORDER BY seq, position LIMIT 1
             FOR UPDATE SKIP LOCKED)
         UPDATE import_run_files f
         SET claim = $2, claimed_until = now() + make_interval(secs => $3::float8)
         FROM next
         WHERE f.run_id = next.run_id AND f.seq = next.seq
           AND f.source_file_id = next.source_file_id
         RETURNING f.seq, f.source_file_id",
    )
    .bind(run_id)
    .bind(claim)
    .bind(ttl.as_secs_f64())
    .bind(spacing.as_secs_f64())
    .fetch_optional(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(match taken {
        Some(key) => Claimed::Row(key),
        None => Claimed::Nothing,
    })
}

/// How many files still wait, and how many of them another lane holds or was charged an attempt
/// less than `spacing` ago, so that it rests and cannot be claimed yet. Nothing waits in a run
/// that is not importing (cancelled meanwhile).
async fn backlog(pool: &PgPool, run_id: Uuid, spacing: Duration) -> Result<(i64, i64), AppError> {
    Ok(sqlx::query_as(
        "SELECT count(*),
                count(*) FILTER (WHERE claimed_until >= now()
                                 OR attempted_at > now() - make_interval(secs => $2::float8))
         FROM import_run_files
         WHERE run_id = $1 AND state = 'pending'
           AND EXISTS (SELECT 1 FROM import_runs WHERE id = $1 AND status = 'importing')",
    )
    .bind(run_id)
    .bind(spacing.as_secs_f64())
    .fetch_one(pool)
    .await?)
}

/// Extends the claim of a file for `ttl`. `false`: the row is not this claim's any more, or the run
/// is not importing.
async fn renew(pool: &PgPool, run_id: Uuid, claim: Uuid, ttl: Duration) -> Result<bool, AppError> {
    let renewed = sqlx::query(
        "UPDATE import_run_files
         SET claimed_until = now() + make_interval(secs => $3::float8)
         WHERE run_id = $1 AND claim = $2 AND state = 'pending'
           AND EXISTS (SELECT 1 FROM import_runs WHERE id = $1 AND status = 'importing')",
    )
    .bind(run_id)
    .bind(claim)
    .bind(ttl.as_secs_f64())
    .execute(pool)
    .await?;
    Ok(renewed.rows_affected() > 0)
}

/// What an attempt costs a file that is given back.
#[derive(Clone, Copy)]
enum Charged<'a> {
    No,
    /// An attempt at once; the third fails the file with this reason.
    Now(&'a str),
    /// An attempt, unless one was charged less than this long ago.
    Spaced(Duration, &'a str),
}

/// Gives back the files that carry this claim, and charges an attempt as `charge` says. True when
/// one of them failed on its third. Nothing happens unless the run is importing (`cancel` has
/// cleared the claims otherwise); the transaction takes `FOR SHARE` on the run first.
async fn release(
    pool: &PgPool,
    run_id: Uuid,
    claim: Uuid,
    keys: &[Key],
    charge: Charged<'_>,
) -> Result<bool, AppError> {
    if keys.is_empty() {
        return Ok(false);
    }
    let mut tx = pool.begin().await?;
    if !store::share_run(&mut tx, Phase::ISSUES, run_id).await? {
        return Ok(false);
    }
    let (charged, spacing, reason) = match charge {
        Charged::No => (false, None, ""),
        Charged::Now(reason) => (true, None, reason),
        Charged::Spaced(spacing, reason) => (true, Some(spacing.as_secs_f64()), reason),
    };
    let seqs: Vec<i32> = keys.iter().map(|key| key.0).collect();
    let ids: Vec<&str> = keys.iter().map(|key| key.1.as_str()).collect();
    let failed: Vec<String> = sqlx::query_scalar(
        "WITH mine AS (
             SELECT f.seq, f.source_file_id,
                    ($4 AND ($5::float8 IS NULL OR f.attempted_at IS NULL
                             OR f.attempted_at <= now() - make_interval(secs => $5::float8)))::int AS n
             FROM import_run_files f
             WHERE f.run_id = $1 AND f.claim = $2 AND f.state = 'pending'
               AND (f.seq, f.source_file_id) IN (SELECT * FROM unnest($6::int[], $7::text[]))
             ORDER BY f.seq, f.source_file_id FOR UPDATE)
         UPDATE import_run_files f
         SET claim = NULL, claimed_until = NULL,
             attempts = f.attempts + mine.n,
             attempted_at = CASE WHEN mine.n > 0 THEN now() ELSE f.attempted_at END,
             state = CASE WHEN f.attempts + mine.n >= $8 THEN 'failed' ELSE f.state END,
             reason = CASE WHEN f.attempts + mine.n >= $8 THEN $3 ELSE f.reason END
         FROM mine
         WHERE f.run_id = $1 AND f.seq = mine.seq AND f.source_file_id = mine.source_file_id
         RETURNING f.state",
    )
    .bind(run_id)
    .bind(claim)
    .bind(reason)
    .bind(charged)
    .bind(spacing)
    .bind(&seqs)
    .bind(&ids)
    .bind(MAX_ATTEMPTS)
    .fetch_all(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(failed.iter().any(|state| state == "failed"))
}

/// What a file ends as.
struct Settled {
    key: Key,
    state: &'static str,
    reason: Option<String>,
}

/// Writes the outcome of files that carry the claim, and marks them looked at; a row that stays
/// `pending` is only given back to the downloads. False when the run is not importing or no row is
/// this claim's any more: nothing was written.
async fn write_settled(
    pool: &PgPool,
    run_id: Uuid,
    claim: Uuid,
    settled: &[Settled],
) -> Result<bool, AppError> {
    if settled.is_empty() {
        return Ok(false);
    }
    let mut tx = pool.begin().await?;
    if !store::share_run(&mut tx, Phase::ISSUES, run_id).await? {
        return Ok(false);
    }
    let seqs: Vec<i32> = settled.iter().map(|row| row.key.0).collect();
    let ids: Vec<&str> = settled.iter().map(|row| row.key.1.as_str()).collect();
    let states: Vec<&str> = settled.iter().map(|row| row.state).collect();
    let reasons: Vec<Option<&str>> = settled.iter().map(|row| row.reason.as_deref()).collect();
    let written = sqlx::query(
        "UPDATE import_run_files f
         SET state = u.state, reason = u.reason, checked = true, attempts = 0,
             claim = NULL, claimed_until = NULL
         FROM unnest($3::int[], $4::text[], $5::text[], $6::text[]) AS u(seq, id, state, reason)
         WHERE f.run_id = $1 AND f.claim = $2 AND f.state = 'pending'
           AND f.seq = u.seq AND f.source_file_id = u.id",
    )
    .bind(run_id)
    .bind(claim)
    .bind(&seqs)
    .bind(&ids)
    .bind(&states)
    .bind(&reasons)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(written.rows_affected() > 0)
}

/// What the run says that the files need besides the files themselves.
struct RunFacts {
    started_by: Option<Uuid>,
    /// The destination was archived: it can be restored, so no file fails for it.
    archived: bool,
}

async fn run_facts(pool: &PgPool, run_id: Uuid) -> Result<RunFacts, AppError> {
    let (started_by, archived): (Option<Uuid>, bool) = sqlx::query_as(
        "SELECT r.started_by, COALESCE(p.archived_at IS NOT NULL, false)
         FROM import_runs r LEFT JOIN projects p ON p.id = r.project_id WHERE r.id = $1",
    )
    .bind(run_id)
    .fetch_one(pool)
    .await?;
    Ok(RunFacts {
        started_by,
        archived,
    })
}

/// Why the files of an issue are not copied when its thread failed: because of where the issue is
/// now, or because the comments are not known.
fn unread_reason(error: Option<&str>) -> String {
    match error {
        Some(error @ (MOVED_SINCE | PROJECT_UNKNOWN | NO_LONGER_IN_JIRA)) => error.into(),
        _ => THREAD_UNREAD.into(),
    }
}

/// The columns of an issue of the run that its files need: seq, issue, state of the thread, what
/// the comments say about files, why the thread failed, Jira's id, and the account that read them.
type IssueColumns = (
    i32,
    Option<Uuid>,
    String,
    Option<Value>,
    Option<String>,
    String,
    Option<String>,
);

/// What is known of each of these issues of the run, with plain reads: no lock is taken.
async fn load_facts(
    pool: &PgPool,
    run_id: Uuid,
    workspace_id: Uuid,
    seqs: &[i32],
) -> Result<HashMap<i32, IssueFacts>, AppError> {
    let issues: Vec<IssueColumns> = sqlx::query_as(
        "SELECT seq, issue_id, comments_state, comment_files, comments_error,
                COALESCE(source_issue_id, ''), comments_reader
         FROM import_run_issues
         WHERE run_id = $1 AND seq = ANY($2)",
    )
    .bind(run_id)
    .bind(seqs)
    .fetch_all(pool)
    .await?;
    let files: Vec<(i32, String, String, i64, Option<String>)> = sqlx::query_as(
        "SELECT seq, source_file_id, filename, size, mime_type FROM import_run_files
         WHERE run_id = $1 AND seq = ANY($2) ORDER BY seq, position",
    )
    .bind(run_id)
    .bind(seqs)
    .fetch_all(pool)
    .await?;
    let ids: Vec<Uuid> = issues.iter().filter_map(|issue| issue.1).collect();
    let active: HashSet<Uuid> = sqlx::query_scalar(
        "SELECT i.id FROM issues i JOIN projects p ON p.id = i.project_id
         WHERE i.id = ANY($1) AND i.archived_at IS NULL
           AND p.archived_at IS NULL AND p.workspace_id = $2",
    )
    .bind(&ids)
    .bind(workspace_id)
    .fetch_all(pool)
    .await?
    .into_iter()
    .collect();
    let stored: Vec<(Uuid, String, String)> = sqlx::query_as(
        "SELECT issue_id, external_id, filename FROM attachments
         WHERE issue_id = ANY($1) AND external_id IS NOT NULL",
    )
    .bind(&ids)
    .fetch_all(pool)
    .await?;
    let mut facts: HashMap<i32, IssueFacts> = issues
        .into_iter()
        .map(
            |(seq, issue_id, state, comment_files, error, source_id, reader)| {
                let facts = IssueFacts {
                    issue_id,
                    active: issue_id.is_some_and(|id| active.contains(&id)),
                    // A thread that was not read leaves nothing to decide restricted files by.
                    thread_unread: (state == "failed" || comment_files.is_none())
                        .then(|| unread_reason(error.as_deref())),
                    source_id,
                    reader,
                    copies: Vec::new(),
                    listed: Vec::new(),
                    fresh: fresh_list_from(comment_files.as_ref()),
                    comment_files: comment_files_from(comment_files.as_ref()),
                };
                (seq, facts)
            },
        )
        .collect();
    for (seq, id, filename, size, mime_type) in files {
        if let Some(issue) = facts.get_mut(&seq) {
            issue.listed.push(SourceAttachment {
                id,
                filename,
                size,
                mime_type,
            });
        }
    }
    for issue in facts.values_mut() {
        if let Some(id) = issue.issue_id {
            issue.copies = stored
                .iter()
                .filter(|(owner, _, _)| *owner == id)
                .map(|(_, external, filename)| (external.clone(), filename.clone()))
                .collect();
        }
    }
    Ok(facts)
}

// ---- the first look ---------------------------------------------------------------------------------

impl Step<'_> {
    /// One unit of the files: looks at the next batch of files nobody has looked at, settles what
    /// needs no download and hands the rest to the downloads. `None` when no such file is left.
    async fn settle_files(&mut self, run: &StepState) -> Result<Option<Unit>, AppError> {
        let claim = Uuid::new_v4();
        let rows = claim_unchecked(
            self.pool,
            self.run_id,
            claim,
            self.limits.claim,
            self.limits.file_batch,
        )
        .await?;
        if rows.is_empty() {
            return Ok(None);
        }
        self.phase = Some("files");
        if run_facts(self.pool, self.run_id).await?.archived {
            release(self.pool, self.run_id, claim, &rows, Charged::No).await?;
            return Err(store::archived_destination());
        }
        let seqs: Vec<i32> = rows
            .iter()
            .map(|row| row.0)
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        let facts = load_facts(self.pool, self.run_id, run.workspace_id, &seqs).await?;
        let mut settled: Vec<Settled> = Vec::with_capacity(rows.len());
        let mut to_link: BTreeSet<i32> = BTreeSet::new();
        let restrictions: HashMap<i32, Restriction<'_>> = facts
            .iter()
            .map(|(seq, issue)| (*seq, issue.restriction()))
            .collect();
        for key in &rows {
            let fate = facts
                .get(&key.0)
                .and_then(|issue| {
                    issue
                        .listed
                        .iter()
                        .find(|file| file.id == key.1)
                        .map(|file| decide(file, issue, &restrictions[&key.0], MAX_BYTES))
                })
                .unwrap_or_else(|| Fate::Refused(ISSUE_REMOVED.into()));
            let (state, reason) = match fate {
                Fate::Found => {
                    to_link.insert(key.0);
                    ("done", None)
                }
                Fate::LeftOut => ("left_out", Some(LEFT_OUT.to_string())),
                Fate::Refused(reason) => ("failed", Some(reason)),
                Fate::Download => ("pending", None),
            };
            settled.push(Settled {
                key: key.clone(),
                state,
                reason,
            });
        }
        // The files the issue has are linked before they are marked: a crash in between is repaired
        // by the next look, which finds them there again.
        let mut unlinked: BTreeMap<i32, Charged<'_>> = BTreeMap::new();
        for seq in to_link {
            let Some(issue) = facts.get(&seq) else {
                continue;
            };
            let Some(issue_id) = issue.issue_id else {
                continue;
            };
            let guard = FileGuard {
                run_id: self.run_id,
                claim,
                seq,
            };
            match relink_placeholders(
                self.pool,
                run.workspace_id,
                issue_id,
                &issue.listed,
                Writes::Quiet,
                Some(guard),
            )
            .await
            {
                Ok(()) => {}
                // The run was stopped, or a file of this look is no longer the lane's own: nothing
                // of this look is written, not even what the other issues need.
                Err(AppError::ImportStopped) => return Ok(Some(Unit::Again)),
                Err(AppError::NotFound(_)) => {
                    for row in settled
                        .iter_mut()
                        .filter(|row| row.key.0 == seq && row.state == "done")
                    {
                        row.state = "failed";
                        row.reason = Some(ISSUE_REMOVED.into());
                    }
                }
                Err(error) => {
                    tracing::error!(
                        "Linking the files of an issue of run {} failed: {error:?}",
                        self.run_id
                    );
                    unlinked.insert(
                        seq,
                        match trouble_of(&error) {
                            Trouble::Passing => Charged::No,
                            _ => Charged::Now(LINK_FAILED),
                        },
                    );
                }
            }
        }
        let (held_back, settled): (Vec<Settled>, Vec<Settled>) = settled
            .into_iter()
            .partition(|row| unlinked.contains_key(&row.key.0) && row.state == "done");
        for (seq, charge) in &unlinked {
            let keys: Vec<Key> = held_back
                .iter()
                .filter(|row| row.key.0 == *seq)
                .map(|row| row.key.clone())
                .collect();
            release(self.pool, self.run_id, claim, &keys, *charge).await?;
            self.files_failed = true;
        }
        let written = write_settled(self.pool, self.run_id, claim, &settled).await?;
        // Files that needed no download and were settled show that the step works.
        self.content_worked |= written && settled.iter().any(|row| row.state != "pending");
        Ok(Some(if written {
            Unit::Done
        } else if held_back.is_empty() {
            Unit::Again
        } else {
            Unit::Failed
        }))
    }

    /// One unit of the files. `None` when no file is left.
    pub(super) async fn import_file(&mut self, run: &StepState) -> Result<Option<Unit>, AppError> {
        if let Some(unit) = self.settle_files(run).await? {
            return Ok(Some(unit));
        }
        let claim = Uuid::new_v4();
        let file = match claim_file(
            self.pool,
            self.run_id,
            claim,
            self.limits.claim,
            self.limits.file_jobs_per_run,
            self.limits.attempt_spacing,
        )
        .await?
        {
            Claimed::NotImporting => return Ok(None),
            Claimed::Full => return Ok(Some(Unit::Busy)),
            Claimed::Nothing => {
                let (waiting, held) =
                    backlog(self.pool, self.run_id, self.limits.attempt_spacing).await?;
                if waiting == 0 {
                    store::finish_run(self.pool, self.run_id).await?;
                    return Ok(None);
                }
                return Ok(Some(if held > 0 { Unit::Busy } else { Unit::Again }));
            }
            Claimed::Row(file) => file,
        };
        let project_id = run
            .source_project_id
            .clone()
            .ok_or_else(|| AppError::BadRequest("This run has no Jira project".into()))?;
        self.phase = Some("files");
        let job = FileJob {
            pool: self.pool.clone(),
            run_id: self.run_id,
            claim,
            caller: self.caller,
            file,
            project_id,
            run: run.clone(),
            jira: self.jira.clone(),
            limits: self.limits.clone(),
        };
        let (pool, run_id, key) = (job.pool.clone(), job.run_id, job.file.clone());
        let spacing = job.limits.attempt_spacing;
        let mut job = jobs::start(
            self.pool.clone(),
            self.run_id,
            async move { work(&job).await },
            move || crashed(pool, run_id, claim, key, spacing),
        );
        match jobs::wait_for(&mut job, self.jira_deadline).await {
            Waited::Running => Ok(Some(Unit::Busy)),
            Waited::Crashed(why) => {
                tracing::error!("A file job of run {} was lost: {why}", self.run_id);
                self.files_failed = true;
                Ok(Some(Unit::Failed))
            }
            Waited::Ended(end) => {
                self.unproven |= end.unproven;
                self.files_failed |= end.files_failed;
                self.content_worked |= matches!(end.unit, Ok(Unit::Done));
                end.unit.map(Some)
            }
        }
    }
}

// ---- the download -----------------------------------------------------------------------------------

/// Everything a job owns. The login is in `jira`, in the memory of the task.
struct FileJob {
    pool: PgPool,
    run_id: Uuid,
    claim: Uuid,
    /// The user who asked for the step that started the job: the uploader of the files when
    /// nobody started the run.
    caller: Uuid,
    file: Key,
    project_id: String,
    run: StepState,
    jira: JiraSource,
    limits: StepLimits,
}

/// What a job tells the step that waits for it.
struct FileEnd {
    unit: Result<Unit, AppError>,
    /// Only the project call showed that Jira is up.
    unproven: bool,
    /// The database or the storage could not write the file, or the job ended abnormally.
    files_failed: bool,
}

impl FileEnd {
    fn of(unit: Result<Unit, AppError>) -> Self {
        Self {
            unit,
            unproven: false,
            files_failed: false,
        }
    }

    fn trouble() -> Self {
        Self {
            unit: Ok(Unit::Failed),
            unproven: false,
            files_failed: true,
        }
    }
}

/// What becomes of a file whose job ended abnormally: the attempt is charged, with the spacing.
async fn crashed(pool: PgPool, run_id: Uuid, claim: Uuid, file: Key, spacing: Duration) -> FileEnd {
    let spaced = Charged::Spaced(spacing, JOB_STOPPED);
    if let Err(error) = release(&pool, run_id, claim, &[file], spaced).await {
        // The claim runs out by itself.
        tracing::error!("Charging a file of run {run_id} failed: {error:?}");
    }
    FileEnd::trouble()
}

/// Records the outcome of the job's file, if the run is importing and the row still carries the
/// claim.
async fn settle(job: &FileJob, state: &'static str, reason: Option<String>) -> FileEnd {
    let row = [Settled {
        key: job.file.clone(),
        state,
        reason,
    }];
    match write_settled(&job.pool, job.run_id, job.claim, &row).await {
        Ok(true) => FileEnd::of(Ok(Unit::Done)),
        Ok(false) => FileEnd::of(Ok(Unit::Again)),
        Err(error) => {
            tracing::error!("Recording a file of run {} failed: {error:?}", job.run_id);
            FileEnd::trouble()
        }
    }
}

/// What the job's writes are bound to: the run and the job's file.
fn guard_of(job: &FileJob) -> FileGuard {
    FileGuard {
        run_id: job.run_id,
        claim: job.claim,
        seq: job.file.0,
    }
}

/// Gives the claim back, charging nothing.
async fn give_back(job: &FileJob) {
    if let Err(error) = release(
        &job.pool,
        job.run_id,
        job.claim,
        std::slice::from_ref(&job.file),
        Charged::No,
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

/// Counts an attempt for something that is not Jira's doing; the third one fails the file.
async fn count_attempt(job: &FileJob, reason: &str) -> FileEnd {
    match release(
        &job.pool,
        job.run_id,
        job.claim,
        std::slice::from_ref(&job.file),
        Charged::Now(reason),
    )
    .await
    {
        Ok(true) => FileEnd::of(Ok(Unit::Done)),
        Ok(false) => FileEnd::trouble(),
        Err(error) => {
            tracing::error!(
                "Counting the failed file of run {} failed: {error:?}",
                job.run_id
            );
            FileEnd::trouble()
        }
    }
}

/// The job: settles its file, whatever happens.
async fn work(job: &FileJob) -> FileEnd {
    let seqs = [job.file.0];
    let (run, facts) = match tokio::try_join!(
        run_facts(&job.pool, job.run_id),
        load_facts(&job.pool, job.run_id, job.run.workspace_id, &seqs)
    ) {
        Ok(read) => read,
        Err(error) => {
            tracing::error!("Reading a file of run {} failed: {error:?}", job.run_id);
            give_back(job).await;
            return FileEnd::trouble();
        }
    };
    let Some((issue, file)) = facts.get(&job.file.0).and_then(|issue| {
        issue
            .listed
            .iter()
            .find(|file| file.id == job.file.1)
            .map(|file| (issue, file))
    }) else {
        return settle(job, "failed", Some(ISSUE_REMOVED.into())).await;
    };
    if run.archived {
        give_back(job).await;
        return FileEnd::of(Err(store::archived_destination()));
    }
    // What a crash or another lane may have done since the first look.
    match decide(file, issue, &issue.restriction(), MAX_BYTES) {
        Fate::Found => return link_and_finish(job, issue).await,
        Fate::LeftOut => return settle(job, "left_out", Some(LEFT_OUT.into())).await,
        Fate::Refused(reason) => return settle(job, "failed", Some(reason)).await,
        Fate::Download => {}
    }
    if let Some(end) = ask_before_download(job, issue).await {
        return end;
    }
    let client = match job.jira.download_client().await {
        Ok(client) => client,
        Err(error) => {
            give_back(job).await;
            return FileEnd::of(Err(error));
        }
    };
    let downloaded = jobs::supervise(
        job.limits.job_renewal,
        job.limits.job_total,
        || renew(&job.pool, job.run_id, job.claim, job.limits.claim),
        job.jira.download(&client, &file.id, MAX_BYTES),
    )
    .await;
    let result = match downloaded {
        // Nothing is stored, and the claim is not ours to give back.
        JobEnd::Lost => return FileEnd::of(Ok(Unit::Again)),
        JobEnd::TimedOut => Err(JiraFetchError::Timeout),
        JobEnd::Done(result) => result,
    };
    match result {
        // Fewer bytes than Jira lists: another attempt would bring the same, so the file fails
        // at once and nothing is stored.
        Ok((data, _)) if is_partial(file.size, data.len()) => {
            settle(job, "failed", Some(PARTIAL_TEXT.into())).await
        }
        Ok((data, served_type)) => store_and_link(job, &run, issue, file, data, served_type).await,
        Err(error) => {
            let reason = download_failure(&error, MAX_BYTES);
            download_failed(job, error, reason).await
        }
    }
}

/// What has to be asked of Jira before the file may be downloaded: the comments, when another
/// account (or an unknown one) read the stored ones, and then the project the issue is in now.
/// `Some`: the file is not downloaded, and this is how the job ends.
async fn ask_before_download(job: &FileJob, issue: &IssueFacts) -> Option<FileEnd> {
    let own = job.jira.reader(job.run_id);
    let same_account = own.is_some() && own == issue.reader;
    let asked = jobs::supervise(
        job.limits.job_renewal,
        job.limits.job_total,
        || renew(&job.pool, job.run_id, job.claim, job.limits.claim),
        async {
            let comments = if same_account {
                None
            } else {
                let limits = &job.limits.thread_read;
                Some(job.jira.comments(&issue.source_id, limits).await?)
            };
            let project = job.jira.project_of(&issue.source_id).await?;
            // The list of the files as it is now. Whether the issue has a copy by then cannot be
            // known here: other jobs store files meanwhile.
            let needed = not_in_project(project.as_deref(), &job.project_id).is_none()
                && comments.as_deref().is_some_and(embeds_restricted_file);
            let listed = if needed {
                job.jira.attachments(&issue.source_id).await?
            } else {
                None
            };
            Ok::<_, JiraFetchError>((comments, project, listed))
        },
    )
    .await;
    let asked = match asked {
        JobEnd::Lost => return Some(FileEnd::of(Ok(Unit::Again))),
        JobEnd::TimedOut => Err(JiraFetchError::Timeout),
        JobEnd::Done(asked) => asked,
    };
    let (comments, project, listed) = match asked {
        Ok(answers) => answers,
        Err(error) => {
            let reason = match error {
                JiraFetchError::Http(404, _) => NO_LONGER_IN_JIRA,
                _ => THREAD_UNREAD,
            };
            return Some(download_failed(job, error, reason.into()).await);
        }
    };
    if let Some(reason) = not_in_project(project.as_deref(), &job.project_id) {
        return Some(settle(job, "failed", Some(reason.into())).await);
    }
    // The stored decision let the file through already. What this account sees has to do so too.
    let comments = comments?;
    if !comments.iter().any(|comment| comment.restricted) {
        return None;
    }
    match withdraw(job, issue, &comments, listed.as_deref()).await {
        Ok(Withdrawn::Kept) => None,
        Ok(Withdrawn::LeftOut) => Some(FileEnd::of(Ok(Unit::Done))),
        Ok(Withdrawn::Lost) => Some(FileEnd::of(Ok(Unit::Again))),
        // It can be restored: nothing is withdrawn and no file fails.
        Ok(Withdrawn::Archived) => {
            give_back(job).await;
            Some(FileEnd::of(Err(store::archived_destination())))
        }
        Err(AppError::NotFound(_)) => Some(settle(job, "failed", Some(ISSUE_REMOVED.into())).await),
        Err(error) => {
            tracing::error!("Reading a file of run {} failed: {error:?}", job.run_id);
            give_back(job).await;
            Some(FileEnd::trouble())
        }
    }
}

/// What became of the job's file when its reading was acted on.
enum Withdrawn {
    /// Nothing speaks against the download.
    Kept,
    LeftOut,
    /// The run is not importing or the file is not the job's any more: nothing was written.
    Lost,
    /// The destination was archived meanwhile: nothing was written.
    Archived,
}

/// Withdraws what `comments` show to be restricted, in one transaction. The locks are taken in the
/// order of every write of files: the run, the rows of the run, then the project and the issue.
async fn withdraw(
    job: &FileJob,
    issue: &IssueFacts,
    comments: &[JiraComment],
    listed: Option<&[SourceAttachment]>,
) -> Result<Withdrawn, AppError> {
    let issue_id = issue
        .issue_id
        .ok_or_else(|| AppError::NotFound("Issue not found".into()))?;
    let seq = job.file.0;
    let mut tx = crate::common::quiet::begin(&job.pool).await?;
    if !store::share_run(&mut tx, Phase::ISSUES, job.run_id).await? {
        return Ok(Withdrawn::Lost);
    }
    sqlx::query(
        "SELECT seq FROM import_run_issues WHERE run_id = $1 AND seq = $2 FOR NO KEY UPDATE",
    )
    .bind(job.run_id)
    .bind(seq)
    .execute(&mut *tx)
    .await?;
    let claims: Vec<(String, Option<Uuid>)> = sqlx::query_as(
        "SELECT source_file_id, claim FROM import_run_files
         WHERE run_id = $1 AND seq = $2 ORDER BY source_file_id FOR UPDATE",
    )
    .bind(job.run_id)
    .bind(seq)
    .fetch_all(&mut *tx)
    .await?;
    if !claims.contains(&(job.file.1.clone(), Some(job.claim))) {
        return Ok(Withdrawn::Lost);
    }
    let archived: Option<bool> = sqlx::query_scalar(
        "SELECT p.archived_at IS NOT NULL FROM import_runs r
         JOIN projects p ON p.id = r.project_id WHERE r.id = $1 FOR SHARE OF p",
    )
    .bind(job.run_id)
    .fetch_optional(&mut *tx)
    .await?;
    if archived == Some(true) {
        return Ok(Withdrawn::Archived);
    }
    lock_active_issue(&mut tx, job.run.workspace_id, issue_id).await?;
    let copies = copies_of(&mut tx, issue_id).await?;
    let mut counts = withdraw_restricted_comments(&mut tx, issue_id, comments).await?;
    // The run's own list is always there, so no copy is judged without one.
    let mut lists = vec![issue.listed.as_slice(), issue.fresh.as_slice()];
    lists.extend(listed);
    let removed = remove_restricted_files(&mut tx, issue_id, &lists, &mut counts).await?;
    record_removed_files(&mut tx, job.run_id, seq, &removed).await?;
    let seen = comment_files_from(Some(&super::issues::comment_files(&counts)));
    let left = leave_out_restricted(&mut tx, job.run_id, seq, &lists, &copies, &seen).await?;
    sqlx::query(
        "UPDATE import_run_issues SET restricted_comments = GREATEST(restricted_comments, $3)
         WHERE run_id = $1 AND seq = $2",
    )
    .bind(job.run_id)
    .bind(seq)
    .bind(i32::try_from(counts.restricted).unwrap_or(i32::MAX))
    .execute(&mut *tx)
    .await?;
    commit_and_delete_copies(tx, removed.into_keys()).await?;
    Ok(if left.contains(&job.file.1) {
        Withdrawn::LeftOut
    } else {
        Withdrawn::Kept
    })
}

/// Checks, in one transaction, that the file is still this job's and the run still importing, and
/// extends the claim for the store.
enum Go {
    Ahead,
    /// The destination was archived meanwhile: it can be restored, so nothing is stored and no
    /// file fails.
    Archived,
    /// The claim is not ours any more, or the run is not importing: nothing is stored.
    Stop,
}

async fn begin_store(job: &FileJob) -> Result<Go, AppError> {
    let mut tx = job.pool.begin().await?;
    if !store::share_run(&mut tx, Phase::ISSUES, job.run_id).await? {
        return Ok(Go::Stop);
    }
    let archived: Option<bool> = sqlx::query_scalar(
        "SELECT p.archived_at IS NOT NULL FROM import_runs r
         JOIN projects p ON p.id = r.project_id WHERE r.id = $1 FOR SHARE OF p",
    )
    .bind(job.run_id)
    .fetch_optional(&mut *tx)
    .await?;
    if archived == Some(true) {
        return Ok(Go::Archived);
    }
    let held = sqlx::query(
        "UPDATE import_run_files
         SET claimed_until = now() + make_interval(secs => $3::float8)
         WHERE run_id = $1 AND claim = $2 AND state = 'pending'",
    )
    .bind(job.run_id)
    .bind(job.claim)
    .bind(job.limits.claim.as_secs_f64())
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(if held.rows_affected() > 0 {
        Go::Ahead
    } else {
        Go::Stop
    })
}

async fn store_and_link(
    job: &FileJob,
    run: &RunFacts,
    issue: &IssueFacts,
    file: &SourceAttachment,
    data: bytes::Bytes,
    served_type: Option<String>,
) -> FileEnd {
    match begin_store(job).await {
        Ok(Go::Ahead) => {}
        Ok(Go::Stop) => return FileEnd::of(Ok(Unit::Again)),
        Ok(Go::Archived) => {
            give_back(job).await;
            return FileEnd::of(Err(store::archived_destination()));
        }
        Err(error) => {
            tracing::error!("Checking a file of run {} failed: {error:?}", job.run_id);
            give_back(job).await;
            return FileEnd::trouble();
        }
    }
    let Some(issue_id) = issue.issue_id else {
        return settle(job, "failed", Some(ISSUE_REMOVED.into())).await;
    };
    // What is being stored is not cut off: the claim is kept alive until it is.
    let stored = jobs::keep_renewing(
        job.limits.job_renewal,
        || renew(&job.pool, job.run_id, job.claim, job.limits.claim),
        store_downloaded(
            &job.pool,
            job.run.workspace_id,
            issue_id,
            run.started_by.unwrap_or(job.caller),
            file,
            data,
            served_type.as_deref(),
            Writes::Quiet,
            Some(guard_of(job)),
        ),
    )
    .await;
    match stored {
        Ok(_) => link_and_finish(job, issue).await,
        Err(error) => match store_fate(&error) {
            StoreFate::AlreadyThere => link_and_finish(job, issue).await,
            StoreFate::Removed => settle(job, "failed", Some(ISSUE_REMOVED.into())).await,
            // The run was stopped, or the file is no longer this job's: nothing was stored.
            StoreFate::Stopped => FileEnd::of(Ok(Unit::Again)),
            StoreFate::Refused => {
                tracing::warn!(
                    "The database refused a file of run {}: {error:?}",
                    job.run_id
                );
                settle(job, "failed", Some(STORE_FAILED.into())).await
            }
            StoreFate::Passing => {
                tracing::warn!(
                    "A file of run {} will be tried again: {error:?}",
                    job.run_id
                );
                give_back(job).await;
                FileEnd::trouble()
            }
            StoreFate::Unexpected => {
                tracing::error!("Storing a file of run {} failed: {error:?}", job.run_id);
                count_attempt(job, STORE_FAILED).await
            }
        },
    }
}

/// Links the placeholders of the issue, with all its files, and only then marks the file done: a
/// crash before that finds the file on the issue and does this again.
async fn link_and_finish(job: &FileJob, issue: &IssueFacts) -> FileEnd {
    let Some(issue_id) = issue.issue_id else {
        return settle(job, "failed", Some(ISSUE_REMOVED.into())).await;
    };
    match relink_placeholders(
        &job.pool,
        job.run.workspace_id,
        issue_id,
        &issue.listed,
        Writes::Quiet,
        Some(guard_of(job)),
    )
    .await
    {
        Ok(()) => settle(job, "done", None).await,
        Err(AppError::ImportStopped) => FileEnd::of(Ok(Unit::Again)),
        Err(AppError::NotFound(_)) => settle(job, "failed", Some(ISSUE_REMOVED.into())).await,
        Err(error) => match trouble_of(&error) {
            Trouble::Passing => {
                tracing::warn!(
                    "Linking a file of run {} will be tried again: {error:?}",
                    job.run_id
                );
                give_back(job).await;
                FileEnd::trouble()
            }
            _ => {
                tracing::error!("Linking a file of run {} failed: {error:?}", job.run_id);
                count_attempt(job, LINK_FAILED).await
            }
        },
    }
}

/// What a failed download means, or a failed question before it; `reason` is what a file that fails
/// for it says. Some files cannot be had and fail at once; a refusal of the login
/// is told from a refusal of the file by the probe; anything else of Jira follows the rules of a
/// row that is read alone.
async fn download_failed(job: &FileJob, error: JiraFetchError, reason: String) -> FileEnd {
    let transient = matches!(
        error,
        JiraFetchError::Timeout | JiraFetchError::Network(_) | JiraFetchError::Http(500..=599, _)
    );
    let refused = matches!(error, JiraFetchError::Http(401 | 403, _));
    if !transient && !refused {
        return match classify(&error) {
            Fault::RateLimited(seconds) => {
                give_back(job).await;
                FileEnd::of(Ok(Unit::RateLimited(seconds)))
            }
            _ => settle(job, "failed", Some(reason)).await,
        };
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
    let proof = step
        .prove_jira_works(Held::File, &job.run, &job.project_id, job.claim)
        .await;
    let unit = match proof {
        Err(error) => {
            give_back(job).await;
            tracing::error!("The probe after a failed download failed: {error:?}");
            return FileEnd::trouble();
        }
        Ok(Proof::NotOurs) => return FileEnd::of(Ok(Unit::Again)),
        // Jira works: it is this file that it refuses.
        Ok(Proof::Reads | Proof::ProjectOnly) if refused => {
            return settle(job, "failed", Some(reason)).await;
        }
        // Reading an issue says nothing of the download of a file, whatever the probe shows: an
        // attempt is charged once in the spacing.
        Ok(Proof::Reads | Proof::ProjectOnly) => {
            let unit = charge(job, Charged::Spaced(job.limits.attempt_spacing, &reason)).await;
            return FileEnd {
                unit,
                unproven: true,
                files_failed: false,
            };
        }
        Ok(Proof::Refused(fault)) => {
            give_back(job).await;
            match fault {
                Fault::Credentials => Err(AppError::SourceCredentials),
                Fault::RateLimited(seconds) => Ok(Unit::RateLimited(seconds)),
                Fault::Failure => Ok(Unit::Failed),
            }
        }
    };
    FileEnd::of(unit)
}

/// Charges an attempt for trouble of Jira. The step goes on with the next unit, unless the probe
/// could only show that the project answers: then it counts as a failure of the unit.
async fn charge(job: &FileJob, charge: Charged<'_>) -> Result<Unit, AppError> {
    let spaced = matches!(charge, Charged::Spaced(..));
    match release(
        &job.pool,
        job.run_id,
        job.claim,
        std::slice::from_ref(&job.file),
        charge,
    )
    .await
    {
        Ok(failed) if failed => Ok(Unit::Done),
        Ok(_) if spaced => Ok(Unit::Failed),
        Ok(_) => Ok(Unit::Again),
        Err(error) => Err(error),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn file(id: &str, name: &str, size: i64) -> SourceAttachment {
        SourceAttachment {
            id: id.into(),
            filename: name.into(),
            size,
            mime_type: None,
        }
    }

    fn issue(files: &[SourceAttachment]) -> IssueFacts {
        IssueFacts {
            issue_id: None,
            active: true,
            thread_unread: None,
            source_id: "100001".into(),
            reader: None,
            copies: Vec::new(),
            listed: files.to_vec(),
            fresh: Vec::new(),
            comment_files: CommentFiles::default(),
        }
    }

    const LIMIT: usize = 1024;

    fn decided(file: &SourceAttachment, issue: &IssueFacts, max_bytes: usize) -> Fate {
        decide(file, issue, &issue.restriction(), max_bytes)
    }

    #[test]
    fn a_file_is_downloaded_when_nothing_speaks_against_it() {
        let files = [file("1", "a.png", 5)];
        assert_eq!(decided(&files[0], &issue(&files), LIMIT), Fate::Download);
    }

    #[test]
    fn a_file_the_issue_has_is_found_even_when_its_comments_were_not_read() {
        let files = [file("1", "a.png", 5)];
        let mut facts = issue(&files);
        facts.copies.push(("1".into(), "a.png".into()));
        assert_eq!(decided(&files[0], &facts, LIMIT), Fate::Found);
        facts.thread_unread = Some(THREAD_UNREAD.into());
        assert_eq!(decided(&files[0], &facts, LIMIT), Fate::Found);
    }

    #[test]
    fn an_issue_that_is_gone_fails_every_file_even_one_that_was_stored() {
        let files = [file("1", "a.png", 5)];
        let mut facts = issue(&files);
        facts.copies.push(("1".into(), "a.png".into()));
        facts.active = false;
        assert_eq!(
            decided(&files[0], &facts, LIMIT),
            Fate::Refused(ISSUE_REMOVED.into())
        );
    }

    #[test]
    fn without_the_comments_no_file_that_is_not_there_is_copied() {
        let files = [file("1", "a.png", 5)];
        let mut facts = issue(&files);
        facts.thread_unread = Some(THREAD_UNREAD.into());
        assert_eq!(
            decided(&files[0], &facts, LIMIT),
            Fate::Refused(THREAD_UNREAD.into())
        );
    }

    #[test]
    fn an_entry_without_a_usable_id_is_refused_whatever_the_comments_say() {
        let files = [
            file("missing:1", "a.png", 5),
            file("conflict:2", "b.png", 5),
        ];
        let mut facts = issue(&files);
        facts.thread_unread = Some(THREAD_UNREAD.into());
        assert_eq!(
            decided(&files[0], &facts, LIMIT),
            Fate::Refused("Jira gave no id for this file".into())
        );
        assert_eq!(
            decided(&files[1], &facts, LIMIT),
            Fate::Refused("Jira listed this file twice with different data".into())
        );
        // An issue that is gone is the reason that counts first.
        facts.active = false;
        assert_eq!(
            decided(&files[0], &facts, LIMIT),
            Fate::Refused(ISSUE_REMOVED.into())
        );
    }

    #[test]
    fn a_file_a_restricted_comment_embeds_is_left_out_before_the_other_checks() {
        let files = [file("bad id", "a.png", 5_000)];
        let mut facts = issue(&files);
        facts.comment_files.restricted = vec!["a.png".into()];
        assert_eq!(decided(&files[0], &facts, LIMIT), Fate::LeftOut);
    }

    #[test]
    fn an_invalid_id_and_a_file_over_the_limit_fail_with_the_words_of_the_page() {
        let files = [file("bad id", "a.png", 5), file("2", "b.png", 5_000)];
        let facts = issue(&files);
        assert_eq!(
            decided(&files[0], &facts, LIMIT),
            Fate::Refused("Jira gave an invalid attachment id".into())
        );
        assert!(matches!(
            decided(&files[1], &facts, LIMIT),
            Fate::Refused(text) if text.starts_with("File is larger than")
        ));
    }

    #[test]
    fn the_comment_files_of_an_issue_are_read_from_what_the_issue_phase_kept() {
        let kept = json!({
            "restricted_files": ["a.png"],
            "restricted_files_also_public": ["b.png"],
            "restricted_unnamed": true,
            "public_files": ["c.png"],
        });
        let read = comment_files_from(Some(&kept));
        assert_eq!(read.restricted, ["a.png"]);
        assert_eq!(read.also_public, ["b.png"]);
        assert!(read.restricted_unnamed);
        assert_eq!(read.public, ["c.png"]);
        let none = comment_files_from(None);
        assert!(none.restricted.is_empty() && !none.restricted_unnamed);
    }

    /// A database error with the given SQLSTATE.
    #[derive(Debug)]
    struct Refusal(&'static str);

    impl std::fmt::Display for Refusal {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            write!(f, "refused {}", self.0)
        }
    }

    impl std::error::Error for Refusal {}

    impl sqlx::error::DatabaseError for Refusal {
        fn message(&self) -> &str {
            "refused"
        }
        fn code(&self) -> Option<std::borrow::Cow<'_, str>> {
            Some(std::borrow::Cow::Borrowed(self.0))
        }
        fn as_error(&self) -> &(dyn std::error::Error + Send + Sync + 'static) {
            self
        }
        fn as_error_mut(&mut self) -> &mut (dyn std::error::Error + Send + Sync + 'static) {
            self
        }
        fn into_error(self: Box<Self>) -> Box<dyn std::error::Error + Send + Sync + 'static> {
            self
        }
        fn kind(&self) -> sqlx::error::ErrorKind {
            sqlx::error::ErrorKind::Other
        }
    }

    fn database(code: &'static str) -> AppError {
        AppError::DatabaseError(sqlx::Error::Database(Box::new(Refusal(code))))
    }

    #[test]
    fn a_failed_store_is_told_apart_by_what_it_means_for_the_file() {
        assert_eq!(
            store_fate(&AppError::NotFound("Issue not found".into())),
            StoreFate::Removed
        );
        // The unique key of the copies of a file on an issue.
        assert_eq!(store_fate(&database("23505")), StoreFate::AlreadyThere);
        assert_eq!(store_fate(&database("23514")), StoreFate::Refused);
        assert_eq!(store_fate(&database("22001")), StoreFate::Refused);
        assert_eq!(store_fate(&database("40P01")), StoreFate::Passing);
        assert_eq!(store_fate(&database("55P03")), StoreFate::Passing);
        assert_eq!(store_fate(&database("XX000")), StoreFate::Unexpected);
        assert_eq!(
            store_fate(&AppError::DatabaseError(sqlx::Error::PoolTimedOut)),
            StoreFate::Passing
        );
        // The storage backend.
        assert_eq!(
            store_fate(&AppError::Internal("Attachment storage unavailable".into())),
            StoreFate::Unexpected
        );
    }

    #[test]
    fn the_sentences_of_a_failed_file_say_what_happened_and_hold_no_database_text() {
        for text in [ISSUE_REMOVED, THREAD_UNREAD, LEFT_OUT, LINK_FAILED] {
            assert!(!text.is_empty());
            assert!(!text.contains("violates") && !text.contains("SQL") && !text.contains("0x"));
        }
    }
}
