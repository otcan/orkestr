//! Spacing of the Deep loop's `managed_pending` checks.
//!
//! The Deep loop steps its provider pump about every 10 ms. Each
//! `managed_pending` check is a round trip to the Root manager, which answers
//! the control requests of every window one at a time. One check per loop step
//! from about eight Deep windows saturated it on 2026-11-10 (ORK-781): checks
//! missed their 5 s deadline and every one of those runs was cancelled.
//!
//! A managed tool call waits in Root's queue until the next check. While no
//! call arrives, the checks back off: the first is immediate, then 250 ms,
//! 500 ms and from then on 1 s apart. A call that finds an idle window
//! therefore waits at most 1 s longer than before. After a call is found, the
//! next check runs as soon as that call is handled, so a burst of calls is not
//! slowed. Ten idle seconds cost at most 13 checks instead of about a thousand.
//!
//! An idle check that Root does not answer in time is retried at the same
//! pace for up to `PENDING_OUTAGE_GRACE` before the window pauses.
use crate::window_runtime::manager_client::ManagerError;
use std::time::{Duration, Instant};

/// First idle spacing, also used again after every found request.
pub(super) const PENDING_MIN: Duration = Duration::from_millis(250);
/// Longest idle spacing: the most a call arriving at an idle window waits.
pub(super) const PENDING_MAX: Duration = Duration::from_secs(1);

#[derive(Debug)]
pub(super) struct PendingPace {
    due: Instant,
    idle: Duration,
}

impl PendingPace {
    /// The first check is due at once.
    pub(super) fn new(now: Instant) -> Self {
        Self {
            due: now,
            idle: PENDING_MIN,
        }
    }

    pub(super) fn due(&self, now: Instant) -> bool {
        now >= self.due
    }

    /// The check found nothing: space the next one further, up to the cap.
    pub(super) fn idle(&mut self, now: Instant) {
        self.due = now.checked_add(self.idle).unwrap_or(now);
        self.idle = self.idle.saturating_mul(2).min(PENDING_MAX);
    }

    /// The check found a request: check again as soon as it is handled.
    pub(super) fn found(&mut self, now: Instant) {
        self.due = now;
        self.idle = PENDING_MIN;
    }
}

/// Whether a lease renewal of this in-flight managed call must also reach
/// Root. Only a desk login keeps a Root-side effect (its helper) whose
/// deadline the renewal extends. A Root request submission is final in Root
/// the moment it is consumed, and Root refuses to renew it
/// (`managed_renewal_not_active`): sending that renewal could only pause the
/// window, which happened when a stall delayed the call's result poll past a
/// lease renewal (2026-12-01). Core still transfers the lease for every call;
/// an unknown kind keeps the old behaviour.
pub(super) fn renews_root_effect(root_request: &serde_json::Value) -> bool {
    root_request["evidence"]["request"]["operation"].as_str() != Some("root_request_submit")
}

/// How long idle checks may stay unanswered before the window pauses.
///
/// A `managed_pending` check only reads Root's queue: an unanswered one
/// changes nothing, and a call that arrived meanwhile is still found by the
/// next check. Root answers every window's control requests one at a time, so
/// one slow request (a burst of window binds, a child cleanup) delays every
/// window's check at once. When an unanswered check paused its window, a
/// single Root stall of a few seconds cancelled every active Deep run
/// together, and each paused window's cleanup kept Root busy for the next.
/// Half the 60 s run lease, like the timer heartbeat's grace.
pub(super) const PENDING_OUTAGE_GRACE: Duration = Duration::from_secs(30);

/// Consecutive idle checks that Root did not answer in time.
#[derive(Debug, Default)]
pub(super) struct PendingOutage {
    since: Option<Instant>,
}

impl PendingOutage {
    /// Whether this failed idle check is retried instead of pausing the window.
    ///
    /// Only a late or refused connection (`Deadline`, `Unavailable`) is
    /// transient, and only within the grace counted from the first failure of
    /// the current run of failures. Peer, protocol, refusal and request errors
    /// stay fatal at once. The caller keeps the work and lease bounds fatal:
    /// it never reaches this check once either has passed.
    pub(super) fn tolerates(&mut self, error: ManagerError, now: Instant) -> bool {
        if !matches!(error, ManagerError::Deadline | ManagerError::Unavailable) {
            return false;
        }
        let since = *self.since.get_or_insert(now);
        now.saturating_duration_since(since) < PENDING_OUTAGE_GRACE
    }

