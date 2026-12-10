//! Settle still-queued intents under Core's writer lock.
use super::queue::{by_key, queued, SOURCE_CONTINUATION_KEY};
use super::*;
use orkestr_v2_contracts::{ExecutionWindowQueued, QueuedWindowWithdrawal};

fn withdrawal_name(value: QueuedWindowWithdrawal) -> &'static str {
    match value {
        QueuedWindowWithdrawal::InputUnavailable => "input_unavailable",
        QueuedWindowWithdrawal::ReconciliationRequired => "reconciliation_required",
        QueuedWindowWithdrawal::AdmissionRefused => "admission_refused",
    }
}

impl Store {
    /// Withdraw a still-queued row. A dispatched or withdrawn row is unchanged.
    pub async fn withdraw_queued_execution_window_authenticated(
        &self,
        credential: &str,
        conversation: &ConversationId,
        request_key: &str,
        reason: QueuedWindowWithdrawal,
    ) -> Result<ExecutionWindowQueued> {
        let mut tx = self.begin_writer().await?;
        let owner = browser_owner(self, &mut tx, credential).await?;
        crate::runtime::scope(&mut tx, &owner, conversation).await?;
        // ORK-902: the dispatcher decided "unavailable" before this write
        // lock. A release cut's hold released in between leaves an input that
        // is available again; withdrawing it now would leave it neither held
        // nor queued.
        if reason == QueuedWindowWithdrawal::InputUnavailable {
            if let Some(row) = by_key(&mut tx, &owner, conversation, request_key).await? {
                if released_and_available(&mut tx, &owner, conversation, &row).await? {
                    let result = queued(&mut tx, &row).await?;
                    tx.commit().await.map_err(db)?;
                    return Ok(result);
                }
            }
        }
        let (result, _) = withdraw_in(&mut tx, &owner, conversation, request_key, reason).await?;
        tx.commit().await.map_err(db)?;
        Ok(result)
    }

    /// Confirm a dispatcher read's source fence on the writer's current snapshot.
    /// A changed window plan, an eligible source, or a store error does not
    /// authorize withdrawal. Dispatched and already withdrawn rows are untouched.
    pub async fn withdraw_ineligible_queued_execution_window_authenticated(
        &self,
        credential: &str,
        conversation: &ConversationId,
        request_key: &str,
    ) -> Result<bool> {
        let mut tx = self.begin_writer().await?;
        let owner = browser_owner(self, &mut tx, credential).await?;
        crate::runtime::scope(&mut tx, &owner, conversation).await?;
        let row = by_key(&mut tx, &owner, conversation, request_key)
            .await?
            .ok_or(RuntimeStoreError::NotFound)?;
        let mut withdrawn = false;
        if row.get::<&str, _>("state") == "queued"
            && !source_available(&mut tx, &owner, conversation, &row).await?
        {
            (_, withdrawn) = withdraw_in(
                &mut tx,
                &owner,
                conversation,
                request_key,
                QueuedWindowWithdrawal::InputUnavailable,
            )
            .await?;
        }
        tx.commit().await.map_err(db)?;
        Ok(withdrawn)
    }
}

async fn withdraw_in(
    tx: &mut SqliteConnection,
    owner: &OwnerId,
    conversation: &ConversationId,
    request_key: &str,
    reason: QueuedWindowWithdrawal,
) -> Result<(ExecutionWindowQueued, bool)> {
    let withdrawn = sqlx::query("UPDATE execution_window_queue SET state='withdrawn',withdrawal=? WHERE owner_id=? AND conversation_id=? AND request_key=? AND state='queued'")
        .bind(withdrawal_name(reason)).bind(owner.to_string()).bind(conversation.to_string()).bind(request_key)
        .execute(&mut *tx).await.map_err(db)?.rows_affected() == 1;
    let row = by_key(tx, owner, conversation, request_key)
        .await?
        .ok_or(RuntimeStoreError::NotFound)?;
    // ORK-783: retire a superseded continuation with its existing receipt.
    if withdrawn
        && reason == QueuedWindowWithdrawal::InputUnavailable
        && request_key.starts_with(SOURCE_CONTINUATION_KEY)
    {
        crate::production_runtime::superseded_source::retire_superseded_queued_in(
            tx,
            owner,
            conversation,
            row.get::<&str, _>("event_id"),
        )
        .await?;
    }
    Ok((queued(tx, &row).await?, withdrawn))
}

/// ORK-902: the queued `row` is an input a release cut's Stop boundary held
/// (a guarded `release-…` or `forced-release…` Stop's boundary covers it) and
/// it is no longer held, and every source predicate of admission holds for it
/// now (`admission::source_in`, in the caller's write transaction).
async fn released_and_available(
    tx: &mut SqliteConnection,
    owner: &OwnerId,
    conversation: &ConversationId,
    row: &SqliteRow,
) -> Result<bool> {
    if row.get::<&str, _>("state") != "queued" {
        return Ok(false);
    }
    let event: String = row.get("event_id");
    let released: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM reasoning_inbox i JOIN production_stop_boundaries b ON b.conversation_id=i.conversation_id AND b.through_scope_sequence>=i.sequence
  JOIN production_cancellations sc ON sc.event_id=b.event_id
  WHERE i.event_id=?1 AND sc.request_revision IS NOT NULL AND (sc.request_key GLOB 'release-*' OR sc.request_key GLOB 'forced-release*')
   AND NOT EXISTS(SELECT 1 FROM production_held_inputs h WHERE h.event_id=i.event_id))")
        .bind(&event)
        .fetch_one(&mut *tx)
        .await
        .map_err(db)?;
    if released {
        source_available(tx, owner, conversation, row).await
    } else {
        Ok(false)
    }
}

async fn source_available(
    tx: &mut SqliteConnection,
    owner: &OwnerId,
    conversation: &ConversationId,
    row: &SqliteRow,
) -> Result<bool> {
    let request = ExecutionWindowRequest {
        request_key: row.get("request_key"),
        input_message_id: MessageId(row.get::<String, _>("message_id").parse().map_err(db)?),
        input_event_id: EventId(row.get::<String, _>("event_id").parse().map_err(db)?),
        input_request_key: row.get("input_request_key"),
        expected_generation: 0,
        window_id: None,
        predecessor_window_id: None,
    };
    match admission::source_in(tx, owner, conversation, &request).await {
        Ok(()) => Ok(true),
        Err(RuntimeStoreError::Fenced) => Ok(false),
        Err(error) => Err(error),
    }
}
