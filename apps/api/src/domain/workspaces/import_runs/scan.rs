//! The step: the work of an import run, a little at a time. This file holds the loop and the
//! phases up to the scan; `issues.rs` imports the issues, with the same claims and failure rules.
//!
//! A step is a loop of small units. Each unit looks at the run's status afresh,
//! does one piece of work for that status and saves it before the next begins.
//!
//! The Jira token and the login email exist only in the `JiraSource` that the
//! caller hands in. Nothing here stores or logs them. No database connection is
//! held while Jira is being called: a claim is committed first, the result is
//! written in a second transaction.

use super::store::{
    self, Charge, Phase, ScanResult, ScannedIssue, ScannedPerson, Written, MAX_ACCOUNT_ID_BYTES,
};
use crate::common::error::AppError;
use crate::common::state::AppState;
use crate::domain::workspaces::import_people::SourcePerson;
use crate::domain::workspaces::jira_content::{JiraFetchError, ReadLimits};
use crate::domain::workspaces::jira_source::{Detail, FetchedBatch, FetchedIssue, JiraSource};
use crate::domain::workspaces::jira_sprints::{self, SyncSprint};
use chrono::Datelike;
use serde::Serialize;
use sqlx::PgPool;
use std::collections::BTreeMap;
use std::future::Future;
use std::time::Duration;
use tokio::time::Instant;
use uuid::Uuid;

/// Seconds a lane is told to wait when all remaining work is held by other lanes.
const BUSY_WAIT_SECONDS: u32 = 1;
/// Seconds to wait after a 429 without `Retry-After`. The server keeps no count
/// between calls, so it does not double this: the client does.
const RATE_LIMIT_DEFAULT_SECONDS: u32 = 2;
/// Handled Jira failures in a row after which a step gives up.
const MAX_FAILURES_IN_A_ROW: u32 = 3;
/// What a step says when it could not even read the run before its deadline.
const STEP_TIMED_OUT: &str = "The import run could not be read within the step's time";
/// Time kept back from `total` for what must happen after a Jira call is cut off.
const RESERVE: Duration = Duration::from_secs(2);

/// How long a step may work.
#[derive(Clone, Debug)]
pub struct StepLimits {
    /// No unit starts after this much time.
    pub work: Duration,
    /// Everything stops at this time: a unit in progress is cut off.
    pub total: Duration,
    /// How long a lane holds the rows it claimed.
    pub claim: Duration,
    /// Least time between two attempts charged to an issue when only the project call
    /// shows that Jira is up.
    pub attempt_spacing: Duration,
    /// How often a background job renews its claim.
    pub job_renewal: Duration,
    /// The longest a background job may run.
    pub job_total: Duration,
    /// Most background jobs of one kind in progress for one run.
    pub jobs_per_run: u32,
    /// How a long comment thread is read, and how patiently.
    pub thread_read: ReadLimits,
    /// Most downloads of files in progress for one run.
    pub file_jobs_per_run: u32,
    /// Most files settled together without a download.
    pub file_batch: usize,
}

impl Default for StepLimits {
    fn default() -> Self {
        Self {
            work: Duration::from_secs(20),
            total: Duration::from_secs(50),
            claim: Duration::from_secs(90),
            attempt_spacing: Duration::from_secs(60),
            job_renewal: Duration::from_secs(20),
            job_total: Duration::from_secs(600),
            jobs_per_run: 4,
            // Starting a thread over costs everything read so far, so a rate limit inside a job
            // is waited for: up to a minute at a time, five minutes in all (ten waits of that
            // length would be more, so the total is what ends it). A page that does not come
            // within 30 seconds ends the read as a timeout, instead of holding the job for its
            // whole ten minutes.
            thread_read: ReadLimits {
                max_wait_secs: 60,
                max_waits: 10,
                total_wait_secs: 300,
                request_timeout: Some(Duration::from_secs(30)),
                ..ReadLimits::default()
            },
            file_jobs_per_run: 4,
            file_batch: 200,
        }
    }
}

