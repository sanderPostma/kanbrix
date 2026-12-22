//! Database access for import runs.

use crate::common::error::{AppError, IMPORT_COLUMN_MISSING, IMPORT_PROJECT_ARCHIVED};
use crate::domain::workspaces::jira_source::Detail;
use crate::domain::workspaces::jira_sprints::{SprintStatus, SyncSprint};
use chrono::{DateTime, Utc};
use serde_json::{json, Value};
use sqlx::PgPool;
use std::collections::{BTreeMap, HashMap, HashSet};
use uuid::Uuid;

/// Runs of a workspace that finished or were cancelled longer ago than this are
/// deleted when a new run is created, so no cleanup job is needed.
const KEEP_FINISHED_DAYS: i32 = 30;

/// Most runs the list answers with.
const LIST_LIMIT: i64 = 50;

/// Sample issues shown on the review page.
const SAMPLE_SIZE: i64 = 10;

macro_rules! run_columns {
    () => {
        "id, workspace_id, created_by, started_by, provider, source_id, base_url, api_version,
         source_project_id, source_project_key, source_project_name, status, list_cursor,
         estimated_total, batch_size, project_id, status_ids, keep_source_ids,
         import_attachments, import_sprints, sprints_state, sprints_reason, sprints_imported,
         prepare_error, sprint_field, sprint_field_known, created_at, finished_at"
    };
}

/// One row of `import_runs`. It holds no token and no login email: no column can. An issue of a
/// run remembers which account read its comments, as a hash of the run and the email.
#[derive(Debug, sqlx::FromRow)]
pub struct ImportRun {
    pub id: Uuid,
    pub workspace_id: Uuid,
    pub created_by: Option<Uuid>,
    pub started_by: Option<Uuid>,
    pub provider: String,
    pub source_id: Option<String>,
    pub base_url: Option<String>,
    pub api_version: Option<i16>,
    pub source_project_id: Option<String>,
    pub source_project_key: String,
    pub source_project_name: String,
    pub status: String,
    pub list_cursor: Option<String>,
    pub estimated_total: Option<i32>,
    pub batch_size: i16,
    pub project_id: Option<Uuid>,
    pub status_ids: Option<Value>,
    pub keep_source_ids: Option<bool>,
    pub import_attachments: Option<bool>,
    pub import_sprints: Option<bool>,
    /// `none`, `pending`, `done`, `failed` or `skipped`; decided when the import starts, and
    /// settled by the step.
    pub sprints_state: String,
    /// Why the sprints are skipped or failed, or why they are not known.
    pub sprints_reason: Option<String>,
    /// How many sprints were imported.
    pub sprints_imported: i32,
    pub prepare_error: Option<String>,
    /// The id of the site's sprint field. `None` with `sprint_field_known`: the site has none.
    pub sprint_field: Option<String>,
    /// Whether the lookup of the sprint field worked. Without it the scan asks for no sprints.
    pub sprint_field_known: bool,
    pub created_at: DateTime<Utc>,
    pub finished_at: Option<DateTime<Utc>>,
}

/// What a new run is created from.
#[derive(Debug)]
pub struct NewRun {
    pub provider: String,
    pub source_id: String,
    pub base_url: String,
    pub api_version: i16,
    pub source_project_id: Option<String>,
    pub source_project_key: String,
    pub source_project_name: String,
    pub estimated_total: Option<i32>,
    /// The sprint field of the site, `None` when it has none or the lookup failed.
    pub sprint_field: Option<String>,
    pub sprint_field_known: bool,
}

/// The run, if it belongs to the workspace; a run of another workspace is 404.
pub(crate) async fn load_run(pool: &PgPool, ws: Uuid, run_id: Uuid) -> Result<ImportRun, AppError> {
    sqlx::query_as(concat!(
        "SELECT ",
        run_columns!(),
        " FROM import_runs WHERE id = $1 AND workspace_id = $2"
    ))
    .bind(run_id)
    .bind(ws)
    .fetch_optional(pool)
    .await?
    .ok_or_else(|| AppError::NotFound("Import run not found".into()))
}

/// The run with this id, whatever its workspace: for callers that were given the workspace's
/// run by a route already.
pub(crate) async fn run_by_id(pool: &PgPool, run_id: Uuid) -> Result<ImportRun, AppError> {
    sqlx::query_as(concat!(
        "SELECT ",
        run_columns!(),
        " FROM import_runs WHERE id = $1"
    ))
    .bind(run_id)
    .fetch_optional(pool)
    .await?
    .ok_or_else(|| AppError::NotFound("Import run not found".into()))
}

/// Locks the run `FOR UPDATE` and reads it, unless another transaction holds any lock on it:
/// then `None`, without waiting. A start that finds the run locked knows a plan is under way.
pub(crate) async fn lock_run_unless_busy(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    run_id: Uuid,
) -> Result<Option<ImportRun>, sqlx::Error> {
    sqlx::query_as(concat!(
        "SELECT ",
        run_columns!(),
        " FROM import_runs WHERE id = $1 FOR UPDATE SKIP LOCKED"
    ))
    .bind(run_id)
    .fetch_optional(&mut **tx)
    .await
}

/// The 409 for the destination of an import that was archived: the import goes on when it is
/// restored, or it is stopped.
pub(crate) fn archived_destination() -> AppError {
    AppError::CodedConflict(
        IMPORT_PROJECT_ARCHIVED,
        "The destination project was archived. Restore it to go on with the import, or stop the \
         import."
            .into(),
    )
}

/// The 409 for a column of the mapping that the destination no longer has, with the sentence that
/// tells a person which one.
pub(crate) fn column_missing(message: String) -> AppError {
    AppError::CodedConflict(IMPORT_COLUMN_MISSING, message)
}

// A change of a run waits at most two seconds for a lock on it: lanes and other changes hold it
// for milliseconds, a plan that numbers all issues for much longer.
/// The 409 for a run that stayed locked for longer than that.
const LOCKED: &str =
    "The import is busy being prepared and cannot be changed yet. Try again in a moment.";

/// Locks the run `FOR UPDATE`, waiting at most `LOCK_WAIT` for the transaction that holds it:
/// 409 after that. `None` when the run does not exist. The wait limit is lifted again for the
/// rest of the transaction.
pub(crate) async fn lock_run_briefly(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    ws: Uuid,
    run_id: Uuid,
) -> Result<Option<ImportRun>, AppError> {
    sqlx::query("SET LOCAL lock_timeout = '2s'")
        .execute(&mut **tx)
        .await?;
    let run = sqlx::query_as(concat!(
        "SELECT ",
        run_columns!(),
        " FROM import_runs WHERE id = $1 AND workspace_id = $2 FOR UPDATE"
    ))
    .bind(run_id)
    .bind(ws)
    .fetch_optional(&mut **tx)
    .await
    .map_err(lock_refused)?;
    sqlx::query("SET LOCAL lock_timeout = 0")
        .execute(&mut **tx)
        .await?;
    Ok(run)
}

/// An error of a locking statement: the 409 when the lock was not granted in time.
fn lock_refused(error: sqlx::Error) -> AppError {
    match &error {
        sqlx::Error::Database(db) if db.code().as_deref() == Some("55P03") => {
            AppError::Conflict(LOCKED.into())
        }
        _ => AppError::from(error),
    }
}

/// Stores a new run in `listing` and deletes the workspace's runs that ended
/// more than 30 days ago (by `finished_at`), in one transaction.
pub async fn insert_run(
    pool: &PgPool,
    ws: Uuid,
    user: Uuid,
    new: &NewRun,
) -> Result<ImportRun, AppError> {
    if new.source_id.is_empty() || new.source_id.len() > 1024 {
        return Err(AppError::BadRequest(
            "The Jira site address is too long".into(),
        ));
    }
    let mut tx = pool.begin().await?;
    sqlx::query(
        "DELETE FROM import_runs
         WHERE workspace_id = $1 AND status IN ('finished', 'cancelled')
           AND finished_at < now() - make_interval(days => $2)",
    )
    .bind(ws)
    .bind(KEEP_FINISHED_DAYS)
    .execute(&mut *tx)
    .await?;
    let run = sqlx::query_as(concat!(
        "INSERT INTO import_runs (workspace_id, created_by, provider, source_id, base_url,
             api_version, source_project_id, source_project_key, source_project_name,
             status, estimated_total, sprint_field, sprint_field_known)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, 'listing', $10, $11, $12)
         RETURNING ",
        run_columns!()
    ))
    .bind(ws)
    .bind(user)
    .bind(&new.provider)
    .bind(&new.source_id)
    .bind(&new.base_url)
    .bind(new.api_version)
    .bind(&new.source_project_id)
    .bind(&new.source_project_key)
    .bind(&new.source_project_name)
    .bind(new.estimated_total)
    .bind(&new.sprint_field)
    .bind(new.sprint_field_known)
    .fetch_one(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(run)
}

