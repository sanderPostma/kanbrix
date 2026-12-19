//! Background jobs of a step.
//!
//! A job is a `tokio::spawn` task for one claimed row. The step that started it waits for it until
//! its own deadline and then answers `busy` while the job goes on, so a piece of work may take
//! longer than a request may. The login lives only in the memory of that task.
//!
//! A job renews the claim of its row every `StepLimits::job_renewal`, and stops at once when the
//! claim is no longer its own (another lane took the row after it ran out, or `cancel` cleared it)
//! or when the run is no longer importing. It has a total limit of `StepLimits::job_total`. What a
//! job writes at its end still checks the claim and the run in the transaction that writes it: the
//! renewal only makes a job that has lost its row stop reading.
//!
//! The task of a job is owned by a second one (`start`) that nobody has to wait for: it notices when
//! the work ended abnormally, has the row charged for it, and finishes the run when the job was the
//! last thing that was open.
//!
//! What a job works on, and the SQL that counts and claims, belong to the phase that uses it
//! (`comments.rs`). This file holds what every kind of job shares.

use super::store;
use crate::common::error::AppError;
use sqlx::PgPool;
use std::future::Future;
use std::time::Duration;
use tokio::task::JoinHandle;
use tokio::time::Instant;
use uuid::Uuid;

/// How supervised work ended.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum JobEnd<T> {
    /// The work ended by itself.
    Done(T),
    /// The claim is no longer the job's own, or the run is no longer importing. The work was
    /// dropped where it was, and nothing is written for it.
    Lost,
    /// The job's total time ran out. The work was dropped where it was.
    TimedOut,
}

/// Runs `work`, renewing the claim every `renewal` with `renew` (`true`: still ours), until the
/// work ends, the claim is lost, or `total` is over. A renewal that fails for a database reason is
/// tried again at the next beat: the claim only matters once it has run out.
pub(super) async fn supervise<T, Renew, Renewal>(
    renewal: Duration,
    total: Duration,
    mut renew: Renew,
    work: impl Future<Output = T>,
) -> JobEnd<T>
where
    Renew: FnMut() -> Renewal,
    Renewal: Future<Output = Result<bool, AppError>>,
{
    tokio::pin!(work);
    let renewal = renewal.max(Duration::from_millis(1));
    let deadline = Instant::now() + total;
    let mut beat = tokio::time::interval_at(Instant::now() + renewal, renewal);
    beat.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        tokio::select! {
            output = &mut work => return JobEnd::Done(output),
            () = tokio::time::sleep_until(deadline) => return JobEnd::TimedOut,
            _ = beat.tick() => match renew().await {
                Ok(true) => {}
                Ok(false) => return JobEnd::Lost,
                Err(error) => tracing::warn!("Renewing the claim of a job failed: {error:?}"),
            },
        }
    }
}

/// Runs `work` to its end, renewing the claim every `renewal` with `renew` meanwhile. Unlike
/// `supervise` it never drops the work: it is for what must not be cut off in the middle (a file
/// that is being stored), and keeps the claim alive for as long as that takes. Whether the claim
/// is still ours is not its concern.
///
/// The work and the renewal are polled together. A renewal may wait for a connection that the
/// work holds (a pool that is full), so the work must go on while it waits; and a renewal that
/// takes longer than a beat is given up on, and a new one is tried at the next beat.
pub(super) async fn keep_renewing<T, Renew, Renewal>(
    renewal: Duration,
    mut renew: Renew,
    work: impl Future<Output = T>,
) -> T
where
    Renew: FnMut() -> Renewal,
    Renewal: Future<Output = Result<bool, AppError>>,
{
    tokio::pin!(work);
    let renewal = renewal.max(Duration::from_millis(1));
    let mut beat = tokio::time::interval_at(Instant::now() + renewal, renewal);
    beat.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let mut renewing = None;
    loop {
        tokio::select! {
            output = &mut work => return output,
            _ = beat.tick(), if renewing.is_none() => {
                renewing = Some(Box::pin(tokio::time::timeout(renewal, renew())));
            }
            ended = async {
                match renewing.as_mut() {
                    Some(running) => running.await,
                    None => std::future::pending().await,
                }
            } => {
                renewing = None;
                match ended {
                    Ok(Ok(_)) => {}
                    Ok(Err(error)) => tracing::warn!("Renewing the claim of a job failed: {error:?}"),
                    Err(_) => tracing::warn!("Renewing the claim of a job took too long"),
                }
            }
        }
    }
}

