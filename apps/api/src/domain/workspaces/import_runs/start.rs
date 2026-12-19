//! Starting an import run: the numbers of all issues are decided once, over the whole run,
//! before the first issue is written, with the rules of the single import.
//!
//! Everything that changes data happens in one transaction in a spawned task, so that a caller
//! that gives up waiting does not stop it. The task locks, in this order, the run
//! (`FOR UPDATE SKIP LOCKED`: a second start sees the lock and answers "preparing"), the project,
//! and the issues the rows may update (in id order), as the single import does.

use super::store::{self, ImportRun};
use crate::common::auth::verify_workspace_membership;
use crate::common::error::{AppError, IMPORT_COLUMN_MISSING, IMPORT_OPTIONS_FIXED};
use crate::common::quiet;
use crate::common::state::AppState;
use crate::domain::workspaces::configuration::permit;
use crate::domain::workspaces::import_numbers::{
    apply_moves, key_issue_number, plan_import, ExistingIssue, PlanItem,
};
use crate::domain::workspaces::import_write::lock_matching_issues;
use crate::domain::workspaces::jira_sprints::SprintsSkipped;
use crate::domain::workspaces::sync::{check_status_mapping, check_workflow_revision};
use serde::Deserialize;
use serde_json::json;
use sqlx::{PgConnection, PgPool, Postgres, Transaction};
use std::collections::{BTreeSet, HashMap, HashSet};
use std::time::Duration;
use uuid::Uuid;

/// What a person is told when a run of another provider is started.
const NOT_JIRA: &str =
    "Only Jira import runs can be started. Other sources do not use import runs yet.";

/// What a person is told when planning failed. Nothing of the database is in it.
const PREPARE_FAILED: &str = "Preparing the import failed and nothing was changed. \
    Start the import again. If it keeps failing, ask an administrator to look at the server log.";

/// What a person is told when sprints are left out because Jira would not say where they are.
const SPRINT_FIELD_UNKNOWN: &str =
    "Jira did not say which field holds the sprints, so none were imported.";

/// Why the files that a retry gave back are failed again when the import starts without files.
const FILES_TURNED_OFF: &str = "Files were turned off when the import was started again";

/// What a person is told when a run is started again with other choices than the first time.
const OPTIONS_FIXED: &str = "The first start of this import decided whether issues keep their \
    Jira numbers and whether sprints are imported. Start it again with the same choices; only the \
    attachments can still be turned on or off.";

/// The mapping of source statuses to destination columns, as the single import takes it.
#[derive(Debug, Deserialize)]
pub struct StartMapping {
    pub workflow_revision: i64,
    pub status_ids: HashMap<String, Uuid>,
}

fn default_true() -> bool {
    true
}

/// The body of `POST /{run}/start`.
#[derive(Debug, Deserialize)]
pub struct StartRequest {
    pub target_project_id: Uuid,
    pub status_mapping: StartMapping,
    #[serde(default = "default_true")]
    pub keep_source_ids: bool,
    #[serde(default = "default_true")]
    pub import_attachments: bool,
    #[serde(default = "default_true")]
    pub import_sprints: bool,
}

/// How a start ended for the caller.
#[derive(Debug)]
pub enum StartOutcome {
    /// The import is open (now, or it was already, with the same settings).
    Started(Box<ImportRun>),
    /// The planning goes on, in the task that was started for it. Ask again.
    Preparing,
}

/// A pending row as the plan reads it: seq, external id, title and source status.
type PendingRow = (i32, Option<String>, Option<String>, Option<String>);

/// What the planning task ends with.
enum Planned {
    Opened(Box<ImportRun>),
    /// Another call holds the run: its planning is under way.
    Busy,
}

/// What the planning task tells its caller when it did not open the import.
struct Reported {
    error: AppError,
    /// The message was also kept in `prepare_error`, for a caller that is not waiting.
    kept: Option<String>,
}

impl From<AppError> for Reported {
    fn from(error: AppError) -> Self {
        Self { error, kept: None }
    }
}

/// Why the planning task did not open the import.
enum PlanError {
    /// The request or the state of the run is at fault. Nothing is kept.
    Refused(AppError),
    /// Another run is importing into the project, as far as the unique index knows.
    Occupied(Uuid),
    /// The plan itself failed. The caller is told, or the next start is.
    Failed(AppError),
}

