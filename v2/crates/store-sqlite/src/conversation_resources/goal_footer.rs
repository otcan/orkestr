//! Conversation-wide goal display preferences use the existing goal settings events.
use super::{now_ms, unavailable, Result};
use orkestr_v2_contracts::{ConversationId, OwnerId};
use sqlx::SqliteConnection;

pub(crate) const EVENT: &str = "goals.footer_changed";

pub(super) async fn read(
    db: &mut SqliteConnection,
    owner: &OwnerId,
    conversation: &ConversationId,
) -> Result<Option<bool>> {
    sqlx::query_scalar(
        "SELECT json_extract(source_fact,'$') FROM ledger_goal_events
         WHERE owner_id=? AND conversation_id=? AND event=? AND goal_id IS NULL
         ORDER BY sequence DESC LIMIT 1",
    )
    .bind(owner.to_string())
    .bind(conversation.to_string())
    .bind(EVENT)
    .fetch_optional(db)
    .await
    .map_err(unavailable)
}

pub(super) async fn record(
    db: &mut SqliteConnection,
    owner: &OwnerId,
    conversation: &ConversationId,
    enabled: bool,
) -> Result<()> {
    sqlx::query(
        "INSERT INTO ledger_goal_events(owner_id,conversation_id,goal_revision,event,actor,occurred_ms,source_fact)
         VALUES(?,?,0,?,'owner',?,?)",
    )
    .bind(owner.to_string())
    .bind(conversation.to_string())
    .bind(EVENT)
    .bind(now_ms())
    .bind(if enabled { "true" } else { "false" })
    .execute(db)
    .await
    .map_err(unavailable)?;
    Ok(())
}
