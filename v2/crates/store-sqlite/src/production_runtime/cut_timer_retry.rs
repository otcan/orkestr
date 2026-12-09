//! One new dispatch intent for a timer occurrence released by failed opens.
use super::cut_release::{release_stop, ReleasedHold};
use super::*;
use orkestr_v2_contracts::{ConversationId, EventId, ExecutionWindowRequest, MessageId};
use sqlx::sqlite::SqliteRow;

pub(crate) const KEY_PREFIX: &str = "cut-retry:";
pub(super) const ERROR_PREFIX: &str = "cut_retry_error:";

pub(super) enum Decision {
    Queued,
    PassedOver(&'static str),
}

// A completion proposal, acceptance or final from an ordinary turn is owned
// by its run. A timer outcome can exist independently of a run.
const UNSTARTED: &str = "
    i.state='queued' AND i.claimant_session_id IS NULL AND i.claim_deadline_ms IS NULL
    AND i.admitted_run_id IS NULL AND i.admitted_fixture_run_id IS NULL
    AND NOT EXISTS(SELECT 1 FROM production_runs r WHERE r.event_id=q.event_id OR r.message_id=q.message_id)
    AND NOT EXISTS(SELECT 1 FROM fixture_runs r WHERE r.event_id=q.event_id OR r.message_id=q.message_id)
    AND NOT EXISTS(SELECT 1 FROM execution_window_inputs wi WHERE wi.event_id=q.event_id OR wi.message_id=q.message_id)
    AND NOT EXISTS(SELECT 1 FROM timer_outcomes o WHERE o.claim_id=t.claim_id)
    AND NOT EXISTS(SELECT 1 FROM owner_input_retirements o WHERE o.event_id=q.event_id)
    AND NOT EXISTS(SELECT 1 FROM execution_window_released_inputs a WHERE a.event_id=q.event_id OR a.message_id=q.message_id)";

// All archived admissions must have been the opener of an exact failed
// window. Joined admissions under a different key may be refused by the
// broker's reuse rule and cannot establish this proof.
const FAILED_OPENS: &str = "
 SELECT a.request_key, a.window_id,
        (a.owner_id=?1 AND a.conversation_id=?2 AND a.message_id=?3 AND a.event_id=?4
         AND a.input_request_key=?5 AND f.window_id=a.window_id
         AND f.owner_id=a.owner_id AND f.conversation_id=a.conversation_id
         AND f.generation=w.generation AND f.decision='abandon_unaccepted'
         AND w.owner_id=a.owner_id AND w.conversation_id=a.conversation_id
         AND w.input_event_id=a.event_id AND w.input_message_id=a.message_id
         AND w.state='closed' AND w.terminal_run_id IS NULL) AS exact
 FROM execution_window_open_failure_inputs a
 JOIN execution_window_open_failures f ON f.id=a.failure_id
 JOIN execution_windows w ON w.id=a.window_id
 WHERE a.event_id=?4 OR a.message_id=?3 ORDER BY w.generation LIMIT 3";

async fn archived_dispatch(tx: &mut SqliteConnection, row: &SqliteRow) -> Result<bool> {
    let owner = row.try_get::<&str, _>("owner_id").map_err(db)?;
    let conversation = row.try_get::<&str, _>("conversation_id").map_err(db)?;
    let message = row.try_get::<&str, _>("message_id").map_err(db)?;
    let event = row.try_get::<&str, _>("event_id").map_err(db)?;
    let opens: Vec<(String, String, bool)> = sqlx::query_as(FAILED_OPENS)
        .bind(owner)
        .bind(conversation)
        .bind(message)
        .bind(event)
        .bind(row.try_get::<&str, _>("input_request_key").map_err(db)?)
        .fetch_all(&mut *tx)
        .await
        .map_err(db)?;
    let first = format!("timer-window:{event}");
    let attempts_match = match opens.as_slice() {
        [(key, _, true)] => *key == first,
        [(key, _, true), (retry, _, true)] => *key == first && *retry == format!("{first}:retry1"),
        _ => false,
    };
    let request_key = row.try_get::<&str, _>("request_key").map_err(db)?;
    let window_id = row.try_get::<&str, _>("window_id").map_err(db)?;
    let latest_matches = opens
        .last()
        .is_some_and(|(key, window, _)| key == request_key && window == window_id);
    if !attempts_match || !latest_matches {
        return Ok(false);
    }
    // An unarchived window opening for the same input is ambiguous even if
    // its window membership has disappeared.
    let openers: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM execution_windows WHERE owner_id=? AND conversation_id=?
         AND (input_event_id=? OR input_message_id=?)",
    )
    .bind(owner)
    .bind(conversation)
    .bind(event)
    .bind(message)
    .fetch_one(&mut *tx)
    .await
    .map_err(db)?;
    Ok(openers == opens.len() as i64)
}

