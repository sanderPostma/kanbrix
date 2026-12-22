//! The step's import of issues, with their comments.
//!
//! A unit claims pending rows, reads them from Jira in full, makes their labels in a short
//! transaction of its own and then writes the whole batch in one transaction: the run is locked
//! `FOR SHARE` and must be importing, the lane's rows are locked by `seq`, the issues the rows
//! may update are locked in id order, and then the issues are written in `seq` order, each in a
//! savepoint. An issue that the database refuses for its own sake is `failed` with a reason for
//! people and the rest goes through. Anything else (a deadlock, a lost connection, a timeout)
//! rolls the whole transaction back: the claim is given back, nothing is charged, and the unit
//! counts as a failure.
//!
//! A thread that came with its issue also removes the copied files it restricts, in the issue's
//! savepoint; their objects are deleted once the batch is committed.
//!
//! No database connection is held while Jira is called, and the outcome of a row is written in
//! the transaction that writes its issue.

use super::files::LEFT_OUT;
use super::scan::{clean, Step, Unit};
use super::store::{
    self, Charge, ClaimedRow, Phase, StepState, MOVED_IN_JIRA, NO_LONGER_IN_JIRA, PROJECT_UNKNOWN,
};
use crate::common::error::AppError;
use crate::common::quiet;
use crate::domain::workspaces::import_people::{self, Member, MemberIndex};
use crate::domain::workspaces::import_write::{
    create_labels, find_existing, import_item, lock_matching_issues, LabelCache, WriteContext,
    WriteItem, Written, LABEL_MAX_CHARS,
};
use crate::domain::workspaces::jira_attachments::{
    commit_and_delete_copies, revoke_restricted_copies, CommentFiles, Restriction, Revoked,
    SourceAttachment,
};
use crate::domain::workspaces::jira_content::CommentCounts;
use crate::domain::workspaces::jira_source::{
    Detail, EmbeddedComments, FetchedBatch, FetchedIssue,
};
use serde_json::{json, Value};
use sqlx::{Acquire, PgPool, Postgres, Transaction};
use std::collections::{HashMap, HashSet};
use uuid::Uuid;

/// Why a row fails when the issue it updates is gone.
const REMOVED: &str =
    "The issue this row updates was removed after the import started. Retry plans it again.";
/// Why an issue fails when one of its labels is too long to be stored.
const LABEL_TOO_LONG: &str = "A label of this issue is longer than 64 characters";
/// Why an issue fails when the workflow of the destination refuses its new column.
const TRANSITION: &str =
    "The workflow of the destination does not allow moving this issue to the mapped column";
/// Why an issue fails when a value of it cannot be stored.
const VALUE_REFUSED: &str = "Kanbrix cannot store a value of this issue";
/// Why an issue fails when its number or Jira key is taken.
const NUMBER_TAKEN: &str = "Another issue of the destination already has this number or key";
/// Why an issue fails for any other reason of its own.
const REFUSED: &str = "The destination did not accept this issue";
/// Why a row is skipped when the issue it matches was archived in Kanbrix.
const ARCHIVED: &str = "The issue is archived in Kanbrix";
/// Why an issue fails when no column is mapped for any status it has.
const NO_COLUMN: &str = "No destination column is mapped to the Jira status of this issue";

/// What a row becomes in this unit.
enum Fate<'a> {
    /// The issue is written.
    Write(&'a FetchedIssue),
    /// Nothing is written; the row is `skipped` for this reason.
    Skip(&'static str),
    /// Jira could not read it right now: it is read again by itself.
    Retry,
}

/// What became of the issues Jira was asked for, by row, in `seq` order. Rows that Jira did not
/// return, that it says are in another project now, or that carry another key than the scan saw,
/// are not written.
fn decide<'a>(rows: &[ClaimedRow], batch: &'a FetchedBatch, project_id: &str) -> Vec<Fate<'a>> {
    let returned: HashMap<&str, &FetchedIssue> = batch
        .issues
        .iter()
        .map(|issue| (issue.source_id.as_str(), issue))
        .collect();
    let retriable: HashSet<&str> = batch.retriable.iter().map(String::as_str).collect();
    rows.iter()
        .map(|row| match returned.get(row.source_id.as_str()) {
            None if retriable.contains(row.source_id.as_str()) => Fate::Retry,
            None => Fate::Skip(NO_LONGER_IN_JIRA),
            Some(issue) => match issue.project_id.as_deref() {
                None => Fate::Skip(PROJECT_UNKNOWN),
                Some(project) if project != project_id => Fate::Skip(MOVED_IN_JIRA),
                Some(_) => match row.key.as_deref() {
                    // Not the key the scan saw: the issue was moved or renumbered since.
                    Some(key) if key != clean(&issue.item.external_id) => Fate::Skip(MOVED_IN_JIRA),
                    _ => Fate::Write(issue),
                },
            },
        })
        .collect()
}

/// The reason for people when the database refused an issue for its own sake, or `None` when the
/// error is not the issue's: a deadlock, a serialization failure, a lost connection, a timeout.
/// Only constraint and data errors, and the workflow's refusal, are the issue's own.
pub(super) fn own_reason(error: &AppError) -> Option<&'static str> {
    let AppError::DatabaseError(sqlx::Error::Database(db)) = error else {
        return None;
    };
    if db.constraint() == Some("issue_transition") {
        return Some(TRANSITION);
    }
    let code = db.code()?;
    let code = code.as_ref();
    if code.starts_with("22") {
        return Some(VALUE_REFUSED);
    }
    if code == "23505" {
        return Some(NUMBER_TAKEN);
    }
    (code.starts_with("23") || code == "P0001").then_some(REFUSED)
}

