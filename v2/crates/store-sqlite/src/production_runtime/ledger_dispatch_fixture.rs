//! Test-only: a ledger test's next Deep turn, and what its consumed dispatch
//! carries: the ledger enrollment (ORK-887) and the turn text (ORK-902).
use super::super::thread_asks::tests::ready_in;
use super::super::{ConsumedProviderDispatch, ExecutionConsumption};
use super::LedgerCase;
use orkestr_v2_application::runtime::{DispatchClaimResult, RuntimeStore};
use orkestr_v2_contracts::ConversationId;
use std::time::Duration;

impl LedgerCase {
    /// `start_turn`, returning whether its consumed Deep dispatch found the
    /// conversation enrolled in the task ledger (what its turn text uses).
    pub(crate) async fn start_turn_enrolled(&self, c: &ConversationId, key: &str) -> bool {
        self.dispatch_next(c, key).await.ledger_enrolled()
    }

    pub(crate) async fn start_turn_goals_enabled(&self, c: &ConversationId, key: &str) -> bool {
        self.dispatch_next(c, key).await.goals_enabled()
    }

    /// `start_turn`, returning its consumed Deep dispatch's turn text as Core
    /// assembled it (grouping and update notes included).
    pub(crate) async fn start_turn_text(&self, c: &ConversationId, key: &str) -> String {
        self.dispatch_next(c, key).await.text().to_owned()
    }

    pub(crate) async fn dispatch_next(
        &self,
        c: &ConversationId,
        key: &str,
    ) -> Box<ConsumedProviderDispatch> {
        let (handle, owner) = (&self.case.handle, &self.case.owner);
        let deep = handle.ensure_role_bindings(owner, c).await.unwrap().deep;
        let deep = if deep.native_session_id.is_some() {
            deep
        } else {
            ready_in(&self.case, c).await
        };
        let claim = handle
            .claim_next(owner, c, &deep.session_id, Duration::from_secs(60))
            .await
            .unwrap()
            .unwrap();
        let run = handle
            .admit_run(
                &claim,
                &deep.session_id,
                deep.generation,
                &format!("run-{key}"),
            )
            .await
            .unwrap();
        let DispatchClaimResult::Reserved(reservation) = handle
            .claim_provider_dispatch(&run, &format!("reserve-{key}"))
            .await
            .unwrap()
        else {
            panic!("reserved")
        };
        let ExecutionConsumption::Dispatch(dispatch) =
            handle.consume_execution(&reservation).await.unwrap()
        else {
            panic!("dispatched")
        };
        self.turns.lock().unwrap().insert(c.clone(), run.provider);
        dispatch
    }
}