impl From<sqlx::Error> for PlanError {
    fn from(error: sqlx::Error) -> Self {
        PlanError::Failed(AppError::DatabaseError(error))
    }
}

fn refuse(error: AppError) -> PlanError {
    PlanError::Refused(error)
}

fn not_ready(status: &str) -> AppError {
    AppError::Conflict(match status {
        "finished" => "This import has finished and cannot be started again".to_string(),
        "cancelled" => "This import was stopped and cannot be started again".to_string(),
        other => format!("This run is not ready to start yet (it is {other})"),
    })
}

/// The 409 of a mapping that names a column the destination does not have has a code of its own,
/// so that a page can tell it from other conflicts. Other errors of the check stay as they are.
fn coded_mapping_error(error: AppError) -> AppError {
    match error {
        AppError::Conflict(message) => AppError::CodedConflict(IMPORT_COLUMN_MISSING, message),
        other => other,
    }
}

/// The 409 for a project that a run is importing into: who started it, or "another admin" when
/// that user is gone. The single import answers with the same text.
fn importing_message(started_by: Option<&str>) -> String {
    format!(
        "An import run started by {} is already importing into this project. \
         Wait until it has finished or stop it, then try again.",
        started_by.unwrap_or("another admin")
    )
}

/// Refuses with 409 when a run (other than `except`) is importing into the project. Call it after
/// the project row is locked: then no run can open an import into the project between this and
/// the end of the caller's transaction.
pub(crate) async fn refuse_while_importing(
    conn: &mut PgConnection,
    project_id: Uuid,
    except: Option<Uuid>,
) -> Result<(), AppError> {
    let importing: Option<Option<String>> = sqlx::query_scalar(
        "SELECT u.name FROM import_runs r LEFT JOIN users u ON u.id = r.started_by
         WHERE r.project_id = $1 AND r.status = 'importing' AND ($2::uuid IS NULL OR r.id <> $2)
         LIMIT 1",
    )
    .bind(project_id)
    .bind(except)
    .fetch_optional(conn)
    .await?;
    match importing {
        None => Ok(()),
        Some(name) => Err(AppError::Conflict(importing_message(name.as_deref()))),
    }
}

/// The same request again on an importing or a finished run changes nothing: it is the same when
/// the destination and the options are, whatever mapping and workflow revision it carries. A
/// different destination or other options is a conflict; the mapping is changed with
/// `change_mapping`, not by starting again.
fn same_request(run: &ImportRun, req: &StartRequest) -> Result<(), AppError> {
    if run.project_id == Some(req.target_project_id)
        && run.keep_source_ids == Some(req.keep_source_ids)
        && run.import_attachments == Some(req.import_attachments)
        && run.import_sprints == Some(req.import_sprints)
    {
        Ok(())
    } else {
        Err(AppError::Conflict(
            "This run is already importing, with another destination or other options. \
             Stop it to start again with these."
                .into(),
        ))
    }
}

/// Starts the import of a ready Jira run: plans the number of every issue and the moves of the
/// existing ones, stores them, and opens the import. Safe to repeat.
///
/// The work is done by a spawned task. This waits up to `wait` for it: `Started` when the task
/// finished, `Preparing` when it is still at work (or when another call holds the run).
/// A plan that failed is returned to the caller that waited for it; one that failed after its
/// caller stopped waiting is kept in `prepare_error`, and the next start returns it once.
pub async fn start_run(
    state: &AppState,
    run_id: Uuid,
    user: Uuid,
    req: StartRequest,
    wait: Duration,
) -> Result<StartOutcome, AppError> {
    let run = store::run_by_id(&state.pool, run_id).await?;
    if run.provider != "jira" {
        return Err(AppError::BadRequest(NOT_JIRA.into()));
    }
    // Whether the user may manage sprints decides what happens to them; the route has checked
    // the rest.
    let role = verify_workspace_membership(&state.pool, run.workspace_id, user).await?;
    let may_manage_sprints = match permit(
        &state.pool,
        run.workspace_id,
        role.to_str(),
        "manage_sprints",
    )
    .await
    {
        Ok(()) => true,
        Err(AppError::Forbidden(_)) => false,
        Err(error) => return Err(error),
    };
    match run.status.as_str() {
        "importing" => {
            same_request(&run, &req)?;
            return Ok(StartOutcome::Started(Box::new(run)));
        }
        // A run may finish before its start is repeated (one that had nothing to do is finished by
        // its start): the same destination and options are answered with the run.
        "finished" if run.project_id.is_some() && same_request(&run, &req).is_ok() => {
            return Ok(StartOutcome::Started(Box::new(run)));
        }
        "ready" => {}
        other => return Err(not_ready(other)),
    }

    let mut task = tokio::spawn(plan(
        state.pool.clone(),
        run_id,
        user,
        req,
        may_manage_sprints,
    ));
    let finished = match tokio::time::timeout(wait, &mut task).await {
        Err(_) => return Ok(StartOutcome::Preparing),
        Ok(finished) => finished,
    };
    match finished {
        Ok(Ok(Planned::Opened(run))) => Ok(StartOutcome::Started(run)),
        Ok(Ok(Planned::Busy)) => Ok(StartOutcome::Preparing),
        Ok(Err(reported)) => {
            // This caller is told now, so the next start has nothing to report.
            if let Some(message) = &reported.kept {
                sqlx::query(
                    "UPDATE import_runs SET prepare_error = NULL
                     WHERE id = $1 AND prepare_error = $2",
                )
                .bind(run_id)
                .bind(message)
                .execute(&state.pool)
                .await?;
            }
            Err(reported.error)
        }
        Err(joined) => {
            tracing::error!("Planning an import run ended abnormally: {joined}");
            Err(AppError::Conflict(PREPARE_FAILED.into()))
        }
    }
}

