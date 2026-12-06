use super::*;
use tokio::time::{self, Instant};

const INITIAL_RETRY: Duration = Duration::from_millis(100);
const MAX_RETRY: Duration = Duration::from_secs(4);
const GUARD_INTERVAL: Duration = Duration::from_millis(100);
const MAINTENANCE_INTERVAL: Duration = Duration::from_secs(1);

pub(super) struct InboxWait {
    changes: watch::Receiver<()>,
    idle_retry: Duration,
}

impl InboxWait {
    pub(super) fn new(store: &Store, conversation: &orkestr_v2_contracts::ConversationId) -> Self {
        Self {
            changes: store.changes().subscribe_inbox(conversation),
            idle_retry: INITIAL_RETRY,
        }
    }

    pub(super) fn next_idle_retry(&mut self) -> Duration {
        let delay = self.idle_retry;
        self.idle_retry = (delay * 2).min(MAX_RETRY);
        delay
    }

    pub(super) fn reset(&mut self) {
        self.idle_retry = INITIAL_RETRY;
    }

    async fn wake_or_retry(&mut self, deadline: Instant) -> bool {
        tokio::select! {
            // Prioritize an already pending change over a coincident retry.
            biased;
            Ok(()) = self.changes.changed() => {
                self.reset();
                true
            }
            _ = time::sleep_until(deadline) => false,
        }
    }
}

impl ConfiguredExecution {
    /// Keep cheap local guard checks at their old cadence while the SQLite
    /// claim/eligibility scan sleeps. Keep the supervisor alive independently
    /// of the scan, including when a known claim lease has a long deadline.
    pub(super) async fn idle_inbox_until(
        &self,
        wait: &mut InboxWait,
        delay: Duration,
        shutdown: &mut watch::Receiver<bool>,
        heartbeat: &mut std::time::Instant,
        mut guard: impl FnMut() -> Result<bool, &'static str>,
    ) -> Result<bool, &'static str> {
        let now = Instant::now();
        let deadline = self
            .window
            .as_ref()
            .map_or(now + delay, |w| (now + delay).min(w.work_deadline().into()));
        let mut guards = time::interval_at(now + GUARD_INTERVAL, GUARD_INTERVAL);
        guards.set_missed_tick_behavior(time::MissedTickBehavior::Delay);
        let mut maintenance = time::interval_at(now + MAINTENANCE_INTERVAL, MAINTENANCE_INTERVAL);
        maintenance.set_missed_tick_behavior(time::MissedTickBehavior::Delay);
        loop {
            tokio::select! {
                biased;
                _ = shutdown.changed() => return Ok(false),
                _ = wait.wake_or_retry(deadline) => return Ok(true),
                _ = guards.tick() => {
                    if !guard()? {
                        return Ok(false);
                    }
                }
                _ = maintenance.tick() => self.maintain(heartbeat).await?,
            }
        }
    }
}

#[cfg(test)]
#[path = "inbox_wait_tests.rs"]
mod tests;