/// The reason for people when the database refused what the write of an issue holds for a reason
/// of its data: `own_reason`, and a value too large for an index (an external id, a file id).
fn data_reason(error: &AppError) -> Option<&'static str> {
    own_reason(error).or_else(|| match error {
        AppError::DatabaseError(sqlx::Error::Database(db))
            if db.code().as_deref() == Some("54000") =>
        {
            Some(VALUE_REFUSED)
        }
        _ => None,
    })
}

/// A file of a created or updated issue.
struct FileRow {
    seq: i32,
    id: String,
    position: i32,
    filename: String,
    size: i64,
    mime_type: Option<String>,
}

/// What a row of the batch ends as.
struct Outcome {
    seq: i32,
    state: &'static str,
    issue_id: Option<Uuid>,
    reason: Option<String>,
    unknown_source: bool,
    comments_state: &'static str,
    restricted: i32,
    removed: i32,
    empty: i32,
    /// What the file phase needs from the comments, as JSON text; `None` until the thread was read.
    comment_files: Option<String>,
    files: Vec<FileRow>,
    /// The copied files that this write removed.
    removed_files: RemovedFiles,
}

/// The copied files of one issue that a write of its thread removed.
#[derive(Default)]
pub(super) struct RemovedFiles {
    names: Vec<String>,
    revoked: Revoked,
}

impl RemovedFiles {
    /// The storage keys of the objects, for after the commit.
    pub(super) fn into_keys(self) -> Vec<String> {
        self.revoked.keys
    }
}

/// Removes the copied files of the issue that its thread, just written with these `counts`,
/// restricts, by the same rule as the request that copies the comments of one issue. `lists` are
/// Jira's lists of the issue's files, as far as they are known. The caller holds the lock of the
/// issue.
pub(super) async fn remove_restricted_files(
    tx: &mut Transaction<'_, Postgres>,
    issue_id: Uuid,
    lists: &[&[SourceAttachment]],
    counts: &mut CommentCounts,
) -> Result<RemovedFiles, AppError> {
    let revoked = revoke_restricted_copies(tx, issue_id, lists, counts).await?;
    Ok(RemovedFiles {
        names: std::mem::take(&mut counts.removed_files),
        revoked,
    })
}

/// The issue's copied files as (Jira id, stored name): what `Restriction` judges names by, read
/// under the lock of the issue, before anything is removed.
pub(super) async fn copies_of(
    tx: &mut Transaction<'_, Postgres>,
    issue_id: Uuid,
) -> Result<Vec<(String, String)>, AppError> {
    Ok(sqlx::query_as(
        "SELECT external_id, filename FROM attachments
         WHERE issue_id = $1 AND external_id IS NOT NULL",
    )
    .bind(issue_id)
    .fetch_all(&mut **tx)
    .await?)
}

/// Leaves out the files of the row that are not copied yet and that restricted comments leave out
/// by `lists`, taken together. Returns their ids.
pub(super) async fn leave_out_restricted(
    tx: &mut Transaction<'_, Postgres>,
    run_id: Uuid,
    seq: i32,
    lists: &[&[SourceAttachment]],
    copies: &[(String, String)],
    comment_files: &CommentFiles,
) -> Result<Vec<String>, AppError> {
    let pending: Vec<(String, String)> = sqlx::query_as(
        "SELECT source_file_id, filename FROM import_run_files
         WHERE run_id = $1 AND seq = $2 AND state = 'pending'
         ORDER BY source_file_id FOR UPDATE",
    )
    .bind(run_id)
    .bind(seq)
    .fetch_all(&mut **tx)
    .await?;
    let restriction = Restriction::of_lists(lists, copies, comment_files);
    let restricted: Vec<String> = pending
        .into_iter()
        .filter(|(id, filename)| restriction.leaves_out(id, filename))
        .map(|(id, _)| id)
        .collect();
    leave_out(tx, run_id, seq, &restricted).await?;
    Ok(restricted)
}

