//! The admitted inputs of system continuations in one conversation (ORK-896),
//! for the compat WhatsApp adapter: it relays them like timer occurrences
//! (`GET …/timer-inputs?include=ledger`), so the turn's reply reaches the
//! group and its window watch keeps the dispatcher's credential current.
use super::*;

/// One admitted system continuation input, in the timer-input shape.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LedgerSystemInput {
    pub continuation_id: Uuid,
    pub task_id: LedgerTaskId,
    /// `T-n`.
    pub task_ref: String,
    pub title: String,
    pub due_ms: i64,
    pub message_id: String,
    pub event_id: String,
    pub sequence: i64,
    /// `ledger-system:<id>`, needed to open a window for it.
    pub request_key: String,
    /// Held or retired before it ran: it will never execute.
    pub held: bool,
    /// Server window intent: queued, dispatched, withdrawn or none.
    pub window: Option<String>,
}

#[derive(sqlx::FromRow)]
struct InputRow {
    id: String,
    task_id: String,
    number: i64,
    title: String,
    due_ms: i64,
    message_id: String,
    event_id: String,
    sequence: i64,
    request_key: String,
    held: bool,
    window_state: Option<String>,
    windowed: bool,
}

impl Store {
    /// System continuation inputs of the conversation after a sequence,
    /// oldest first (owner session of any kind; read-only).
    pub async fn ledger_system_inputs(
        &self,
        credential: &str,
        owner: &OwnerId,
        conversation: &ConversationId,
        after_sequence: i64,
        limit: u16,
    ) -> Result<Vec<LedgerSystemInput>> {
        if after_sequence < 0 || !(1..=100).contains(&limit) {
            return Err(ResourceError::Invalid);
        }
        let mut tx = self.ledger_owner_scope(credential, owner, false).await?;
        crate::conversation_resources::owned(&mut tx, owner, conversation).await?;
        let rows: Vec<InputRow> = sqlx::query_as("SELECT s.id,s.task_id,t.number,t.title,s.due_ms,m.id AS message_id,e.id AS event_id,m.sequence,m.request_key,
 EXISTS(SELECT 1 FROM ordinary_input_holds h WHERE h.event_id=e.id) OR coalesce((SELECT i.state='retired' FROM reasoning_inbox i WHERE i.message_id=m.id),0) AS held,
 (SELECT q.state FROM execution_window_queue q WHERE q.event_id=e.id) AS window_state,
 EXISTS(SELECT 1 FROM execution_window_inputs w WHERE w.event_id=e.id) AS windowed
 FROM ledger_system_continuations s
 JOIN ledger_tasks t ON t.id=s.task_id AND t.owner_id=s.owner_id
 JOIN messages m ON m.id=s.message_id AND m.owner_id=s.owner_id AND m.conversation_id=s.conversation_id
 JOIN events e ON e.message_id=m.id
 WHERE s.owner_id=? AND s.conversation_id=? AND s.state='admitted' AND m.sequence>?
 ORDER BY m.sequence LIMIT ?")
            .bind(owner.to_string()).bind(conversation.to_string()).bind(after_sequence).bind(i64::from(limit))
            .fetch_all(&mut *tx).await.map_err(unavailable)?;
        tx.commit().await.map_err(unavailable)?;
        rows.into_iter()
            .map(|row| {
                Ok(LedgerSystemInput {
                    continuation_id: Uuid::parse_str(&row.id).map_err(unavailable)?,
                    task_id: LedgerTaskId(Uuid::parse_str(&row.task_id).map_err(unavailable)?),
                    task_ref: task_ref(row.number),
                    title: row.title,
                    due_ms: row.due_ms,
                    message_id: row.message_id,
                    event_id: row.event_id,
                    sequence: row.sequence,
                    request_key: row.request_key,
                    held: row.held,
                    window: row
                        .window_state
                        .or_else(|| row.windowed.then(|| "dispatched".to_owned())),
                })
            })
            .collect()
    }
}