/// Cancels an unfinished run. Everything imported stays, and so do the numbers a start planned (the
/// counter does not go back); the people rows go in the same transaction. A cancelled run is returned
/// as it is; a finished one is 409, and so is one whose plan is under way.
pub async fn cancel_run(pool: &PgPool, ws: Uuid, run_id: Uuid) -> Result<ImportRun, AppError> {
    let mut tx = pool.begin().await?;
    // A lane or another cancel holds the run for milliseconds. A start that plans the numbers
    // holds it for the whole plan: waiting for that would hang the request, so it is refused.
    let status = lock_run_briefly(&mut tx, ws, run_id)
        .await?
        .map(|run| run.status);
    match status.as_deref() {
        None => return Err(AppError::NotFound("Import run not found".into())),
        Some("finished") => {
            return Err(AppError::Conflict(
                "This import has finished and cannot be cancelled".into(),
            ))
        }
        Some("cancelled") => {}
        Some(_) => {
            // Lock order: the run (held), its issues by seq, its files, its people.
            // A lane that is still reading finds its claim gone and writes nothing. What the
            // issues kept about files in restricted comments goes with the people.
            sqlx::query(
                "WITH mine AS (
                     SELECT seq FROM import_run_issues
                     WHERE run_id = $1 AND (claim IS NOT NULL OR comment_files IS NOT NULL)
                     ORDER BY seq FOR UPDATE)
                 UPDATE import_run_issues i
                 SET claim = NULL, claimed_until = NULL, comment_files = NULL,
                     comments_reader = NULL
                 FROM mine WHERE i.run_id = $1 AND i.seq = mine.seq",
            )
            .bind(run_id)
            .execute(&mut *tx)
            .await?;
            sqlx::query(
                "WITH mine AS (
                     SELECT seq, source_file_id FROM import_run_files
                     WHERE run_id = $1 AND claim IS NOT NULL
                     ORDER BY seq, source_file_id FOR UPDATE)
                 UPDATE import_run_files f SET claim = NULL, claimed_until = NULL
                 FROM mine
                 WHERE f.run_id = $1 AND f.seq = mine.seq AND f.source_file_id = mine.source_file_id",
            )
            .bind(run_id)
            .execute(&mut *tx)
            .await?;
            sqlx::query("DELETE FROM import_run_people WHERE run_id = $1")
                .bind(run_id)
                .execute(&mut *tx)
                .await?;
            sqlx::query(
                "UPDATE import_runs SET status = 'cancelled', finished_at = now(),
                     list_claim = NULL, list_claimed_until = NULL
                 WHERE id = $1",
            )
            .bind(run_id)
            .execute(&mut *tx)
            .await?;
        }
    }
    let run = sqlx::query_as(concat!(
        "SELECT ",
        run_columns!(),
        " FROM import_runs WHERE id = $1"
    ))
    .bind(run_id)
    .fetch_one(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(run)
}

/// The workspace's runs, at most 50, newest first: an open run by when it was created, one that
/// finished or was cancelled by when it ended. Only the workspace is looked up in an index; its
/// runs are few (ended ones are deleted after some weeks), so they are sorted.
pub async fn list_runs(
    pool: &PgPool,
    ws: Uuid,
    open_only: bool,
) -> Result<Vec<ImportRun>, AppError> {
    Ok(sqlx::query_as(concat!(
        "SELECT ",
        run_columns!(),
        " FROM import_runs
         WHERE workspace_id = $1 AND (NOT $2 OR status NOT IN ('finished', 'cancelled'))
         ORDER BY COALESCE(finished_at, created_at) DESC, id DESC LIMIT $3"
    ))
    .bind(ws)
    .bind(open_only)
    .bind(LIST_LIMIT)
    .fetch_all(pool)
    .await?)
}

#[derive(Default)]
struct IssueCounts {
    pending: i64,
    created: i64,
    updated: i64,
    skipped: i64,
    failed: i64,
    scanned: i64,
    unknown_source: i64,
    comments_pending: i64,
    comments_failed: i64,
    /// Issues whose thread goes to the thread phase, done or not.
    comments_threads: i64,
    restricted: i64,
    removed: i64,
    attachment_count: i64,
    attachment_bytes: i64,
    /// Scanned issues (not skipped, not failed) whose sprints the scan could not read.
    unknown_sprints: i64,
    /// Scanned issues (the same ones) that Jira says are in no sprint at all.
    empty_sprints: i64,
    statuses: Vec<(String, i64)>,
}

impl IssueCounts {
    fn total(&self) -> i64 {
        self.pending + self.created + self.updated + self.skipped + self.failed
    }
}

type IssueGroup = (
    Uuid,
    Option<String>,
    Option<String>,
    i32,
    i64,
    i64,
    i64,
    i64,
    i64,
    i64,
    i64,
    i64,
    i64,
    i64,
    i64,
    i64,
);

/// A sample issue: run, key, title, type and source status.
type SampleRow = (
    Uuid,
    Option<String>,
    Option<String>,
    Option<String>,
    Option<String>,
);

/// The counts of the runs, one grouped query per table.
async fn issue_counts(pool: &PgPool, ids: &[Uuid]) -> Result<HashMap<Uuid, IssueCounts>, AppError> {
    // Two grouping sets in one pass: per state (all the counters) and per source
    // status (the status list). `GROUPING(state)` is 1 on the second kind.
    let groups: Vec<IssueGroup> = sqlx::query_as(
        "SELECT run_id, state, source_status, GROUPING(state),
                count(*),
                count(*) FILTER (WHERE external_id IS NOT NULL),
                count(*) FILTER (WHERE unknown_source),
                count(*) FILTER (WHERE comments_state = 'pending'),
                count(*) FILTER (WHERE comments_state = 'failed'),
                count(*) FILTER (WHERE comments_state IN ('pending', 'failed') OR thread_phase),
                COALESCE(sum(restricted_comments), 0)::bigint,
                COALESCE(sum(removed_comments), 0)::bigint,
                COALESCE(sum(attachment_count), 0)::bigint,
                LEAST(COALESCE(sum(attachment_bytes), 0), 9223372036854775807)::bigint,
                count(*) FILTER (WHERE sprint_ids IS NULL),
                count(*) FILTER (WHERE cardinality(sprint_ids) = 0)
         FROM import_run_issues WHERE run_id = ANY($1)
         GROUP BY GROUPING SETS ((run_id, state), (run_id, source_status))",
    )
    .bind(ids)
    .fetch_all(pool)
    .await?;
    let mut by_run: HashMap<Uuid, IssueCounts> = HashMap::new();
    for (
        run,
        state,
        source_status,
        by_status,
        n,
        scanned,
        unknown,
        c_pending,
        c_failed,
        c_threads,
        restricted,
        removed,
        att_n,
        att_b,
        no_sprint_ids,
        empty_sprint_ids,
    ) in groups
    {
        let counts = by_run.entry(run).or_default();
        if by_status == 1 {
            if let Some(name) = source_status {
                counts.statuses.push((name, n));
            }
            continue;
        }
        match state.as_deref() {
            Some("listed" | "pending") => counts.pending += n,
            Some("created") => counts.created += n,
            Some("updated") => counts.updated += n,
            Some("skipped") => counts.skipped += n,
            Some("failed") => counts.failed += n,
            _ => {}
        }
        counts.scanned += scanned;
        counts.unknown_source += unknown;
        counts.comments_pending += c_pending;
        counts.comments_failed += c_failed;
        counts.comments_threads += c_threads;
        counts.restricted += restricted;
        counts.removed += removed;
        counts.attachment_count += att_n;
        // The sizes are what Jira says they are: the sum stops at the largest number, here as in
        // the statement.
        counts.attachment_bytes = counts.attachment_bytes.saturating_add(att_b);
        // Only an issue that was scanned and not given up on can have unknown sprints.
        if matches!(state.as_deref(), Some("pending" | "created" | "updated")) {
            counts.unknown_sprints += no_sprint_ids;
            counts.empty_sprints += empty_sprint_ids;
        }
    }
    for counts in by_run.values_mut() {
        counts
            .statuses
            .sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    }
    Ok(by_run)
}

