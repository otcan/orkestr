//! One coalescing slot per run, including across Codex fallback turns.
use crate::ports::ProviderEvent;
use orkestr_v2_application::runtime::{ProviderAdmission, RuntimeStoreError};
use orkestr_v2_contracts::ledger::LedgerAgentPlanItem;
use orkestr_v2_store_sqlite::Store;
use std::time::{Duration, Instant};

const WRITE_INTERVAL: Duration = Duration::from_millis(250);
const WRITE_BUDGET: Duration = Duration::from_millis(25);

struct Snapshot {
    items: Vec<LedgerAgentPlanItem>,
    sequence: Option<i64>,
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
        let result = tokio::time::timeout(WRITE_BUDGET, self.write(store, admission)).await;
        let retry = matches!(
            result,
            Err(_) | Ok(Err(RuntimeStoreError::Busy | RuntimeStoreError::Unavailable))
        );
        // A terminal always proceeds after its one bounded best-effort attempt.
        self.due = (retry && !terminal).then(|| Instant::now() + WRITE_INTERVAL);
    }

    async fn write(
        &mut self,
        store: &Store,
        admission: &ProviderAdmission,
    ) -> Result<(), RuntimeStoreError> {
        let Some(snapshot) = self.latest.as_mut() else {
            return Ok(());
        };
        let seq = match snapshot.sequence {
            Some(seq) => seq,
            None => {
                let high_water = match self.high_water {
                    Some(seq) => seq,
                    None => store.run_plan_high_water(admission).await?,
                };
                let seq = high_water
                    .checked_add(1)
                    .ok_or(RuntimeStoreError::InvalidInput)?;
                self.high_water = Some(seq);
                snapshot.sequence = Some(seq);
                seq
            }
        };
        store
            .observe_run_plan(admission, seq, &snapshot.items)
            .await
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
}