async fn held_dispatch(
    tx: &mut SqliteConnection,
    owner: &str,
    conversation: &str,
    message: &str,
    event: &str,
    boundary: Option<&str>,
) -> Result<Option<SqliteRow>> {
    sqlx::query(&format!(
        "SELECT q.*, t.claim_id, ({UNSTARTED}) AS unstarted
         FROM execution_window_queue q
         JOIN dormant_timer_inputs t ON t.event_id=q.event_id AND t.message_id=q.message_id AND t.owner_id=q.owner_id
         JOIN reasoning_inbox i ON i.event_id=q.event_id AND i.message_id=q.message_id
          AND i.conversation_id=q.conversation_id AND i.sequence=t.scope_sequence
         JOIN production_held_inputs h ON h.event_id=q.event_id AND h.message_id=q.message_id
          AND h.conversation_id=q.conversation_id AND h.scope_sequence=i.sequence
         JOIN production_stop_boundaries b ON b.event_id=h.boundary_event_id AND b.owner_id=q.owner_id
          AND b.conversation_id=q.conversation_id AND b.through_scope_sequence>=i.sequence
         JOIN production_cancellations sc ON sc.event_id=b.event_id AND sc.run_id=b.run_id
         WHERE q.owner_id=? AND q.conversation_id=? AND q.message_id=? AND q.event_id=?
          AND (?5 IS NULL OR b.event_id=?5) AND h.reason='stop_boundary' AND {}
          AND q.state='dispatched'
          AND NOT EXISTS(SELECT 1 FROM cut_timer_retry_dispositions d WHERE d.event_id=q.event_id)
          AND q.input_request_key='timer:'||t.claim_id",
        release_stop("sc")
    ))
    .bind(owner)
    .bind(conversation)
    .bind(message)
    .bind(event)
    .bind(boundary)
    .fetch_optional(&mut *tx)
    .await
    .map_err(db)
}

async fn proof_refusal(tx: &mut SqliteConnection, row: &SqliteRow) -> Result<Option<&'static str>> {
    if row
        .try_get::<&str, _>("request_key")
        .map_err(db)?
        .starts_with(KEY_PREFIX)
    {
        return Ok(Some("the timer occurrence already used its cut retry"));
    }
    if !row.try_get::<bool, _>("unstarted").map_err(db)? || !archived_dispatch(tx, row).await? {
        return Ok(Some(
            "failed-open evidence does not prove the timer occurrence unstarted",
        ));
    }
    Ok(None)
}

/// A read-only adapter hint. The accepted-cut writer must still prove the
/// same evidence under its lock, check authority and reserve queue capacity.
pub(crate) async fn is_cut_retry_pending(
    tx: &mut SqliteConnection,
    owner: &OwnerId,
    conversation: &ConversationId,
    message: &str,
    event: &str,
) -> Result<bool> {
    let Some(row) = held_dispatch(
        tx,
        &owner.to_string(),
        &conversation.to_string(),
        message,
        event,
        None,
    )
    .await?
    else {
        return Ok(false);
    };
    Ok(proof_refusal(tx, &row).await?.is_none()
        && crate::history_import::timers::occurrence_retry::authorized(
            tx,
            owner,
            conversation,
            event,
        )
        .await
        .map_err(db)?)
}