/// The JSON of a run, for runs in the order given. Fields of the phases after the
/// scan (comments, files, destination, options) are present with their empty
/// values. Nothing here reads a description, a comment, a token or an email.
pub async fn run_json(pool: &PgPool, runs: &[ImportRun]) -> Result<Vec<Value>, AppError> {
    if runs.is_empty() {
        return Ok(Vec::new());
    }
    let ids: Vec<Uuid> = runs.iter().map(|run| run.id).collect();
    let mut issues = issue_counts(pool, &ids).await?;

    let files: Vec<(Uuid, String, i64, i64)> = sqlx::query_as(
        "SELECT run_id, state, count(*), count(DISTINCT seq) FROM import_run_files
         WHERE run_id = ANY($1) GROUP BY run_id, state",
    )
    .bind(&ids)
    .fetch_all(pool)
    .await?;
    let mut file_counts: HashMap<(Uuid, String), i64> = HashMap::new();
    let mut failed_issues: HashMap<Uuid, i64> = HashMap::new();
    for (run, state, n, issues_of) in files {
        if state == "failed" {
            failed_issues.insert(run, issues_of);
        }
        file_counts.insert((run, state), n);
    }

    // Read through the index of the collisions, so the rows without one cost nothing.
    let collisions: Vec<(Uuid, i64)> = sqlx::query_as(
        "SELECT run_id, count(*) FROM import_run_issues
         WHERE run_id = ANY($1) AND requested_number IS NOT NULL AND state = 'created'
         GROUP BY run_id",
    )
    .bind(&ids)
    .fetch_all(pool)
    .await?;
    let collisions: HashMap<Uuid, i64> = collisions.into_iter().collect();

    let sprint_rows: Vec<(Uuid, String, i64)> = sqlx::query_as(
        "SELECT run_id, status, count(*) FROM import_run_sprints
         WHERE run_id = ANY($1) GROUP BY run_id, status",
    )
    .bind(&ids)
    .fetch_all(pool)
    .await?;
    let sprint_counts: HashMap<(Uuid, String), i64> = sprint_rows
        .into_iter()
        .map(|(run, status, n)| ((run, status), n))
        .collect();

    let sample_rows: Vec<SampleRow> = sqlx::query_as(
        "SELECT r.id, s.external_id, s.title, s.issue_type, s.source_status
             FROM unnest($1::uuid[]) AS r(id)
             CROSS JOIN LATERAL (
                 SELECT external_id, title, issue_type, source_status, seq
                 FROM import_run_issues
                 WHERE run_id = r.id AND external_id IS NOT NULL
                 ORDER BY seq LIMIT $2
             ) s
             ORDER BY r.id, s.seq",
    )
    .bind(&ids)
    .bind(SAMPLE_SIZE)
    .fetch_all(pool)
    .await?;
    let mut samples: HashMap<Uuid, Vec<Value>> = HashMap::new();
    for (run, external_id, title, issue_type, status) in sample_rows {
        samples.entry(run).or_default().push(json!({
            "external_id": external_id, "title": title, "issue_type": issue_type, "status": status,
        }));
    }

    let user_ids: Vec<Uuid> = runs
        .iter()
        .flat_map(|run| [run.created_by, run.started_by])
        .flatten()
        .collect();
    let names: HashMap<Uuid, String> =
        sqlx::query_as::<_, (Uuid, String)>("SELECT id, name FROM users WHERE id = ANY($1)")
            .bind(&user_ids)
            .fetch_all(pool)
            .await?
            .into_iter()
            .collect();
    let project_ids: Vec<Uuid> = runs.iter().filter_map(|run| run.project_id).collect();
    let keys: HashMap<Uuid, String> = sqlx::query_as::<_, (Uuid, String)>(
        "SELECT id, project_key FROM projects WHERE id = ANY($1)",
    )
    .bind(&project_ids)
    .fetch_all(pool)
    .await?
    .into_iter()
    .collect();

    // Counted apart from the other counts of the issues, over the rows that have any.
    let removed_files: HashMap<Uuid, i64> = sqlx::query_as(
        "SELECT run_id, sum(cardinality(removed_files))::bigint FROM import_run_issues
         WHERE run_id = ANY($1) AND removed_files <> '{}' GROUP BY run_id",
    )
    .bind(&ids)
    .fetch_all(pool)
    .await?
    .into_iter()
    .collect();

    Ok(runs
        .iter()
        .map(|run| {
            let counts = issues.remove(&run.id).unwrap_or_default();
            let listing = run.status == "listing";
            let file = |state: &str| file_counts.get(&(run.id, state.to_string())).copied().unwrap_or(0);
            let sprints = |status: &str| {
                sprint_counts
                    .get(&(run.id, status.to_string()))
                    .copied()
                    .unwrap_or(0)
            };
            let total = if listing {
                run.estimated_total.map(i64::from)
            } else {
                Some(counts.total())
            };
            json!({
                "id": run.id,
                "provider": run.provider,
                "status": run.status,
                "source": {
                    "id": run.source_id,
                    "base_url": run.base_url,
                    "project_key": run.source_project_key,
                    "project_name": run.source_project_name,
                },
                "content_copy": run.api_version == Some(3),
                "created_by_name": run.created_by.and_then(|id| names.get(&id)),
                // Who started the import last; null before the start, or when that user is gone.
                "started_by_name": run.started_by.and_then(|id| names.get(&id)),
                "created_at": run.created_at,
                // When the run finished or was cancelled; null while it is open.
                "finished_at": run.finished_at,
                "total": total,
                "total_is_estimate": listing,
                "scanned": counts.scanned,
                "issues": {
                    "pending": counts.pending,
                    "created": counts.created,
                    "updated": counts.updated,
                    "skipped": counts.skipped,
                    "failed": counts.failed,
                },
                "unknown_source_count": counts.unknown_source,
                "comments": {
                    "pending_issues": counts.comments_pending,
                    // The issues whose thread goes to the thread phase, done or not.
                    "total_issues": counts.comments_threads,
                    "restricted": counts.restricted,
                    // Copies that were deleted because Jira no longer returns the comment.
                    "removed": counts.removed,
                    "failed_issues": counts.comments_failed,
                },
                "files": {
                    "pending": file("pending"),
                    // A file that the issue had already, from an earlier import, counts as copied:
                    // it is on the issue, and its placeholders are linked.
                    "copied": file("done"),
                    "failed": file("failed"),
                    // The issues that have a failed file, not the files.
                    "failed_issues": failed_issues.get(&run.id).copied().unwrap_or(0),
                    "left_out": file("left_out"),
                    // Copies of earlier imports that were removed because restricted comments
                    // may embed them now.
                    "removed": removed_files.get(&run.id).copied().unwrap_or(0),
                },
                // The status of Jira and the column it goes to, once the import has started.
                "mapping": run.project_id.and(run.status_ids.clone()),
                "statuses": counts.statuses.iter()
                    .map(|(name, count)| json!({"name": name, "count": count}))
                    .collect::<Vec<_>>(),
                "attachments": {"count": counts.attachment_count, "bytes": counts.attachment_bytes},
                "sample": samples.remove(&run.id).unwrap_or_default(),
                "destination": run.project_id.map(|project_id| json!({
                    "project_id": project_id,
                    "project_key": keys.get(&project_id),
                })),
                "options": (run.keep_source_ids.is_some() || run.import_attachments.is_some()).then(|| json!({
                    "keep_source_ids": run.keep_source_ids.unwrap_or(false),
                    "import_attachments": run.import_attachments.unwrap_or(false),
                    "import_sprints": run.import_sprints.unwrap_or(false),
                })),
                "number_collision_count": collisions.get(&run.id).copied().unwrap_or(0),
                "sprints": {
                    "known": run.sprint_field_known,
                    "active": sprints("active"),
                    "planned": sprints("planned"),
                    "completed": sprints("completed"),
                    // Issues whose sprints are not known, so that they keep their sprint:
                    // the field was missing or unreadable, or a sprint could not be stored.
                    // A site without the field has nothing to be unknown about.
                    "unknown_issues": if run.sprint_field.is_some() { counts.unknown_sprints } else { 0 },
                    // Issues that Jira says are in no sprint at all, out of the same ones: the
                    // import takes them out of a sprint they were imported into before.
                    "empty_issues": if run.sprint_field.is_some() { counts.empty_sprints } else { 0 },
                    "state": run.sprints_state,
                    "reason": run.sprints_reason,
                    "imported": run.sprints_imported,
                },
            })
        })
        .collect())
}

// ---- the step: listing and scanning ----------------------------------------------

/// Why an issue is `skipped` when Jira does not return it.
pub(crate) const NO_LONGER_IN_JIRA: &str = "No longer in Jira, or not visible to this account";

/// Why an issue is `skipped` when Jira says it is in another project now.
pub(crate) const MOVED_IN_JIRA: &str = "Moved in Jira";

/// Why a thread or a file is `failed` when its issue was moved after it was imported.
pub(crate) const MOVED_SINCE: &str = "The issue is in another Jira project now";

/// Why an issue is `skipped` when Jira does not say which project it is in.
pub(crate) const PROJECT_UNKNOWN: &str = "Jira did not say which project this issue belongs to";