/// What a step did, as the step route answers it.
#[derive(Debug, Serialize)]
pub struct StepResult {
    pub status: String,
    pub phase: Option<&'static str>,
    pub units: u32,
    pub wait_seconds: u32,
    pub wait_reason: Option<&'static str>,
}

/// How one unit ended.
pub(super) enum Unit {
    /// Work was saved.
    Done,
    /// Nothing to save here (a page was discarded, a cursor reset): look at the run again.
    Again,
    /// Jira asked to wait this many seconds.
    RateLimited(u32),
    /// Other lanes hold everything that is left.
    Busy,
    /// Jira failed in a way that was handled: the claim is given back.
    Failed,
}

/// What a Jira error means for the step.
pub(super) enum Fault {
    Credentials,
    RateLimited(u32),
    Failure,
}

pub(super) fn classify(error: &JiraFetchError) -> Fault {
    match error {
        JiraFetchError::Http(401 | 403, _) => Fault::Credentials,
        JiraFetchError::RateLimited { retry_after_secs } => Fault::RateLimited(
            retry_after_secs
                .map(|seconds| seconds.clamp(1, u32::MAX as u64) as u32)
                .unwrap_or(RATE_LIMIT_DEFAULT_SECONDS),
        ),
        _ => Fault::Failure,
    }
}

pub(super) struct Step<'a> {
    pub(super) pool: &'a PgPool,
    pub(super) run_id: Uuid,
    /// The user who calls the step: the importer of the issues when the user who started the
    /// run is gone.
    pub(super) caller: Uuid,
    pub(super) jira: &'a JiraSource,
    pub(super) limits: &'a StepLimits,
    /// A Jira call that is still running at this time is cut off.
    pub(super) jira_deadline: Instant,
    units: u32,
    /// Handled failures since the last unit that worked.
    failures: u32,
    /// Times a refused page token was dropped in this step.
    cursor_resets: u32,
    /// An issue could not be read and only the project call showed that Jira is up: an outage
    /// of reading cannot be told from the issue's own trouble. What the step listed before does
    /// not make this good news.
    pub(super) unproven: bool,
    /// A unit failed because the database could not write it, not because of Jira.
    pub(super) database_failed: bool,
    /// A unit failed because the sprints could not be written (not an issue, and not Jira).
    pub(super) sprints_failed: bool,
    /// A unit failed because a thread could not be written, or its job ended abnormally.
    pub(super) comments_failed: bool,
    /// A unit failed because a file could not be stored or linked, or its job ended abnormally.
    pub(super) files_failed: bool,
    pub(super) phase: Option<&'static str>,
    /// A thread or a file was settled in this step: the endpoints of the comments and of the
    /// downloads work, whatever the issues did earlier in the step.
    pub(super) content_worked: bool,
}

impl<'a> Step<'a> {
    /// A step that began at `started`.
    pub(super) fn new(
        pool: &'a PgPool,
        run_id: Uuid,
        caller: Uuid,
        jira: &'a JiraSource,
        limits: &'a StepLimits,
        started: Instant,
    ) -> Self {
        Self {
            pool,
            run_id,
            caller,
            jira,
            limits,
            jira_deadline: started + limits.total.saturating_sub(RESERVE.min(limits.total / 4)),
            units: 0,
            failures: 0,
            cursor_resets: 0,
            unproven: false,
            database_failed: false,
            sprints_failed: false,
            comments_failed: false,
            files_failed: false,
            phase: None,
            content_worked: false,
        }
    }
}

