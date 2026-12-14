//! One coalescing slot per run, including across Codex fallback turns.
use crate::ports::ProviderEvent;
use orkestr_v2_application::runtime::{ProviderAdmission, RuntimeStoreError};
use orkestr_v2_contracts::ledger::LedgerAgentPlanItem;
use orkestr_v2_store_sqlite::Store;
use std::time::{Duration, Instant};

const WRITE_INTERVAL: Duration = Duration::from_millis(250);
const WRITE_BUDGET: Duration = Duration::from_millis(25);
const MAX_ATTEMPTS: u32 = 7; // Initial attempt plus retries at 250 ms through 8 s.

struct Snapshot {
    items: Vec<LedgerAgentPlanItem>,
    sequence: Option<i64>,
    attempts: u32,
}

#[derive(Default)]
pub(super) struct PlanEvidence {
    latest: Option<Snapshot>,
    due: Option<Instant>,
    high_water: Option<i64>,
}

impl PlanEvidence {
    pub(super) fn observe(&mut self, items: Vec<LedgerAgentPlanItem>) {
        if self.latest.as_ref().is_some_and(|last| last.items == items) {
            return;
        }
        self.latest = Some(Snapshot {
            items,
            sequence: None,
            attempts: 0,
        });
        self.due
            .get_or_insert_with(|| Instant::now() + WRITE_INTERVAL);
    }

    pub(super) async fn flush(
        &mut self,
        store: &Store,
        admission: &ProviderAdmission,
        event: Option<&ProviderEvent>,
    ) {
        self.flush_with(event, async |high_water, snapshot| {
            let seq = match snapshot.sequence {
                Some(seq) => seq,
                None => {
                    let previous = match *high_water {
                        Some(seq) => seq,
                        None => store.run_plan_high_water(admission).await?,
                    };
                    let seq = previous
                        .checked_add(1)
                        .ok_or(RuntimeStoreError::InvalidInput)?;
                    *high_water = Some(seq);
                    snapshot.sequence = Some(seq);
                    seq
                }
            };
            store
                .observe_run_plan(admission, seq, &snapshot.items)
                .await
        })
        .await;
    }

