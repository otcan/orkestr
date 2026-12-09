//! Recheck the existing occurrence's execution authority without claiming
//! a schedule slot or changing cadence.
use super::{input::stop_revoked, policy_pause, schedule, *};
use sqlx::SqliteConnection;

pub(crate) async fn authorized(
    tx: &mut SqliteConnection,
    owner: &OwnerId,
    conversation: &ConversationId,
    event: &str,
) -> Result<bool> {
    let owner_id = owner.to_string();
    let conversation_id = conversation.to_string();
    let row = sqlx::query(&format!(
        "SELECT t.namespace, t.schedule_json, c.due_ms
         FROM dormant_timer_inputs i
         JOIN dormant_timer_claims c ON c.claim_id=i.claim_id
          AND c.owner_id=i.owner_id AND c.namespace=i.namespace AND c.generation=i.generation
         JOIN dormant_timers t ON t.owner_id=i.owner_id AND t.namespace=i.namespace
          AND t.generation=i.generation AND t.conversation_id=c.conversation_id
         JOIN dormant_timer_input_guards g ON g.owner_id=i.owner_id AND g.namespace=i.namespace
          AND g.generation=i.generation AND g.conversation_id=c.conversation_id
         JOIN durable_timer_authorities a ON a.owner_id=g.owner_id AND a.namespace=g.namespace
          AND a.generation=g.generation AND a.conversation_id=g.conversation_id
          AND a.stop_sequence=g.stop_sequence AND a.request_key=g.request_key
         WHERE i.event_id=? AND i.owner_id=? AND c.conversation_id=? AND c.cancelled=0
          AND t.state IN ('enabled','exhausted') AND NOT {}
          AND NOT EXISTS(SELECT 1 FROM timer_outcomes o WHERE o.claim_id=i.claim_id)",
        stop_revoked("g.owner_id", "g.conversation_id", "g.stop_sequence")
    ))
    .bind(event)
    .bind(owner_id)
    .bind(&conversation_id)
    .fetch_optional(&mut *tx)
    .await
    .map_err(unavailable)?;
    let Some(row) = row else { return Ok(false) };
    let namespace = row
        .try_get::<&str, _>("namespace")
        .map_err(unavailable)?
        .parse()
        .map_err(unavailable)?;
    let schedule = schedule::decode(row.try_get("schedule_json").map_err(unavailable)?)?;
    let suppression =
        policy_pause::load(tx, owner, namespace, &schedule, Some(&conversation_id)).await?;
    Ok(!suppression.blocks(row.try_get("due_ms").map_err(unavailable)?))
}