/// How often a plan that PostgreSQL ended (a deadlock, a serialization failure) is made again
/// before its caller is told anything.
const PLAN_REPEATS: u32 = 3;

/// Whether the database ended the transaction to resolve a conflict with another one: nothing of
/// it was written, and it can be made again.
fn is_victim(error: &AppError) -> bool {
    matches!(
        error,
        AppError::DatabaseError(sqlx::Error::Database(db))
            if matches!(db.code().as_deref(), Some("40P01" | "40001"))
    )
}

/// The planning task. Its error is what the waiting caller is told.
async fn plan(
    pool: PgPool,
    run_id: Uuid,
    user: Uuid,
    req: StartRequest,
    may_manage_sprints: bool,
) -> Result<Planned, Reported> {
    let mut repeats = 0;
    let planned = loop {
        match plan_in_transaction(&pool, run_id, user, &req, may_manage_sprints).await {
            Err(PlanError::Failed(error)) if is_victim(&error) && repeats < PLAN_REPEATS => {
                repeats += 1;
                tracing::warn!(
                    "Planning import run {run_id} was ended by the database, planning again \
                     ({repeats}): {error:?}"
                );
            }
            other => break other,
        }
    };
    match planned {
        Ok(planned) => Ok(planned),
        Err(PlanError::Refused(error)) => Err(error.into()),
        Err(PlanError::Occupied(project_id)) => {
            // The unique index said it: look up who, as the check before the plan would have.
            let mut conn = pool.acquire().await.map_err(AppError::from)?;
            Err(
                match refuse_while_importing(&mut conn, project_id, Some(run_id)).await {
                    Err(conflict) => conflict,
                    Ok(()) => AppError::Conflict(importing_message(None)),
                }
                .into(),
            )
        }
        Err(PlanError::Failed(error)) => {
            tracing::error!("Planning import run {run_id} failed: {error:?}");
            // For people: the text of an error of ours (a conflict), else a general one.
            let message = match error {
                AppError::Conflict(message) => message,
                _ => PREPARE_FAILED.to_string(),
            };
            // Kept for a caller that has stopped waiting; the one that waits clears it again.
            let kept = sqlx::query(
                "UPDATE import_runs SET prepare_error = $2 WHERE id = $1 AND status = 'ready'",
            )
            .bind(run_id)
            .bind(&message)
            .execute(&pool)
            .await
            .map(|done| done.rows_affected() > 0)
            .unwrap_or(false);
            Err(Reported {
                error: AppError::Conflict(message.clone()),
                kept: kept.then_some(message),
            })
        }
    }
}

