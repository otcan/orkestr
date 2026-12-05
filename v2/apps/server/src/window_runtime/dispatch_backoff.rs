//! Policy deferrals park the dispatcher when no FIFO head can make progress.
use super::retry_delay;
use orkestr_v2_contracts::{ExecutionWindowQueued, MAX_QUEUED_WINDOW_REQUESTS};
use std::{
    collections::HashMap,
    future::{poll_fn, Future},
    task::Poll,
};
use tokio::{sync::watch, time::Instant};

#[derive(Default)]
pub(super) struct PolicyBackoff(HashMap<String, Retry>);

struct Retry {
    attempts: u32,
    refusals: u32,
    deadline: Instant,
    changes: watch::Receiver<()>,
}

impl PolicyBackoff {
    pub(super) fn defer(
        &mut self,
        event: String,
        changes: watch::Receiver<()>,
        refused: bool,
    ) -> bool {
        let (attempts, refusals) = self
            .0
            .get(&event)
            .map_or((0, 0), |retry| (retry.attempts, retry.refusals));
        let attempts = attempts.saturating_add(1);
        let refusals = refusals.saturating_add(u32::from(refused));
        self.0.insert(
            event,
            Retry {
                attempts,
                refusals,
                deadline: Instant::now() + retry_delay(attempts),
                changes,
            },
        );
        refused && refusals == 3
    }

    fn pending(&self, event: &str) -> Option<&Retry> {
        self.0.get(event).filter(|retry| {
            Instant::now() < retry.deadline && matches!(retry.changes.has_changed(), Ok(false))
        })
    }

    pub(super) fn is_waiting(&self, event: &str) -> bool {
        self.pending(event).is_some()
    }

    #[cfg(test)]
    pub(super) fn attempts(&self, event: &str) -> u32 {
        self.0.get(event).map_or(0, |retry| retry.attempts)
    }

    pub(super) fn clear(&mut self, event: &str) {
        self.0.remove(event);
    }

    pub(super) fn schedule(&mut self, rows: &[ExecutionWindowQueued]) -> Option<PolicySleep> {
        let full = rows.len() >= MAX_QUEUED_WINDOW_REQUESTS as usize;
        if !full {
            let present: std::collections::HashSet<_> = rows
                .iter()
                .map(|row| row.input_event_id.to_string())
                .collect();
            self.0.retain(|event, _| present.contains(event));
        }
        // A truncated snapshot cannot establish that every head is deferred.
        if rows.is_empty() || full {
            return None;
        }
        let mut seen = std::collections::HashSet::new();
        let mut changes = Vec::new();
        let mut deadline = None;
        for row in rows.iter().filter(|row| seen.insert(&row.conversation_id)) {
            let retry = self.pending(&row.input_event_id.to_string())?;
            deadline = Some(deadline.map_or(retry.deadline, |at: Instant| at.min(retry.deadline)));
            changes.push(retry.changes.clone());
        }
        Some(PolicySleep {
            deadline: deadline?,
            changes,
        })
    }
}

pub(in crate::window_runtime) struct PolicySleep {
    deadline: Instant,
    changes: Vec<watch::Receiver<()>>,
}

impl PolicySleep {
    pub(super) async fn until_change_or_deadline(&mut self) {
        let mut changed: Vec<_> = self
            .changes
            .iter_mut()
            .map(|receiver| Box::pin(receiver.changed()))
            .collect();
        tokio::select! {
            _ = tokio::time::sleep_until(self.deadline) => {}
            _ = poll_fn(|cx| {
                if changed.iter_mut().any(|change| change.as_mut().poll(cx).is_ready()) {
                    Poll::Ready(())
                } else {
                    Poll::Pending
                }
            }) => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_third_refusal_alerts_even_if_policy_first_waits_for_custody() {
        let mut policy = PolicyBackoff::default();
        let (_send, receive) = watch::channel(());
        for attempt in 1..=8 {
            assert_eq!(
                policy.defer("event".to_owned(), receive.clone(), attempt > 4),
                attempt == 7
            );
        }
    }
}