/// Sets these files of the row to `left_out`, whether they wait, were counted as copied or
/// failed (a file whose linking failed has a copy). A job that is at one of them has lost its
/// claim.
async fn leave_out(
    tx: &mut Transaction<'_, Postgres>,
    run_id: Uuid,
    seq: i32,
    ids: &[String],
) -> Result<(), AppError> {
    sqlx::query(
        "UPDATE import_run_files
         SET state = 'left_out', reason = $4, checked = true, claim = NULL, claimed_until = NULL
         WHERE run_id = $1 AND seq = $2 AND source_file_id = ANY($3)
           AND state IN ('pending', 'done', 'failed')",
    )
    .bind(run_id)
    .bind(seq)
    .bind(ids)
    .bind(LEFT_OUT)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

/// Records the removed files on the row of the run, and leaves them out of the run's files: a
/// copy that was removed neither counts as copied nor is made again by the run that removed it.
pub(super) async fn record_removed_files(
    tx: &mut Transaction<'_, Postgres>,
    run_id: Uuid,
    seq: i32,
    removed: &RemovedFiles,
) -> Result<(), AppError> {
    if removed.names.is_empty() {
        return Ok(());
    }
    let names: Vec<String> = removed.names.iter().map(|name| clean(name)).collect();
    sqlx::query(
        "UPDATE import_run_issues SET removed_files = removed_files || $3
         WHERE run_id = $1 AND seq = $2",
    )
    .bind(run_id)
    .bind(seq)
    .bind(&names)
    .execute(&mut **tx)
    .await?;
    leave_out(tx, run_id, seq, &removed.revoked.source_ids).await
}

impl Outcome {
    fn new(seq: i32, state: &'static str) -> Self {
        Self {
            seq,
            state,
            issue_id: None,
            reason: None,
            unknown_source: false,
            comments_state: "none",
            restricted: 0,
            removed: 0,
            empty: 0,
            comment_files: None,
            files: Vec::new(),
            removed_files: RemovedFiles::default(),
        }
    }

    fn skipped(seq: i32, reason: &str) -> Self {
        Self {
            reason: Some(reason.to_string()),
            ..Self::new(seq, "skipped")
        }
    }

    fn failed(seq: i32, reason: &str) -> Self {
        Self {
            reason: Some(reason.to_string()),
            ..Self::new(seq, "failed")
        }
    }
}

/// How the write of a batch did not end in a commit.
enum WriteError {
    /// The destination cannot take the issues: the unit ends the step with this answer, after
    /// it has given the claim back and charged nothing.
    Refused(AppError),
    /// The write failed for a reason that is not an issue's: the claim is given back, nothing
    /// is charged.
    Failed(AppError),
    /// A statement that writes the whole batch (its outcomes, its files) refused a value of one
    /// of its issues, and nobody can say which: nothing was written. The batch is halved, and an
    /// issue that is alone fails with this reason.
    Data(&'static str),
}

impl From<sqlx::Error> for WriteError {
    fn from(error: sqlx::Error) -> Self {
        WriteError::Failed(AppError::DatabaseError(error))
    }
}

impl From<AppError> for WriteError {
    fn from(error: AppError) -> Self {
        WriteError::Failed(error)
    }
}

/// What became of a write.
enum Wrote {
    Saved,
    /// The run is no longer importing, or a row is no longer this lane's: nothing was written.
    Discarded,
}

/// The settings of the run that the write needs, read under the run's share lock.
#[derive(sqlx::FromRow)]
struct Settings {
    project_id: Option<Uuid>,
    status_ids: Option<Value>,
    source_id: Option<String>,
    started_by: Option<Uuid>,
    import_attachments: Option<bool>,
}

/// Everything a write needs besides the database.
struct Batch<'a> {
    run_id: Uuid,
    claim: Uuid,
    caller: Uuid,
    /// The Jira ids of the claimed rows.
    claimed: &'a [String],
    rows: &'a [ClaimedRow],
    fates: &'a [Fate<'a>],
    members: &'a [Member],
    /// The account that read the issues (see `JiraSource::reader`).
    reader: Option<String>,
}

/// A Jira status as a person reads it.
fn status_label(status: &str) -> &str {
    if status.trim().is_empty() {
        "(No Jira status)"
    } else {
        status
    }
}

/// The column an issue goes to: the one mapped for the status read now, else the one mapped for
/// the status of the scan. `None` when neither status is mapped. The status that decided is
/// returned with it.
fn mapped_column<'a>(
    mapping: &HashMap<String, Uuid>,
    now: &'a str,
    scanned: Option<&'a str>,
) -> Option<(Uuid, &'a str)> {
    if let Some(column) = mapping.get(now) {
        return Some((*column, now));
    }
    let scanned = scanned?;
    mapping.get(scanned).map(|column| (*column, scanned))
}