async fn plan_in_transaction(
    pool: &PgPool,
    run_id: Uuid,
    user: Uuid,
    req: &StartRequest,
    may_manage_sprints: bool,
) -> Result<Planned, PlanError> {
    let mut tx = quiet::begin(pool).await?;
    let Some(run) = store::lock_run_unless_busy(&mut tx, run_id).await? else {
        // Someone else holds the run: a plan is under way, or the run is gone. Asked in the
        // transaction that is open: a second connection may not be there to ask with.
        let exists: bool =
            sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM import_runs WHERE id = $1)")
                .bind(run_id)
                .fetch_one(&mut *tx)
                .await?;
        return if exists {
            Ok(Planned::Busy)
        } else {
            Err(refuse(AppError::NotFound("Import run not found".into())))
        };
    };
    match run.status.as_str() {
        "ready" => {}
        "importing" => {
            same_request(&run, req).map_err(refuse)?;
            return Ok(Planned::Opened(Box::new(run)));
        }
        "finished" if run.project_id.is_some() && same_request(&run, req).is_ok() => {
            return Ok(Planned::Opened(Box::new(run)));
        }
        other => return Err(refuse(not_ready(other))),
    }
    if let Some(message) = &run.prepare_error {
        // A plan that failed earlier is reported once. This call plans nothing.
        sqlx::query("UPDATE import_runs SET prepare_error = NULL WHERE id = $1")
            .bind(run_id)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        return Err(refuse(AppError::Conflict(message.clone())));
    }

    prepare(&mut tx, &run, user, req, may_manage_sprints).await?;
    tx.commit().await?;
    // A run that has nothing to import, no sprint, thread or file to do finishes now: it would
    // otherwise keep other imports out of the project until somebody steps.
    if let Err(error) = store::finish_run(pool, run_id).await {
        tracing::error!("Finishing run {run_id} after its start failed: {error:?}");
    }
    let opened = store::run_by_id(pool, run_id)
        .await
        .map_err(PlanError::Failed)?;
    Ok(Planned::Opened(Box::new(opened)))
}