/// Starts a job: `work` in a task of its own, and a task that owns it and sees it through whether
/// or not a step still waits. Work that ends abnormally (a panic) settles nothing, so `crashed` is
/// run for it: it charges the row an attempt under the claim of the job, because the row would
/// otherwise be started again and again, and says what a waiting step is told. At the end, however
/// the work ended, the run is finished if nothing else is open.
pub(super) fn start<T, Crashed>(
    pool: PgPool,
    run_id: Uuid,
    work: impl Future<Output = T> + Send + 'static,
    crashed: impl FnOnce() -> Crashed + Send + 'static,
) -> JoinHandle<T>
where
    T: Send + 'static,
    Crashed: Future<Output = T> + Send,
{
    let worker = tokio::spawn(work);
    tokio::spawn(async move {
        let end = match worker.await {
            Ok(end) => end,
            Err(joined) => {
                tracing::error!("A job of run {run_id} ended abnormally: {joined}");
                crashed().await
            }
        };
        if let Err(error) = store::finish_run(&pool, run_id).await {
            tracing::error!("Finishing run {run_id} failed: {error:?}");
        }
        end
    })
}

/// What the step that started a job sees when it waits for it.
pub(super) enum Waited<T> {
    /// The job ended in time.
    Ended(T),
    /// The job is still at work when the step's deadline came: the step answers `busy`.
    Running,
    /// The task that owns the job panicked or was cancelled. What the job itself does abnormally
    /// is settled by that task (see `start`).
    Crashed(String),
}