/// Does the next pieces of work for a run: lists the project, scans its issues, then imports
/// them. In every other status it does nothing and answers the status. `caller` is the user who
/// asks for the step.
///
/// Errors: `SourceCredentials` when Jira refuses the login (the run keeps its
/// state, a new token continues it), `SourceUnavailable` when Jira failed and
/// the step got nowhere, and `Conflict` when the destination cannot take the issues (a mapped
/// column is gone, or the project was archived): the run keeps its state and goes on once that
/// is repaired.
pub async fn run_step(
    state: &AppState,
    run_id: Uuid,
    caller: Uuid,
    jira: &JiraSource,
    limits: &StepLimits,
) -> Result<StepResult, AppError> {
    let started = Instant::now();
    let total_deadline = started + limits.total;
    let mut step = Step::new(&state.pool, run_id, caller, jira, limits, started);
    let mut wait: Option<(u32, &'static str)> = None;
    // Reading the run is bound by the step's deadline like everything else: a
    // database that does not answer must not hold the request open.
    let mut status =
        match tokio::time::timeout_at(total_deadline, store::step_state(step.pool, run_id)).await {
            Ok(state) => state?.status,
            Err(_) => return Err(AppError::Internal(STEP_TIMED_OUT.into())),
        };
    loop {
        if started.elapsed() >= limits.work {
            break;
        }
        let outcome = match tokio::time::timeout_at(total_deadline, step.unit()).await {
            // A login that Jira refused after the run was cancelled (or finished by another lane)
            // is no news: the step ends with the status of the run, as one that was never refused.
            Ok(Err(AppError::SourceCredentials)) if !still_working(step.pool, run_id).await => {
                break;
            }
            Ok(outcome) => outcome?,
            // Cut off: whatever was not committed is rolled back, claims expire.
            Err(_) => {
                step.failures += 1;
                break;
            }
        };
        match outcome {
            Some(Unit::Done) => {
                step.units += 1;
                step.failures = 0;
            }
            Some(Unit::Again) => {}
            Some(Unit::Failed) => {
                step.failures += 1;
                if step.failures >= MAX_FAILURES_IN_A_ROW {
                    break;
                }
            }
            Some(Unit::RateLimited(seconds)) => {
                wait = Some((seconds, "rate_limited"));
                break;
            }
            Some(Unit::Busy) => {
                wait = Some((BUSY_WAIT_SECONDS, "busy"));
                break;
            }
            // Nothing to do in this status.
            None => break,
        }
    }
    // The status as it is now, if the deadline leaves time to ask; the last one seen otherwise.
    if let Ok(Ok(now)) =
        tokio::time::timeout_at(total_deadline, store::step_state(step.pool, run_id)).await
    {
        status = now.status;
    }
    // Jira trouble is only news while the run still wants Jira: a run cancelled
    // meanwhile answers with its status. Units that only listed pages do not hide it when an
    // issue could not be read.
    if (step.units == 0 || (step.unproven && !step.content_worked))
        && step.failures > 0
        && wait.is_none()
        && matches!(status.as_str(), "listing" | "scanning" | "importing")
    {
        // Jira is not at fault when the database could not write: that is ours to report.
        return Err(if step.sprints_failed {
            AppError::Internal("The sprints of the import could not be written".into())
        } else if step.comments_failed {
            AppError::Internal("The comments of the import could not be written".into())
        } else if step.files_failed {
            AppError::Internal("The files of the import could not be written".into())
        } else if step.database_failed {
            AppError::Internal("The issues of the import could not be written".into())
        } else {
            AppError::SourceUnavailable
        });
    }
    Ok(StepResult {
        status,
        phase: step.phase,
        units: step.units,
        wait_seconds: wait.map_or(0, |wait| wait.0),
        wait_reason: wait.map(|wait| wait.1),
    })
}

/// Whether the run still wants Jira: it is listing, scanning or importing. A run that cannot be
/// read counts as working, so that an error is not hidden.
async fn still_working(pool: &PgPool, run_id: Uuid) -> bool {
    match store::step_state(pool, run_id).await {
        Ok(state) => matches!(state.status.as_str(), "listing" | "scanning" | "importing"),
        Err(_) => true,
    }
}

impl Step<'_> {
    /// One unit of work for the run's status, or `None` when there is nothing to do.
    async fn unit(&mut self) -> Result<Option<Unit>, AppError> {
        let run = store::step_state(self.pool, self.run_id).await?;
        match run.status.as_str() {
            "listing" => self.list_page().await.map(Some),
            "scanning" => self.scan_batch(&run).await.map(Some),
            "importing" => self.import_batch(&run).await,
            _ => Ok(None),
        }
    }

    /// Runs a Jira call, cut off at the step's deadline.
    pub(super) async fn jira_call<T>(
        &self,
        call: impl Future<Output = Result<T, JiraFetchError>>,
    ) -> Result<T, JiraFetchError> {
        match tokio::time::timeout_at(self.jira_deadline, call).await {
            Ok(result) => result,
            Err(_) => Err(JiraFetchError::Timeout),
        }
    }

    /// Reads one page of ids and writes it, if no other lane was faster. One lane
    /// lists at a time, in any process: the lane holds the run's listing lease,
    /// which expires by itself should the lane die. No transaction is open while
    /// Jira is called.
    async fn list_page(&mut self) -> Result<Unit, AppError> {
        let lease = Uuid::new_v4();
        let Some(start) =
            store::acquire_listing(self.pool, self.run_id, lease, self.limits.claim).await?
        else {
            // Either the listing is over, or another lane holds the lease.
            let run = store::step_state(self.pool, self.run_id).await?;
            return Ok(if run.status == "listing" {
                Unit::Busy
            } else {
                Unit::Again
            });
        };
        self.phase = Some("listing");
        let outcome = self.list_under_lease(lease, &start).await;
        // Every handled outcome gives the lease back; a lane that dies does not,
        // and its lease runs out.
        let released = store::release_listing(self.pool, self.run_id, lease).await;
        let unit = outcome?;
        released?;
        Ok(unit)
    }

    async fn list_under_lease(
        &mut self,
        lease: Uuid,
        start: &store::ListingStart,
    ) -> Result<Unit, AppError> {
        let project_id = start
            .source_project_id
            .as_deref()
            .ok_or_else(|| AppError::BadRequest("This run has no Jira project".into()))?;
        let cursor = start.cursor.as_deref();
        let page = match self.jira_call(self.jira.list_ids(project_id, cursor)).await {
            Ok(page) => page,
            Err(JiraFetchError::ExpiredCursor) => {
                // Known ids are ignored when the listing starts again, so
                // nothing is lost. Once per step: a Jira that refuses every
                // token would otherwise keep us here until the work limit.
                self.cursor_resets += 1;
                if self.cursor_resets > 1 {
                    return Err(AppError::SourceUnavailable);
                }
                if let Some(refused) = cursor {
                    store::clear_cursor(self.pool, self.run_id, lease, refused).await?;
                }
                return Ok(Unit::Again);
            }
            Err(error) => {
                return match classify(&error) {
                    Fault::Credentials => Err(AppError::SourceCredentials),
                    Fault::RateLimited(seconds) => Ok(Unit::RateLimited(seconds)),
                    Fault::Failure => Ok(Unit::Failed),
                }
            }
        };
        let written = store::write_listing_page(
            self.pool,
            self.run_id,
            lease,
            cursor,
            &page.ids,
            page.next.as_deref(),
        )
        .await?;
        Ok(match written {
            Written::Saved => Unit::Done,
            Written::Discarded => Unit::Again,
        })
    }

    /// Claims a batch of listed issues, reads them from Jira without their
    /// descriptions and writes what they are.
    async fn scan_batch(&mut self, run: &store::StepState) -> Result<Unit, AppError> {
        let project_id = run
            .source_project_id
            .as_deref()
            .ok_or_else(|| AppError::BadRequest("This run has no Jira project".into()))?;
        let claim = Uuid::new_v4();
        let rows = store::claim_rows(
            self.pool,
            Phase::SCAN,
            self.run_id,
            claim,
            i64::from(run.batch_size),
            self.limits.claim,
        )
        .await?;
        if rows.ids.is_empty() {
            let (waiting, held) = store::backlog(self.pool, Phase::SCAN, self.run_id, None).await?;
            if waiting == 0 {
                store::finish_scan(self.pool, self.run_id).await?;
                return Ok(Unit::Again);
            }
            return Ok(if held > 0 { Unit::Busy } else { Unit::Again });
        }
        self.phase = Some(Phase::SCAN.name);
        let used = rows.ids.len() as i16;
        let sprint_field = run.sprint_field.as_deref();
        let batch = match self
            .jira_call(self.jira.fetch(&rows.ids, Detail::Scan, sprint_field))
            .await
        {
            Ok(batch) => batch,
            Err(error) => {
                return self
                    .fetch_failed(Phase::SCAN, run, project_id, used, claim, error)
                    .await;
            }
        };
        let result = scan_result(batch, project_id, run.source_id.as_deref());
        match store::write_scan(self.pool, self.run_id, claim, &rows.ids, &result).await? {
            Written::Saved => {
                // Issues read alone for being marked `alone` say nothing about batches.
                if !rows.alone {
                    store::grow_batch(self.pool, Phase::SCAN, self.run_id, run.batch_size, used)
                        .await?;
                }
                // The last batch ends the scan, even if the step's work time is over.
                store::finish_scan(self.pool, self.run_id).await?;
                Ok(Unit::Done)
            }
            Written::Discarded => Ok(Unit::Again),
        }
    }

    /// A fetch failed: gives the claim back and decides what it means. Only an
    /// issue read alone can be charged, and only when Jira shows that it works.
    /// Credentials and rate limits never count, and a failed batch of several
    /// issues only makes batches smaller.
    ///
    /// The proof for a single issue is, best first: reading an issue of this run
    /// that was scanned before (reading works, so this issue is the problem; the
    /// step goes on, the issue is charged at once), or, when there is none or that
    /// read proves nothing, the project call. The project call only shows that Jira
    /// is up: reading may be broken for every issue. The issue is then charged at
    /// most once in the attempt spacing, whatever the number of steps, and the unit
    /// counts as a failure, so that three in a row end the step, which then answers
    /// that the source is unavailable. A probe that fails is the outcome of the
    /// unit and nothing is charged; neither is anything when the run was cancelled
    /// or the claim taken over meanwhile, and then no probe is sent. In the phases of threads and
    /// files (`Phase::reads_prove` is false) reading an issue proves nothing about their
    /// endpoints: the probe still reads, but an attempt is charged with the spacing whatever it
    /// shows.
    pub(super) async fn fetch_failed(
        &mut self,
        phase: Phase,
        run: &store::StepState,
        project_id: &str,
        used: i16,
        claim: Uuid,
        error: JiraFetchError,
    ) -> Result<Unit, AppError> {
        let claimed_with = run.batch_size;
        let single = used == 1;
        let mut fault = classify(&error);
        if single && matches!(fault, Fault::Failure) {
            match self
                .prove_jira_works(Held::Row(phase), run, project_id, claim)
                .await?
            {
                Proof::Reads if phase.reads_prove => {
                    store::release_claim(self.pool, phase, self.run_id, claim, Charge::Now).await?;
                    return Ok(Unit::Again);
                }
                // Reading an issue says nothing of the endpoint of the phase: only the spacing
                // keeps a short outage from failing a row.
                Proof::Reads | Proof::ProjectOnly => {
                    let spaced = Charge::Spaced(self.limits.attempt_spacing);
                    let failed =
                        store::release_claim(self.pool, phase, self.run_id, claim, spaced).await?;
                    // A thread whose last attempt this was is settled: the step has worked, and
                    // the others go on. Otherwise the thread rests for the spacing (the claim
                    // leaves it alone), so the next unit takes another one.
                    if failed && !phase.reads_prove {
                        return Ok(Unit::Done);
                    }
                    self.unproven = true;
                    return Ok(Unit::Failed);
                }
                Proof::NotOurs => {
                    store::release_claim(self.pool, phase, self.run_id, claim, Charge::No).await?;
                    return Ok(Unit::Again);
                }
                Proof::Refused(probe) => fault = probe,
            }
        }
        store::release_claim(self.pool, phase, self.run_id, claim, Charge::No).await?;
        match fault {
            Fault::Credentials => Err(AppError::SourceCredentials),
            Fault::RateLimited(seconds) => Ok(Unit::RateLimited(seconds)),
            Fault::Failure => {
                if !single {
                    store::shrink_batch(self.pool, phase, self.run_id, claimed_with, used).await?;
                }
                Ok(Unit::Failed)
            }
        }
    }
}