/// Why an issue is `failed` when Jira could not read it three times.
pub(crate) const UNREADABLE: &str = "Jira could not read this issue after three attempts";

/// Why an issue is `failed` when a person of it has an account id of more than
/// `MAX_ACCOUNT_ID_BYTES`.
pub(crate) const ACCOUNT_ID_TOO_LONG: &str =
    "Jira gave a person of this issue an account id that is too long for Kanbrix";

/// The longest account id a run stores, in bytes. Jira's have at most 128 characters. The id is in
/// the key of the people of a run, and an index refuses values of some thousand bytes; cut off, two
/// ids could become one.
pub(crate) const MAX_ACCOUNT_ID_BYTES: usize = 255;

/// Why a thread is `failed` when Jira could not deliver it three times.
pub(crate) const THREAD_UNDELIVERED: &str = "Jira could not deliver all comments of this issue";

/// An issue fails after this many attempts: reads of it alone that failed for its own sake.
const MAX_ATTEMPTS: i16 = 3;

/// Most issues one read asks for, and the largest `batch_size`.
const MAX_BATCH_SIZE: i16 = 100;

/// The part of a run that a step decides on.
#[derive(Clone, Debug, sqlx::FromRow)]
pub(crate) struct StepState {
    pub workspace_id: Uuid,
    pub status: String,
    pub source_id: Option<String>,
    pub source_project_id: Option<String>,
    pub batch_size: i16,
    /// The sprint field to ask for; `None` when the site has none or it is not known.
    pub sprint_field: Option<String>,
    /// What the import does with the sprints: `pending` until the unit for them has run.
    pub sprints_state: String,
}

pub(crate) async fn step_state(pool: &PgPool, run_id: Uuid) -> Result<StepState, AppError> {
    sqlx::query_as(
        "SELECT workspace_id, status, source_id, source_project_id, batch_size, sprint_field,
                sprints_state
         FROM import_runs WHERE id = $1",
    )
    .bind(run_id)
    .fetch_optional(pool)
    .await?
    .ok_or_else(|| AppError::NotFound("Import run not found".into()))
}

/// The Jira id of an issue of this run that was read successfully before (and not one this lane
/// holds), to find out whether issues can be read at all. It is picked at random, so that one that
/// cannot be read any more does not decide every probe: the next such issue from a random `seq`
/// between the first and the last of them. A plain read, no lock.
pub(crate) async fn scanned_reference(
    pool: &PgPool,
    run_id: Uuid,
    claim: Uuid,
) -> Result<Option<String>, AppError> {
    const READ: &str = "run_id = $1 AND state IN ('pending', 'created', 'updated')
                        AND source_issue_id IS NOT NULL AND claim IS DISTINCT FROM $2";
    let sql = format!(
        "SELECT source_issue_id FROM import_run_issues
         WHERE {READ} AND seq >= (
             SELECT first + floor(random() * (last - first + 1))::int
             FROM (SELECT (SELECT seq FROM import_run_issues WHERE {READ}
                           ORDER BY seq LIMIT 1) AS first,
                          (SELECT seq FROM import_run_issues WHERE {READ}
                           ORDER BY seq DESC LIMIT 1) AS last) AS ends)
         ORDER BY seq LIMIT 1"
    );
    Ok(sqlx::query_scalar(sqlx::AssertSqlSafe(sql))
        .bind(run_id)
        .bind(claim)
        .fetch_optional(pool)
        .await?)
}

/// What became of a page or a batch that was ready to be written.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Written {
    Saved,
    /// The run changed meanwhile (cancelled, or another lane was faster): nothing was written.
    Discarded,
}

/// What a lane that took the listing lease starts from.
#[derive(Debug, sqlx::FromRow)]
pub(crate) struct ListingStart {
    pub cursor: Option<String>,
    pub source_project_id: Option<String>,
}

/// Takes the run's listing lease for `ttl`: one conditional `UPDATE`, no
/// transaction. It succeeds only for a listing run whose lease is free or has
/// expired, and answers the cursor as it is under the lease. `None` means no
/// lease: the run is not listing, or another lane holds it.
pub(crate) async fn acquire_listing(
    pool: &PgPool,
    run_id: Uuid,
    lease: Uuid,
    ttl: std::time::Duration,
) -> Result<Option<ListingStart>, AppError> {
    Ok(sqlx::query_as(
        "UPDATE import_runs
         SET list_claim = $2, list_claimed_until = now() + make_interval(secs => $3::float8)
         WHERE id = $1 AND status = 'listing'
           AND (list_claim IS NULL OR list_claimed_until < now())
         RETURNING list_cursor AS cursor, source_project_id",
    )
    .bind(run_id)
    .bind(lease)
    .bind(ttl.as_secs_f64())
    .fetch_optional(pool)
    .await?)
}

/// Gives the lease back, if it is still this lane's.
pub(crate) async fn release_listing(
    pool: &PgPool,
    run_id: Uuid,
    lease: Uuid,
) -> Result<(), AppError> {
    sqlx::query(
        "UPDATE import_runs SET list_claim = NULL, list_claimed_until = NULL
         WHERE id = $1 AND list_claim = $2",
    )
    .bind(run_id)
    .bind(lease)
    .execute(pool)
    .await?;
    Ok(())
}

/// Writes one page of issue ids and moves the cursor, but only if the run is
/// still listing, its cursor is still the one the page was read with, and the
/// lane still holds an unexpired lease. The commit gives the lease back.
/// The last page (`next` is `None`) moves the run to `scanning`, or straight to
/// `ready` when the project has no issues.
///
/// Ids the run already knows are left out before `seq` is assigned, so `seq`
/// continues in listing order without gaps.
pub(crate) async fn write_listing_page(
    pool: &PgPool,
    run_id: Uuid,
    lease: Uuid,
    read_cursor: Option<&str>,
    ids: &[String],
    next: Option<&str>,
) -> Result<Written, AppError> {
    let mut tx = pool.begin().await?;
    // The lock serialises writers of one run and keeps `cancel` out until we commit.
    let current: Option<bool> = sqlx::query_scalar(
        "SELECT status = 'listing' AND list_cursor IS NOT DISTINCT FROM $2
                AND list_claim = $3 AND list_claimed_until > now()
         FROM import_runs WHERE id = $1 FOR UPDATE",
    )
    .bind(run_id)
    .bind(read_cursor)
    .bind(lease)
    .fetch_optional(&mut *tx)
    .await?;
    if current != Some(true) {
        return Ok(Written::Discarded);
    }
    sqlx::query(
        "INSERT INTO import_run_issues (run_id, seq, source_issue_id)
         SELECT $1, (base.top + row_number() OVER (ORDER BY fresh.position))::int, fresh.id
         FROM (
             SELECT t.id, min(t.position) AS position
             FROM unnest($2::text[]) WITH ORDINALITY AS t(id, position)
             WHERE NOT EXISTS (
                 SELECT 1 FROM import_run_issues known
                 WHERE known.run_id = $1 AND known.source_issue_id = t.id)
             GROUP BY t.id
         ) fresh
         CROSS JOIN (SELECT COALESCE(max(seq), 0) AS top FROM import_run_issues WHERE run_id = $1) base
         ON CONFLICT DO NOTHING",
    )
    .bind(run_id)
    .bind(ids)
    .execute(&mut *tx)
    .await?;
    match next {
        Some(cursor) => {
            sqlx::query(
                "UPDATE import_runs SET list_cursor = $2, list_claim = NULL, list_claimed_until = NULL
                 WHERE id = $1",
            )
            .bind(run_id)
            .bind(cursor)
            .execute(&mut *tx)
            .await?;
        }
        None => {
            sqlx::query(
                "UPDATE import_runs SET list_cursor = NULL, list_claim = NULL, list_claimed_until = NULL,
                     status = CASE WHEN EXISTS (SELECT 1 FROM import_run_issues WHERE run_id = $1)
                                   THEN 'scanning' ELSE 'ready' END
                 WHERE id = $1",
            )
            .bind(run_id)
            .execute(&mut *tx)
            .await?;
        }
    }
    tx.commit().await?;
    Ok(Written::Saved)
}

/// Forgets a page cursor Jira no longer accepts, so the listing starts again,
/// and gives the lease back. Only if the lane still holds an unexpired lease and
/// the cursor is still the one that was refused.
pub(crate) async fn clear_cursor(
    pool: &PgPool,
    run_id: Uuid,
    lease: Uuid,
    refused: &str,
) -> Result<(), AppError> {
    sqlx::query(
        "UPDATE import_runs
         SET list_cursor = NULL, list_claim = NULL, list_claimed_until = NULL
         WHERE id = $1 AND status = 'listing' AND list_cursor = $2
           AND list_claim = $3 AND list_claimed_until > now()",
    )
    .bind(run_id)
    .bind(refused)
    .bind(lease)
    .execute(pool)
    .await?;
    Ok(())
}

