//! Canonical source selection is read-only and never claims the Deep inbox.
use super::*;
use orkestr_v2_contracts::{ConversationId, EventId, MessageId};

/// Locators only. Admission revalidates scope, holds, binding and uniqueness.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FastSource {
    pub message_id: MessageId,
    pub event_id: EventId,
    pub sequence: i64,
}

fn source_sql(window: bool) -> String {
    // A window-scoped poll starts with its inputs, even when the caller's
    // cursor is zero and the conversation has years of journal history.
    let events = if window {
        "execution_window_inputs i CROSS JOIN events e ON e.id=i.event_id"
    } else {
        "events e"
    };
    let membership = if window { "AND i.window_id=?4" } else { "" };
    format!(
        "SELECT e.id,e.message_id,e.sequence FROM {events} CROSS JOIN messages m ON m.id=e.message_id
         WHERE e.owner_id=?1 AND e.conversation_id=?2 AND m.owner_id=e.owner_id
           AND m.conversation_id=e.conversation_id AND e.kind='message_accepted'
           AND m.actor_kind='owner' AND e.sequence>?3 {membership}
           AND NOT EXISTS(SELECT 1 FROM production_runs r
             WHERE r.owner_id=e.owner_id AND r.event_id=e.id AND r.role='fast')
           AND NOT EXISTS(SELECT 1 FROM ordinary_input_holds h WHERE h.event_id=e.id)
         ORDER BY e.sequence LIMIT 1"
    )
}

#[cfg(test)]
#[tokio::test]
async fn periodic_reads_fast_source_seeks_the_current_windows_inputs() {
    use crate::query_plan_tests::{assert_indexed, HOLD_LOOKUPS};
    let searches = [
        &[
            "execution_window_inputs_window_message (window_id=?)",
            "sqlite_autoindex_events_1 (id=?)",
            "sqlite_autoindex_messages_1 (id=?)",
            "production_fast_source (owner_id=? AND event_id=?)",
        ][..],
        HOLD_LOOKUPS,
    ]
    .concat();
    assert_indexed(&source_sql(true), 4, &searches).await;
}

#[cfg(test)]
#[tokio::test]
async fn periodic_reads_fast_source_seeks_the_conversation_cursor_without_a_window() {
    use crate::query_plan_tests::{assert_indexed, HOLD_LOOKUPS};
    let searches = [
        &[
            "sqlite_autoindex_events_2 (conversation_id=? AND sequence>?)",
            "sqlite_autoindex_messages_1 (id=?)",
            "production_fast_source (owner_id=? AND event_id=?)",
        ][..],
        HOLD_LOOKUPS,
    ]
    .concat();
    assert_indexed(&source_sql(false), 3, &searches).await;
}

impl Store {
    /// Exclusive journal-sequence cursor. Select the earliest immutable owner
    /// input not already scheduled as Fast and not held by Stop/timer authority.
    /// Timer inputs are presented too (the window's Fast lifecycle needs its
    /// input), but `consume_execution` gives Fast only a no-action note.
    /// Absence grants no readiness. A source selected before Stop can still be
    /// refused by admission; a caller must never convert that refusal to retry I/O.
    pub async fn next_fast_source(
        &self,
        credential: &str,
        conversation: &ConversationId,
        after_sequence: i64,
    ) -> Result<Option<FastSource>> {
        self.worker_credential(credential)?;
        if conversation.0.is_nil() || after_sequence < 0 {
            return Err(RuntimeStoreError::InvalidInput);
        }
        let c = self.context()?;
        let mut tx = self.pool.begin().await.map_err(db)?;
        c.validate(&mut tx).await?;
        crate::runtime::scope(&mut tx, &c.owner, conversation).await?;
        let window = self
            .execution_window_input_in(&mut tx, conversation, None)
            .await?;
        let sql = source_sql(window.is_some());
        let mut query = sqlx::query(&sql)
            .bind(c.owner.to_string())
            .bind(conversation.to_string())
            .bind(after_sequence);
        if let Some(window) = window {
            query = query.bind(window);
        }
        let row = query.fetch_optional(&mut *tx).await.map_err(db)?;
        let result = row
            .map(|r| -> Result<_> {
                Ok(FastSource {
                    message_id: MessageId(r.get::<String, _>("message_id").parse().map_err(db)?),
                    event_id: EventId(r.get::<String, _>("id").parse().map_err(db)?),
                    sequence: r.get("sequence"),
                })
            })
            .transpose()?;
        tx.commit().await.map_err(db)?;
        Ok(result)
    }
}