/// What a probe checks before it sends a request: that the work it is for is still its own.
#[derive(Clone, Copy)]
pub(super) enum Held {
    /// An open row of an issue phase that carries the claim.
    Row(Phase),
    /// A file that carries the claim.
    File,
}

/// What the probe after a failed read of one issue showed.
pub(super) enum Proof {
    /// An issue scanned before can be read: reading works, this issue is the problem.
    Reads,
    /// Only the project call works: Jira is up, but reading may be broken for all.
    ProjectOnly,
    /// The run was cancelled or the claim taken over while the read was in flight: no
    /// request was sent.
    NotOurs,
    /// The probe failed: its fault is the outcome and nothing is charged.
    Refused(Fault),
}

impl Step<'_> {
    /// How much of an issue a probe for this work reads.
    fn probe_detail(held: Held) -> Detail {
        match held {
            Held::Row(phase) => phase.probe,
            Held::File => Detail::Scan,
        }
    }

    async fn still_ours(&self, held: Held, claim: Uuid) -> Result<bool, AppError> {
        match held {
            Held::Row(phase) => store::claim_is_ours(self.pool, phase, self.run_id, claim).await,
            Held::File => super::files::claim_is_ours(self.pool, self.run_id, claim).await,
        }
    }

    /// Reads an issue of this run that was scanned before, picked at random, with the fields the
    /// phase reads, and throws the answer away; without one, or when it proves nothing (the issue
    /// is gone or retriable), asks for the project. Within the step's deadline. Right before each
    /// request the run must still be in the phase and the claim still be this lane's.
    pub(super) async fn prove_jira_works(
        &self,
        held: Held,
        run: &store::StepState,
        project_id: &str,
        claim: Uuid,
    ) -> Result<Proof, AppError> {
        // The reference is looked up first: ownership can change while it is, so it is checked
        // right before each request, not before the lookup.
        let reference = store::scanned_reference(self.pool, self.run_id, claim).await?;
        if let Some(reference) = reference {
            if !self.still_ours(held, claim).await? {
                return Ok(Proof::NotOurs);
            }
            let detail = Self::probe_detail(held);
            // Only the scan asks for the sprints.
            let sprint_field = run
                .sprint_field
                .as_deref()
                .filter(|_| detail == Detail::Scan);
            match self
                .jira_call(
                    self.jira
                        .fetch(std::slice::from_ref(&reference), detail, sprint_field),
                )
                .await
            {
                Ok(read) if read.issues.iter().any(|issue| issue.source_id == reference) => {
                    return Ok(Proof::Reads);
                }
                Ok(_) => {}
                Err(error) => return Ok(Proof::Refused(classify(&error))),
            }
        }
        if !self.still_ours(held, claim).await? {
            return Ok(Proof::NotOurs);
        }
        Ok(match self.jira_call(self.jira.project(project_id)).await {
            Ok(_) => Proof::ProjectOnly,
            Err(error) => Proof::Refused(classify(&error)),
        })
    }
}