/// What a lane works on: the status the run must have, and the state of the rows it takes.
/// The scan and the import of issues claim, release, charge and size their reads by the same
/// code, each with its own phase.
#[derive(Clone, Copy, Debug)]
pub struct Phase {
    /// The run's status while the phase works; nothing is claimed or written in any other.
    pub run_status: &'static str,
    /// The column that holds the state of the unit of work: `state`, or `comments_state` for
    /// a thread.
    pub state_column: &'static str,
    /// The value of that column while the unit is open.
    pub row_state: &'static str,
    /// The column that holds why a unit failed.
    pub reason_column: &'static str,
    /// Why a unit fails when Jira could not read it three times.
    pub unreadable: &'static str,
    /// What a step reports as its phase.
    pub name: &'static str,
    /// Whether reading an issue of the run shows that the phase's own reads work. It does for the
    /// scan and the import of issues, which read issues; it says nothing of the endpoint of a
    /// thread, so there an attempt is charged with the spacing whatever the probe shows.
    pub reads_prove: bool,
    /// How much of an issue the probe reads: what the phase itself reads of one, because Jira may
    /// be unable to give some field of any issue while the others can be read.
    pub probe: Detail,
}

impl Phase {
    /// Reading the issues without their descriptions.
    pub const SCAN: Phase = Phase {
        run_status: "scanning",
        state_column: "state",
        row_state: "listed",
        reason_column: "reason",
        unreadable: UNREADABLE,
        name: "scanning",
        reads_prove: true,
        probe: Detail::Scan,
    };
    /// Reading the issues in full and writing them.
    pub const ISSUES: Phase = Phase {
        run_status: "importing",
        state_column: "state",
        row_state: "pending",
        reason_column: "reason",
        unreadable: UNREADABLE,
        name: "issues",
        reads_prove: true,
        probe: Detail::Full,
    };
    /// Reading the whole thread of an imported issue.
    pub const COMMENTS: Phase = Phase {
        run_status: "importing",
        state_column: "comments_state",
        row_state: "pending",
        reason_column: "comments_error",
        unreadable: THREAD_UNDELIVERED,
        name: "comments",
        reads_prove: false,
        probe: Detail::Scan,
    };
}

/// The rows one lane claimed for a read.
#[derive(Debug)]
pub struct ScanClaim {
    /// The Jira ids, in `seq` order. Empty when nothing could be claimed.
    pub ids: Vec<String>,
    /// The one row was claimed because it must be read by itself (`alone`), not
    /// because the batch happened to be one issue.
    pub alone: bool,
}

/// Claims up to `count` open issues of the phase, in order, that nobody holds and that are
/// not marked `alone`; when there are none, one `alone` issue. The claim is committed before
/// the caller talks to Jira.
///
/// The transaction first takes `FOR SHARE` on the run and requires the phase's status: after
/// `cancel` has committed, nothing is claimed. Rows are taken with `SKIP LOCKED`, so the
/// claim never waits for a row lock.
pub async fn claim_rows(
    pool: &PgPool,
    phase: Phase,
    run_id: Uuid,
    claim: Uuid,
    count: i64,
    ttl: std::time::Duration,
) -> Result<ScanClaim, AppError> {
    let mut tx = pool.begin().await?;
    if !share_run(&mut tx, phase, run_id).await? {
        return Ok(ScanClaim {
            ids: Vec::new(),
            alone: false,
        });
    }
    let mut alone = false;
    let mut rows = take_rows(&mut tx, phase, run_id, claim, ttl, false, count).await?;
    if rows.is_empty() {
        alone = true;
        rows = take_rows(&mut tx, phase, run_id, claim, ttl, true, 1).await?;
    }
    tx.commit().await?;
    rows.sort_unstable_by_key(|row| row.0);
    Ok(ScanClaim {
        ids: rows.into_iter().map(|row| row.1).collect(),
        alone,
    })
}

/// Takes `FOR SHARE` on the run: `cancel` (which takes it `FOR UPDATE`) cannot
/// commit while the caller's transaction is open. True when the run has the phase's status.
pub(crate) async fn share_run(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    phase: Phase,
    run_id: Uuid,
) -> Result<bool, AppError> {
    let status: Option<String> =
        sqlx::query_scalar("SELECT status FROM import_runs WHERE id = $1 FOR SHARE")
            .bind(run_id)
            .fetch_optional(&mut **tx)
            .await?;
    Ok(status.as_deref() == Some(phase.run_status))
}

/// Locks the issue rows of a batch that carry this claim (state `pending`), in `seq` order, in a
/// transaction that holds the run `FOR SHARE` (see `share_run`). True when the run is importing
/// and every one of `claimed` is still the lane's own. A lane that is told no writes nothing.
pub(crate) async fn lock_claimed_issues(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    run_id: Uuid,
    claim: Uuid,
    claimed: &[String],
) -> Result<bool, AppError> {
    if !share_run(tx, Phase::ISSUES, run_id).await? {
        return Ok(false);
    }
    let ours: Vec<i32> = sqlx::query_scalar(
        "SELECT seq FROM import_run_issues
         WHERE run_id = $1 AND claim = $2 AND state = 'pending' AND source_issue_id = ANY($3)
         ORDER BY seq FOR UPDATE",
    )
    .bind(run_id)
    .bind(claim)
    .bind(claimed)
    .fetch_all(&mut **tx)
    .await?;
    Ok(ours.len() == claimed.len())
}

/// What a write of the files of one issue must still be true of at the moment it is committed:
/// the run is importing, and the file rows of the issue that the writer claimed are still its
/// own. `begin` is the transaction of such a write: it takes the run `FOR SHARE` (so `cancel`,
/// which needs it `FOR UPDATE`, answers before the write begins or after it has committed, never
/// in between), then the claimed rows `FOR UPDATE` in the order of the files, and only then the
/// project and the issue, as every write of a run does.
#[derive(Clone, Copy, Debug)]
pub struct FileGuard {
    pub run_id: Uuid,
    pub claim: Uuid,
    /// The issue the files belong to, by the `seq` of its row.
    pub seq: i32,
}

impl FileGuard {
    /// The transaction, or `ImportStopped` when the run is not importing or no file of the issue
    /// carries the claim any more (it ran out and another lane took the file, or `cancel` cleared
    /// it). Nothing was written then.
    pub async fn begin(
        &self,
        pool: &PgPool,
    ) -> Result<sqlx::Transaction<'static, sqlx::Postgres>, AppError> {
        let mut tx = crate::common::quiet::begin(pool).await?;
        if !share_run(&mut tx, Phase::ISSUES, self.run_id).await? {
            return Err(AppError::ImportStopped);
        }
        let held: Vec<String> = sqlx::query_scalar(
            "SELECT source_file_id FROM import_run_files
             WHERE run_id = $1 AND claim = $2 AND seq = $3 AND state = 'pending'
             ORDER BY source_file_id FOR UPDATE",
        )
        .bind(self.run_id)
        .bind(self.claim)
        .bind(self.seq)
        .fetch_all(&mut *tx)
        .await?;
        if held.is_empty() {
            return Err(AppError::ImportStopped);
        }
        Ok(tx)
    }
}

async fn take_rows(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    phase: Phase,
    run_id: Uuid,
    claim: Uuid,
    ttl: std::time::Duration,
    alone: bool,
    limit: i64,
) -> Result<Vec<(i32, String)>, AppError> {
    // The rows are chosen in a statement of their own that is run once (`MATERIALIZED`): in the
    // form `WHERE (..) IN (SELECT .. LIMIT n FOR UPDATE SKIP LOCKED)` the choice may be made again
    // for every row that the update looks at, and more rows than `n` are claimed.
    // The state comes from the phase's constants, never from a request.
    let sql = format!(
        "WITH next AS MATERIALIZED (
             SELECT run_id, seq FROM import_run_issues
             WHERE run_id = $1 AND {} = '{}' AND source_issue_id IS NOT NULL
               AND alone = $5 AND (claimed_until IS NULL OR claimed_until < now())
             ORDER BY seq LIMIT $4
             FOR UPDATE SKIP LOCKED)
         UPDATE import_run_issues i
         SET claim = $2, claimed_until = now() + make_interval(secs => $3::float8)
         FROM next
         WHERE i.run_id = next.run_id AND i.seq = next.seq
         RETURNING i.seq, i.source_issue_id",
        phase.state_column, phase.row_state
    );
    Ok(sqlx::query_as(sqlx::AssertSqlSafe(sql))
        .bind(run_id)
        .bind(claim)
        .bind(ttl.as_secs_f64())
        .bind(limit)
        .bind(alone)
        .fetch_all(&mut **tx)
        .await?)
}