impl Step<'_> {
    /// One unit of the import: a batch of pending rows, read, written, finished. `None` when
    /// nothing is left to do for this status.
    pub(super) async fn import_batch(&mut self, run: &StepState) -> Result<Option<Unit>, AppError> {
        let project_id = run
            .source_project_id
            .as_deref()
            .ok_or_else(|| AppError::BadRequest("This run has no Jira project".into()))?;
        // The sprints come when the last issue has its outcome, before long threads and files.
        // Looking first keeps this lane from queueing behind the unit's lock on the run.
        if run.sprints_state == "pending"
            && !store::has_pending_issues(self.pool, self.run_id).await?
        {
            return self.import_sprints().await.map(Some);
        }
        let claim = Uuid::new_v4();
        let rows = store::claim_rows(
            self.pool,
            Phase::ISSUES,
            self.run_id,
            claim,
            i64::from(run.batch_size),
            self.limits.claim,
        )
        .await?;
        if rows.ids.is_empty() {
            let (waiting, held) =
                store::backlog(self.pool, Phase::ISSUES, self.run_id, None).await?;
            if waiting == 0 {
                // Nothing is open here. A run that starts with nothing to do, or whose lane
                // stopped before it could finish, finishes now if nothing else is open.
                store::finish_run(self.pool, self.run_id).await?;
                // The last row was settled by another lane since this one looked: the sprints
                // are next.
                if run.sprints_state == "pending" {
                    return Ok(Some(Unit::Again));
                }
                // The long threads come after the issues and the sprints.
                return self.import_thread(run).await;
            }
            return Ok(Some(if held > 0 { Unit::Busy } else { Unit::Again }));
        }
        self.phase = Some(Phase::ISSUES.name);
        let used = rows.ids.len() as i16;
        let batch = match self
            .jira_call(self.jira.fetch(&rows.ids, Detail::Full, None))
            .await
        {
            Ok(batch) => batch,
            Err(error) => {
                return self
                    .fetch_failed(Phase::ISSUES, run, project_id, used, claim, error)
                    .await
                    .map(Some);
            }
        };

        let written = self
            .write_batch(run, project_id, claim, &rows.ids, &batch)
            .await;
        match written {
            Ok(Wrote::Saved) => {
                // Issues read alone for being marked `alone` say nothing about batches.
                if !rows.alone {
                    store::grow_batch(self.pool, Phase::ISSUES, self.run_id, run.batch_size, used)
                        .await?;
                }
                // The unit that closed the last open row finishes the run.
                store::finish_run(self.pool, self.run_id).await?;
                Ok(Some(Unit::Done))
            }
            Ok(Wrote::Discarded) => Ok(Some(Unit::Again)),
            Err(WriteError::Refused(error)) => {
                store::release_claim(self.pool, Phase::ISSUES, self.run_id, claim, Charge::No)
                    .await?;
                Err(error)
            }
            Err(WriteError::Data(_)) if used > 1 => {
                tracing::warn!(
                    "The database refused a value in a batch of {used} issues of import run {}",
                    self.run_id
                );
                // Like after a failed read: nothing is charged, and the next batch is smaller.
                store::release_claim(self.pool, Phase::ISSUES, self.run_id, claim, Charge::No)
                    .await?;
                store::shrink_batch(self.pool, Phase::ISSUES, self.run_id, run.batch_size, used)
                    .await?;
                Ok(Some(Unit::Again))
            }
            Err(WriteError::Data(reason)) => {
                // Alone, the issue is the one: it fails with the reason, and the others go on.
                store::fail_claimed(self.pool, Phase::ISSUES, self.run_id, claim, reason).await?;
                Ok(Some(Unit::Done))
            }
            Err(WriteError::Failed(error)) => {
                tracing::error!(
                    "Writing a batch of import run {} failed: {error:?}",
                    self.run_id
                );
                // The claim expires by itself if even this fails.
                if let Err(release) =
                    store::release_claim(self.pool, Phase::ISSUES, self.run_id, claim, Charge::No)
                        .await
                {
                    tracing::error!(
                        "Giving back the claim of run {} failed: {release:?}",
                        self.run_id
                    );
                }
                self.database_failed = true;
                Ok(Some(Unit::Failed))
            }
        }
    }

    /// Makes the labels and writes the batch. Nothing is written when the lane no longer holds
    /// its rows.
    async fn write_batch(
        &self,
        run: &StepState,
        project_id: &str,
        claim: Uuid,
        claimed: &[String],
        batch: &FetchedBatch,
    ) -> Result<Wrote, WriteError> {
        let rows = store::claimed_rows(self.pool, Phase::ISSUES, self.run_id, claim).await?;
        if rows.len() != claimed.len() {
            return Ok(Wrote::Discarded);
        }
        let fates = decide(&rows, batch, project_id);
        let names: Vec<&str> = fates
            .iter()
            .filter_map(|fate| match fate {
                Fate::Write(issue) => Some(*issue),
                _ => None,
            })
            .flat_map(|issue| issue.item.labels.iter().map(String::as_str))
            .collect();
        // The labels are published in a short transaction of their own, which begins like the
        // write of the batch: a run that is no longer importing, or rows that are no longer this
        // lane's, make no label, and `cancel` answers before it or after it, never in between.
        let mut tx = self.pool.begin().await?;
        if !store::lock_claimed_issues(&mut tx, self.run_id, claim, claimed).await? {
            return Ok(Wrote::Discarded);
        }
        let labels = create_labels(&mut tx, run.workspace_id, &names).await?;
        tx.commit().await?;
        let members = import_people::workspace_members(self.pool, run.workspace_id).await?;
        write_issues(
            self.pool,
            Batch {
                run_id: self.run_id,
                claim,
                caller: self.caller,
                claimed,
                rows: &rows,
                fates: &fates,
                members: &members,
                reader: self.jira.reader(self.run_id),
            },
            labels,
        )
        .await
    }
}