/// Text for a column: Postgres does not store NUL.
pub(super) fn clean(text: &str) -> String {
    text.replace('\0', "")
}

/// The first year of the database's calendar, 4713 BC, as astronomers count. Its last one is beyond
/// what a date here can hold.
const FIRST_YEAR: i32 = -4712;

fn has_storable_dates(sprint: &SyncSprint) -> bool {
    [sprint.start_date, sprint.end_date]
        .iter()
        .flatten()
        .all(|date| date.year() >= FIRST_YEAR)
}

/// Everybody an issue names: its reporter, its assignee and the authors of its public comments.
fn people_of(fetched: &FetchedIssue) -> impl Iterator<Item = &SourcePerson> {
    let item = &fetched.item;
    item.reporter
        .iter()
        .chain(item.assignee.iter().flatten())
        .chain(&fetched.comment_authors)
}

/// What the run keeps of a fetched batch, with every person once. An issue that
/// Jira places in another project than `project_id`, or in none that Jira names,
/// is only reported as moved or as unplaced: no title, key or person of it is kept. Neither
/// is anything of an issue that names a person whose account id is too long to store.
fn scan_result(batch: FetchedBatch, project_id: &str, source_id: Option<&str>) -> ScanResult {
    let mut people: BTreeMap<String, ScannedPerson> = BTreeMap::new();
    let mut see = |person: &SourcePerson| {
        let email = person
            .email
            .as_deref()
            .map(str::trim)
            .filter(|email| !email.is_empty())
            .map(clean);
        let entry = people
            .entry(clean(&person.account_id))
            .or_insert_with_key(|account_id| ScannedPerson {
                account_id: account_id.clone(),
                display_name: String::new(),
                email: None,
            });
        if entry.display_name.is_empty() {
            entry.display_name = clean(&person.display_name);
        }
        if entry.email.is_none() {
            entry.email = email;
        }
    };
    let mut issues = Vec::with_capacity(batch.issues.len());
    let mut moved = Vec::new();
    let mut unplaced = Vec::new();
    let mut unstorable = Vec::new();
    for fetched in &batch.issues {
        match fetched.project_id.as_deref() {
            None => {
                unplaced.push(fetched.source_id.clone());
                continue;
            }
            Some(project) if project != project_id => {
                moved.push(fetched.source_id.clone());
                continue;
            }
            Some(_) => {}
        }
        if people_of(fetched).any(|person| clean(&person.account_id).len() > MAX_ACCOUNT_ID_BYTES) {
            unstorable.push(fetched.source_id.clone());
            continue;
        }
        let item = &fetched.item;
        // The single import refuses a whole request for one sprint the database cannot
        // store. A run cannot refuse: it does not keep that sprint, and an issue that names
        // it says nothing about its sprints, as one whose field cannot be read.
        let (stored, refused): (Vec<&SyncSprint>, Vec<&SyncSprint>) =
            fetched.sprints.iter().partition(|sprint| {
                jira_sprints::validate(source_id, std::slice::from_ref(*sprint)).is_ok()
                    && has_storable_dates(sprint)
            });
        people_of(fetched).for_each(&mut see);
        issues.push(ScannedIssue {
            source_id: fetched.source_id.clone(),
            key: clean(&item.external_id),
            title: clean(&item.title),
            issue_type: clean(&item.issue_type),
            status: clean(&item.status),
            attachment_count: item.attachments.len().min(i32::MAX as usize) as i32,
            attachment_bytes: item
                .attachments
                .iter()
                .fold(0i64, |sum, file| sum.saturating_add(file.size.max(0))),
            sprint_ids: item.sprint_ids.clone().filter(|_| refused.is_empty()),
            sprints: stored.into_iter().cloned().collect(),
        });
    }
    ScanResult {
        issues,
        retriable: batch.retriable,
        moved,
        unplaced,
        unstorable,
        // A `BTreeMap` is in `account_id` order (bytewise, as `COLLATE "C"`).
        people: people.into_values().collect(),
    }
}
