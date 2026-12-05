use std::time::Duration;
use tokio::time::Instant;

const LOG_INTERVAL: Duration = Duration::from_secs(60);
// Let short store faults clear on retry, but alert if a live supervisor
// continues to miss timer work for ten minutes.
const ALERT_AFTER: Duration = Duration::from_secs(10 * 60);

#[derive(Default)]
pub(super) struct PassDeferrals(Option<Streak>);

struct Streak {
    started: Instant,
    next_log: Instant,
    suppressed: u64,
    healthy_since: Option<Instant>,
    alerted: bool,
}

pub(super) struct Report {
    pub suppressed: Option<u64>,
    pub alert_after: Option<Duration>,
}

impl PassDeferrals {
    pub(super) fn record(&mut self, now: Instant, heartbeat_healthy: bool) -> Report {
        let streak = self.0.get_or_insert(Streak {
            started: now,
            next_log: now,
            suppressed: 0,
            healthy_since: None,
            alerted: false,
        });
        let suppressed = if now >= streak.next_log {
            streak.next_log = now + LOG_INTERVAL;
            Some(std::mem::take(&mut streak.suppressed))
        } else {
            streak.suppressed += 1;
            None
        };
        let mut alert_after = None;
        if heartbeat_healthy {
            let duration = now - *streak.healthy_since.get_or_insert(now);
            if duration >= ALERT_AFTER && !streak.alerted {
                streak.alerted = true;
                alert_after = Some(duration);
            }
        } else {
            streak.healthy_since = None;
        }
        Report {
            suppressed,
            alert_after,
        }
    }

    pub(super) fn interrupt(&mut self) {
        if let Some(streak) = &mut self.0 {
            streak.healthy_since = None;
        }
    }

    pub(super) fn recover(&mut self, now: Instant) -> Option<Duration> {
        self.0.take().map(|streak| now - streak.started)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn deferral_logs_report_suppressed_passes_at_most_once_a_minute() {
        let start = Instant::now();
        let mut deferrals = PassDeferrals::default();
        let mut record = |seconds, healthy| {
            deferrals
                .record(start + Duration::from_secs(seconds), healthy)
                .suppressed
        };
        assert_eq!(record(0, true), Some(0));
        assert_eq!(record(1, false), None);
        assert_eq!(record(59, true), None);
        assert_eq!(record(60, true), Some(2));
        assert_eq!(record(61, true), None);
        assert_eq!(record(120, true), Some(1));

        let elapsed = Duration::from_secs(121);
        assert_eq!(deferrals.recover(start + elapsed), Some(elapsed));
        assert_eq!(deferrals.recover(start + elapsed), None);
        assert_eq!(deferrals.record(start + elapsed, true).suppressed, Some(0));
    }

    #[test]
    fn alerts_once_after_ten_consecutive_minutes_and_rearms_after_recovery() {
        let start = Instant::now();
        let at = |seconds| start + Duration::from_secs(seconds);
        let mut deferrals = PassDeferrals::default();
        assert_eq!(deferrals.record(at(0), true).alert_after, None);
        assert_eq!(deferrals.record(at(599), true).alert_after, None);
        assert_eq!(deferrals.record(at(600), false).alert_after, None);
        assert_eq!(deferrals.record(at(601), true).alert_after, None);
        assert_eq!(deferrals.record(at(1200), true).alert_after, None);
        assert_eq!(
            deferrals.record(at(1201), true).alert_after,
            Some(ALERT_AFTER)
        );
        assert_eq!(deferrals.record(at(1261), true).alert_after, None);
        assert_eq!(deferrals.recover(at(1262)), Some(Duration::from_secs(1262)));
        assert_eq!(deferrals.record(at(1263), true).alert_after, None);
        assert_eq!(
            deferrals.record(at(1863), true).alert_after,
            Some(ALERT_AFTER)
        );
    }
}
