//! Test-only bridge for the task ledger tests (`crate::ledger`): an owner
//! session, extra conversations, attributed messages and a running Deep turn,
//! built with the same fixtures the agent-timer and thread-ask tests use.
use super::tests::{setup, Case};
use super::thread_asks::tests::{asking_turn, conversation};
use crate::Store;
use orkestr_v2_contracts::{ConversationId, InputAuthor, MessageInput, OwnerId};
use std::path::PathBuf;
use uuid::Uuid;

pub(crate) struct LedgerCase(Case);

impl LedgerCase {
    pub(crate) async fn new() -> Self {
        Self(setup().await)
    }
    pub(crate) fn store(&self) -> &Store {
        &self.0.store
    }
    pub(crate) fn owner(&self) -> &OwnerId {
        &self.0.owner
    }
    /// The owner's home conversation.
    pub(crate) fn home(&self) -> &ConversationId {
        &self.0.conversation
    }
    /// The owner session token (a machine session).
    pub(crate) fn token(&self) -> &str {
        &self.0.token
    }
    pub(crate) fn database(&self) -> PathBuf {
        self.0.root.join("core.sqlite3")
    }
    pub(crate) async fn conversation(&self, name: &str) -> ConversationId {
        conversation(&self.0, name).await
    }
    /// Issue the conversation's agent grant (the agent-timer grant).
    pub(crate) async fn grant(&self, c: &ConversationId) -> String {
        self.0
            .store
            .issue_agent_timer_grant(&self.0.token, &self.0.owner, c)
            .await
            .unwrap()
            .grant
    }
    /// A dispatched, running Deep turn of `c`, started by a fresh owner input.
    pub(crate) async fn running_turn(&self, c: &ConversationId, key: &str) {
        asking_turn(&self.0, c, key).await;
    }
    /// The production run id of the running Deep turn of `c`.
    pub(crate) async fn running_run(&self, c: &ConversationId) -> Uuid {
        let id: String = sqlx::query_scalar("SELECT id FROM production_runs WHERE conversation_id=? AND role='deep' AND state IN ('starting','running') ORDER BY rowid DESC LIMIT 1")
            .bind(c.to_string()).fetch_one(&self.0.store.pool).await.unwrap();
        Uuid::parse_str(&id).unwrap()
    }
    /// Admit one message with this author; `authenticated` records the owner
    /// session as its request source (a machine credential, like the adapter).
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
        let store = &self.0.store;
        let admission = if authenticated {
            store
                .admit_authenticated_attributed(
                    &self.0.token,
                    &self.0.owner,
                    c,
                    &input,
                    None,
                    None,
                    None,
                    author,
                    None,
                )
                .await
        } else {
            store
                .admit_attributed(&self.0.owner, c, &input, None, None, None, author)
                .await
        };
        admission.unwrap().receipt.message_id.0
    }
    pub(crate) async fn finish(self) {
        self.0.store.close().await;
        let _ = std::fs::remove_dir_all(&self.0.root);
    }
}

/// A Deep turn the continuation tests drive to its end (ORK-886).
pub(crate) struct LedgerTurn(orkestr_v2_application::runtime::ProviderAdmission);
impl LedgerTurn {
    pub(crate) fn run(&self) -> Uuid {
        self.0.run.run_id.0
    }
}
impl LedgerCase {
    /// Like `running_turn`, keeping the turn so the test can finish it.
    pub(crate) async fn started_turn(&self, c: &ConversationId, key: &str) -> LedgerTurn {
        LedgerTurn(asking_turn(&self.0, c, key).await.1)
    }
    /// The next Deep turn of `c`: it claims and admits the next queued input.
    pub(crate) async fn next_turn(&self, c: &ConversationId, key: &str) -> LedgerTurn {
        LedgerTurn(super::thread_asks::tests::next_turn(&self.0, c, key).await)
    }
    /// Complete and accept a turn: its run succeeds.
    pub(crate) async fn finish_turn(&self, c: &ConversationId, turn: &LedgerTurn, key: &str) {
        super::thread_asks::tests::finish(&self.0, c, &turn.0, "synthetic reply", key).await;
    }
}
