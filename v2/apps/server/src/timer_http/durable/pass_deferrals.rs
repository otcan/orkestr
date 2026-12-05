use std::time::Duration;
use tokio::time::Instant;

const LOG_INTERVAL: Duration = Duration::from_secs(60);
// Let short store faults clear on retry, but alert if a live supervisor
// continues to miss timer work for ten minutes.
const ALERT_AFTER: Duration = Duration::from_secs(10 * 60);

pub(super) struct PassDeferrals<F> {
    enqueue: F,
    streak: Option<Streak>,
    next_log: Option<Instant>,
    suppressed: u64,
    recovery: Option<Duration>,
}

struct Streak {
    started: Instant,
    alerted: bool,
}

impl<F: FnMut(String) -> bool> PassDeferrals<F> {
    pub(super) fn new(enqueue: F) -> Self {
        Self {
            enqueue,
            streak: None,
            next_log: None,
            suppressed: 0,
            recovery: None,
        }
    }

    pub(super) fn record(&mut self, now: Instant, heartbeat_healthy: bool) {
        // A new failure supersedes any recovery still waiting for the log budget.
        self.recovery = None;
        let streak = self.streak.get_or_insert(Streak {
            started: now,
            alerted: false,
        });
        let elapsed = now - streak.started;
        if heartbeat_healthy && elapsed >= ALERT_AFTER && !streak.alerted {
            streak.alerted = (self.enqueue)(format!(
                "timer controller pass failing for {}s while heartbeat healthy",
                elapsed.as_secs()
            ));
        }
        if self.next_log.is_none_or(|next| now >= next)
            && (self.enqueue)(format!(
                "timer controller pass deferred: store unavailable ({} deferrals suppressed)",
                self.suppressed
            ))
        {
            self.logged(now);
        } else {
            self.suppressed += 1;
        }
    }

    pub(super) fn recover(&mut self, now: Instant) {
        if let Some(streak) = self.streak.take() {
            self.recovery = Some(now - streak.started);
        }
        if let Some(elapsed) = self.recovery {
            if self.next_log.is_none_or(|next| now >= next)
                && (self.enqueue)(format!(
                    "timer controller pass recovered after {}s ({} deferrals suppressed)",
                    elapsed.as_secs(),
                    self.suppressed
                ))
            {
                self.logged(now);
                self.recovery = None;
            }
        }
    }

    fn logged(&mut self, now: Instant) {
        self.next_log = Some(now + LOG_INTERVAL);
        self.suppressed = 0;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn alert_age_survives_tolerated_heartbeat_misses() {
        let start = Instant::now();
        let at = |seconds| start + Duration::from_secs(seconds);
        let mut alerts = Vec::new();
        let mut deferrals = PassDeferrals::new(|line: String| {
            if line.contains("while heartbeat healthy") {
                alerts.push(line);
            }
            true
        });
        deferrals.record(at(0), true);
        deferrals.record(at(300), false);
        deferrals.record(at(301), true);
        deferrals.record(at(599), true);
        deferrals.record(at(600), false);
        deferrals.record(at(601), true);
        deferrals.record(at(602), true);
        assert_eq!(
            alerts,
            ["timer controller pass failing for 601s while heartbeat healthy"]
        );
    }

    #[test]
    fn log_budget_coalesces_flapping_passes_and_reports_stable_recovery() {
        let start = Instant::now();
        let at = |seconds| start + Duration::from_secs(seconds);
        let mut lines = Vec::new();
        let mut deferrals = PassDeferrals::new(|line| {
            lines.push(line);
            true
        });
        for second in 0..=60 {
            if second % 2 == 0 {
                deferrals.record(at(second), true);
            } else {
                deferrals.recover(at(second));
            }
        }
        for second in 61..=121 {
            deferrals.recover(at(second));
        }
        assert_eq!(
            lines,
            [
                "timer controller pass deferred: store unavailable (0 deferrals suppressed)",
                "timer controller pass deferred: store unavailable (29 deferrals suppressed)",
                "timer controller pass recovered after 1s (0 deferrals suppressed)",
            ]
        );
    }
}