/// What a handled read error costs the issue that was read alone.
#[derive(Clone, Copy, Debug)]
pub(crate) enum Charge {
    /// Nothing: the trouble is not the issue's.
    No,
    /// An attempt, at once: Jira shows that reading works.
    Now,
    /// An attempt, unless one was charged less than this long ago: only the project call
    /// shows that Jira is up, so an outage cannot be told from the issue's own trouble.
    Spaced(std::time::Duration),
}

/// Gives back a claim after a handled error, and counts an attempt as `charge` says. A
/// charged issue is read alone from now on and fails on the third attempt; the answer is true
/// when a row failed on this one. Nothing happens unless the run is still `scanning` (`cancel`
/// has cleared the claims otherwise); the transaction takes `FOR SHARE` on the run, then the rows
/// by `seq`.
pub(crate) async fn release_claim(
    pool: &PgPool,
    phase: Phase,
    run_id: Uuid,
    claim: Uuid,
    charge: Charge,
) -> Result<bool, AppError> {
    let mut tx = pool.begin().await?;
    if !share_run(&mut tx, phase, run_id).await? {
        return Ok(false);
    }
    // `spacing` is NULL when an attempt is charged at once.
    let (charged, spacing) = match charge {
        Charge::No => (false, None),
        Charge::Now => (true, None),
        Charge::Spaced(spacing) => (true, Some(spacing.as_secs_f64())),
    };
    let sql = format!(
        "WITH mine AS (
             SELECT seq, ($3 AND ($6::float8 IS NULL OR attempted_at IS NULL
                                  OR attempted_at <= now() - make_interval(secs => $6::float8)))
                         AS charged
             FROM import_run_issues
             WHERE run_id = $1 AND claim = $2 AND {state} = '{open}' ORDER BY seq FOR UPDATE)
         UPDATE import_run_issues i
         SET claim = NULL, claimed_until = NULL,
             attempts = i.attempts + mine.charged::int::smallint,
             attempted_at = CASE WHEN mine.charged THEN now() ELSE i.attempted_at END,
             alone = i.alone OR mine.charged,
             {state} = CASE WHEN i.attempts + mine.charged::int >= $4 THEN 'failed' ELSE i.{state} END,
             {reason} = CASE WHEN i.attempts + mine.charged::int >= $4 THEN $5 ELSE i.{reason} END
         FROM mine WHERE i.run_id = $1 AND i.seq = mine.seq
         RETURNING i.{state}",
        state = phase.state_column,
        open = phase.row_state,
        reason = phase.reason_column
    );
    let states: Vec<String> = sqlx::query_scalar(sqlx::AssertSqlSafe(sql))
        .bind(run_id)
        .bind(claim)
        .bind(charged)
        .bind(MAX_ATTEMPTS)
        .bind(phase.unreadable)
        .bind(spacing)
        .fetch_all(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(states.iter().any(|state| state == "failed"))
}

/// Fails the open row that carries this claim, with a reason for people, in a transaction that
/// holds the run `FOR SHARE` and requires the phase's status. False when the run is not in that
/// status or the row is no longer the lane's own: nothing was written.
pub(crate) async fn fail_claimed(
    pool: &PgPool,
    phase: Phase,
    run_id: Uuid,
    claim: Uuid,
    reason: &str,
) -> Result<bool, AppError> {
    let mut tx = pool.begin().await?;
    if !share_run(&mut tx, phase, run_id).await? {
        return Ok(false);
    }
    let sql = format!(
        "UPDATE import_run_issues
         SET {state} = 'failed', {reason} = $3, claim = NULL, claimed_until = NULL
         WHERE run_id = $1 AND claim = $2 AND {state} = '{open}'",
        state = phase.state_column,
        open = phase.row_state,
        reason = phase.reason_column
    );
    let failed = sqlx::query(sqlx::AssertSqlSafe(sql))
        .bind(run_id)
        .bind(claim)
        .bind(reason)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(failed.rows_affected() > 0)
}

/// Whether the run still has the phase's status and some open issue still carries this claim:
/// a lane that is not told so by this has been cancelled or taken over, and must not call Jira
/// for it.
pub(crate) async fn claim_is_ours(
    pool: &PgPool,
    phase: Phase,
    run_id: Uuid,
    claim: Uuid,
) -> Result<bool, AppError> {
    let sql = format!(
        "SELECT EXISTS (
             SELECT 1 FROM import_run_issues i JOIN import_runs r ON r.id = i.run_id
             WHERE i.run_id = $1 AND i.claim = $2 AND i.{} = '{}'
               AND r.status = '{}')",
        phase.state_column, phase.row_state, phase.run_status
    );
    Ok(sqlx::query_scalar(sqlx::AssertSqlSafe(sql))
        .bind(run_id)
        .bind(claim)
        .fetch_one(pool)
        .await?)
}

/// How many issues still wait for the phase, and how many of them another lane holds or, with
/// `resting`, were charged an attempt less than that long ago and so cannot be claimed yet (the
/// claim of the threads leaves them alone for the spacing). Nothing waits in a run that has
/// another status (cancelled meanwhile).
pub(crate) async fn backlog(
    pool: &PgPool,
    phase: Phase,
    run_id: Uuid,
    resting: Option<std::time::Duration>,
) -> Result<(i64, i64), AppError> {
    let sql = format!(
        "SELECT count(*),
                count(*) FILTER (WHERE claimed_until >= now()
                                 OR ($2::float8 IS NOT NULL
                                     AND attempted_at > now() - make_interval(secs => $2::float8)))
         FROM import_run_issues
         WHERE run_id = $1 AND {} = '{}' AND source_issue_id IS NOT NULL
           AND EXISTS (SELECT 1 FROM import_runs WHERE id = $1 AND status = '{}')",
        phase.state_column, phase.row_state, phase.run_status
    );
    Ok(sqlx::query_as(sqlx::AssertSqlSafe(sql))
        .bind(run_id)
        .bind(resting.map(|spacing| spacing.as_secs_f64()))
        .fetch_one(pool)
        .await?)
}

/// Moves a scanning run to `ready` once no issue waits for a scan. Failed and
/// skipped issues do not keep it open, and neither does a row with no Jira id
/// (the claim cannot take it either).
pub(crate) async fn finish_scan(pool: &PgPool, run_id: Uuid) -> Result<bool, AppError> {
    Ok(sqlx::query(
        "UPDATE import_runs SET status = 'ready'
         WHERE id = $1 AND status = 'scanning'
           AND NOT EXISTS (SELECT 1 FROM import_run_issues
                           WHERE run_id = $1 AND state = 'listed' AND source_issue_id IS NOT NULL)",
    )
    .bind(run_id)
    .execute(pool)
    .await?
    .rows_affected()
        > 0)
}

/// Halves the batch size after a failed batch of `used` issues (more than one),
/// down to 1. Only while the run has the phase's status and its size is still the one the
/// lane claimed with: another lane has halved it already otherwise.
pub(crate) async fn shrink_batch(
    pool: &PgPool,
    phase: Phase,
    run_id: Uuid,
    claimed_with: i16,
    used: i16,
) -> Result<(), AppError> {
    sqlx::query(
        "UPDATE import_runs SET batch_size = LEAST(batch_size, GREATEST(1, $3::smallint / 2))
         WHERE id = $1 AND status = $4 AND batch_size = $2",
    )
    .bind(run_id)
    .bind(claimed_with)
    .bind(used)
    .bind(phase.run_status)
    .execute(pool)
    .await?;
    Ok(())
}

/// Doubles the batch size after a full batch went through, up to 100. At 100, or
/// after a batch that was not full, no statement runs at all.
pub(crate) async fn grow_batch(
    pool: &PgPool,
    phase: Phase,
    run_id: Uuid,
    claimed_with: i16,
    used: i16,
) -> Result<(), AppError> {
    if claimed_with >= MAX_BATCH_SIZE || used < claimed_with {
        return Ok(());
    }
    sqlx::query(
        "UPDATE import_runs SET batch_size = LEAST($3::smallint, $2::smallint * 2)
         WHERE id = $1 AND status = $4 AND batch_size = $2",
    )
    .bind(run_id)
    .bind(claimed_with)
    .bind(MAX_BATCH_SIZE)
    .bind(phase.run_status)
    .execute(pool)
    .await?;
    Ok(())
}

/// One scanned issue, as the run keeps it. No description, no comment.
#[derive(Debug)]
pub(crate) struct ScannedIssue {
    pub source_id: String,
    pub key: String,
    pub title: String,
    pub issue_type: String,
    pub status: String,
    pub attachment_count: i32,
    pub attachment_bytes: i64,
    /// Every sprint of the issue; `None` when the sprint field was missing or unreadable, or
    /// named a sprint the run cannot store, so that the issue keeps its sprint.
    pub sprint_ids: Option<Vec<String>>,
    /// The definitions the issue gave of its sprints, those that can be stored.
    pub sprints: Vec<SyncSprint>,
}

