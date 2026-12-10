use super::super::cut_timer_retry::{record_disposition, KEY_PREFIX};
use super::super::retired_inputs::{retire_if_unstarted, InputRetirement};
use super::*;
use crate::history_import::timers::occurrence_retry;

pub(in crate::production_runtime) async fn replace_cut_timer_dispatch(
    tx: &mut SqliteConnection,
    owner: &OwnerId,
    conversation: &ConversationId,
    retry: &ExecutionWindowRequest,
    previous: &SqliteRow,
) -> Result<()> {
    super::queue::ensure_queue_capacity(tx, owner).await?;
    if !retry.is_valid() {
        return Err(RuntimeStoreError::Fenced);
    }
    let digest = crate::digest(&serde_json::to_string(retry).map_err(db)?);
    let clock = now(tx).await?;
    let changed = sqlx::query(
        "UPDATE execution_window_queue SET request_key=?,semantic_digest=?,state='queued',window_id=NULL,queued_at_ms=?
         WHERE position=? AND state='dispatched' AND request_key=? AND window_id=?",
    )
    .bind(&retry.request_key)
    .bind(digest)
    .bind(clock)
    .bind(previous.try_get::<i64, _>("position").map_err(db)?)
    .bind(previous.try_get::<&str, _>("request_key").map_err(db)?)
    .bind(previous.try_get::<&str, _>("window_id").map_err(db)?)
    .execute(&mut *tx)
    .await
    .map_err(db)?
    .rows_affected();
    if changed != 1 {
        return Err(RuntimeStoreError::Fenced);
    }
    super::admission::source_in(tx, owner, conversation, retry).await
}

async fn retry_intent(tx: &mut SqliteConnection, event: &str) -> Result<Option<SqliteRow>> {
    sqlx::query(
        "SELECT * FROM execution_window_queue WHERE event_id=? AND request_key GLOB 'cut-retry:*'",
    )
    .bind(event)
    .fetch_optional(tx)
    .await
    .map_err(db)
}

async fn validate_authority(
    tx: &mut SqliteConnection,
    owner: &OwnerId,
    conversation: &ConversationId,
    event: &str,
) -> Result<()> {
    match occurrence_retry::authorized(tx, owner, conversation, event).await {
        Ok(true) => Ok(()),
        Ok(false) => Err(RuntimeStoreError::Fenced),
        Err(error) => Err(db(error)),
    }
}

/// A second caller cannot dispatch the same occurrence under a different key,
/// or forge a cut-retry key with the browser's regular enqueue/admit routes.
pub(super) async fn validate_intent(
    tx: &mut SqliteConnection,
    owner: &OwnerId,
    conversation: &ConversationId,
    input: &ExecutionWindowRequest,
) -> Result<()> {
    let event = input.input_event_id.to_string();
    let Some(row) = retry_intent(tx, &event).await? else {
        return if input.request_key.starts_with(KEY_PREFIX) {
            Err(RuntimeStoreError::Fenced)
        } else {
            Ok(())
        };
    };
    if row.try_get::<&str, _>("state").map_err(db)? != "queued"
        || row.try_get::<&str, _>("request_key").map_err(db)? != input.request_key
        || row.try_get::<&str, _>("input_request_key").map_err(db)? != input.input_request_key
        || row.try_get::<&str, _>("message_id").map_err(db)? != input.input_message_id.to_string()
        || row.try_get::<&str, _>("owner_id").map_err(db)? != owner.to_string()
        || row.try_get::<&str, _>("conversation_id").map_err(db)? != conversation.to_string()
    {
        return Err(RuntimeStoreError::Fenced);
    }
    validate_authority(tx, owner, conversation, &event).await
}

impl Store {
    /// Window admission and run admission are separate commits. Recheck even
    /// when a pause or an owner Stop arrived during window setup.
    pub(in crate::production_runtime) async fn execution_window_run_input_in(
        &self,
        tx: &mut SqliteConnection,
        conversation: &ConversationId,
        event: &EventId,
    ) -> Result<Option<String>> {
        let window = self
            .execution_window_input_in(tx, conversation, Some(event))
            .await?;
        let event = event.to_string();
        if let Some(row) = retry_intent(tx, &event).await? {
            if window.is_none()
                || row.get::<Option<String>, _>("window_id") != window
                || row.get::<&str, _>("state") != "dispatched"
            {
                return Err(RuntimeStoreError::Fenced);
            }
            validate_authority(tx, &self.context()?.owner, conversation, &event).await?;
        }
        Ok(window)
    }

    /// The provider payload is still fenced if policy changes after admission
    /// but before the reservation is consumed.
    pub(in crate::production_runtime) async fn check_cut_retry_before_consume(
        &self,
        tx: &mut SqliteConnection,
        conversation: &ConversationId,
        event: &str,
    ) -> Result<()> {
        if retry_intent(tx, event).await?.is_some() {
            validate_authority(tx, &self.context()?.owner, conversation, event).await?;
        }
        Ok(())
    }
}

/// The retry's window released the input without running it. Keep the key
/// spent, and record a terminal disposition so a later cut cannot retry it.
/// A cut retry already follows the ordinary failed-open attempts. Another
/// attempt would need a new key and proof for both opener and joined-window
/// releases, including the broker's input-reuse checks.
pub(super) async fn finish_unrun(
    tx: &mut SqliteConnection,
    window: Uuid,
    event: &str,
) -> Result<bool> {
    let row = sqlx::query(
        "UPDATE execution_window_queue SET state='withdrawn',window_id=NULL,withdrawal='admission_refused'
         WHERE window_id=? AND event_id=? AND state='dispatched' AND request_key GLOB 'cut-retry:*'
         RETURNING *",
    )
    .bind(window.to_string())
    .bind(event)
    .fetch_optional(&mut *tx)
    .await
    .map_err(db)?;
    let Some(row) = row else { return Ok(false) };
    record_failure(tx, &row).await?;
    Ok(true)
}

pub(super) async fn record_failure(tx: &mut SqliteConnection, row: &SqliteRow) -> Result<()> {
    let owner = OwnerId(row.get::<&str, _>("owner_id").parse().map_err(db)?);
    let conversation = ConversationId(row.get::<&str, _>("conversation_id").parse().map_err(db)?);
    let message = MessageId(row.get::<&str, _>("message_id").parse().map_err(db)?);
    let reason = match row.get::<&str, _>("withdrawal") {
        "input_unavailable" => {
            "cut retry passed over because the timer occurrence was no longer eligible"
        }
        "reconciliation_required" => {
            "cut retry passed over because the window required reconciliation"
        }
        _ => "cut retry ended when the window released the occurrence unrun",
    };
    let retired = retire_if_unstarted(
        tx,
        &owner,
        &conversation,
        &message,
        row.get("request_key"),
        reason,
    )
    .await?;
    if retired == InputRetirement::NotRetirable {
        record_disposition(tx, row.get("event_id"), "cut_retry_not_retirable").await?;
    }
    Ok(())
}