/// The transaction: checks that the run is importing and the rows are the lane's, then writes
/// the issues in `seq` order and the outcome of every row, and commits.
async fn write_issues(
    pool: &PgPool,
    batch: Batch<'_>,
    mut labels: LabelCache,
) -> Result<Wrote, WriteError> {
    let mut tx = quiet::begin(pool).await?;
    // The run is shared and the lane's rows are locked, in `seq` order, before anything else. If
    // one is no longer this lane's (its claim ran out and another lane took it, or the run was
    // cancelled) nothing at all is written.
    if !store::lock_claimed_issues(&mut tx, batch.run_id, batch.claim, batch.claimed).await? {
        return Ok(Wrote::Discarded);
    }
    let settings: Settings = sqlx::query_as(
        "SELECT project_id, status_ids, source_id, started_by, import_attachments
         FROM import_runs WHERE id = $1",
    )
    .bind(batch.run_id)
    .fetch_one(&mut *tx)
    .await?;
    let Some(project_id) = settings.project_id else {
        return Ok(Wrote::Discarded);
    };
    // The project is shared for the whole transaction: it cannot be archived, nor a column
    // deleted (that changes the workflow of the project), while the batch is written.
    let archived: Option<bool> =
        sqlx::query_scalar("SELECT archived_at IS NOT NULL FROM projects WHERE id = $1 FOR SHARE")
            .bind(project_id)
            .fetch_optional(&mut *tx)
            .await?;
    match archived {
        None => return Ok(Wrote::Discarded),
        Some(true) => return Err(WriteError::Refused(store::archived_destination())),
        Some(false) => {}
    }
    let columns: HashSet<Uuid> =
        sqlx::query_scalar("SELECT id FROM issue_statuses WHERE project_id = $1")
            .bind(project_id)
            .fetch_all(&mut *tx)
            .await?
            .into_iter()
            .collect();
    let mapping: HashMap<String, Uuid> = settings
        .status_ids
        .clone()
        .map(serde_json::from_value)
        .transpose()
        .map_err(|error| {
            WriteError::Failed(AppError::Internal(format!("status mapping: {error}")))
        })?
        .unwrap_or_default();

    // Which column every issue goes to, decided before anything is written: a column that is
    // gone ends the unit and nothing is charged.
    let mut targets: HashMap<i32, Option<Uuid>> = HashMap::new();
    for (row, fate) in batch.rows.iter().zip(batch.fates) {
        let Fate::Write(issue) = fate else { continue };
        if issue.item.title.trim().is_empty() {
            continue;
        }
        match mapped_column(&mapping, &issue.item.status, row.status.as_deref()) {
            Some((column, _)) if columns.contains(&column) => {
                targets.insert(row.seq, Some(column));
            }
            Some((_, status)) => {
                return Err(WriteError::Refused(store::column_missing(format!(
                    "The column that the Jira status \"{}\" is mapped to no longer exists in \
                     the destination. Choose another column for it, then go on with the import.",
                    status_label(status)
                ))));
            }
            None => {
                targets.insert(row.seq, None);
            }
        }
    }

    // The issues the rows may update are locked before they are read, in one statement and in
    // id order.
    let source_id = settings.source_id.as_deref();
    let keys: Vec<&str> = batch
        .rows
        .iter()
        .zip(batch.fates)
        .filter_map(|(_, fate)| match fate {
            Fate::Write(issue) if !issue.item.title.trim().is_empty() => {
                Some(issue.item.external_id.trim())
            }
            _ => None,
        })
        .filter(|key| !key.is_empty())
        .collect();
    lock_matching_issues(&mut tx, project_id, source_id, &keys).await?;

    let index = MemberIndex::new(batch.members);
    let ctx = WriteContext {
        project_id,
        source_id,
        importer: settings.started_by.unwrap_or(batch.caller),
        members: &index,
    };
    let want_files = settings.import_attachments.unwrap_or(false);
    let mut outcomes: Vec<Outcome> = Vec::with_capacity(batch.rows.len());
    let mut retry: Vec<String> = Vec::new();
    for (row, fate) in batch.rows.iter().zip(batch.fates) {
        let issue = match fate {
            Fate::Skip(reason) => {
                outcomes.push(Outcome::skipped(row.seq, reason));
                continue;
            }
            Fate::Retry => {
                retry.push(row.source_id.clone());
                continue;
            }
            Fate::Write(issue) => issue,
        };
        let titled = !issue.item.title.trim().is_empty();
        let status_id = match targets.get(&row.seq) {
            Some(Some(column)) => *column,
            Some(None) => {
                outcomes.push(Outcome::failed(row.seq, NO_COLUMN));
                continue;
            }
            // Never used: a row without a title is skipped before any column is read.
            None => Uuid::nil(),
        };
        if titled
            && issue
                .item
                .labels
                .iter()
                .any(|name| name.trim().chars().count() > LABEL_MAX_CHARS)
        {
            outcomes.push(Outcome::failed(row.seq, LABEL_TOO_LONG));
            continue;
        }
        // One savepoint per issue. A label that was made inside it is not kept when it is
        // rolled back.
        let kept_labels = labels.clone();
        let mut savepoint = tx.begin().await?;
        let written = write_one(
            &mut savepoint,
            &ctx,
            &mut labels,
            row,
            issue,
            status_id,
            want_files,
        )
        .await;
        match written {
            Ok(outcome) => {
                savepoint.commit().await?;
                outcomes.push(outcome);
            }
            Err(error) => match data_reason(&error) {
                Some(reason) => {
                    savepoint.rollback().await?;
                    labels = kept_labels;
                    outcomes.push(Outcome::failed(row.seq, reason));
                }
                None => return Err(WriteError::Failed(error)),
            },
        }
    }
    // What the statements of the outcomes refuse for a reason of the data, they refuse for the
    // whole batch: the savepoints above cannot tell which issue it was.
    save_outcomes(&mut tx, &batch, &outcomes)
        .await
        .map_err(|error| match data_reason(&error) {
            Some(reason) => WriteError::Data(reason),
            None => WriteError::Failed(error),
        })?;
    if !retry.is_empty() {
        store::mark_retriable(
            &mut tx,
            Phase::ISSUES,
            batch.run_id,
            batch.claim,
            &retry,
            batch.claimed.len() == 1,
        )
        .await?;
    }
    // The objects of the removed files go once their rows are gone for good.
    let keys: Vec<String> = outcomes
        .into_iter()
        .flat_map(|outcome| outcome.removed_files.into_keys())
        .collect();
    commit_and_delete_copies(tx, keys).await?;
    Ok(Wrote::Saved)
}

