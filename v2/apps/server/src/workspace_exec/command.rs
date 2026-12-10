//! Fenced synchronous commands for the legacy local workspace sandbox.
use super::{now_ms, render, ConsumedWorkspaceExec, WorkspaceExecDispatcher, WorkspaceExecOutput};
use crate::delegated_process::{self, CancelOnDrop, GrantDeadline, RESULT_MARGIN_MS};
use orkestr_runtime::{
    worker_sandbox::{WorkerCancellation, WorkerLimits, WorkerSandboxError},
    workspace_exec::CommandKind,
};
use std::{sync::Arc, time::Duration};
use tokio::sync::oneshot;

const SPAWN_DEADLINE: &str = "workspace command spawn deadline";
const SPAWN_CANCELLED: &str = "workspace command cancelled before spawn";
const INSUFFICIENT_LIFETIME: &str = "workspace command grant has insufficient lifetime";
const MIN_TRUSTED_RUN_MS: i64 = 1_000;

#[derive(Debug, PartialEq, Eq)]
enum SpawnFailure {
    SpawnDeadline,
    Cancelled,
    Limits(&'static str),
    Sandbox(WorkerSandboxError),
}

impl SpawnFailure {
    fn log(self, launch: &ConsumedWorkspaceExec) -> &'static str {
        log_unknown(launch, format_args!("{self:?}"));
        match self {
            Self::SpawnDeadline => SPAWN_DEADLINE,
            Self::Cancelled | Self::Sandbox(WorkerSandboxError::Cancelled) => SPAWN_CANCELLED,
            Self::Limits(message) => message,
            Self::Sandbox(_) => "workspace command spawn refused",
        }
    }
}

pub(super) fn check_admission(
    expires_at_ms: i64,
    managed: bool,
    trusted: bool,
) -> Result<(), &'static str> {
    // Managed commands use the Root manager's own launch and result bounds.
    if managed {
        return Ok(());
    }
    let remaining = expires_at_ms
        .checked_sub(now_ms()?)
        .ok_or(INSUFFICIENT_LIFETIME)?;
    let fits = if trusted {
        trusted_run_ms(remaining).is_some()
    } else {
        remaining > RESULT_MARGIN_MS
    };
    fits.then_some(()).ok_or(INSUFFICIENT_LIFETIME)
}

impl WorkspaceExecDispatcher {
    pub(super) async fn command(
        &self,
        launch: &Arc<ConsumedWorkspaceExec>,
        permit: tokio::sync::OwnedSemaphorePermit,
        retained: Box<dyn Send + 'static>,
    ) -> Result<WorkspaceExecOutput, &'static str> {
        let cancellation = WorkerCancellation::default();
        let _cleanup = CancelOnDrop(cancellation.clone());
        let child_cancel = cancellation.clone();
        let trusted = self.trusted();
        let maximum = self
            .sandbox
            .as_ref()
            .ok_or("legacy workspace sandbox absent")?
            .limits(CommandKind::Command)
            .ok_or("workspace command limits unavailable")?;
        let (store, credential, sandbox, cap) = (
            self.store.clone(),
            self.credential.clone(),
            self.sandbox
                .clone()
                .ok_or("legacy workspace sandbox absent")?,
            launch.clone(),
        );
        let deadline = GrantDeadline::new(launch.expires_at_ms())
            .ok_or_else(|| SpawnFailure::SpawnDeadline.log(launch))?;
        let (started, spawned_child) = oneshot::channel();
        let job = tokio::task::spawn_blocking(move || {
            check_spawn(deadline, &child_cancel).map_err(|error| error.log(&cap))?;
            let (child, limits) = store
                .with_workspace_exec_fence(&credential, &cap, |workspace| {
                    let limits = fenced_limits(
                        deadline,
                        &child_cancel,
                        cap.expires_at_ms(),
                        trusted.then_some(maximum),
                    )?;
                    sandbox
                        .start_before(
                            cap.source(),
                            workspace,
                            limits,
                            &child_cancel,
                            Some(deadline.spawn_by().into_std()),
                            Box::new((permit, retained, cap.clone())),
                        )
                        .map(|child| (child, limits))
                        .map_err(SpawnFailure::Sandbox)
                })
                .map_err(|error| {
                    log_unknown(&cap, format_args!("Authority({error:?})"));
                    "workspace command spawn fence refused"
                })?
                .map_err(|error| error.log(&cap))?;
            if started.send(()).is_err() {
                child_cancel.cancel();
            }
            // The actual reaper owns the accounting and grant even when this
            // bounded wait refuses cleanup. Never block SQLite on that wait.
            if !trusted {
                return child
                    .wait(&child_cancel)
                    .map_err(|_| "workspace command wait refused");
            }
            match child.wait_truncated(&child_cancel) {
                // Dropping the process already killed and reaped its cgroup.
                Err(WorkerSandboxError::Timeout) => Ok(render::timed_out(limits.timeout)),
                result => result.map_err(|_| "workspace command wait refused"),
            }
        });
        let (joined, refusal) =
            delegated_process::wait(job, spawned_child, &cancellation, deadline, || {
                self.store.check_workspace_exec(&self.credential, launch)
            })
            .await;
        if let Some(error) = refusal {
            log_unknown(launch, format_args!("Authority({error:?})"));
        }
        let output = joined.map_err(|_| "workspace command join refused")??;
        if refusal.is_some() {
            return Err("workspace command authority changed");
        }
        Ok(WorkspaceExecOutput {
            stdout: output.stdout,
            stderr: output.stderr,
            exit_code: output.exit_code,
            signal: output.signal,
        })
    }
}

