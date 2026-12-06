//! A bounded wait for Root observations, including its shared control queue.
use crate::window_runtime::manager_client::ManagerError;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

// The existing control/setup allowance includes queueing behind other windows.
const CONTROL_ALLOWANCE: Duration = Duration::from_secs(5);

#[derive(Clone, Copy)]
pub(super) struct ControlAttempt {
    pub(super) until: Instant,
    local_until: Instant,
}

impl ControlAttempt {
    pub(super) fn local_open(self) -> bool {
        Instant::now() < self.local_until
    }
}

pub(super) fn attempt(work: Instant, lease_ms: i64) -> Result<ControlAttempt, ManagerError> {
    let (now, wall) = clocks()?;
    attempt_at(now, wall, work, lease_ms, CONTROL_ALLOWANCE)
}

pub(super) fn deadline(work: Instant, lease_ms: i64) -> Result<Instant, ManagerError> {
    within(work, lease_ms, CONTROL_ALLOWANCE)
}

/// The earliest of `now + allowance`, the window's work deadline and the run
/// lease; `Deadline` once either bound has passed. A longer allowance spans
/// several control attempts across a Root stall (`manager_stall`).
pub(super) fn within(
    work: Instant,
    lease_ms: i64,
    allowance: Duration,
) -> Result<Instant, ManagerError> {
    let (now, wall) = clocks()?;
    deadline_at(now, wall, work, lease_ms, allowance)
}

fn clocks() -> Result<(Instant, Duration), ManagerError> {
    // Translating the later wall sample onto the earlier monotonic sample
    // rounds toward an earlier lease deadline.
    let now = Instant::now();
    let wall = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|_| ManagerError::Deadline)?;
    Ok((now, wall))
}

/// One control attempt's own allowance, queueing behind other windows included.
pub(super) const fn control_allowance() -> Duration {
    CONTROL_ALLOWANCE
}

fn deadline_at(
    now: Instant,
    wall: Duration,
    work: Instant,
    lease_ms: i64,
    allowance: Duration,
) -> Result<Instant, ManagerError> {
    Ok(attempt_at(now, wall, work, lease_ms, allowance)?.until)
}

fn attempt_at(
    now: Instant,
    wall: Duration,
    work: Instant,
    lease_ms: i64,
    allowance: Duration,
) -> Result<ControlAttempt, ManagerError> {
    let lease = u64::try_from(lease_ms)
        .ok()
        .and_then(|ms| Duration::from_millis(ms).checked_sub(wall))
        .filter(|remaining| !remaining.is_zero())
        .and_then(|remaining| now.checked_add(remaining))
        .ok_or(ManagerError::Deadline)?;
    let control = now.checked_add(allowance).ok_or(ManagerError::Deadline)?;
    let local_until = work.min(lease);
    let until = control.min(local_until);
    if until <= now {
        return Err(ManagerError::Deadline);
    }
    Ok(ControlAttempt { until, local_until })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn observation_wait_uses_earliest_control_work_and_lease_bound() {
        let now = Instant::now();
        let wall = Duration::from_micros(1_000_500);
        for (work_ms, lease_ms, expected_us) in [
            (10_000, 20_000, 5_000_000),
            (2_000, 20_000, 2_000_000),
            (10_000, 2_000, 999_500),
        ] {
            assert_eq!(
                deadline_at(
                    now,
                    wall,
                    now + Duration::from_millis(work_ms),
                    lease_ms,
                    CONTROL_ALLOWANCE
                ),
                Ok(now + Duration::from_micros(expected_us))
            );
        }
        for work in [now, now - Duration::from_millis(1)] {
            assert_eq!(
                deadline_at(now, wall, work, 20_000, CONTROL_ALLOWANCE),
                Err(ManagerError::Deadline)
            );
        }
        for lease_ms in [-1, 0, 999, 1_000] {
            assert_eq!(
                deadline_at(
                    now,
                    wall,
                    now + CONTROL_ALLOWANCE,
                    lease_ms,
                    CONTROL_ALLOWANCE
                ),
                Err(ManagerError::Deadline)
            );
        }
    }

    #[test]
    fn in_flight_control_keeps_its_original_local_cutoff_after_an_extension() {
        let now = Instant::now();
        let past = now - Duration::from_secs(2);
        let expired = attempt_at(
            past,
            Duration::ZERO,
            past + Duration::from_secs(1),
            60_000,
            CONTROL_ALLOWANCE,
        )
        .unwrap();
        let extended = attempt_at(
            now,
            Duration::ZERO,
            now + Duration::from_secs(60),
            60_000,
            CONTROL_ALLOWANCE,
        )
        .unwrap();
        assert!(!expired.local_open());
        assert!(extended.local_open());
    }

    #[tokio::test]
    async fn queued_observation_can_complete_after_one_second_without_renewal() {
        let now = Instant::now();
        let bound = deadline_at(
            now,
            Duration::from_secs(1),
            now + Duration::from_secs(2),
            4_000,
            CONTROL_ALLOWANCE,
        )
        .unwrap();
        let result = tokio::time::timeout_at(bound.into(), async {
            tokio::time::sleep(Duration::from_millis(1_100)).await;
            17
        })
        .await;
        assert_eq!(result, Ok(17));
        assert_eq!(bound, now + Duration::from_secs(2));
    }

    #[tokio::test]
    async fn queue_wait_cannot_spend_run_lease_or_window_cleanup_margin() {
        for (work_ms, lease_ms) in [(30, 3_000), (2_000, 1_030)] {
            let now = Instant::now();
            let bound = deadline_at(
                now,
                Duration::from_secs(1),
                now + Duration::from_millis(work_ms),
                lease_ms,
                CONTROL_ALLOWANCE,
            )
            .unwrap();
            assert!(tokio::time::timeout_at(bound.into(), async {
                tokio::time::sleep(Duration::from_millis(100)).await;
            })
            .await
            .is_err());
        }
    }

    #[test]
    fn a_stall_allowance_still_ends_at_the_work_and_lease_bounds() {
        let now = Instant::now();
        let wall = Duration::from_secs(1);
        let grace = Duration::from_secs(30);
        // Plenty of work and lease: the full grace.
        assert_eq!(
            deadline_at(now, wall, now + Duration::from_secs(600), 600_000, grace),
            Ok(now + grace)
        );
        // The work deadline and the run lease stay the hard ends.
        assert_eq!(
            deadline_at(now, wall, now + Duration::from_secs(12), 600_000, grace),
            Ok(now + Duration::from_secs(12))
        );
        assert_eq!(
            deadline_at(now, wall, now + Duration::from_secs(600), 9_000, grace),
            Ok(now + Duration::from_secs(8))
        );
        assert_eq!(
            deadline_at(now, wall, now, 600_000, grace),
            Err(ManagerError::Deadline)
        );
    }
}
