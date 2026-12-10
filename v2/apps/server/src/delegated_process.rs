//! Launch and monitor bounds for a local process with a one-use Core grant.
use orkestr_runtime::worker_sandbox::WorkerCancellation;
use orkestr_v2_application::runtime::RuntimeStoreError;
use std::{
    future::Future,
    time::{Duration, SystemTime},
};
use tokio::{
    sync::oneshot,
    task::{JoinError, JoinHandle},
    time::{self, Instant, MissedTickBehavior},
};

/// Leave time for Core to prepare a result while the grant is still current.
pub(super) const RESULT_MARGIN_MS: i64 = 2_000;
const CHECK_TIMEOUT: Duration = Duration::from_millis(50);
const CHECK_BUDGET: Duration = Duration::from_millis(500);

#[derive(Clone, Copy)]
pub(super) struct GrantDeadline {
    expires_at: Instant,
    spawn_by: Instant,
}

impl GrantDeadline {
    pub(super) fn new(expires_at_ms: i64) -> Option<Self> {
        let now = Instant::now();
        let expiry = SystemTime::UNIX_EPOCH
            .checked_add(Duration::from_millis(expires_at_ms.try_into().ok()?))?;
        let remaining = expiry.duration_since(SystemTime::now()).ok()?;
        Self::from_remaining(now, remaining).filter(|deadline| deadline.spawn_by > now)
    }

    fn from_remaining(now: Instant, remaining: Duration) -> Option<Self> {
        let spawn_window = remaining.checked_sub(Duration::from_millis(RESULT_MARGIN_MS as u64))?;
        Some(Self {
            expires_at: now.checked_add(remaining)?,
            spawn_by: now.checked_add(spawn_window)?,
        })
    }

    pub(super) fn can_spawn(self) -> bool {
        Instant::now() < self.spawn_by
    }

    #[cfg(test)]
    pub(super) fn spawn_by(self) -> Instant {
        self.spawn_by
    }
}

pub(super) struct CancelOnDrop(pub(super) WorkerCancellation);

impl Drop for CancelOnDrop {
    fn drop(&mut self) {
        self.0.cancel();
    }
}

#[cfg(test)]
pub(super) fn deadline_in(remaining: Duration) -> GrantDeadline {
    GrantDeadline::from_remaining(Instant::now(), remaining).unwrap()
}

pub(super) async fn wait<T, F>(
    mut work: JoinHandle<T>,
    started: oneshot::Receiver<()>,
    cancellation: &WorkerCancellation,
    deadline: GrantDeadline,
    check: impl FnMut() -> F,
) -> (Result<T, JoinError>, Option<RuntimeStoreError>)
where
    F: Future<Output = Result<(), RuntimeStoreError>>,
{
    // The blocking owner signals only after the fenced spawn has committed.
    // If the launch failed, just collect its outcome and retained resources.
    if started.await.is_err() {
        return (work.await, None);
    }
    let refusal = tokio::select! {
        // The join includes physical cleanup. Result preparation still checks
        // fresh authority, even when a pending monitor is dropped here.
        biased;
        result = &mut work => return (result, None),
        _ = time::sleep_until(deadline.expires_at) => RuntimeStoreError::Expired,
        error = monitor(check) => error,
    };
    cancellation.cancel();
    (work.await, Some(refusal))
}

async fn monitor<F>(mut check: impl FnMut() -> F) -> RuntimeStoreError
where
    F: Future<Output = Result<(), RuntimeStoreError>>,
{
    let mut interval = time::interval(Duration::from_millis(25));
    interval.set_missed_tick_behavior(MissedTickBehavior::Skip);
    loop {
        interval.tick().await;
        if let Err(error) = check_authority(&mut check).await {
            return error;
        }
    }
}