/// A person seen in a batch. Several sightings of one account are merged by the caller.
#[derive(Debug)]
pub(crate) struct ScannedPerson {
    pub account_id: String,
    pub display_name: String,
    pub email: Option<String>,
}

/// What one lane learned from Jira about the issues it claimed.
#[derive(Debug)]
pub(crate) struct ScanResult {
    pub issues: Vec<ScannedIssue>,
    /// Ids Jira could not read right now.
    pub retriable: Vec<String>,
    /// Ids of issues that are in another project now: nothing of them is kept.
    pub moved: Vec<String>,
    /// Ids of issues for which Jira did not say the project: nothing of them is kept either.
    pub unplaced: Vec<String>,
    /// Ids of issues with a person whose account id is too long: nothing of them is kept.
    pub unstorable: Vec<String>,
    /// Sorted by `account_id`, so parallel lanes lock people rows in the same order.
    pub people: Vec<ScannedPerson>,
}

/// Writes a scan result in one transaction: people, sprints, then issues. Only rows that
/// still carry `claim` are touched, and only while the run is `scanning`
/// (`FOR SHARE` keeps `cancel` out until the commit). Issues Jira did not return
/// become `skipped`, and one whose people cannot be stored becomes `failed`. A
/// retriable issue goes back to open: when `claimed` was
/// more than one issue it is marked `alone` and nothing is counted; when it was
/// read alone, one attempt is.
pub(crate) async fn write_scan(
    pool: &PgPool,
    run_id: Uuid,
    claim: Uuid,
    claimed: &[String],
    result: &ScanResult,
) -> Result<Written, AppError> {
    let mut tx = pool.begin().await?;
    if !share_run(&mut tx, Phase::SCAN, run_id).await? {
        return Ok(Written::Discarded);
    }
    // The rows this lane claimed, locked in `seq` order. If one is no longer
    // ours (the claim expired and another lane took it, or `cancel` cleared it),
    // this lane is stale: it writes nothing at all, people included.
    let ours: Vec<(i32, String)> = sqlx::query_as(
        "SELECT seq, source_issue_id FROM import_run_issues
         WHERE run_id = $1 AND claim = $2 AND state = 'listed' AND source_issue_id = ANY($3)
         ORDER BY seq FOR UPDATE",
    )
    .bind(run_id)
    .bind(claim)
    .bind(claimed)
    .fetch_all(&mut *tx)
    .await?;
    if ours.len() != claimed.len() {
        return Ok(Written::Discarded);
    }
    if !result.people.is_empty() {
        let ids: Vec<&str> = result
            .people
            .iter()
            .map(|p| p.account_id.as_str())
            .collect();
        let names: Vec<&str> = result
            .people
            .iter()
            .map(|p| p.display_name.as_str())
            .collect();
        let emails: Vec<Option<&str>> = result.people.iter().map(|p| p.email.as_deref()).collect();
        // A later sighting with an email fills a missing one; nothing is ever
        // erased. The rows come in `account_id` order, which is the lock order.
        sqlx::query(
            "INSERT INTO import_run_people (run_id, account_id, display_name, email)
             SELECT $1, t.account_id, t.display_name, t.email
             FROM unnest($2::text[], $3::text[], $4::text[]) AS t(account_id, display_name, email)
             ORDER BY t.account_id
             ON CONFLICT (run_id, account_id) DO UPDATE
             SET email = COALESCE(import_run_people.email, EXCLUDED.email),
                 display_name = CASE WHEN import_run_people.display_name = ''
                                     THEN EXCLUDED.display_name
                                     ELSE import_run_people.display_name END
             WHERE (import_run_people.email IS NULL AND EXCLUDED.email IS NOT NULL)
                OR (import_run_people.display_name = '' AND EXCLUDED.display_name <> '')",
        )
        .bind(run_id)
        .bind(&ids)
        .bind(&names)
        .bind(&emails)
        .execute(&mut *tx)
        .await?;
    }
    // A sprint is stored once, as the issue of the lowest seq that names it gave it: whatever
    // lane commits last, a lower seq replaces a later one and a later one never replaces it.
    let seq_of: HashMap<&str, i32> = ours
        .iter()
        .map(|(seq, source_id)| (source_id.as_str(), *seq))
        .collect();
    let mut sprints: BTreeMap<&str, (i32, &SyncSprint)> = BTreeMap::new();
    for issue in &result.issues {
        let Some(&seq) = seq_of.get(issue.source_id.as_str()) else {
            continue;
        };
        for sprint in &issue.sprints {
            let best = sprints
                .entry(sprint.external_id.as_str())
                .or_insert((seq, sprint));
            if seq < best.0 {
                *best = (seq, sprint);
            }
        }
    }
    if !sprints.is_empty() {
        // The map is in `external_id` order, bytewise as `COLLATE "C"`: the lock order.
        let status = |sprint: &SyncSprint| match sprint.status {
            SprintStatus::Planned => "planned",
            SprintStatus::Active => "active",
            SprintStatus::Completed => "completed",
        };
        let ids: Vec<&str> = sprints.keys().copied().collect();
        let names: Vec<&str> = sprints.values().map(|(_, s)| s.name.as_str()).collect();
        let goals: Vec<Option<&str>> = sprints.values().map(|(_, s)| s.goal.as_deref()).collect();
        let statuses: Vec<&str> = sprints.values().map(|(_, s)| status(s)).collect();
        let starts: Vec<Option<DateTime<Utc>>> =
            sprints.values().map(|(_, s)| s.start_date).collect();
        let ends: Vec<Option<DateTime<Utc>>> = sprints.values().map(|(_, s)| s.end_date).collect();
        let seqs: Vec<i32> = sprints.values().map(|(seq, _)| *seq).collect();
        sqlx::query(
            "INSERT INTO import_run_sprints
                 (run_id, external_id, name, goal, status, start_date, end_date, seq)
             SELECT $1, t.external_id, t.name, t.goal, t.status, t.start_date, t.end_date, t.seq
             FROM unnest($2::text[], $3::text[], $4::text[], $5::text[], $6::timestamptz[],
                         $7::timestamptz[], $8::int[])
                  AS t(external_id, name, goal, status, start_date, end_date, seq)
             ORDER BY t.external_id COLLATE \"C\"
             ON CONFLICT (run_id, external_id) DO UPDATE
             SET name = EXCLUDED.name, goal = EXCLUDED.goal, status = EXCLUDED.status,
                 start_date = EXCLUDED.start_date, end_date = EXCLUDED.end_date,
                 seq = EXCLUDED.seq
             WHERE EXCLUDED.seq <= import_run_sprints.seq",
        )
        .bind(run_id)
        .bind(&ids)
        .bind(&names)
        .bind(&goals)
        .bind(&statuses)
        .bind(&starts)
        .bind(&ends)
        .bind(&seqs)
        .execute(&mut *tx)
        .await?;
    }
    if !result.issues.is_empty() {
        let source: Vec<&str> = result.issues.iter().map(|i| i.source_id.as_str()).collect();
        let keys: Vec<&str> = result.issues.iter().map(|i| i.key.as_str()).collect();
        let titles: Vec<&str> = result.issues.iter().map(|i| i.title.as_str()).collect();
        let types: Vec<&str> = result
            .issues
            .iter()
            .map(|i| i.issue_type.as_str())
            .collect();
        let statuses: Vec<&str> = result.issues.iter().map(|i| i.status.as_str()).collect();
        let counts: Vec<i32> = result.issues.iter().map(|i| i.attachment_count).collect();
        let bytes: Vec<i64> = result.issues.iter().map(|i| i.attachment_bytes).collect();
        // One JSON list of sprint ids per issue: arrays of different lengths do not make one
        // array. NULL stays NULL.
        let sprint_ids: Vec<Option<String>> = result
            .issues
            .iter()
            .map(|i| i.sprint_ids.as_ref().map(|ids| json!(ids).to_string()))
            .collect();
        sqlx::query(
            "UPDATE import_run_issues r
             SET external_id = u.key, title = u.title, issue_type = u.issue_type,
                 source_status = u.status, attachment_count = u.attachments,
                 attachment_bytes = u.bytes, state = 'pending', attempts = 0, attempted_at = NULL,
                 alone = false,
                 sprint_ids = CASE WHEN u.sprint_ids IS NULL THEN NULL
                                   ELSE ARRAY(SELECT jsonb_array_elements_text(u.sprint_ids::jsonb))
                              END,
                 claim = NULL, claimed_until = NULL
             FROM unnest($3::text[], $4::text[], $5::text[], $6::text[], $7::text[], $8::int[],
                         $9::bigint[], $10::text[])
                  AS u(source_id, key, title, issue_type, status, attachments, bytes, sprint_ids)
             WHERE r.run_id = $1 AND r.claim = $2 AND r.state = 'listed'
               AND r.source_issue_id = u.source_id",
        )
        .bind(run_id)
        .bind(claim)
        .bind(&source)
        .bind(&keys)
        .bind(&titles)
        .bind(&types)
        .bind(&statuses)
        .bind(&counts)
        .bind(&bytes)
        .bind(&sprint_ids)
        .execute(&mut *tx)
        .await?;
    }
    if !result.retriable.is_empty() {
        mark_retriable(
            &mut tx,
            Phase::SCAN,
            run_id,
            claim,
            &result.retriable,
            claimed.len() == 1,
        )
        .await?;
    }
    if !result.moved.is_empty() {
        sqlx::query(
            "UPDATE import_run_issues
             SET state = 'skipped', reason = $4, claim = NULL, claimed_until = NULL
             WHERE run_id = $1 AND claim = $2 AND state = 'listed' AND source_issue_id = ANY($3)",
        )
        .bind(run_id)
        .bind(claim)
        .bind(&result.moved)
        .bind(MOVED_IN_JIRA)
        .execute(&mut *tx)
        .await?;
    }
    if !result.unplaced.is_empty() {
        sqlx::query(
            "UPDATE import_run_issues
             SET state = 'skipped', reason = $4, claim = NULL, claimed_until = NULL
             WHERE run_id = $1 AND claim = $2 AND state = 'listed' AND source_issue_id = ANY($3)",
        )
        .bind(run_id)
        .bind(claim)
        .bind(&result.unplaced)
        .bind(PROJECT_UNKNOWN)
        .execute(&mut *tx)
        .await?;
    }
    if !result.unstorable.is_empty() {
        sqlx::query(
            "UPDATE import_run_issues
             SET state = 'failed', reason = $4, claim = NULL, claimed_until = NULL
             WHERE run_id = $1 AND claim = $2 AND state = 'listed' AND source_issue_id = ANY($3)",
        )
        .bind(run_id)
        .bind(claim)
        .bind(&result.unstorable)
        .bind(ACCOUNT_ID_TOO_LONG)
        .execute(&mut *tx)
        .await?;
    }
    // Asked for and not answered by any of the lists above: gone or not visible.
    let answered: HashSet<&str> = result
        .issues
        .iter()
        .map(|issue| issue.source_id.as_str())
        .chain(result.retriable.iter().map(String::as_str))
        .chain(result.moved.iter().map(String::as_str))
        .chain(result.unplaced.iter().map(String::as_str))
        .chain(result.unstorable.iter().map(String::as_str))
        .collect();
    let missing: Vec<&str> = claimed
        .iter()
        .map(String::as_str)
        .filter(|id| !answered.contains(id))
        .collect();
    if !missing.is_empty() {
        sqlx::query(
            "UPDATE import_run_issues
             SET state = 'skipped', reason = $4, claim = NULL, claimed_until = NULL
             WHERE run_id = $1 AND claim = $2 AND state = 'listed' AND source_issue_id = ANY($3)",
        )
        .bind(run_id)
        .bind(claim)
        .bind(&missing)
        .bind(NO_LONGER_IN_JIRA)
        .execute(&mut *tx)
        .await?;
    }
    tx.commit().await?;
    Ok(Written::Saved)
}

