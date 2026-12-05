//! An unused provider handoff can be superseded without rewriting either receipt.
use super::*;

pub(super) async fn custody_in(
    tx: &mut SqliteConnection,
    owner: &OwnerId,
    conversation: &ConversationId,
    window: &str,
) -> Result<SqliteRow> {
    // A Core-only handoff cut has no supervisor or manager window. Follow
    // only closed, receipt-backed cuts to the actual retired manager window.
    sqlx::query(
        "WITH RECURSIVE lineage AS (
            SELECT id,generation,predecessor_window_id,context_id FROM execution_windows
            WHERE id=?1 AND owner_id=?2 AND conversation_id=?3 AND state='closed'
            UNION ALL
            SELECT p.id,p.generation,p.predecessor_window_id,p.context_id
            FROM lineage l JOIN execution_windows p ON p.id=l.predecessor_window_id
            JOIN conversation_provider_handoffs h ON h.window_id=l.id
              AND h.owner_id=?2 AND h.conversation_id=?3 AND h.window_generation=l.generation
            WHERE l.context_id IS NULL AND p.owner_id=?2 AND p.conversation_id=?3
              AND p.state='closed' AND p.generation=l.generation-1
         )
         SELECT w.*,s.namespace,s.supervisor_key,s.provider_kind
         FROM lineage l JOIN execution_windows w ON w.id=l.id
         JOIN production_supervisors s ON s.context_id=l.context_id AND s.owner_id=?2",
    )
    .bind(window)
    .bind(owner.to_string())
    .bind(conversation.to_string())
    .fetch_optional(tx)
    .await
    .map_err(db)?
    .ok_or(RuntimeStoreError::Fenced)
}

pub(super) async fn unused_cut_in(
    tx: &mut SqliteConnection,
    owner: &OwnerId,
    conversation: &ConversationId,
    request: &orkestr_v2_contracts::ProviderHandoffRequest,
    before: &orkestr_v2_contracts::ConversationSettings,
    clock: i64,
) -> Result<(Uuid, u64)> {
    let previous = request.window_id.to_string();
    let unused: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM conversation_provider_handoffs h
         WHERE h.window_id=? AND h.owner_id=? AND h.conversation_id=? AND h.window_generation=?
           AND h.provider_generation=? AND h.to_provider=?
           AND NOT EXISTS(SELECT 1 FROM conversation_handoff_sessions b
               JOIN production_runs r ON r.session_id=b.session_id
               WHERE b.handoff_id=h.id)
           AND NOT EXISTS(SELECT 1 FROM conversation_handoff_context_delivery d
               WHERE d.handoff_id=h.id))",
    )
    .bind(&previous)
    .bind(owner.to_string())
    .bind(conversation.to_string())
    .bind(request.generation as i64)
    .bind(before.provider_generation)
    .bind(before.provider.as_str())
    .fetch_one(&mut *tx)
    .await
    .map_err(db)?;
    if !unused {
        return Err(RuntimeStoreError::Fenced);
    }
    let generation = request.generation + 1;
    // Leave room for admission of the real successor.
    if generation + 1 >= 9_007_199_254_740_992 {
        return Err(RuntimeStoreError::Unavailable);
    }
    let cut = Uuid::new_v4();
    // Keep UNIQUE(window_id) and both immutable receipts. This closed slot is
    // only a lineage boundary. It has no input membership, native session,
    // terminal run, credential or manager authority.
    sqlx::query(
        "INSERT INTO execution_windows(id,owner_id,conversation_id,generation,state,
          input_message_id,input_event_id,predecessor_window_id,opened_at_ms,work_deadline_ms,expires_at_ms)
         SELECT ?,owner_id,conversation_id,?,'closed',input_message_id,input_event_id,id,?,?,?
         FROM execution_windows WHERE id=?",
    )
    .bind(cut.to_string())
    .bind(generation as i64)
    .bind(clock)
    .bind(clock + EXECUTION_WINDOW_BASE_LIFETIME_MS - EXECUTION_WINDOW_CLEANUP_MS)
    .bind(clock + EXECUTION_WINDOW_BASE_LIFETIME_MS)
    .bind(previous)
    .execute(tx)
    .await
    .map_err(db)?;
    Ok((cut, generation))
}

impl Store {
    /// Resolve the exact manager custody behind a closed policy predecessor.
    pub async fn execution_window_handoff_custody_authenticated(
        &self,
        browser: &str,
        conversation: &ConversationId,
        window: Uuid,
    ) -> Result<ExecutionWindowStatus> {
        let mut tx = self.pool.begin().await.map_err(db)?;
        let owner = browser_owner(self, &mut tx, browser).await?;
        crate::runtime::scope(&mut tx, &owner, conversation).await?;
        let physical = custody_in(&mut tx, &owner, conversation, &window.to_string()).await?;
        let result = status(&physical)?;
        tx.commit().await.map_err(db)?;
        Ok(result)
    }
}
