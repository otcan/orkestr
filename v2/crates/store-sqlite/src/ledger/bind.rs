//! `request.bind_message`: what an agent may bind, and what is recorded.
//!
//! An agent binds only a verified owner message that its running Deep turn
//! serves, accepted after the request's current revision was opened, and
//! never an approval (the owner approves the exact digest in the web app or
//! with the explicit WhatsApp form). The message must name the request's
//! `R-n`, or the request must have been the conversation's only unresolved
//! one when the message arrived. A choice must be named in the message; a
//! text answer is recorded as the owner's own words, never the agent's.
use super::binding_text::{body, owner_words};
use super::command::Ctx;
use super::*;

/// How a response is recorded (always as the owner's answer).
pub(super) struct Recorder {
    pub channel: LedgerChannel,
    pub source_message: Option<Uuid>,
    pub binding: Option<MessageBinding>,
    /// Replaces the submitted value (a bound text answer: the message).
    pub value: Option<ResponseValue>,
}

pub(super) async fn bind_checks(
    c: &mut Conn,
    ctx: &Ctx<'_>,
    request: &LedgerRequest,
    message: Uuid,
    value: &ResponseValue,
) -> Result<Recorder> {
    if request.kind == RequestKind::Approval {
        return Err(ResourceError::Conflict("ledger_approval_needs_owner_form"));
    }
    let conversation = request.conversation_id.to_string();
    let found = relayed_message(c, ctx.caller, &conversation, message).await?;
    if found.channel == LedgerChannel::Web {
        return Err(ResourceError::Conflict(
            "ledger_web_reply_uses_owner_binding",
        ));
    }
    let before_enrollment: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM ledger_enrollment_policy p JOIN messages m
         ON m.owner_id=p.owner_id AND m.conversation_id=p.conversation_id
         WHERE p.owner_id=? AND p.conversation_id=? AND m.id=? AND m.sequence<=p.binding_floor)",
    )
    .bind(&ctx.owner)
    .bind(&conversation)
    .bind(message.to_string())
    .fetch_one(&mut *c)
    .await
    .map_err(unavailable)?;
    if before_enrollment {
        return Err(ResourceError::Conflict("ledger_source_too_old"));
    }
    // A compact WhatsApp candidate belongs to the owner binder. The agent
    // cannot turn a refused or ambiguous candidate into an implicit answer.
    if matches!(
        found.context,
        Some(crate::intake::ReplyContext::Whatsapp { .. })
    ) {
        return Err(ResourceError::Conflict(
            "ledger_numbered_reply_uses_owner_binding",
        ));
    }
    let words = body(&found.text);
    let revised: i64 = sqlx::query_scalar("SELECT coalesce(max(occurred_ms),?) FROM ledger_events WHERE owner_id=? AND entity='request' AND entity_id=? AND event IN ('request.opened','request.revised')")
        .bind(request.updated_ms).bind(&ctx.owner).bind(request.id.to_string())
        .fetch_one(&mut *c).await.map_err(unavailable)?;
    let accepted = match found.accepted_ms {
        Some(accepted) if accepted > revised => accepted,
        _ => return Err(ResourceError::Conflict("ledger_source_too_old")),
    };
    if !names_request(words, &request.short_ref) {
        // Unresolved when the message arrived: the request's latest state
        // event before that instant opened or revised it.
        let unresolved: Vec<String> = sqlx::query_scalar("SELECT r.id FROM ledger_requests r WHERE r.owner_id=?1 AND r.conversation_id=?2 AND (SELECT e.event FROM ledger_events e WHERE e.entity='request' AND e.entity_id=r.id AND e.occurred_ms<?3 AND e.event IN ('request.opened','request.revised','request.satisfied','request.declined','request.cancelled','request.expired','request.superseded') ORDER BY e.sequence DESC LIMIT 1) IN ('request.opened','request.revised') LIMIT 2")
            .bind(&ctx.owner).bind(&conversation).bind(accepted)
            .fetch_all(&mut *c).await.map_err(unavailable)?;
        if unresolved != [request.id.to_string()] {
            return Err(ResourceError::Conflict("ledger_binding_ambiguous"));
        }
    }
    let unsupported = ResourceError::Conflict("ledger_binding_unsupported");
    if super::request_source::source(c, request, &ctx.owner)
        .await?
        .is_some()
    {
        return Err(ResourceError::Conflict(
            "ledger_thread_answer_uses_owner_binding",
        ));
    }
    let recorded = match (request.kind, value) {
        (RequestKind::Choice, ResponseValue::Choice { option, .. }) => {
            let chosen = request
                .options
                .iter()
                .find(|o| &o.key == option)
                .ok_or(ResourceError::Invalid)?;
            if !mentions(words, &chosen.key) && !mentions(words, &chosen.label) {
                return Err(unsupported);
            }
            None
        }
        (RequestKind::Choice, _) => return Err(ResourceError::Invalid),
        (_, ResponseValue::Text { .. }) => Some(ResponseValue::Text {
            text: owner_words(&found.text, parse_request_ref(&request.short_ref))
                .ok_or(unsupported)?,
        }),
        _ => return Err(ResourceError::Invalid),
    };
    Ok(Recorder {
        channel: LedgerChannel::Whatsapp,
        source_message: Some(message),
        binding: Some(MessageBinding::AgentProposed),
        value: recorded,
    })
}

/// Whether `text` names the request reference as a word (case-insensitive).
pub(super) fn names_request(text: &str, short_ref: &str) -> bool {
    let wanted = parse_request_ref(short_ref);
    wanted.is_some()
        && text
            .split(|ch: char| !(ch.is_ascii_alphanumeric() || ch == '-'))
            .any(|word| parse_request_ref(word) == wanted)
}

/// Whether `text` contains `phrase` as a whole word or phrase, ignoring case.
pub(super) fn mentions(text: &str, phrase: &str) -> bool {
    let text = text.to_lowercase();
    let phrase = phrase.trim().to_lowercase();
    let word = |ch: Option<char>| ch.is_some_and(char::is_alphanumeric);
    !phrase.is_empty()
        && text.match_indices(&phrase).any(|(at, _)| {
            !word(text[..at].chars().next_back()) && !word(text[at + phrase.len()..].chars().next())
        })
}
