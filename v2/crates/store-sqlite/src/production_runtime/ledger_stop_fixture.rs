//! Test-only: Stops of a ledger test's running Deep turn (system or owner),
//! a later turn without finishing one, and a process restart.
use super::super::observation_tests::input as observation;
use super::super::thread_asks::tests::next_turn;
use super::LedgerCase;
use crate::Store;
use orkestr_v2_application::runtime::{ProviderEvent, RuntimeStore};
use orkestr_v2_contracts::{ConversationId, ExecutionControlRequest};

/// Who stops the running turn.
pub(crate) enum Cut {
    /// The release train's Stop route (`release_train/<key>`).
    ReleaseTrain,
    /// A server deadline or shutdown (unguarded, `platform/<key>`).
    Platform,
    /// The owner's web Stop (its key is a canonical UUID). `hold`: it cuts a
    /// Stop boundary that holds the queued inputs (not during native attach).
    Owner { hold: bool },
    /// The guarded Stop route in Hold mode with a non-owner key, as the
    /// release train (`release-…`, `forced-release…`) and operators
    /// (`lead-…`) call it: it cuts a Stop boundary that holds every queued
    /// input.
    Guarded,
}

impl LedgerCase {
    /// Stop the running Deep turn of `c` with `key`; the run ends cancelled.
    pub(crate) async fn stop_turn(&self, c: &ConversationId, key: &str, cut: Cut) {
        let turn = self.turns.lock().unwrap().remove(c).expect("running turn");
        let (handle, owner) = (&self.case.handle, &self.case.owner);
        handle
            .append_provider_event(owner, &turn, &observation(&turn, 1, ProviderEvent::Started))
            .await
            .unwrap();
        let run = &turn.run.run_id;
        let cancel = if let Cut::Platform = cut {
            handle
                .request_platform_cancel(owner, run, key)
                .await
                .unwrap()
        } else {
            let status = handle
                .execution_run_status_authenticated(&self.browser, c, run)
                .await
                .unwrap()
                .unwrap();
            let request = ExecutionControlRequest {
                run_id: run.clone(),
                expected_revision: status.revision,
                expected_control_revision: status.control_revision,
                request_key: key.into(),
            };
            let stopped = match cut {
                Cut::Owner { hold } => {
                    handle
                        .stop_execution_control_authenticated_holding(
                            &self.browser,
                            c,
                            &request,
                            hold,
                        )
                        .await
                }
                Cut::Guarded => {
                    handle
                        .stop_execution_control_authenticated_holding(
                            &self.browser,
                            c,
                            &request,
                            true,
                        )
                        .await
                }
                _ => {
                    handle
                        .stop_execution_for_release_train_authenticated(&self.browser, c, &request)
                        .await
                }
            };
            stopped.unwrap().1
        };
        let mut stopped = turn.clone();
        stopped.run = cancel.new_fenced_admission;
        handle
            .append_provider_event(
                owner,
                &stopped,
                &observation(&stopped, 2, ProviderEvent::Stopped),
            )
            .await
            .unwrap();
    }

    /// Start the next Deep turn of `c` when none runs (after a Stop): it
    /// claims the next queued input.
    pub(crate) async fn start_turn(&self, c: &ConversationId, key: &str) {
        let next = next_turn(&self.case, c, key).await;
        self.turns.lock().unwrap().insert(c.clone(), next);
    }

    /// A process restart: the store closes and reopens from its file, and the
    /// same supervisor reattaches. Nothing in memory survives but the turns.
    pub(crate) async fn restart(&mut self) {
        self.case.store.close().await;
        let store = Store::open(&self.database()).await.unwrap();
        self.case.handle = self.case.handle.reattach_supervisor(&store).await.unwrap();
        self.case.store = store;
    }
}