/// Called under the accepted-cut writer lock. The queue is unique on event
/// and the replacement key persists across dispatch and withdrawal. A later
/// cut cannot claim the original dispatch again.
pub(super) async fn queue(
    tx: &mut SqliteConnection,
    owner: &str,
    held: &ReleasedHold,
) -> Result<Decision> {
    let mut point = sqlx::Connection::begin(&mut *tx).await.map_err(db)?;
    let attempt = queue_in(&mut point, owner, held).await;
    if matches!(attempt, Ok(Decision::Queued)) {
        point.commit().await.map_err(db)?;
        return Ok(Decision::Queued);
    }
    point.rollback().await.map_err(db)?;
    let reason = match attempt {
        Ok(decision) => return Ok(decision),
        Err(RuntimeStoreError::Fenced | RuntimeStoreError::Conflict) => {
            "timer occurrence is no longer authorized or has a pause policy"
        }
        Err(RuntimeStoreError::Busy) => "window intent queue was full at the cut retry deadline",
        Err(RuntimeStoreError::InvalidInput) => "cut_retry_error:invalid_input",
        Err(RuntimeStoreError::NotFound) => "cut_retry_error:not_found",
        Err(RuntimeStoreError::Unauthorized) => "cut_retry_error:unauthorized",
        Err(RuntimeStoreError::StaleLease) => "cut_retry_error:stale_lease",
        Err(RuntimeStoreError::Expired) => "cut_retry_error:expired",
        Err(RuntimeStoreError::Unavailable) => "cut_retry_error:unavailable",
    };
    // The hold still fences admission. Record the disposition with raw IDs
    // so a malformed identity or a refused retirement cannot lose it.
    record_disposition(tx, &held.event_id, reason).await?;
    Ok(Decision::PassedOver(reason))
}

pub(super) async fn record_disposition(
    tx: &mut SqliteConnection,
    event: &str,
    reason: &str,
) -> Result<()> {
    sqlx::query("INSERT INTO cut_timer_retry_dispositions(event_id,reason) VALUES(?,?) ON CONFLICT(event_id) DO NOTHING")
        .bind(event)
        .bind(reason)
        .execute(tx)
        .await
        .map_err(db)?;
    Ok(())
}

async fn queue_in(tx: &mut SqliteConnection, owner: &str, held: &ReleasedHold) -> Result<Decision> {
    let owner_id = OwnerId(owner.parse().map_err(db)?);
    let conversation = ConversationId(held.conversation_id.parse().map_err(db)?);
    let message = MessageId(held.message_id.parse().map_err(db)?);
    let event = EventId(held.event_id.parse().map_err(db)?);
    let Some(row) = held_dispatch(
        tx,
        owner,
        &held.conversation_id,
        &held.message_id,
        &held.event_id,
        Some(&held.boundary_event_id),
    )
    .await?
    else {
        return Ok(Decision::PassedOver(
            "cut retry lacks exact timer dispatch and hold evidence",
        ));
    };
    if let Some(reason) = proof_refusal(tx, &row).await? {
        return Ok(Decision::PassedOver(reason));
    }
    let retry = ExecutionWindowRequest {
        request_key: format!(
            "{KEY_PREFIX}{}:{}",
            held.boundary_event_id,
            row.try_get::<&str, _>("claim_id").map_err(db)?
        ),
        input_message_id: message,
        input_event_id: event,
        input_request_key: row.try_get("input_request_key").map_err(db)?,
        expected_generation: 0,
        window_id: None,
        predecessor_window_id: None,
    };
    sqlx::query("DELETE FROM production_held_inputs WHERE event_id=? AND boundary_event_id=? AND reason='stop_boundary'")
        .bind(&held.event_id).bind(&held.boundary_event_id)
        .execute(&mut *tx).await.map_err(db)?;
    execution_window::replace_cut_timer_dispatch(tx, &owner_id, &conversation, &retry, &row)
        .await?;
    Ok(Decision::Queued)
}
