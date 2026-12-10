//! Bounded retries for storage errors before admitting a durable queue head.
use super::*;
use orkestr_v2_contracts::EventId;

const MAX_DELAY: Duration = Duration::from_secs(8);
const MAX_ATTEMPTS: u32 = 5;
const LOG_INTERVAL: Duration = Duration::from_secs(10);

#[derive(Default)]
pub(super) struct StoreRetry {
    pending: HashMap<EventId, Retry>,
    next_scan_log: Option<Instant>,
    next_retry_log: Option<Instant>,
    next_exhausted_log: Option<Instant>,
}

struct Retry {
    request_key: String,
    failures: u32,
    due: Instant,
}

impl StoreRetry {
    pub(super) fn retain(&mut self, rows: &[ExecutionWindowQueued], truncated: bool) {
        if !truncated && !self.pending.is_empty() {
            let present: HashSet<_> = rows.iter().map(|row| &row.input_event_id).collect();
            self.pending.retain(|event, _| present.contains(event));
        }
    }

    pub(super) fn clear(&mut self, event: &EventId) {
        self.pending.remove(event);
    }

    fn for_row(&self, row: &ExecutionWindowQueued) -> Option<&Retry> {
        self.pending
            .get(&row.input_event_id)
            .filter(|retry| retry.request_key == row.request_key)
    }

    pub(super) fn is_waiting(&self, row: &ExecutionWindowQueued) -> bool {
        self.for_row(row)
            .is_some_and(|retry| Instant::now() < retry.due)
    }

    pub(super) fn needs_settlement(&self, row: &ExecutionWindowQueued) -> bool {
        self.for_row(row)
            .is_some_and(|retry| retry.failures == MAX_ATTEMPTS)
    }

    pub(super) fn settlement_failed(&mut self, event: &EventId) {
        if let Some(retry) = self.pending.get_mut(event) {
            retry.due = Instant::now() + MAX_DELAY;
        }
    }

    /// At most five consecutive failures before dispatch stops inspecting the row.
    pub(super) fn failed(&mut self, row: &ExecutionWindowQueued) -> bool {
        let now = Instant::now();
        let failures = self.for_row(row).map_or(1, |retry| retry.failures + 1);
        let delay = Duration::from_secs(1 << (failures - 1)).min(MAX_DELAY);
        self.pending.insert(
            row.input_event_id.clone(),
            Retry {
                request_key: row.request_key.clone(),
                failures,
                due: now + delay,
            },
        );
        if failures == MAX_ATTEMPTS {
            return true;
        }
        if allow_log(&mut self.next_retry_log, now) {
            eprintln!(
                "WARN orkestr-v2-server window_queue_deferred conversation={} event={} cause=store_unavailable attempt={} retry_ms={}",
                row.conversation_id, row.input_event_id, failures, delay.as_millis(),
            );
        }
        false
    }

    pub(super) fn scan_deferred(&mut self, error: RuntimeStoreError) {
        if allow_log(&mut self.next_scan_log, Instant::now()) {
            eprintln!("WARN orkestr-v2-server window_dispatch_deferred store_error={error:?}");
        }
    }

    pub(super) fn exhausted(&mut self) -> bool {
        allow_log(&mut self.next_exhausted_log, Instant::now())
    }

    #[cfg(test)]
    pub(super) fn make_due(&mut self, event: &EventId) {
        self.pending.get_mut(event).expect("deferred event").due = Instant::now();
    }
}

fn allow_log(next: &mut Option<Instant>, now: Instant) -> bool {
    if next.is_some_and(|next| now < next) {
        return false;
    }
    *next = Some(now + LOG_INTERVAL);
    true
}
