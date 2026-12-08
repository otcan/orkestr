//! `request.bind_message`: what an agent may bind, and what is recorded.
//!
//! An agent binds only a verified owner message that its running Deep turn
//! serves, accepted after the request's current revision was opened, and
//! never an approval (the owner approves the exact digest in the web app or
//! with the explicit WhatsApp form). The message must name the request's
//! `R-n`, or the request must have been the conversation's only unresolved
//! one when the message arrived. A choice must be named in the message; a
//! text answer is recorded as the owner's own words, never the agent's.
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
    // The input a web answer admitted already is that answer: it never
    // answers another request.
    if is_ledger_input(c, message).await? {
        return Err(ResourceError::Conflict("ledger_source_is_answer"));
    }
    let revised: i64 = sqlx::query_scalar("SELECT coalesce(max(occurred_ms),?) FROM ledger_events WHERE owner_id=? AND entity='request' AND entity_id=? AND event IN ('request.opened','request.revised')")
        .bind(request.updated_ms).bind(&ctx.owner).bind(request.id.to_string())
        .fetch_one(&mut *c).await.map_err(unavailable)?;
    let accepted = match found.accepted_ms {
        Some(accepted) if accepted > revised => accepted,
        _ => return Err(ResourceError::Conflict("ledger_source_too_old")),
    };
    if !names_request(&found.text, &request.short_ref) {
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
    let recorded = match (request.kind, value) {
        (RequestKind::Choice, ResponseValue::Choice { option, .. }) => {
            let chosen = request
                .options
                .iter()
                .find(|o| &o.key == option)
                .ok_or(ResourceError::Invalid)?;
            if !mentions(&found.text, &chosen.key) && !mentions(&found.text, &chosen.label) {
                return Err(unsupported);
            }
            None
        }
        (RequestKind::Choice, _) => return Err(ResourceError::Invalid),
        (_, ResponseValue::Text { .. }) => Some(ResponseValue::Text {
            text: owner_words(&found.text).ok_or(unsupported)?,
        }),
        _ => return Err(ResourceError::Invalid),
    };
    Ok(Recorder {
        channel: if found.machine {
            LedgerChannel::Whatsapp
        } else {
            LedgerChannel::Web
        },
        source_message: Some(message),
        binding: Some(MessageBinding::AgentProposed),
        value: recorded,
    })
}

async fn is_ledger_input(c: &mut Conn, message: Uuid) -> Result<bool> {
    let n: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM messages WHERE id=? AND substr(request_key,1,7)='ledger:'",
    )
    .bind(message.to_string())
    .fetch_one(c)
    .await
    .map_err(unavailable)?;
    Ok(n != 0)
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

/// The owner's message as a text answer: trimmed, cut to `LEDGER_TEXT_MAX`
/// bytes on a character boundary; `None` when nothing valid remains.
pub(super) fn owner_words(text: &str) -> Option<String> {
    let text = text.trim();
    let mut end = text.len().min(LEDGER_TEXT_MAX);
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    let cut = text[..end].trim_end();
    valid_ledger_text(cut, LEDGER_TEXT_MAX).then(|| cut.to_owned())
}