/// The planning proper, in the transaction that holds the run.
async fn prepare(
    tx: &mut Transaction<'_, Postgres>,
    run: &ImportRun,
    user: Uuid,
    req: &StartRequest,
    may_manage_sprints: bool,
) -> Result<(), PlanError> {
    // The destination: the project of the run's workspace, not archived, locked. `NO KEY UPDATE`
    // keeps out every other start, the single import, the numbers of new issues and changes of the
    // workflow (they all update the project or lock it `FOR UPDATE` or `FOR SHARE`), and lets
    // through the key lock that the history row of an issue needs when people edit an issue the
    // plan waits for: with `FOR UPDATE` the two would wait for each other.
    let project: Option<(Uuid, String, i32, i64, bool, bool)> = sqlx::query_as(
        "SELECT id, project_key, issue_counter, workflow_revision, archived_at IS NOT NULL,
                sprint_enabled
         FROM projects WHERE id = $1 AND workspace_id = $2 FOR NO KEY UPDATE",
    )
    .bind(req.target_project_id)
    .bind(run.workspace_id)
    .fetch_optional(&mut **tx)
    .await?;
    let Some((project_id, project_key, counter, revision, archived, sprints_enabled)) = project
    else {
        return Err(refuse(AppError::NotFound(
            "Target project not found in workspace".into(),
        )));
    };
    if archived {
        return Err(refuse(AppError::NotFound(
            "The destination project was archived.".into(),
        )));
    }
    // A run that has a destination already (after a retry) goes on in the same project: the
    // issues it imported are there.
    if let Some(chosen) = run.project_id.filter(|chosen| *chosen != project_id) {
        let key: Option<String> =
            sqlx::query_scalar("SELECT project_key FROM projects WHERE id = $1")
                .bind(chosen)
                .fetch_optional(&mut **tx)
                .await?;
        return Err(refuse(AppError::Conflict(format!(
            "This import has put its issues into project {}. Starting it again needs the same \
             project.",
            key.as_deref().unwrap_or("of the import")
        ))));
    }
    // The numbers and the sprints of what was imported follow from the choices of the first start:
    // other ones now would change issues that nobody retries. The files can still be left out or
    // asked for, because they change nothing that is there.
    let again = run.project_id.is_some();
    if again
        && (run.keep_source_ids != Some(req.keep_source_ids)
            || run.import_sprints != Some(req.import_sprints))
    {
        return Err(refuse(AppError::CodedConflict(
            IMPORT_OPTIONS_FIXED,
            OPTIONS_FIXED.into(),
        )));
    }
    // After the project lock no other run can open an import into it. The unique index is
    // still the last word.
    refuse_while_importing(tx, project_id, Some(run.id))
        .await
        .map_err(refuse)?;
    check_workflow_revision(req.status_mapping.workflow_revision, revision).map_err(refuse)?;

    let rows: Vec<PendingRow> = sqlx::query_as(
        "SELECT seq, external_id, title, source_status FROM import_run_issues
         WHERE run_id = $1 AND state = 'pending' ORDER BY seq",
    )
    .bind(run.id)
    .fetch_all(&mut **tx)
    .await?;
    // A row without a title is skipped by the writer, so its status needs no column.
    let creates_title =
        |title: &Option<String>| title.as_deref().is_some_and(|t| !t.trim().is_empty());
    let statuses: Vec<(Uuid, String, String)> = sqlx::query_as(
        "SELECT id, name, category FROM issue_statuses WHERE project_id = $1 ORDER BY position ASC",
    )
    .bind(project_id)
    .fetch_all(&mut **tx)
    .await?;
    // Only the statuses the run has are mapped. A name the request adds besides is ignored, not
    // checked and not stored: it could never be repaired later, because the mapping can only be
    // changed for a status of the run.
    let of_the_run: Vec<String> = sqlx::query_scalar(
        "SELECT DISTINCT source_status FROM import_run_issues
         WHERE run_id = $1 AND source_status IS NOT NULL",
    )
    .bind(run.id)
    .fetch_all(&mut **tx)
    .await?;
    let needed: BTreeSet<&str> = rows
        .iter()
        .filter(|row| creates_title(&row.2))
        .map(|row| row.3.as_deref().unwrap_or(""))
        .collect();
    let mapping: HashMap<String, Uuid> = req
        .status_mapping
        .status_ids
        .iter()
        .filter(|(name, _)| of_the_run.contains(name) || needed.contains(name.as_str()))
        .map(|(name, column)| (name.clone(), *column))
        .collect();
    let mapping = &mapping;
    // Every status a pending row has needs a column; every column that is named must exist.
    let used: BTreeSet<&str> = needed
        .iter()
        .copied()
        .chain(mapping.keys().map(String::as_str))
        .collect();
    check_status_mapping(mapping, used, &statuses)
        .map_err(coded_mapping_error)
        .map_err(refuse)?;

    // The issues the rows may update are locked before anything is read, in one statement and
    // in id order: one that another transaction is moving to another project is waited for and
    // then no longer matched.
    let source_id = run.source_id.as_deref();
    let ids: BTreeSet<&str> = rows
        .iter()
        .filter(|row| creates_title(&row.2))
        .filter_map(|row| row.1.as_deref().map(str::trim))
        .filter(|id| !id.is_empty() && !id.contains('\0'))
        .collect();
    let ids: Vec<&str> = ids.into_iter().collect();
    lock_matching_issues(tx, project_id, source_id, &ids)
        .await
        .map_err(PlanError::Failed)?;

    // Every issue of the project, read after the project lock, decides the numbers.
    let mut existing: Vec<ExistingIssue> =
        sqlx::query_as::<_, (Uuid, i32, Option<String>, Option<String>)>(
            "SELECT id, issue_number, external_id, external_source FROM issues
             WHERE project_id = $1 ORDER BY issue_number",
        )
        .bind(project_id)
        .fetch_all(&mut **tx)
        .await?
        .into_iter()
        .map(|(id, number, external_id, external_source)| ExistingIssue {
            id,
            number,
            external_id,
            external_source,
        })
        .collect();

    // Which row matches which existing issue, with the rule of `find_existing` and without a
    // query for each row: an issue of this source first, else one of no known source.
    let same_source = |issue: &ExistingIssue| {
        issue.external_source.as_deref().unwrap_or("") == source_id.unwrap_or("")
    };
    let mut matches: HashMap<&str, (bool, bool)> = HashMap::new();
    for issue in &existing {
        let Some(external_id) = issue.external_id.as_deref() else {
            continue;
        };
        let entry = matches.entry(external_id).or_default();
        if same_source(issue) {
            entry.0 = true;
        } else if issue.external_source.is_none() {
            entry.1 = true;
        }
    }

    // Which rows create an issue, as the single import decides: a row creates nothing when its
    // title is empty, when it matches an existing issue (also one of unknown source: the writer
    // skips that row and says so), or when an earlier row created the same external ID.
    let mut first_rows: HashSet<&str> = HashSet::new();
    let mut items: Vec<PlanItem<'_>> = rows
        .iter()
        .map(|(_, external_id, title, _)| {
            let external_id = external_id
                .as_deref()
                .map(str::trim)
                .filter(|id| !id.is_empty());
            let mut creates = false;
            if creates_title(title) {
                let matched = external_id
                    .filter(|id| !id.contains('\0'))
                    .and_then(|id| matches.get(id))
                    .is_some_and(|(known, unknown)| *known || *unknown);
                creates = !matched && external_id.is_none_or(|id| first_rows.insert(id));
            }
            PlanItem {
                external_id,
                creates,
            }
        })
        .collect();
    if again {
        let settled: HashSet<Uuid> = sqlx::query_scalar(
            "SELECT issue_id FROM import_run_issues
             WHERE run_id = $1 AND state IN ('created', 'updated') AND issue_id IS NOT NULL",
        )
        .bind(run.id)
        .fetch_all(&mut **tx)
        .await?
        .into_iter()
        .collect();
        claim_only_for_what_comes_back(&project_key, &settled, &mut existing, &mut items);
    }
    let plan = plan_import(
        &project_key,
        source_id,
        req.keep_source_ids,
        &existing,
        counter,
        &items,
    );

    // Existing issues move out of the way first, then everything is recorded.
    apply_moves(tx, project_id, &plan.moves)
        .await
        .map_err(PlanError::Failed)?;
    if !plan.moves.is_empty() {
        let issue_ids: Vec<Uuid> = plan.moves.iter().map(|m| m.issue_id).collect();
        let from: Vec<i32> = plan.moves.iter().map(|m| m.from).collect();
        let to: Vec<i32> = plan.moves.iter().map(|m| m.to).collect();
        let reasons: Vec<&str> = plan.moves.iter().map(|m| m.reason).collect();
        sqlx::query(
            // An issue that an earlier start moved and this one moves again keeps the number it
            // first left, and gets the number it is at now.
            "INSERT INTO import_run_moves (run_id, issue_id, from_number, to_number, reason)
             SELECT $1, t.issue_id, t.from_number, t.to_number, t.reason
             FROM unnest($2::uuid[], $3::int[], $4::int[], $5::text[])
                  AS t(issue_id, from_number, to_number, reason)
             ON CONFLICT (run_id, issue_id) DO UPDATE SET to_number = EXCLUDED.to_number",
        )
        .bind(run.id)
        .bind(&issue_ids)
        .bind(&from)
        .bind(&to)
        .bind(&reasons)
        .execute(&mut **tx)
        .await?;
    }
    let seqs: Vec<i32> = rows.iter().map(|row| row.0).collect();
    sqlx::query(
        "UPDATE import_run_issues r SET planned_number = u.number
         FROM unnest($2::int[], $3::int[]) AS u(seq, number)
         WHERE r.run_id = $1 AND r.seq = u.seq",
    )
    .bind(run.id)
    .bind(&seqs)
    .bind(&plan.numbers)
    .execute(&mut **tx)
    .await?;
    sqlx::query("UPDATE projects SET issue_counter = $1 WHERE id = $2")
        .bind(plan.counter)
        .bind(project_id)
        .execute(&mut **tx)
        .await?;

    if !req.import_attachments {
        settle_open_files(tx, run.id).await?;
    }

    // What becomes of the sprints is known now, and does not change by waiting. There is
    // something to decide when Jira gave a sprint, and also when it said, for an issue that is
    // imported now, that it is in none: that takes the issue out of the sprint it was in.
    let (defined, says_something): (i64, bool) = sqlx::query_as(
        "SELECT (SELECT count(*) FROM import_run_sprints WHERE run_id = $1),
                EXISTS (SELECT 1 FROM import_run_issues
                        WHERE run_id = $1 AND state = 'pending' AND sprint_ids IS NOT NULL)",
    )
    .bind(run.id)
    .fetch_one(&mut **tx)
    .await?;
    let decided = sprints_decision(
        req.import_sprints,
        run.sprint_field_known,
        defined > 0 || says_something,
        may_manage_sprints,
        sprints_enabled,
    );
    // A run that has a destination did its sprints before (a retry brought it back): they are left
    // as they are when no issue goes back, and only the issues that go back are placed when some
    // do. Sprints that failed are done in full again.
    let restarted = again && run.sprints_state != "failed";
    let unchanged = restarted && rows.is_empty();
    let (sprints_state, sprints_reason) = if unchanged {
        (run.sprints_state.as_str(), run.sprints_reason.as_deref())
    } else {
        decided
    };
    if again {
        // What was imported before counts as placed, also when its sprints were left out then: the
        // issues belong to people now. The run is locked, so no lane works on its rows.
        sqlx::query(
            "UPDATE import_run_issues SET sprints_placed = $2
             WHERE run_id = $1 AND state <> 'pending' AND sprints_placed <> $2",
        )
        .bind(run.id)
        .bind(restarted)
        .execute(&mut **tx)
        .await?;
    }

    let opened = sqlx::query(
        "UPDATE import_runs
         SET status = 'importing', project_id = $2, status_ids = $3, keep_source_ids = $4,
             import_attachments = $5, import_sprints = $6, sprints_state = $7,
             sprints_reason = $8, sprints_imported = CASE WHEN $10 THEN sprints_imported ELSE 0 END,
             sprints_attempts = 0, sprints_partial = CASE WHEN $11 THEN sprints_partial ELSE $12 END,
             started_by = $9, prepare_error = NULL
         WHERE id = $1",
    )
    .bind(run.id)
    .bind(project_id)
    .bind(json!(mapping))
    .bind(req.keep_source_ids)
    .bind(req.import_attachments)
    .bind(req.import_sprints)
    .bind(sprints_state)
    .bind(sprints_reason)
    .bind(user)
    .bind(restarted)
    .bind(unchanged)
    .bind(restarted && !rows.is_empty())
    .execute(&mut **tx)
    .await;
    match opened {
        Ok(_) => Ok(()),
        Err(sqlx::Error::Database(error))
            if error.constraint() == Some("import_runs_one_per_project") =>
        {
            Err(PlanError::Occupied(project_id))
        }
        Err(error) => Err(error.into()),
    }
}