    /// Root answered a check: the next failure starts a new grace.
    pub(super) fn answered(&mut self) {
        self.since = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const LOOP_STEP: Duration = Duration::from_millis(10);

    /// Checks a pace makes over `span` of idle Deep loop steps.
    fn idle_checks(span: Duration) -> Vec<Duration> {
        let start = Instant::now();
        let mut pace = PendingPace::new(start);
        let mut checks = Vec::new();
        let mut now = start;
        while now < start + span {
            if pace.due(now) {
                checks.push(now - start);
                pace.idle(now);
            }
            now += LOOP_STEP;
        }
        checks
    }

    #[test]
    fn idle_checks_back_off_from_250_ms_to_1_s() {
        let checks = idle_checks(Duration::from_millis(4_800));
        let ms: Vec<u128> = checks.iter().map(Duration::as_millis).collect();
        assert_eq!(ms, [0, 250, 750, 1_750, 2_750, 3_750, 4_750]);
    }

    #[test]
    fn ten_idle_seconds_cost_a_dozen_checks_instead_of_a_thousand() {
        // Before ORK-781 every 10 ms loop step was a check: 1000 in 10 s per
        // Deep window, all served one at a time by the shared Root manager.
        let checks = idle_checks(Duration::from_secs(10));
        assert!(checks.len() <= 13, "{} checks in 10 s", checks.len());
        // Eight Deep windows together: about one manager request per second each.
        assert!(8 * checks.len() <= 104);
    }

    #[test]
    fn a_call_arriving_at_an_idle_window_waits_at_most_one_second() {
        let start = Instant::now();
        let mut pace = PendingPace::new(start);
        let mut now = start;
        let mut last_check = start;
        // Thirty idle seconds: no gap between checks exceeds the cap (plus one
        // loop step of granularity).
        while now < start + Duration::from_secs(30) {
            if pace.due(now) {
                assert!(now - last_check <= PENDING_MAX + LOOP_STEP);
                last_check = now;
                pace.idle(now);
            }
            now += LOOP_STEP;
        }
    }

    #[test]
    fn a_found_request_rechecks_at_once_and_restarts_the_backoff() {
        let start = Instant::now();
        let mut pace = PendingPace::new(start);
        for step in 0..5 {
            let now = start + Duration::from_secs(step * 2);
            assert!(pace.due(now));
            pace.idle(now);
        }
        let found = start + Duration::from_secs(10);
        assert!(pace.due(found));
        pace.found(found);
        // The handled call's successor is picked up on the very next step.
        assert!(pace.due(found));
        pace.idle(found);
        assert!(!pace.due(found + PENDING_MIN - LOOP_STEP));
        assert!(pace.due(found + PENDING_MIN));
    }

    #[test]
    fn a_root_stall_of_several_seconds_pauses_no_idle_window() {
        // Root stopped answering for about 6 s while every Deep window kept
        // checking about once a second; each check ran into its 5 s deadline.
        let start = Instant::now();
        let mut outage = PendingOutage::default();
        for second in 5..=11 {
            let now = start + Duration::from_secs(second);
            assert!(outage.tolerates(ManagerError::Deadline, now));
        }
        outage.answered();
        // A later, separate stall gets the full grace again.
        let later = start + Duration::from_secs(120);
        assert!(outage.tolerates(ManagerError::Unavailable, later));
        assert!(outage.tolerates(ManagerError::Deadline, later + Duration::from_secs(29)));
    }

    #[test]
    fn an_unanswered_root_still_pauses_the_window_after_the_grace() {
        let start = Instant::now();
        let mut outage = PendingOutage::default();
        assert!(outage.tolerates(ManagerError::Deadline, start));
        assert!(outage.tolerates(
            ManagerError::Deadline,
            start + PENDING_OUTAGE_GRACE - Duration::from_millis(1)
        ));
        assert!(!outage.tolerates(ManagerError::Deadline, start + PENDING_OUTAGE_GRACE));
        assert!(!outage.tolerates(
            ManagerError::Unavailable,
            start + PENDING_OUTAGE_GRACE + Duration::from_secs(5)
        ));
    }

    #[test]
    fn only_late_or_refused_connections_are_transient() {
        let now = Instant::now();
        for error in [
            ManagerError::InvalidRequest,
            ManagerError::Peer,
            ManagerError::Protocol,
            ManagerError::Refused,
        ] {
            let mut outage = PendingOutage::default();
            assert!(!outage.tolerates(error, now), "{error:?}");
        }
        for error in [ManagerError::Deadline, ManagerError::Unavailable] {
            let mut outage = PendingOutage::default();
            assert!(outage.tolerates(error, now), "{error:?}");
        }
    }

    #[test]
    fn only_calls_with_a_root_effect_renew_at_root() {
        let call = |operation: &str| serde_json::json!({"operation_id": "x", "evidence": {"request": {"operation": operation}}});
        assert!(!renews_root_effect(&call("root_request_submit")));
        assert!(renews_root_effect(&call("desk_login")));
        // Anything else, or a malformed request, keeps the previous behaviour.
        assert!(renews_root_effect(&call("worker_wait")));
        assert!(renews_root_effect(&serde_json::json!({"evidence": {}})));
        assert!(renews_root_effect(&serde_json::json!(null)));
    }

    #[test]
    fn a_fatal_error_during_an_outage_does_not_reset_its_grace() {
        let start = Instant::now();
        let mut outage = PendingOutage::default();
        assert!(outage.tolerates(ManagerError::Deadline, start));
        assert!(!outage.tolerates(ManagerError::Protocol, start + Duration::from_secs(10)));
        assert!(!outage.tolerates(ManagerError::Deadline, start + PENDING_OUTAGE_GRACE));
    }
}
