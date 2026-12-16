use super::*;
use crate::history_import::timers::input::{stop_current, stop_revoked};

pub(super) async fn check_replacement(
    tx: &mut Transaction<'_, Sqlite>,
    owner: &OwnerId,
    conversation: &ConversationId,
    label: &str,
) -> Step<()> {
    let revoked = stop_revoked("t.owner_id", "t.conversation_id", "g.stop_sequence");
    let stopped: bool = sqlx::query_scalar(&format!(
        "SELECT EXISTS(SELECT 1 FROM agent_timers a
         JOIN dormant_timers t ON t.owner_id=a.owner_id AND t.namespace=a.namespace
         JOIN dormant_timer_targets target ON target.owner_id=t.owner_id AND target.namespace=t.namespace
         LEFT JOIN dormant_timer_input_guards g ON g.owner_id=t.owner_id AND g.namespace=t.namespace
            AND g.generation=t.generation AND g.conversation_id=t.conversation_id
         WHERE a.owner_id=? AND a.conversation_id=? AND t.conversation_id=a.conversation_id
           AND lower(trim(target.label))=lower(?)
           AND (t.state='stopped' OR (t.state IN ('enabled','exhausted') AND {revoked})))"
    ))
    .bind(owner.to_string())
    .bind(conversation.to_string())
    .bind(label)
    .fetch_one(&mut **tx)
    .await
    .map_err(db)?;
    if stopped {
        return Err(AgentTimerRefusal::OwnerStopped);
    }
    Ok(())
}

pub(super) async fn check_generation(
    tx: &mut Transaction<'_, Sqlite>,
    owner: &OwnerId,
    conversation: &ConversationId,
    namespace: Uuid,
    generation: i64,
) -> Step<()> {
    if !stop_current(tx, owner, namespace, generation, conversation).await? {
        return Err(AgentTimerRefusal::OwnerStopped);
    }
    Ok(())
}