/// In a run that is started again only the issues that come back claim the number of their key:
/// `items` are their rows. Every other issue keeps its number, unless one of those claims it. An
/// issue the run has imported already (`settled`) keeps it even then, and the issue that comes back
/// gets a free number. An issue without an external id claims nothing in the plan, so the ids of
/// all others are taken out of it.
fn claim_only_for_what_comes_back(
    project_key: &str,
    settled: &HashSet<Uuid>,
    existing: &mut [ExistingIssue],
    items: &mut [PlanItem<'_>],
) {
    let kept: HashSet<i32> = existing
        .iter()
        .filter(|issue| settled.contains(&issue.id))
        .map(|issue| issue.number)
        .collect();
    for item in items.iter_mut() {
        item.external_id = item
            .external_id
            .filter(|id| key_issue_number(project_key, id).is_none_or(|n| !kept.contains(&n)));
    }
    let claiming: HashSet<&str> = items.iter().filter_map(|item| item.external_id).collect();
    for issue in existing {
        let claims = !settled.contains(&issue.id)
            && issue
                .external_id
                .as_deref()
                .is_some_and(|id| claiming.contains(id.trim()));
        if !claims {
            issue.external_id = None;
        }
    }
}

/// The files that a retry gave back are open. An import started without files copies none of
/// them: they are settled as failed, so that a later retry with files brings them back. A thread
/// that was read again only for such a file is not read. Locks the issues by `seq`, then the
/// files by `seq` and file id, as a retry does.
async fn settle_open_files(
    tx: &mut Transaction<'_, Postgres>,
    run_id: Uuid,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "WITH mine AS (
             SELECT seq FROM import_run_issues
             WHERE run_id = $1 AND comments_state = 'pending' AND thread_for_files
             ORDER BY seq FOR UPDATE)
         UPDATE import_run_issues i SET comments_state = 'done', thread_for_files = false
         FROM mine WHERE i.run_id = $1 AND i.seq = mine.seq",
    )
    .bind(run_id)
    .execute(&mut **tx)
    .await?;
    sqlx::query(
        "WITH mine AS (
             SELECT seq, source_file_id FROM import_run_files
             WHERE run_id = $1 AND state = 'pending'
             ORDER BY seq, source_file_id FOR UPDATE)
         UPDATE import_run_files f
         SET state = 'failed', reason = $2, checked = true, attempts = 0,
             claim = NULL, claimed_until = NULL
         FROM mine
         WHERE f.run_id = $1 AND f.seq = mine.seq AND f.source_file_id = mine.source_file_id",
    )
    .bind(run_id)
    .bind(FILES_TURNED_OFF)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

