//! The step: the work of an import run, a little at a time.
//!
//! A step is a loop of small units. Each unit looks at the run's status afresh,
//! does one piece of work for that status and saves it before the next begins.
//!
//! The Jira token and the login email exist only in the `JiraSource` that the
//! caller hands in. Nothing here stores or logs them. No database connection is
//! held while Jira is being called: what a unit needs is committed first, the
//! result is written in a second transaction.

use super::store::{self, Written};
use crate::common::error::AppError;
use crate::common::state::AppState;
use crate::domain::workspaces::jira_content::JiraFetchError;
use crate::domain::workspaces::jira_source::JiraSource;
use serde::Serialize;
use sqlx::PgPool;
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
}

impl Default for StepLimits {
    fn default() -> Self {
        Self {
            work: Duration::from_secs(20),
            total: Duration::from_secs(50),
            claim: Duration::from_secs(90),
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
enum Unit {
    /// Work was saved.
    Done,
    /// Nothing to save here (a page was discarded, a cursor reset): look at the run again.
    Again,
    /// Jira asked to wait this many seconds.
    RateLimited(u32),
    /// Other lanes hold everything that is left.
    Busy,
    /// Jira failed in a way that was handled.
    Failed,
}

/// What a Jira error means for the step.
enum Fault {
    Credentials,
    RateLimited(u32),
    Failure,
}

fn classify(error: &JiraFetchError) -> Fault {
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

struct Step<'a> {
    pool: &'a PgPool,
    run_id: Uuid,
    jira: &'a JiraSource,
    limits: &'a StepLimits,
    /// A Jira call that is still running at this time is cut off.
    jira_deadline: Instant,
    units: u32,
    /// Handled failures since the last unit that worked.
    failures: u32,
    /// Times a refused page token was dropped in this step.
    cursor_resets: u32,
    phase: Option<&'static str>,
}

/// Does the next pieces of work for a run: lists the project. In every other
/// status it does nothing and answers the status.
///
/// Errors: `SourceCredentials` when Jira refuses the login (the run keeps its
/// state, a new token continues it) and `SourceUnavailable` when Jira failed and
/// the step got nowhere.
pub async fn run_step(
    state: &AppState,
    run_id: Uuid,
    jira: &JiraSource,
    limits: &StepLimits,
) -> Result<StepResult, AppError> {
    let started = Instant::now();
    let total_deadline = started + limits.total;
    let mut step = Step {
        pool: &state.pool,
        run_id,
        jira,
        limits,
        jira_deadline: started + limits.total.saturating_sub(RESERVE.min(limits.total / 4)),
        units: 0,
        failures: 0,
        cursor_resets: 0,
        phase: None,
    };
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
    // meanwhile answers with its status.
    if step.units == 0
        && step.failures > 0
        && wait.is_none()
        && matches!(status.as_str(), "listing" | "scanning")
    {
        return Err(AppError::SourceUnavailable);
    }
    Ok(StepResult {
        status,
        phase: step.phase,
        units: step.units,
        wait_seconds: wait.map_or(0, |wait| wait.0),
        wait_reason: wait.map(|wait| wait.1),
    })
}

impl Step<'_> {
    /// One unit of work for the run's status, or `None` when there is nothing to do.
    async fn unit(&mut self) -> Result<Option<Unit>, AppError> {
        let run = store::step_state(self.pool, self.run_id).await?;
        match run.status.as_str() {
            "listing" => self.list_page().await.map(Some),
            _ => Ok(None),
        }
    }

    /// Runs a Jira call, cut off at the step's deadline.
    async fn jira_call<T>(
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
}
