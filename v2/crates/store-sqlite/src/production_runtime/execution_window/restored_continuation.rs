//! A withdrawn Core-owned intent goes back in line: a source continuation
//! (ORK-886 follow-up, used by `ledger::rebind`), or a timer occurrence or a
//! task ledger system continuation (ORK-902 and ORK-896, used by
//! `cut_release`).
//!
//! The window dispatcher withdraws a queued `source-continuation:` intent
//! (`input_unavailable`) when its source fence fails at that moment. An
//! owner-authored input keeps its inbox row (`superseded_source` retires only
//! automatic results), so nothing would ever run it again. When the fence
//! holds again, the exact same row returns to `queued` under its own key and
//! digest. Core never admitted that key into a window and the manager never
//! saw it, because only a queued row is ever withdrawn. Its FIFO position is
//! kept. No new input, message or key is created. Every source predicate of
//! the dispatcher's own admission runs here first (`admission::source_in`):
//! the inbox row is still queued, nothing holds it, no window has it, and the
//! fence validates. The dispatcher then repeats all of them.
use super::*;
use orkestr_v2_contracts::MAX_QUEUED_WINDOW_REQUESTS;

/// What became of one withdrawn intent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Restore {
    /// It is queued again.
    Queued,
    /// It is not a withdrawn source continuation, or its source predicates
    /// fail now. Nothing changed.
    Refused,
    /// The owner's window queue is full. Nothing changed; try again later.
    Full,
}

/// Put the withdrawn source continuation intent of `event` back in line, in
/// the caller's write transaction.
pub(crate) async fn restore_withdrawn_continuation(
    tx: &mut SqliteConnection,
    owner: &OwnerId,
    conversation: &ConversationId,
    event: &str,
) -> Result<Restore> {
    restore_withdrawn_intent(tx, owner, conversation, event).await
}

/// Core-owned intent keys Core restores: a source continuation, a timer
/// occurrence (ORK-902) and a task ledger system continuation (ORK-896, the
/// timer supervisor's `ledger-window:`). Core queued each itself; nobody
/// else sends them, and nothing else re-admits their input.
pub(crate) const RESTORABLE_KEYS: [&str; 3] = [
    super::queue::SOURCE_CONTINUATION_KEY,
    "timer-window:",
    crate::ledger::system_admit::SYSTEM_WINDOW_KEY,
];

/// The same for any withdrawn intent of `event` whose key is one of
/// [`RESTORABLE_KEYS`].
pub(crate) async fn restore_withdrawn_intent(
    tx: &mut SqliteConnection,
    owner: &OwnerId,
    conversation: &ConversationId,
    event: &str,
) -> Result<Restore> {
    let Some(row) = sqlx::query("SELECT message_id,request_key,semantic_digest,input_request_key FROM execution_window_queue WHERE owner_id=? AND conversation_id=? AND event_id=? AND state='withdrawn' AND window_id IS NULL AND (substr(request_key,1,length(?))=? OR substr(request_key,1,length(?))=? OR substr(request_key,1,length(?))=?)")
        .bind(owner.to_string()).bind(conversation.to_string()).bind(event)
        .bind(RESTORABLE_KEYS[0]).bind(RESTORABLE_KEYS[0])
        .bind(RESTORABLE_KEYS[1]).bind(RESTORABLE_KEYS[1])
        .bind(RESTORABLE_KEYS[2]).bind(RESTORABLE_KEYS[2])
        .fetch_optional(&mut *tx).await.map_err(db)?
    else {
        return Ok(Restore::Refused);
    };
    let request = ExecutionWindowRequest {
        request_key: row.get("request_key"),
        input_message_id: MessageId(row.get::<String, _>("message_id").parse().map_err(db)?),
        input_event_id: EventId(event.parse().map_err(db)?),
        input_request_key: row.get("input_request_key"),
        expected_generation: 0,
        window_id: None,
        predecessor_window_id: None,
    };
    // The row's body must be exactly the intent Core queued (its key, its
    // input and no window tuple), as the dispatcher rebuilds it.
    let digest = crate::digest(&serde_json::to_string(&request).map_err(db)?);
    if !request.is_valid() || digest != row.get::<String, _>("semantic_digest") {
        return Ok(Restore::Refused);
    }
    // A restricted conversation never gets a Core-owned source continuation
    // (`source_continuation::enqueue`) or a system continuation (the ledger
    // gate defers it).
    let restricted: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM restricted_threads WHERE conversation_id=? AND enabled=1",
    )
    .bind(conversation.to_string())
    .fetch_one(&mut *tx)
    .await
    .map_err(db)?;
    if restricted != 0 {
        return Ok(Restore::Refused);
    }
    let total: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM execution_window_queue WHERE owner_id=? AND state='queued'",
    )
    .bind(owner.to_string())
    .fetch_one(&mut *tx)
    .await
    .map_err(db)?;
    if total >= i64::from(MAX_QUEUED_WINDOW_REQUESTS) {
        return Ok(Restore::Full);
    }
    match admission::source_in(tx, owner, conversation, &request).await {
        Ok(()) => {}
        Err(RuntimeStoreError::Fenced) => return Ok(Restore::Refused),
        Err(error) => return Err(error),
    }
    let restored = sqlx::query("UPDATE execution_window_queue SET state='queued',withdrawal=NULL WHERE owner_id=? AND conversation_id=? AND event_id=? AND request_key=? AND state='withdrawn' AND window_id IS NULL")
        .bind(owner.to_string()).bind(conversation.to_string()).bind(event).bind(&request.request_key)
        .execute(&mut *tx).await.map_err(db)?.rows_affected();
    if restored != 1 {
        return Err(RuntimeStoreError::Fenced);
    }
    Ok(Restore::Queued)
}