/// What the import does with the sprints, decided when it starts: `pending` when there is
/// something to do, `skipped` (with the reason the single import gives) when the user may not
/// manage sprints or the project has them off, and `none` when there is nothing at all to decide
/// (Jira gave no sprint and no issue of the import says it is in none), the user left them out, or
/// Jira would not say where they are (with that as the reason).
fn sprints_decision(
    wanted: bool,
    field_known: bool,
    something_to_decide: bool,
    may_manage_sprints: bool,
    project_has_sprints: bool,
) -> (&'static str, Option<&'static str>) {
    if !wanted {
        ("none", None)
    } else if !field_known {
        ("none", Some(SPRINT_FIELD_UNKNOWN))
    } else if !something_to_decide {
        ("none", None)
    } else if !may_manage_sprints {
        ("skipped", Some(SprintsSkipped::Forbidden.reason()))
    } else if !project_has_sprints {
        ("skipped", Some(SprintsSkipped::Disabled.reason()))
    } else {
        ("pending", None)
    }
}

/// Changes the mapping of an importing run: the given statuses are merged into the stored ones.
/// Every status must be one the run has, and every column one of the destination, so a column
/// deleted during the import can be replaced.
pub async fn change_mapping(
    pool: &PgPool,
    ws: Uuid,
    run_id: Uuid,
    requested: &HashMap<String, Uuid>,
) -> Result<ImportRun, AppError> {
    let mut tx = pool.begin().await?;
    // While a plan is under way the run is locked: this waits a moment, and is refused after.
    let run = store::lock_run_briefly(&mut tx, ws, run_id)
        .await?
        .ok_or_else(|| AppError::NotFound("Import run not found".into()))?;
    let Some(project_id) = run.project_id.filter(|_| run.status == "importing") else {
        return Err(AppError::Conflict(
            "The mapping can only be changed while the import is running".into(),
        ));
    };
    let known: Vec<String> = sqlx::query_scalar(
        "SELECT DISTINCT source_status FROM import_run_issues
         WHERE run_id = $1 AND source_status IS NOT NULL",
    )
    .bind(run_id)
    .fetch_all(&mut *tx)
    .await?;
    let known: HashSet<&str> = known.iter().map(String::as_str).collect();
    let mut names: Vec<&String> = requested.keys().collect();
    names.sort();
    if let Some(unknown) = names
        .into_iter()
        .find(|name| !known.contains(name.as_str()))
    {
        let label = if unknown.trim().is_empty() {
            "(No Jira status)"
        } else {
            unknown
        };
        return Err(AppError::BadRequest(format!(
            "No issue of this run has the status {label}"
        )));
    }
    let statuses: Vec<(Uuid, String, String)> = sqlx::query_as(
        "SELECT id, name, category FROM issue_statuses WHERE project_id = $1 ORDER BY position ASC",
    )
    .bind(project_id)
    .fetch_all(&mut *tx)
    .await?;
    check_status_mapping(requested, requested.keys().map(String::as_str), &statuses)
        .map_err(coded_mapping_error)?;
    sqlx::query(
        "UPDATE import_runs SET status_ids = COALESCE(status_ids, '{}'::jsonb) || $2 WHERE id = $1",
    )
    .bind(run_id)
    .bind(json!(requested))
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    store::run_by_id(pool, run_id).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use sqlx::error::{DatabaseError, ErrorKind};
    use std::borrow::Cow;
    use std::error::Error;
    use std::fmt;

    #[derive(Debug)]
    struct Refusal(&'static str);

    impl fmt::Display for Refusal {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            write!(f, "refused {}", self.0)
        }
    }

    impl Error for Refusal {}

    impl DatabaseError for Refusal {
        fn message(&self) -> &str {
            "refused"
        }
        fn code(&self) -> Option<Cow<'_, str>> {
            Some(Cow::Borrowed(self.0))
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

    fn database(code: &'static str) -> AppError {
        AppError::DatabaseError(sqlx::Error::Database(Box::new(Refusal(code))))
    }

    #[test]
    fn only_a_deadlock_or_a_serialization_failure_is_made_again() {
        assert!(is_victim(&database("40P01")));
        assert!(is_victim(&database("40001")));
        for code in ["55P03", "57014", "23505", "22001", "XX000"] {
            assert!(!is_victim(&database(code)), "{code}");
        }
        assert!(!is_victim(&AppError::DatabaseError(
            sqlx::Error::PoolTimedOut
        )));
        assert!(!is_victim(&AppError::Conflict("x".into())));
    }
}