/// Writes one issue and its embedded comments, inside the issue's savepoint.
async fn write_one(
    savepoint: &mut Transaction<'_, Postgres>,
    ctx: &WriteContext<'_>,
    labels: &mut LabelCache,
    row: &ClaimedRow,
    issue: &FetchedIssue,
    status_id: Uuid,
    want_files: bool,
) -> Result<Outcome, AppError> {
    let item = &issue.item;
    let titled = !item.title.trim().is_empty();
    let key = item.external_id.trim();
    // The row is matched to the issue it updates, if there is one.
    let known = if titled && !key.is_empty() && !key.contains('\0') {
        Some(find_existing(&mut *savepoint, ctx.project_id, ctx.source_id, key).await?)
    } else {
        None
    };
    // An issue that people archived is theirs now: it is neither updated nor given comments, and
    // the row is not matched to a new one. The issue is locked, so this cannot change under us.
    // (An issue of an unknown source is judged by the writer first.)
    if let Some(Some((matched, false))) = known {
        let archived: bool =
            sqlx::query_scalar("SELECT archived_at IS NOT NULL FROM issues WHERE id = $1")
                .bind(matched)
                .fetch_one(&mut **savepoint)
                .await?;
        if archived {
            return Ok(Outcome::skipped(row.seq, ARCHIVED));
        }
    }
    // A row that planned an update has no number to create with. If its issue is gone no number
    // is taken: the plan was made for the issues that existed when the import started.
    if titled && row.planned_number.is_none() && matches!(known, Some(None) | None) {
        return Ok(Outcome::failed(row.seq, REMOVED));
    }
    let write = WriteItem {
        item,
        status_id,
        number: row.planned_number,
        position: f64::from(row.seq) * 1000.0,
        known,
    };
    let (issue_id, state) = match import_item(&mut *savepoint, ctx, labels, &write).await? {
        Written::Skipped {
            reason,
            unknown_source,
        } => {
            return Ok(Outcome {
                unknown_source,
                ..Outcome::skipped(row.seq, reason)
            })
        }
        Written::Created(id) => (id, "created"),
        Written::Updated(id) => (id, "updated"),
    };
    let mut outcome = Outcome::new(row.seq, state);
    outcome.issue_id = Some(issue_id);
    match &issue.comments {
        EmbeddedComments::Complete(comments) => 'thread: {
            // The thread is written whole or not at all, and the files it restricts go with it.
            // When the database refuses that for its own sake the issue stays imported and the
            // thread is read again later.
            let mut inner = savepoint.begin().await?;
            match crate::domain::workspaces::jira_content::upsert_comments(
                &mut inner,
                issue_id,
                ctx.importer,
                ctx.members,
                comments,
            )
            .await
            {
                Ok(mut counts) => {
                    // The list of the files came with the issue, if Jira sent one.
                    outcome.removed_files = match remove_restricted_files(
                        &mut inner,
                        issue_id,
                        issue
                            .listed_files
                            .then_some(item.attachments.as_slice())
                            .as_slice(),
                        &mut counts,
                    )
                    .await
                    {
                        Ok(removed) => removed,
                        Err(error) if data_reason(&error).is_some() => {
                            inner.rollback().await?;
                            outcome.comments_state = "pending";
                            break 'thread;
                        }
                        Err(error) => return Err(error),
                    };
                    inner.commit().await?;
                    outcome.comments_state = "done";
                    outcome.restricted = i32::try_from(counts.restricted).unwrap_or(i32::MAX);
                    outcome.removed = i32::try_from(counts.removed).unwrap_or(i32::MAX);
                    outcome.empty = i32::try_from(counts.empty).unwrap_or(i32::MAX);
                    outcome.comment_files = Some(comment_files(&counts).to_string());
                }
                Err(error) if data_reason(&error).is_some() => {
                    inner.rollback().await?;
                    outcome.comments_state = "pending";
                }
                Err(error) => return Err(error),
            }
        }
        EmbeddedComments::NeedsFetch => outcome.comments_state = "pending",
        EmbeddedComments::NotRequested => {}
    }
    if want_files {
        outcome.files = item
            .attachments
            .iter()
            .enumerate()
            .map(|(position, file)| FileRow {
                seq: row.seq,
                id: clean(&file.id),
                position: i32::try_from(position).unwrap_or(i32::MAX),
                filename: clean(&file.filename),
                size: file.size.max(0),
                mime_type: file.mime_type.as_deref().map(clean),
            })
            .collect();
    }
    Ok(outcome)
}

/// What the comments say about files, in the shape the comments request gives it.
///
/// The names come from Jira's text and go into a `jsonb` column, which cannot hold a NUL character:
/// they are cleaned of it, like everything else the run derives from Jira.
pub(super) fn comment_files(counts: &CommentCounts) -> Value {
    let cleaned =
        |names: &[String]| -> Vec<String> { names.iter().map(|name| clean(name)).collect() };
    json!({
        "restricted_files": cleaned(&counts.restricted_files),
        "restricted_files_also_public": cleaned(&counts.restricted_files_also_public),
        "restricted_unnamed": counts.restricted_unnamed,
        "public_files": cleaned(&counts.public_files),
    })
}