fn log_unknown(launch: &ConsumedWorkspaceExec, reason: std::fmt::Arguments<'_>) {
    eprintln!(
        "workspace_exec delivery unknown: delegation_id={} reason={reason}",
        launch.id()
    );
}

fn check_spawn(
    deadline: GrantDeadline,
    cancellation: &WorkerCancellation,
) -> Result<(), SpawnFailure> {
    if cancellation.is_cancelled() {
        return Err(SpawnFailure::Cancelled);
    }
    if !deadline.can_spawn() {
        return Err(SpawnFailure::SpawnDeadline);
    }
    Ok(())
}

fn fenced_limits(
    deadline: GrantDeadline,
    cancellation: &WorkerCancellation,
    expires_at_ms: i64,
    trusted: Option<WorkerLimits>,
) -> Result<WorkerLimits, SpawnFailure> {
    check_spawn(deadline, cancellation)?;
    let now = now_ms().map_err(SpawnFailure::Limits)?;
    match trusted {
        Some(maximum) => trusted_limits(expires_at_ms, now, maximum),
        None => command_limits(expires_at_ms, now),
    }
    .map_err(SpawnFailure::Limits)
}

fn command_limits(expires_at_ms: i64, now_ms: i64) -> Result<WorkerLimits, &'static str> {
    let remaining = expires_at_ms
        .checked_sub(now_ms)
        .filter(|remaining| *remaining > 0)
        .ok_or("workspace command expired")?;
    Ok(WorkerLimits {
        timeout: Duration::from_millis(remaining.min(30_000) as u64),
        max_output_bytes: 128 * 1024,
    })
}

/// Trusted short commands keep a margin so a timed-out command still returns
/// its bounded result inside the consumed delegation lifetime.
fn trusted_limits(
    expires_at_ms: i64,
    now_ms: i64,
    maximum: WorkerLimits,
) -> Result<WorkerLimits, &'static str> {
    let remaining = expires_at_ms
        .checked_sub(now_ms)
        .and_then(trusted_run_ms)
        .ok_or("workspace command expired")?;
    Ok(WorkerLimits {
        timeout: Duration::from_millis(remaining as u64).min(maximum.timeout),
        max_output_bytes: maximum.max_output_bytes,
    })
}