/// A row of the run that a lane holds, as the scan left it.
#[derive(Debug, sqlx::FromRow)]
pub(crate) struct ClaimedRow {
    pub seq: i32,
    pub source_id: String,
    /// The key the scan saw.
    pub key: Option<String>,
    /// The status the scan saw.
    pub status: Option<String>,
    /// The number the start reserved; `None` for a row that updates an issue or creates nothing.
    pub planned_number: Option<i32>,
}

/// The rows of the phase that carry this claim, in `seq` order. A plain read.
pub(crate) async fn claimed_rows(
    pool: &PgPool,
    phase: Phase,
    run_id: Uuid,
    claim: Uuid,
) -> Result<Vec<ClaimedRow>, AppError> {
    let sql = format!(
        "SELECT seq, source_issue_id AS source_id, external_id AS key, source_status AS status,
                planned_number
         FROM import_run_issues
         WHERE run_id = $1 AND claim = $2 AND {} = '{}' ORDER BY seq",
        phase.state_column, phase.row_state
    );
    Ok(sqlx::query_as(sqlx::AssertSqlSafe(sql))
        .bind(run_id)
        .bind(claim)
        .fetch_all(pool)
        .await?)
}

/// Finishes an importing run in one conditional `UPDATE`, when nothing is open any more: no issue
/// waits for its import, no thread for its reading, no file for its copy, and the sprints are not
/// still to be done. Failed and skipped rows do not keep a run open. The same statement deletes
/// the run's people and what the issues kept about files in restricted comments. True when this
/// call finished the run.
pub(crate) async fn finish_run(pool: &PgPool, run_id: Uuid) -> Result<bool, AppError> {
    let finished: i64 = sqlx::query_scalar(
        "WITH done AS (
             UPDATE import_runs SET status = 'finished', finished_at = now()
             WHERE id = $1 AND status = 'importing'
               AND NOT EXISTS (SELECT 1 FROM import_run_issues
                               WHERE run_id = $1 AND state = 'pending')
               AND NOT EXISTS (SELECT 1 FROM import_run_issues
                               WHERE run_id = $1 AND comments_state = 'pending')
               AND NOT EXISTS (SELECT 1 FROM import_run_files
                               WHERE run_id = $1 AND state = 'pending')
               AND sprints_state <> 'pending'
             RETURNING id),
         people AS (
             DELETE FROM import_run_people WHERE run_id IN (SELECT id FROM done) RETURNING 1),
         files AS (
             UPDATE import_run_issues SET comment_files = NULL, comments_reader = NULL
             WHERE run_id IN (SELECT id FROM done) AND comment_files IS NOT NULL RETURNING 1)
         SELECT count(*) FROM done",
    )
    .bind(run_id)
    .fetch_one(pool)
    .await?;
    Ok(finished > 0)
}

/// Whether some issue of the run still waits for its import. The sprints come after the last one.
pub(crate) async fn has_pending_issues(pool: &PgPool, run_id: Uuid) -> Result<bool, AppError> {
    Ok(sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM import_run_issues WHERE run_id = $1 AND state = 'pending')",
    )
    .bind(run_id)
    .fetch_one(pool)
    .await?)
}

/// Gives back the claimed issues that Jira could not read right now (`issueErrors`), to be read
/// again by themselves: they are marked `alone`. Nothing is charged when `single` is false, the
/// batch held several issues and the trouble may not be the issue's; read alone, it is one
/// attempt, and the third one fails the issue. Rows that no longer carry the claim are left alone.
pub(crate) async fn mark_retriable(
    conn: &mut sqlx::PgConnection,
    phase: Phase,
    run_id: Uuid,
    claim: Uuid,
    source_ids: &[String],
    single: bool,
) -> Result<(), AppError> {
    let sql = format!(
        "UPDATE import_run_issues
         SET attempts = attempts + $6::smallint, alone = true,
             claim = NULL, claimed_until = NULL,
             {state} = CASE WHEN attempts + $6::smallint >= $4 THEN 'failed' ELSE '{open}' END,
             {reason} = CASE WHEN attempts + $6::smallint >= $4 THEN $5 ELSE {reason} END
         WHERE run_id = $1 AND claim = $2 AND {state} = '{open}' AND source_issue_id = ANY($3)",
        state = phase.state_column,
        open = phase.row_state,
        reason = phase.reason_column
    );
    sqlx::query(sqlx::AssertSqlSafe(sql))
        .bind(run_id)
        .bind(claim)
        .bind(source_ids)
        .bind(MAX_ATTEMPTS)
        .bind(phase.unreadable)
        .bind(i16::from(single))
        .execute(conn)
        .await?;
    Ok(())
}

/// One person of a run, for the matching against workspace members.
pub(crate) async fn run_people(
    pool: &PgPool,
    run_id: Uuid,
) -> Result<Vec<crate::domain::workspaces::import_people::SourcePerson>, AppError> {
    let rows: Vec<(String, String, Option<String>)> = sqlx::query_as(
        r#"SELECT account_id, display_name, email FROM import_run_people
           WHERE run_id = $1 ORDER BY account_id COLLATE "C""#,
    )
    .bind(run_id)
    .fetch_all(pool)
    .await?;
    Ok(rows
        .into_iter()
        .map(|(account_id, display_name, email)| {
            crate::domain::workspaces::import_people::SourcePerson {
                account_id,
                display_name,
                email,
            }
        })
        .collect())
}
