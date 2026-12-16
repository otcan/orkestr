//! Test-only bridge for the task ledger tests (`crate::ledger`): an owner
//! session, extra conversations, attributed messages and running Deep turns,
//! built with the same fixtures the agent-timer and thread-ask tests use.
use super::observation_tests::input;
use super::tests::{setup, Case};
use super::thread_asks::tests::{conversation, finish, finish_parts, grant, next_turn};
use crate::Store;
use orkestr_v2_application::runtime::{
    NativeSessionConfirmation, ProviderAdmission, ProviderEvent, RuntimeStore,
};
use orkestr_v2_contracts::{ConversationId, InputAuthor, MessageInput, MessageRequest, OwnerId};
use std::{collections::HashMap, path::PathBuf, sync::Mutex};
use uuid::Uuid;

pub(crate) struct LedgerCase {
    case: Case,
    browser: String,
    adapter: String,
    turns: Mutex<HashMap<ConversationId, ProviderAdmission>>,
}

impl LedgerCase {
    pub(crate) async fn new() -> Self {
        let case = setup().await;
        let browser = format!("browser:{}", Uuid::new_v4().simple());
        case.store
            .save_session(&browser, &case.owner)
            .await
            .unwrap();
        let service = format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple());
        let adapter = format!("browser:{}", Uuid::new_v4().simple());
        case.store
            .create_service_credential(&browser, "synthetic-hash", "synthetic adapter", &service)
            .await
            .unwrap()
            .unwrap();
        case.store
            .exchange_service_session(&service, &adapter)
            .await
            .unwrap()
            .unwrap();
        Self {
            case,
            browser,
            adapter,
            turns: Mutex::default(),
        }
    }
    pub(crate) fn store(&self) -> &Store {
        &self.case.store
    }
    pub(crate) fn owner(&self) -> &OwnerId {
        &self.case.owner
    }
    /// The owner's home conversation.
    pub(crate) fn home(&self) -> &ConversationId {
        &self.case.conversation
    }
    /// An owner bearer session used by internal test helpers.
    pub(crate) fn token(&self) -> &str {
        &self.case.token
    }
    /// The owner's interactive browser session.
    pub(crate) fn browser(&self) -> &str {
        &self.browser
    }
    pub(crate) fn adapter(&self) -> &str {
        &self.adapter
    }
    pub(crate) fn database(&self) -> PathBuf {
        self.case.root.join("core.sqlite3")
    }
    pub(crate) async fn conversation(&self, name: &str) -> ConversationId {
        conversation(&self.case, name).await
    }
    /// Issue the conversation's agent grant (the agent-timer grant).
    pub(crate) async fn grant(&self, c: &ConversationId) -> String {
        self.case
            .store
            .issue_agent_timer_grant(&self.case.token, &self.case.owner, c)
            .await
            .unwrap()
            .grant
    }
    /// A dispatched, running Deep turn of `c`, started by a fresh owner input.
    pub(crate) async fn running_turn(&self, c: &ConversationId, key: &str) {
        self.message(
            c,
            key,
            &format!("synthetic input {key}"),
            Some(InputAuthor::Owner),
            true,
        )
        .await;
        self.run_queued_turn(c, key).await;
    }
    /// Start a turn from an already-admitted input without creating owner input.
    pub(crate) async fn run_queued_turn(&self, c: &ConversationId, key: &str) {
        let turn = next_turn(&self.case, c, key).await;
        self.turns.lock().unwrap().insert(c.clone(), turn);
    }
    /// Attempt real provider admission of the next queued input, then let
    /// the runtime settle the refused claim through the normal path.
    pub(crate) async fn assert_queued_turn_fenced(&self, c: &ConversationId, message: Uuid) {
        let deep = self
            .case
            .handle
            .ensure_role_bindings(&self.case.owner, c)
            .await
            .unwrap()
            .deep;
        let claim = self
            .case
            .handle
            .claim_next(
                &self.case.owner,
                c,
                &deep.session_id,
                std::time::Duration::from_secs(60),
            )
            .await
            .unwrap()
            .unwrap();
        assert_eq!(claim.message_id.0, message);
        assert!(matches!(
            self.case
                .handle
                .admit_run(
                    &claim,
                    &deep.session_id,
                    deep.generation,
                    "fenced-continuous"
                )
                .await,
            Err(orkestr_v2_application::runtime::RuntimeStoreError::Fenced)
        ));
        assert!(self
            .case
            .handle
            .retire_superseded_source_claim(&claim)
            .await
            .unwrap());
    }

    pub(crate) async fn observe_turn_started(&self, c: &ConversationId) {
        let turn = self.turns.lock().unwrap().get(c).unwrap().clone();
        self.case
            .handle
            .append_provider_event(
                &self.case.owner,
                &turn,
                &input(&turn, 1, ProviderEvent::Started),
            )
            .await
            .unwrap();
    }

    pub(super) async fn propose_turn(&self, c: &ConversationId) {
        self.observe_turn_started(c).await;
        let turn = self.turns.lock().unwrap().get(c).unwrap().clone();
        for (sequence, event) in [
            (2, ProviderEvent::Progress("Synthetic final".into())),
            (3, ProviderEvent::CompletedProposal { synthetic: false }),
        ] {
            self.case
                .handle
                .append_provider_event(&self.case.owner, &turn, &input(&turn, sequence, event))
                .await
                .unwrap();
        }
    }

    /// Finish the running turn of `c`, then start the next one, which takes
    /// the next queued input(s).
    pub(crate) async fn next_turn(&self, c: &ConversationId, key: &str) {
        let turn = self.turns.lock().unwrap().remove(c).expect("running turn");
        finish(&self.case, c, &turn, "done", &format!("{key}-done")).await;
        let next = next_turn(&self.case, c, key).await;
        self.turns.lock().unwrap().insert(c.clone(), next);
    }
    pub(crate) async fn fail_turn(&self, c: &ConversationId) {
        let turn = self.turns.lock().unwrap().remove(c).expect("running turn");
        self.case
            .handle
            .append_provider_event(
                &self.case.owner,
                &turn,
                &input(&turn, 1, ProviderEvent::Failed),
            )
            .await
            .unwrap();
        // This fixture has no window to retire the failed native binding.
        // Leave the verified run failure intact and allow a fresh binding.
        sqlx::query("UPDATE session_bindings SET state='retired' WHERE id=? AND state='busy'")
            .bind(turn.binding.session_id.to_string())
            .execute(&self.case.store.pool)
            .await
            .unwrap();
        let handle = &self.case.handle;
        let binding = handle
            .ensure_role_bindings(&self.case.owner, c)
            .await
            .unwrap()
            .deep;
        let native_session_id = format!("synthetic-recovery-{}", binding.session_id);
        handle
            .confirm_native_session(NativeSessionConfirmation {
                session_id: binding.session_id,
                expected_generation: binding.generation,
                native_session_id,
                protocol_version: "codex-rpc-1".into(),
                source_event_key: format!("synthetic-recovery:{}", turn.run.run_id),
            })
            .await
            .unwrap();
    }
    /// Finish the running turn of `c` (accepted, its run succeeded) without
    /// starting another one.
    pub(crate) async fn finish_turn(&self, c: &ConversationId, key: &str) {
        self.finish_turn_with_parts(c, key, &["done"]).await;
    }
    pub(crate) async fn finish_turn_with_parts(
        &self,
        c: &ConversationId,
        key: &str,
        parts: &[&str],
    ) {
        let turn = self.turns.lock().unwrap().remove(c).expect("running turn");
        finish_parts(&self.case, c, &turn, parts, &format!("{key}-finished")).await;
    }
    /// The running Deep turn of `c`: its run id and its input message.
    pub(crate) async fn running_run(&self, c: &ConversationId) -> (Uuid, Uuid) {
        let (run, input): (String, String) = sqlx::query_as("SELECT id,message_id FROM production_runs WHERE conversation_id=? AND role='deep' AND state IN ('starting','running') ORDER BY rowid DESC LIMIT 1")
            .bind(c.to_string()).fetch_one(&self.case.store.pool).await.unwrap();
        (
            Uuid::parse_str(&run).unwrap(),
            Uuid::parse_str(&input).unwrap(),
        )
    }
    pub(crate) async fn observe_plan(
        &self,
        c: &ConversationId,
        sequence: i64,
        items: &[orkestr_v2_contracts::ledger::LedgerAgentPlanItem],
    ) {
        let turn = self.turns.lock().unwrap().get(c).unwrap().clone();
        self.case
            .handle
            .observe_run_plan(&turn, sequence, items)
            .await
            .unwrap();
    }
    /// Admit one message with this author; `authenticated` records the owner
    /// service session as its request source (like the WhatsApp adapter).
    pub(crate) async fn message(
        &self,
        c: &ConversationId,
        key: &str,
        text: &str,
        author: Option<InputAuthor>,
        authenticated: bool,
    ) -> Uuid {
        let input = MessageInput {
            client_message_id: key.into(),
            text: text.into(),
        };
        let store = &self.case.store;
        let owner = &self.case.owner;
        let admission = if authenticated {
            store
                .admit_message_request(
                    &self.adapter,
                    owner,
                    c,
                    MessageRequest {
                        client_message_id: input.client_message_id,
                        text: input.text,
                        reply_to: None,
                        expected_provider_generation: None,
                        continuation_source_run_id: None,
                        author,
                        retry_of: None,
                        whatsapp_ledger_reply: None,
                        owner_input_source: None,
                    },
                    None,
                )
                .await
        } else {
            store
                .admit_attributed(owner, c, &input, None, None, None, author)
                .await
        };
        admission.unwrap().receipt.message_id.0
    }
    /// The provider supervisor that runs the Deep turns (not the timers').
    pub(crate) fn provider_supervisor(&self) -> &Store {
        &self.case.handle
    }
    /// The owner's Stop of the running turn of `c`: an owner Stop boundary
    /// after everything so far. The guarded public Stop route is the only
    /// writer of `request_revision` (which marks a Stop as the owner's);
    /// this fixture has no execution window, so it records it directly.
    pub(crate) async fn owner_stop(&self, c: &ConversationId) {
        let turn = self.turns.lock().unwrap().remove(c).expect("running turn");
        let cancel = self
            .case
            .handle
            .request_cancel(&self.case.owner, &turn.run.run_id, "stop")
            .await
            .unwrap();
        sqlx::query("UPDATE production_cancellations SET request_revision=1 WHERE run_id=?")
            .bind(turn.run.run_id.to_string())
            .execute(&self.case.store.pool)
            .await
            .unwrap();
        let control = ProviderAdmission {
            run: cancel.new_fenced_admission,
            binding: turn.binding.clone(),
        };
        self.case
            .handle
            .append_provider_event(
                &self.case.owner,
                &control,
                &input(&control, 1, ProviderEvent::Stopped),
            )
            .await
            .unwrap();
    }
    /// A thread ask from the running turn of `c` to `target`, with a fresh
    /// thread-ask grant of `c`.
    pub(crate) async fn thread_ask(
        &self,
        c: &ConversationId,
        target: &ConversationId,
    ) -> Result<(), crate::ResourceError> {
        let grant = grant(&self.case, c, None).await;
        let request = orkestr_v2_contracts::ThreadAskRequest {
            request_key: "ledger-ask".into(),
            target_conversation_id: target.clone(),
            text: "Synthetic question".into(),
            handoff: None,
        };
        self.case
            .store
            .create_thread_ask(&grant, c, &request, true)
            .await
            .map(|_| ())
    }
    pub(crate) async fn finish(self) {
        self.case.store.close().await;
        let _ = std::fs::remove_dir_all(&self.case.root);
    }
}

#[path = "ledger_stop_fixture.rs"]
mod stops;
pub(crate) use stops::Cut;
#[path = "ledger_dispatch_fixture.rs"]
mod dispatches;