/// Waits for the job until `deadline`. A job that is still running when the wait ends is not
/// stopped: it goes on by itself.
pub(super) async fn wait_for<T>(job: &mut JoinHandle<T>, deadline: Instant) -> Waited<T> {
    match tokio::time::timeout_at(deadline, job).await {
        Err(_) => Waited::Running,
        Ok(Ok(output)) => Waited::Ended(output),
        Ok(Err(joined)) => Waited::Crashed(joined.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU32, Ordering};
    use std::sync::Arc;

    const BEAT: Duration = Duration::from_millis(10);
    const LONG: Duration = Duration::from_secs(30);

    #[tokio::test]
    async fn work_that_ends_before_the_first_beat_is_never_renewed() {
        let renewed = Arc::new(AtomicU32::new(0));
        let counted = renewed.clone();
        let end = supervise(
            LONG,
            LONG,
            move || {
                counted.fetch_add(1, Ordering::SeqCst);
                async { Ok(true) }
            },
            async { 7 },
        )
        .await;
        assert_eq!(end, JobEnd::Done(7));
        assert_eq!(renewed.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn the_claim_is_renewed_at_every_beat_while_the_work_goes_on() {
        let renewed = Arc::new(AtomicU32::new(0));
        let counted = renewed.clone();
        let seen = renewed.clone();
        let end = supervise(
            BEAT,
            LONG,
            move || {
                counted.fetch_add(1, Ordering::SeqCst);
                async { Ok(true) }
            },
            // The work ends by itself once three renewals went by.
            async move {
                while seen.load(Ordering::SeqCst) < 3 {
                    tokio::time::sleep(Duration::from_millis(1)).await;
                }
                "slow"
            },
        )
        .await;
        assert_eq!(end, JobEnd::Done("slow"));
        assert!(renewed.load(Ordering::SeqCst) >= 3);
    }

    #[tokio::test]
    async fn a_lost_claim_stops_the_work_where_it_is() {
        let dropped = Arc::new(AtomicU32::new(0));
        struct Marker(Arc<AtomicU32>);
        impl Drop for Marker {
            fn drop(&mut self) {
                self.0.fetch_add(1, Ordering::SeqCst);
            }
        }
        let marker = Marker(dropped.clone());
        let end: JobEnd<()> = supervise(BEAT, LONG, || async { Ok(false) }, async move {
            let _held = marker;
            std::future::pending::<()>().await
        })
        .await;
        assert_eq!(end, JobEnd::Lost);
        assert_eq!(dropped.load(Ordering::SeqCst), 1, "the work was dropped");
    }

    #[tokio::test]
    async fn the_total_limit_stops_work_that_never_ends() {
        let end: JobEnd<()> = supervise(
            LONG,
            Duration::from_millis(30),
            || async { Ok(true) },
            std::future::pending(),
        )
        .await;
        assert_eq!(end, JobEnd::TimedOut);
    }

    #[tokio::test]
    async fn a_renewal_that_fails_for_a_database_reason_is_tried_again() {
        let tries = Arc::new(AtomicU32::new(0));
        let counted = tries.clone();
        let end = supervise(
            BEAT,
            LONG,
            move || {
                let attempt = counted.fetch_add(1, Ordering::SeqCst);
                async move {
                    if attempt < 2 {
                        Err(AppError::Internal("the database is away".into()))
                    } else {
                        Ok(false)
                    }
                }
            },
            std::future::pending::<()>(),
        )
        .await;
        assert_eq!(end, JobEnd::Lost);
        assert_eq!(tries.load(Ordering::SeqCst), 3);
    }

    #[tokio::test]
    async fn work_that_must_not_be_cut_off_is_finished_while_the_claim_is_renewed() {
        let renewed = Arc::new(AtomicU32::new(0));
        let counted = renewed.clone();
        let seen = renewed.clone();
        let output = tokio::time::timeout(
            Duration::from_secs(5),
            keep_renewing(
                BEAT,
                move || {
                    counted.fetch_add(1, Ordering::SeqCst);
                    // The claim is gone: the work goes on all the same.
                    async { Ok(false) }
                },
                async move {
                    while seen.load(Ordering::SeqCst) < 3 {
                        tokio::time::sleep(Duration::from_millis(1)).await;
                    }
                    "stored"
                },
            ),
        )
        .await
        .expect("the claim was never renewed, so the work could not end");
        assert_eq!(output, "stored");
        assert!(renewed.load(Ordering::SeqCst) >= 3);
    }

    #[tokio::test]
    async fn work_that_must_not_be_cut_off_is_polled_while_a_renewal_is_stuck() {
        // The renewal waits for something the work holds (a connection of a pool of one): it never
        // ends by itself. The work has to be polled all the same, or it never lets go.
        let output = tokio::time::timeout(
            Duration::from_secs(5),
            keep_renewing(
                BEAT,
                std::future::pending::<Result<bool, AppError>>,
                async {
                    tokio::time::sleep(Duration::from_millis(60)).await;
                    "stored"
                },
            ),
        )
        .await
        .expect("the work was not polled while the renewal waited");
        assert_eq!(output, "stored");
    }

    #[tokio::test]
    async fn a_renewal_that_takes_longer_than_a_beat_is_given_up_and_tried_again() {
        let tries = Arc::new(AtomicU32::new(0));
        let counted = tries.clone();
        let seen = tries.clone();
        let output = tokio::time::timeout(
            Duration::from_secs(5),
            keep_renewing(
                BEAT,
                move || {
                    counted.fetch_add(1, Ordering::SeqCst);
                    std::future::pending::<Result<bool, AppError>>()
                },
                async move {
                    while seen.load(Ordering::SeqCst) < 3 {
                        tokio::time::sleep(Duration::from_millis(1)).await;
                    }
                    "stored"
                },
            ),
        )
        .await
        .expect("a stuck renewal was never given up");
        assert_eq!(output, "stored");
    }

    #[tokio::test]
    async fn work_that_ends_before_the_first_beat_is_not_renewed_when_it_must_not_be_cut_off() {
        let renewed = Arc::new(AtomicU32::new(0));
        let counted = renewed.clone();
        let output = keep_renewing(
            LONG,
            move || {
                counted.fetch_add(1, Ordering::SeqCst);
                async { Ok(true) }
            },
            async { 9 },
        )
        .await;
        assert_eq!(output, 9);
        assert_eq!(renewed.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn the_step_stops_waiting_at_its_deadline_and_the_job_goes_on() {
        let (tx, rx) = tokio::sync::oneshot::channel::<()>();
        let mut job = tokio::spawn(async move {
            rx.await.unwrap();
            5
        });
        let waited = wait_for(&mut job, Instant::now() + Duration::from_millis(20)).await;
        assert!(matches!(waited, Waited::Running));
        tx.send(()).unwrap();
        assert!(matches!(
            wait_for(&mut job, Instant::now() + LONG).await,
            Waited::Ended(5)
        ));
    }

    #[tokio::test]
    async fn a_task_that_panicked_is_reported() {
        let mut job: JoinHandle<u32> = tokio::spawn(async { panic!("job failed") });
        assert!(matches!(
            wait_for(&mut job, Instant::now() + LONG).await,
            Waited::Crashed(_)
        ));
    }
}