fn trusted_run_ms(remaining: i64) -> Option<i64> {
    remaining
        .checked_sub(RESULT_MARGIN_MS)
        .filter(|runtime| *runtime >= MIN_TRUSTED_RUN_MS)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::delegated_process::deadline_in;
    use tokio::time;

    #[test]
    fn legacy_admission_refuses_a_grant_with_only_the_result_margin() {
        let now = now_ms().unwrap();
        assert_eq!(
            check_admission(now + RESULT_MARGIN_MS, false, false),
            Err(INSUFFICIENT_LIFETIME)
        );
        assert_eq!(
            check_admission(now + RESULT_MARGIN_MS + 5_000, false, false),
            Ok(())
        );
    }

    #[test]
    fn trusted_legacy_admission_requires_a_full_second_beyond_the_margin() {
        let now = now_ms().unwrap();
        assert_eq!(
            check_admission(now + RESULT_MARGIN_MS + 500, false, true),
            Err(INSUFFICIENT_LIFETIME)
        );
        assert_eq!(
            trusted_run_ms(RESULT_MARGIN_MS + MIN_TRUSTED_RUN_MS),
            Some(MIN_TRUSTED_RUN_MS)
        );
    }

    #[test]
    fn managed_admission_leaves_the_launch_window_to_root() {
        let short_expiry = now_ms().unwrap() + RESULT_MARGIN_MS;
        assert_eq!(check_admission(short_expiry, true, true), Ok(()));
        assert_eq!(
            check_admission(short_expiry, false, true),
            Err(INSUFFICIENT_LIFETIME)
        );
    }

    #[tokio::test(start_paused = true)]
    async fn fenced_launch_keeps_the_grant_cutoff_after_waiting_for_the_writer() {
        let deadline = deadline_in(Duration::from_secs(3));
        let cancellation = WorkerCancellation::default();
        let expires_at_ms = now_ms().unwrap() + 3_000;
        assert_eq!(check_spawn(deadline, &cancellation), Ok(()));
        time::advance(Duration::from_millis(350)).await;
        assert!(fenced_limits(deadline, &cancellation, expires_at_ms, None).is_ok());
        time::advance(Duration::from_millis(650)).await;
        assert!(matches!(
            fenced_limits(deadline, &cancellation, expires_at_ms, None),
            Err(SpawnFailure::SpawnDeadline)
        ));
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn dropping_the_run_before_started_refuses_the_fenced_launch() {
        let deadline = deadline_in(Duration::from_secs(10));
        let (entered_queue, queued) = oneshot::channel();
        let (release_fence, released) = oneshot::channel();
        let (checked, result) = oneshot::channel();
        let run = tokio::spawn(async move {
            let cancellation = WorkerCancellation::default();
            let _cleanup = CancelOnDrop(cancellation.clone());
            let work = tokio::task::spawn_blocking(move || {
                assert_eq!(check_spawn(deadline, &cancellation), Ok(()));
                entered_queue.send(()).unwrap();
                released.blocking_recv().unwrap();
                checked
                    .send(fenced_limits(deadline, &cancellation, i64::MAX, None))
                    .unwrap();
            });
            work.await.unwrap();
        });
        time::timeout(Duration::from_secs(2), queued)
            .await
            .unwrap()
            .unwrap();
        run.abort();
        assert!(run.await.unwrap_err().is_cancelled());
        release_fence.send(()).unwrap();
        assert!(matches!(
            time::timeout(Duration::from_secs(2), result)
                .await
                .unwrap()
                .unwrap(),
            Err(SpawnFailure::Cancelled)
        ));
    }

    #[test]
    fn command_timeout_never_extends_consumed_lease_or_thirty_second_limit() {
        assert_eq!(
            command_limits(90_000, 10_000).unwrap().timeout,
            Duration::from_secs(30)
        );
        assert_eq!(
            command_limits(12_345, 10_000).unwrap().timeout,
            Duration::from_millis(2345)
        );
        assert_eq!(
            command_limits(12_345, 10_000).unwrap().max_output_bytes,
            128 * 1024
        );
        assert!(command_limits(10_000, 10_000).is_err());
        assert!(command_limits(9_999, 10_000).is_err());
        assert!(command_limits(i64::MAX, -1).is_err());
    }

    #[test]
    fn trusted_timeout_keeps_result_margin_and_profile_ceiling() {
        let maximum = WorkerLimits {
            timeout: Duration::from_secs(20),
            max_output_bytes: 4096,
        };
        assert_eq!(
            trusted_limits(90_000, 10_000, maximum).unwrap().timeout,
            Duration::from_secs(20)
        );
        assert_eq!(
            trusted_limits(15_000, 10_000, maximum).unwrap().timeout,
            Duration::from_secs(3)
        );
        assert_eq!(
            trusted_limits(15_000, 10_000, maximum)
                .unwrap()
                .max_output_bytes,
            4096
        );
        assert!(trusted_limits(12_999, 10_000, maximum).is_err());
        assert!(trusted_limits(i64::MAX, -1, maximum).is_err());
    }
}
