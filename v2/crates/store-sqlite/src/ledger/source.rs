//! Owner-authored source messages: which inputs carry the owner's own words
//! (`message_authors.author = 'owner'`) and which of them an agent may cite.
use super::*;

/// A verified owner-authored message of the conversation.
pub(super) struct OwnerMessage {
    pub(super) text: String,
    /// Acceptance time (UTC ms) of its `message_accepted` event.
    pub(super) accepted_ms: Option<i64>,
    /// Admitted with a machine credential (the WhatsApp adapter).
    pub(super) machine: bool,
    /// The input a web answer admitted (`continue_web.rs`, key `ledger:`).
    pub(super) ledger_input: bool,
}
/// `ledger_source_not_owner` unless the message is this owner's, in this
/// conversation, and its verified author is the owner (never a member,
/// relayed agent or connected assistant).
pub(super) async fn owner_message(
    c: &mut Conn,
    owner: &str,
    conversation: &str,
    message: Uuid,
) -> Result<OwnerMessage> {
    let row: Option<(String, Option<i64>, Option<String>, bool)> = sqlx::query_as("SELECT m.text,(SELECT CAST(ROUND(unixepoch(e.occurred_at,'subsec')*1000) AS INTEGER) FROM events e WHERE e.message_id=m.id AND e.kind='message_accepted'),s.session_kind,substr(m.request_key,1,7)='ledger:' FROM messages m JOIN message_authors a ON a.message_id=m.id AND a.author='owner' LEFT JOIN message_request_sources s ON s.message_id=m.id AND s.owner_id=m.owner_id WHERE m.id=? AND m.owner_id=? AND m.conversation_id=? AND m.actor_kind='owner'")
        .bind(message.to_string()).bind(owner).bind(conversation)
        .fetch_optional(c).await.map_err(unavailable)?;
    let (text, accepted_ms, kind, ledger_input) =
        row.ok_or(ResourceError::Conflict("ledger_source_not_owner"))?;
    Ok(OwnerMessage {
        text,
        accepted_ms,
        machine: matches!(kind.as_deref(), Some("machine" | "service_browser")),
        ledger_input,
    })
}

/// A source message the caller may act on: a verified owner message of the
/// conversation and, for an agent, an input of its running Deep turn (the
/// message it was admitted for, grouped into it, or steered into it), so an
/// agent can never cite an old owner message to borrow the owner's authority
/// (`ledger_source_not_current`). Nor can it cite the input a web answer
/// admitted (`ledger:` key): that is the owner's answer to one request, never
/// a control instruction or an answer to another (`ledger_source_is_answer`).
pub(super) async fn relayed_message(
    c: &mut Conn,
    caller: &Caller,
    conversation: &str,
    message: Uuid,
) -> Result<OwnerMessage> {
    let found = owner_message(c, &caller.owner().to_string(), conversation, message).await?;
    let Caller::Agent { run_id, input, .. } = caller else {
        return Ok(found);
    };
    if found.ledger_input {
        return Err(ResourceError::Conflict("ledger_source_is_answer"));
    }
    if *input == message {
        return Ok(found);
    }
    let current: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM reasoning_inbox WHERE conversation_id=?1 AND message_id=?2 AND admitted_run_id=?3 AND state='consumed') OR EXISTS(SELECT 1 FROM production_steering WHERE conversation_id=?1 AND message_id=?2 AND run_id=?3 AND state IN ('delivery_unknown','acknowledged'))")
        .bind(conversation).bind(message.to_string()).bind(run_id.to_string())
        .fetch_one(c).await.map_err(unavailable)?;
    if current {
        Ok(found)
    } else {
        Err(ResourceError::Conflict("ledger_source_not_current"))
    }
}