async fn check_authority<F>(mut check: impl FnMut() -> F) -> Result<(), RuntimeStoreError>
where
    F: Future<Output = Result<(), RuntimeStoreError>>,
{
    let deadline = time::Instant::now() + CHECK_BUDGET;
    match time::timeout(CHECK_TIMEOUT, check()).await {
        Ok(result) => result,
        // A timed-out read may recover. An explicit error from Core takes
        // effect immediately, and the retry shares the original time budget.
        Err(_) => time::timeout_at(deadline, check())
            .await
            .unwrap_or(Err(RuntimeStoreError::Unavailable)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{cell::Cell, future::pending};

    #[test]
    fn grant_without_the_result_margin_cannot_spawn() {
        let now = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap()
            .as_millis() as i64;
        assert!(GrantDeadline::new(now + RESULT_MARGIN_MS).is_none());
        assert!(GrantDeadline::new(now + RESULT_MARGIN_MS + 5_000)
            .unwrap()
            .can_spawn());
    }

    #[tokio::test(start_paused = true)]
    async fn a_timed_out_check_gets_a_retry_with_time_to_complete() {
        let attempts = Cell::new(0);
        let result = check_authority(|| {
            attempts.set(attempts.get() + 1);
            let attempt = attempts.get();
            async move {
                if attempt == 1 {
                    pending::<()>().await;
                }
                time::sleep(Duration::from_millis(100)).await;
                Ok(())
            }
        })
        .await;
        assert_eq!(result, Ok(()));
        assert_eq!(attempts.get(), 2);
    }

    #[tokio::test(start_paused = true)]
    async fn persistent_timeouts_share_one_budget() {
        let started = time::Instant::now();
        assert_eq!(
            check_authority(pending).await,
            Err(RuntimeStoreError::Unavailable)
        );
        assert_eq!(started.elapsed(), CHECK_BUDGET);
    }

    #[tokio::test(start_paused = true)]
    async fn explicit_authority_refusal_is_immediate() {
        let started = time::Instant::now();
        let result = check_authority(|| async { Err(RuntimeStoreError::Fenced) }).await;
        assert_eq!(result, Err(RuntimeStoreError::Fenced));
        assert!(started.elapsed().is_zero());
    }

    #[tokio::test(start_paused = true)]
    async fn authority_monitor_waits_for_spawn_and_does_not_delay_completion() {
        let (started, spawned_child) = oneshot::channel();
        let (finish, finished) = oneshot::channel();
        let work = tokio::spawn(async move {
            finished.await.unwrap();
            42
        });
        let checks = Cell::new(0);
        let cancellation = WorkerCancellation::default();
        let observation = wait(
            work,
            spawned_child,
            &cancellation,
            deadline_in(Duration::from_secs(5)),
            || {
                checks.set(checks.get() + 1);
                pending()
            },
        );
        tokio::pin!(observation);
        assert!(time::timeout(Duration::from_secs(1), &mut observation)
            .await
            .is_err());
        assert_eq!(checks.get(), 0);
        started.send(()).unwrap();
        assert!(time::timeout(Duration::from_millis(10), &mut observation)
            .await
            .is_err());
        assert_eq!(checks.get(), 1);
        finish.send(()).unwrap();
        let (result, refusal) = time::timeout(Duration::from_millis(10), observation)
            .await
            .unwrap();
        assert_eq!(result.unwrap(), 42);
        assert_eq!(refusal, None);
    }

    #[tokio::test(start_paused = true)]
    async fn grant_expiry_interrupts_a_stalled_retry_and_waits_for_cleanup() {
        let deadline = deadline_in(Duration::from_secs(3));
        time::advance(Duration::from_millis(2_900)).await;
        let cancellation = WorkerCancellation::default();
        let child_cancel = cancellation.clone();
        let (started, spawned_child) = oneshot::channel();
        let work = tokio::spawn(async move {
            started.send(()).unwrap();
            while !child_cancel.is_cancelled() {
                time::sleep(Duration::from_millis(10)).await;
            }
            42
        });
        let (result, refusal) = time::timeout(
            Duration::from_secs(1),
            wait(work, spawned_child, &cancellation, deadline, pending),
        )
        .await
        .unwrap();
        assert_eq!(result.unwrap(), 42);
        assert_eq!(refusal, Some(RuntimeStoreError::Expired));
    }
}
