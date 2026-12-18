//! Database access for import runs.

use crate::common::error::AppError;
use chrono::{DateTime, Utc};
use serde_json::{json, Value};
use sqlx::PgPool;
use std::collections::HashMap;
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
         import_attachments, prepare_error, created_at, finished_at"
    };
}

/// One row of `import_runs`. It holds no token and no login email: no column can.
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
    pub prepare_error: Option<String>,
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
             status, estimated_total)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, 'listing', $10)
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
    .fetch_one(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(run)
}

/// Cancels an unfinished run. Everything imported stays; the people rows go in
/// the same transaction. A cancelled run is returned as it is; a finished one is 409.
pub async fn cancel_run(pool: &PgPool, ws: Uuid, run_id: Uuid) -> Result<ImportRun, AppError> {
    let mut tx = pool.begin().await?;
    let status: Option<String> = sqlx::query_scalar(
        "SELECT status FROM import_runs WHERE id = $1 AND workspace_id = $2 FOR UPDATE",
    )
    .bind(run_id)
    .bind(ws)
    .fetch_optional(&mut *tx)
    .await?;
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
            // A lane that is still reading finds its claim gone and writes nothing.
            sqlx::query(
                "WITH mine AS (
                     SELECT seq FROM import_run_issues
                     WHERE run_id = $1 AND claim IS NOT NULL ORDER BY seq FOR UPDATE)
                 UPDATE import_run_issues i SET claim = NULL, claimed_until = NULL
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

/// The workspace's runs, newest first, at most 50.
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
         ORDER BY created_at DESC, id DESC LIMIT $3"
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
                LEAST(COALESCE(sum(attachment_bytes), 0), 9223372036854775807)::bigint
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

    let moves: Vec<(Uuid, i64)> = sqlx::query_as(
        "SELECT run_id, count(*) FROM import_run_moves WHERE run_id = ANY($1) GROUP BY run_id",
    )
    .bind(&ids)
    .fetch_all(pool)
    .await?;
    let moves: HashMap<Uuid, i64> = moves.into_iter().collect();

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

    let user_ids: Vec<Uuid> = runs.iter().filter_map(|run| run.created_by).collect();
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

    Ok(runs
        .iter()
        .map(|run| {
            let counts = issues.remove(&run.id).unwrap_or_default();
            let listing = run.status == "listing";
            let file = |state: &str| file_counts.get(&(run.id, state.to_string())).copied().unwrap_or(0);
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
                "created_at": run.created_at,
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
                    "copied": file("done"),
                    "failed": file("failed"),
                    // The issues that have a failed file, not the files.
                    "failed_issues": failed_issues.get(&run.id).copied().unwrap_or(0),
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
                })),
                "renumbered_count": moves.get(&run.id).copied().unwrap_or(0),
            })
        })
        .collect())
}

// ---- the step: listing ----------------------------------------------------------

/// The part of a run that a step decides on.
#[derive(Debug, sqlx::FromRow)]
pub(crate) struct StepState {
    pub status: String,
}

pub(crate) async fn step_state(pool: &PgPool, run_id: Uuid) -> Result<StepState, AppError> {
    sqlx::query_as("SELECT status FROM import_runs WHERE id = $1")
        .bind(run_id)
        .fetch_optional(pool)
        .await?
        .ok_or_else(|| AppError::NotFound("Import run not found".into()))
}

/// What became of a page that was ready to be written.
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