    async fn flush_with(
        &mut self,
        event: Option<&ProviderEvent>,
        write: impl AsyncFnOnce(&mut Option<i64>, &mut Snapshot) -> Result<(), RuntimeStoreError>,
    ) {
        let Some(due) = self.due else {
            return;
        };
        if matches!(event, Some(ProviderEvent::Progress(_))) {
            return;
        }
        let terminal = matches!(
            event,
            Some(
                ProviderEvent::CompletedProposal { .. }
                    | ProviderEvent::Failed
                    | ProviderEvent::FailedWith(_)
                    | ProviderEvent::Stopped
                    | ProviderEvent::Lost
            )
        );
        if !terminal && Instant::now() < due {
            return;
        }
        let Some(snapshot) = self.latest.as_mut() else {
            return;
        };
        snapshot.attempts += 1;
        let result =
            tokio::time::timeout(WRITE_BUDGET, write(&mut self.high_water, snapshot)).await;
        // A terminal always proceeds after its one bounded best-effort attempt.
        self.due = match result {
            Err(_) | Ok(Err(RuntimeStoreError::Busy | RuntimeStoreError::Unavailable))
                if !terminal && snapshot.attempts < MAX_ATTEMPTS =>
            {
                Some(Instant::now() + WRITE_INTERVAL * 2_u32.pow(snapshot.attempts - 1))
            }
            Ok(Ok(())) => None,
            _ => {
                // A fresh frame can carry the same snapshot after a failed write.
                self.latest = None;
                None
            }
        };
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use orkestr_v2_contracts::ledger::LedgerAgentPlanStatus;

    #[test]
    fn plan_bursts_coalesce_and_identical_snapshots_keep_the_retry_sequence() {
        let item = |text: &str| LedgerAgentPlanItem {
            text: text.into(),
            status: LedgerAgentPlanStatus::Pending,
        };
        let mut plans = PlanEvidence::default();
        plans.observe(vec![item("First")]);
        let due = plans.due;
        plans.observe(vec![item("Latest")]);
        assert_eq!(plans.due, due);
        assert_eq!(plans.latest.as_ref().unwrap().items[0].text, "Latest");
        plans.latest.as_mut().unwrap().sequence = Some(2);
        plans.high_water = Some(2);
        plans.observe(vec![item("Latest")]);
        assert_eq!(plans.latest.as_ref().unwrap().sequence, Some(2));
        plans.observe(vec![]);
        assert_eq!(plans.latest.as_ref().unwrap().sequence, None);
        assert_eq!(plans.high_water, Some(2));
        assert!(plans.latest.as_ref().unwrap().items.is_empty());
    }

    #[tokio::test]
    async fn plan_flush_skips_progress_and_tries_terminal_only_once() {
        let mut plans = PlanEvidence::default();
        plans.observe(vec![]);
        plans.due = Some(Instant::now());
        plans
            .flush_with(
                Some(&ProviderEvent::Progress("reply".into())),
                async |_, _| panic!("progress must not wait on metadata"),
            )
            .await;
        assert_eq!(plans.latest.as_ref().unwrap().attempts, 0);
        plans.due = Some(Instant::now() + Duration::from_secs(8));
        plans
            .flush_with(Some(&ProviderEvent::Stopped), async |_, _| {
                Err(RuntimeStoreError::Busy)
            })
            .await;
        assert!(plans.latest.is_none());
        assert!(plans.due.is_none());
        plans
            .flush_with(Some(&ProviderEvent::Stopped), async |_, _| {
                panic!("a terminal flush must not be retried")
            })
            .await;
    }

    #[tokio::test]
    async fn plan_flush_backs_off_until_a_fresh_update_after_exhausting_retries() {
        let mut plans = PlanEvidence::default();
        plans.observe(vec![]);
        for (index, delay_ms) in [250, 500, 1_000, 2_000, 4_000, 8_000, 0]
            .into_iter()
            .enumerate()
        {
            let started = Instant::now();
            plans.due = Some(started);
            plans
                .flush_with(None, async |_, snapshot| {
                    assert_eq!(snapshot.attempts, index as u32 + 1);
                    if delay_ms == 500 {
                        std::future::pending().await
                    } else {
                        Err(RuntimeStoreError::Busy)
                    }
                })
                .await;
            if delay_ms == 0 {
                assert!(plans.due.is_none());
            } else {
                let delay = Duration::from_millis(delay_ms);
                let due = plans.due.unwrap();
                assert!(due >= started + delay);
                assert!(due <= Instant::now() + delay);
            }
        }
        assert!(plans.latest.is_none());
        plans
            .flush_with(None, async |_, _| {
                panic!("a fresh update must trigger the next write")
            })
            .await;
        plans.observe(vec![]);
        assert!(plans.due.is_some());
        plans.due = Some(Instant::now());
        plans
            .flush_with(None, async |_, snapshot| {
                assert_eq!(snapshot.attempts, 1);
                Ok(())
            })
            .await;
        plans.observe(vec![]);
        assert!(plans.due.is_none());
    }

    #[tokio::test]
    async fn plan_flush_accepts_identical_resend_after_a_lost_fence() {
        for error in [
            RuntimeStoreError::Fenced,
            RuntimeStoreError::Expired,
            RuntimeStoreError::StaleLease,
        ] {
            let mut plans = PlanEvidence::default();
            plans.observe(vec![]);
            plans.due = Some(Instant::now());
            plans.flush_with(None, async |_, _| Err(error)).await;
            assert!(plans.due.is_none());
            assert!(plans.latest.is_none());

            plans.observe(vec![]);
            plans.due = Some(Instant::now());
            plans.flush_with(None, async |_, _| Ok(())).await;
            assert_eq!(plans.latest.as_ref().unwrap().attempts, 1);
            assert!(plans.due.is_none());
        }
    }
}