/// Writes the outcome of every row and the file rows of the issues that were written. Files are
/// recorded once: a row that is imported again repeats nothing.
async fn save_outcomes(
    tx: &mut Transaction<'_, Postgres>,
    batch: &Batch<'_>,
    outcomes: &[Outcome],
) -> Result<(), AppError> {
    if !outcomes.is_empty() {
        let seqs: Vec<i32> = outcomes.iter().map(|o| o.seq).collect();
        let states: Vec<&str> = outcomes.iter().map(|o| o.state).collect();
        let issues: Vec<Option<Uuid>> = outcomes.iter().map(|o| o.issue_id).collect();
        let reasons: Vec<Option<&str>> = outcomes.iter().map(|o| o.reason.as_deref()).collect();
        let unknown: Vec<bool> = outcomes.iter().map(|o| o.unknown_source).collect();
        let comments: Vec<&str> = outcomes.iter().map(|o| o.comments_state).collect();
        let restricted: Vec<i32> = outcomes.iter().map(|o| o.restricted).collect();
        let removed: Vec<i32> = outcomes.iter().map(|o| o.removed).collect();
        let empty: Vec<i32> = outcomes.iter().map(|o| o.empty).collect();
        let files: Vec<Option<&str>> = outcomes
            .iter()
            .map(|o| o.comment_files.as_deref())
            .collect();
        sqlx::query(
            "UPDATE import_run_issues r
             SET state = u.state, issue_id = u.issue_id, reason = u.reason,
                 unknown_source = u.unknown, comments_state = u.comments_state,
                 thread_phase = r.thread_phase OR u.comments_state = 'pending',
                 restricted_comments = u.restricted, removed_comments = u.removed,
                 empty_comments = u.empty, comment_files = u.files::jsonb,
                 comments_reader = CASE WHEN u.files IS NOT NULL THEN $13 END,
                 attempts = 0, attempted_at = NULL, alone = false,
                 claim = NULL, claimed_until = NULL
             FROM unnest($3::int[], $4::text[], $5::uuid[], $6::text[], $7::bool[], $8::text[],
                         $9::int[], $10::text[], $11::int[], $12::int[])
                  AS u(seq, state, issue_id, reason, unknown, comments_state, restricted, files,
                       removed, empty)
             WHERE r.run_id = $1 AND r.claim = $2 AND r.state = 'pending' AND r.seq = u.seq",
        )
        .bind(batch.run_id)
        .bind(batch.claim)
        .bind(&seqs)
        .bind(&states)
        .bind(&issues)
        .bind(&reasons)
        .bind(&unknown)
        .bind(&comments)
        .bind(&restricted)
        .bind(&files)
        .bind(&removed)
        .bind(&empty)
        .bind(&batch.reader)
        .execute(&mut **tx)
        .await?;
    }
    let files: Vec<&FileRow> = outcomes.iter().flat_map(|o| o.files.iter()).collect();
    if !files.is_empty() {
        let seqs: Vec<i32> = files.iter().map(|f| f.seq).collect();
        let ids: Vec<&str> = files.iter().map(|f| f.id.as_str()).collect();
        let positions: Vec<i32> = files.iter().map(|f| f.position).collect();
        let names: Vec<&str> = files.iter().map(|f| f.filename.as_str()).collect();
        let sizes: Vec<i64> = files.iter().map(|f| f.size).collect();
        let types: Vec<Option<&str>> = files.iter().map(|f| f.mime_type.as_deref()).collect();
        sqlx::query(
            "INSERT INTO import_run_files
                 (run_id, seq, source_file_id, position, filename, size, mime_type)
             SELECT $1, t.seq, t.id, t.position, t.filename, t.size, t.mime_type
             FROM unnest($2::int[], $3::text[], $4::int[], $5::text[], $6::bigint[], $7::text[])
                  AS t(seq, id, position, filename, size, mime_type)
             ORDER BY t.seq, t.position
             ON CONFLICT DO NOTHING",
        )
        .bind(batch.run_id)
        .bind(&seqs)
        .bind(&ids)
        .bind(&positions)
        .bind(&names)
        .bind(&sizes)
        .bind(&types)
        .execute(&mut **tx)
        .await?;
    }
    for outcome in outcomes {
        record_removed_files(tx, batch.run_id, outcome.seq, &outcome.removed_files).await?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::workspaces::sync::SyncIssueItem;
    use std::borrow::Cow;

    /// A database error with the given SQLSTATE and constraint.
    #[derive(Debug)]
    struct Refusal {
        code: &'static str,
        constraint: Option<&'static str>,
    }

    impl std::fmt::Display for Refusal {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            write!(f, "refused {}", self.code)
        }
    }

    impl std::error::Error for Refusal {}

    impl sqlx::error::DatabaseError for Refusal {
        fn message(&self) -> &str {
            "refused"
        }
        fn code(&self) -> Option<Cow<'_, str>> {
            Some(Cow::Borrowed(self.code))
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
        fn constraint(&self) -> Option<&str> {
            self.constraint
        }
        fn kind(&self) -> sqlx::error::ErrorKind {
            sqlx::error::ErrorKind::Other
        }
    }

    fn refused(code: &'static str, constraint: Option<&'static str>) -> AppError {
        AppError::DatabaseError(sqlx::Error::Database(Box::new(Refusal {
            code,
            constraint,
        })))
    }

    #[test]
    fn only_constraint_data_and_workflow_errors_are_the_issues_own() {
        assert_eq!(
            own_reason(&refused("23514", Some("issue_transition"))),
            Some(TRANSITION)
        );
        assert_eq!(own_reason(&refused("23505", None)), Some(NUMBER_TAKEN));
        for code in ["22001", "22021", "22P02", "22003"] {
            assert_eq!(
                own_reason(&refused(code, None)),
                Some(VALUE_REFUSED),
                "{code}"
            );
        }
        for code in ["23503", "23502", "23514", "P0001"] {
            assert_eq!(own_reason(&refused(code, None)), Some(REFUSED), "{code}");
        }
    }

    #[test]
    fn a_value_too_large_for_an_index_is_refused_for_the_issue_but_is_no_constraint_error() {
        assert_eq!(own_reason(&refused("54000", None)), None);
        assert_eq!(data_reason(&refused("54000", None)), Some(VALUE_REFUSED));
        assert_eq!(data_reason(&refused("22021", None)), Some(VALUE_REFUSED));
        assert_eq!(data_reason(&refused("40P01", None)), None);
        assert_eq!(
            data_reason(&AppError::DatabaseError(sqlx::Error::PoolTimedOut)),
            None
        );
    }

    #[test]
    fn a_deadlock_a_lost_connection_or_a_timeout_is_not_the_issues_own() {
        for code in [
            "40P01", "40001", "55P03", "57014", "57P01", "08006", "08003", "53100", "53300",
            "25P02", "XX000",
        ] {
            assert_eq!(own_reason(&refused(code, None)), None, "{code}");
        }
        assert_eq!(
            own_reason(&AppError::DatabaseError(sqlx::Error::PoolTimedOut)),
            None
        );
        assert_eq!(
            own_reason(&AppError::DatabaseError(sqlx::Error::PoolClosed)),
            None
        );
        assert_eq!(
            own_reason(&AppError::DatabaseError(sqlx::Error::Io(
                std::io::ErrorKind::ConnectionReset.into()
            ))),
            None
        );
        assert_eq!(own_reason(&AppError::Internal("x".into())), None);
        assert_eq!(own_reason(&AppError::Conflict("x".into())), None);
    }

    #[test]
    fn the_names_of_files_in_the_comments_are_kept_without_a_nul_character() {
        let counts = CommentCounts {
            restricted_files: vec!["se\u{0}cret.png".into()],
            restricted_files_also_public: vec!["a\u{0}.png".into()],
            public_files: vec!["\u{0}b.png".into()],
            ..CommentCounts::default()
        };
        assert_eq!(
            comment_files(&counts),
            json!({
                "restricted_files": ["secret.png"],
                "restricted_files_also_public": ["a.png"],
                "restricted_unnamed": false,
                "public_files": ["b.png"],
            })
        );
    }

    #[test]
    fn the_status_read_now_wins_when_it_is_mapped() {
        let (todo, done) = (Uuid::new_v4(), Uuid::new_v4());
        let mapping: HashMap<String, Uuid> =
            [("To Do".to_string(), todo), ("Done".to_string(), done)]
                .into_iter()
                .collect();
        assert_eq!(
            mapped_column(&mapping, "Done", Some("To Do")),
            Some((done, "Done"))
        );
        assert_eq!(
            mapped_column(&mapping, "New", Some("To Do")),
            Some((todo, "To Do"))
        );
        assert_eq!(mapped_column(&mapping, "New", Some("Newer")), None);
        assert_eq!(mapped_column(&mapping, "New", None), None);
        assert_eq!(status_label("  "), "(No Jira status)");
        assert_eq!(status_label("Done"), "Done");
    }

    fn fetched(id: &str, key: &str, project: Option<&str>) -> FetchedIssue {
        FetchedIssue {
            listed_files: true,
            source_id: id.to_string(),
            item: SyncIssueItem {
                external_id: key.to_string(),
                title: "Title".into(),
                description: None,
                issue_type: "task".into(),
                priority: "medium".into(),
                status: "To Do".into(),
                labels: Vec::new(),
                reporter: None,
                assignee: None,
                attachments: Vec::new(),
                sprint_ids: None,
            },
            project_id: project.map(str::to_string),
            comments: EmbeddedComments::NotRequested,
            comment_authors: Vec::new(),
            sprints: Vec::new(),
        }
    }

    fn row(seq: i32, id: &str, key: &str) -> ClaimedRow {
        ClaimedRow {
            seq,
            source_id: id.to_string(),
            key: Some(key.to_string()),
            status: Some("To Do".into()),
            planned_number: Some(seq),
        }
    }

    #[test]
    fn what_changed_in_jira_since_the_scan_decides_what_a_row_becomes() {
        let batch = FetchedBatch {
            issues: vec![
                fetched("1", "KEY-1", Some("10000")),
                fetched("3", "KEY-3", Some("10001")),
                fetched("4", "KEY-4", None),
                fetched("5", "KEY-50", Some("10000")),
            ],
            retriable: vec!["6".to_string()],
        };
        let rows = [
            row(1, "1", "KEY-1"),
            row(2, "2", "KEY-2"),
            row(3, "3", "KEY-3"),
            row(4, "4", "KEY-4"),
            row(5, "5", "KEY-5"),
            row(6, "6", "KEY-6"),
        ];
        let fates = decide(&rows, &batch, "10000");
        assert!(matches!(fates[0], Fate::Write(issue) if issue.source_id == "1"));
        assert!(matches!(fates[1], Fate::Skip(reason) if reason == NO_LONGER_IN_JIRA));
        assert!(matches!(fates[2], Fate::Skip(reason) if reason == MOVED_IN_JIRA));
        assert!(matches!(fates[3], Fate::Skip(reason) if reason == PROJECT_UNKNOWN));
        assert!(matches!(fates[4], Fate::Skip(reason) if reason == MOVED_IN_JIRA));
        assert!(matches!(fates[5], Fate::Retry));
    }
}
