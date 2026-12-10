//! Test-only: Stops of a ledger test's running Deep turn (system or owner),
//! a later turn without finishing one, and a process restart.
use super::super::observation_tests::input as observation;
use super::super::thread_asks::tests::next_turn;
use super::LedgerCase;
use crate::Store;
use orkestr_v2_application::runtime::{ProviderEvent, RuntimeStore};
use orkestr_v2_contracts::{ConversationId, ExecutionControlRequest};

use crate::history_import::timers::{
    authority::DurableTimerEnable, TimerEnableRequest, TimerImportRequest, TimerSchedule,
    TimerTarget,
};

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

    /// One due occurrence of a fresh interval timer of `c`, admitted by the
    /// timer scheduler with its queued `timer-window:` intent. Its message.
    pub(crate) async fn timer_input(&self, c: &ConversationId, name: &str) -> uuid::Uuid {
        self.timer_input_with_schedule(c, name, TimerSchedule::Interval { every_ms: 60_000 })
            .await
    }

    pub(in crate::production_runtime) async fn timer_input_with_schedule(
        &self,
        c: &ConversationId,
        name: &str,
        schedule: TimerSchedule,
    ) -> uuid::Uuid {
        let namespace = uuid::Uuid::new_v4();
        let store = &self.case.store;
        store
            .import_dormant_timer_for(
                &self.browser,
                &self.case.owner,
                &TimerImportRequest {
                    namespace,
                    source_namespace: "synthetic-v1".into(),
                    source_timer_id: format!("timer-{name}"),
                    source_enabled: true,
                    schedule,
                },
                &TimerTarget {
                    conversation_id: c.clone(),
                    label: format!("Synthetic {name}"),
                    source_thread_id: "synthetic-thread".into(),
                },
            )
            .await
            .unwrap();
        store
            .enable_durable_timer(
                &self.browser,
                &self.case.owner,
                &DurableTimerEnable {
                    timer: TimerEnableRequest {
                        namespace,
                        expected_revision: 1,
                        request_key: format!("enable-{name}"),
                        conversation_id: c.clone(),
                    },
                    instruction: "Synthetic scheduled task".into(),
                },
            )
            .await
            .unwrap();
        sqlx::query("UPDATE dormant_timers SET next_due_ms=CAST((julianday('now')-2440587.5)*86400000 AS INTEGER)-1 WHERE namespace=?")
            .bind(namespace.to_string())
            .execute(&store.pool)
            .await
            .unwrap();
        let issuer = self
            .case
            .handle
            .authorize_timer_scheduler(namespace)
            .await
            .unwrap();
        let fired = self
            .case
            .handle
            .admit_authorized_timer_turn(&issuer, namespace, true)
            .await
            .unwrap();
        fired.input.message_id.0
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
