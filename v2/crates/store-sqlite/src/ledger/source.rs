//! Resolve the owner's words from a trusted chat intake or its edit.
use super::binding_text::{body, note_header};
use super::*;
use crate::intake::ReplyContext;
use sqlx::Row;

const NOT_OWNER: ResourceError = ResourceError::Conflict("ledger_source_not_owner");

/// A message attributed to the owner, including generic API inputs.
pub(super) struct OwnerMessage {
    text: String,
    /// Acceptance time (UTC ms) of its `message_accepted` event.
    pub(super) accepted_ms: Option<i64>,
    session: Option<String>,
    source: Option<LedgerChannel>,
    /// The input a web answer admitted (`continue_web.rs`, key `ledger:`).
    ledger_input: bool,
}

pub(super) async fn owner_message(
    c: &mut Conn,
    owner: &str,
    conversation: &str,
    message: Uuid,
) -> Result<OwnerMessage> {
    let row = sqlx::query("SELECT m.text,(SELECT CAST(ROUND(unixepoch(e.occurred_at,'subsec')*1000) AS INTEGER) FROM events e WHERE e.message_id=m.id AND e.kind='message_accepted') AS accepted_ms,s.session_kind,s.owner_input_source,substr(m.request_key,1,7)='ledger:' AS ledger_input FROM messages m JOIN message_authors a ON a.message_id=m.id AND a.author='owner' LEFT JOIN message_request_sources s ON s.message_id=m.id AND s.owner_id=m.owner_id WHERE m.id=? AND m.owner_id=? AND m.conversation_id=? AND m.actor_kind='owner'")
        .bind(message.to_string()).bind(owner).bind(conversation)
        .fetch_optional(c).await.map_err(unavailable)?.ok_or(NOT_OWNER)?;
    let session: Option<String> = row.get("session_kind");
    let source = match (
        session.as_deref(),
        row.get::<Option<&str>, _>("owner_input_source"),
    ) {
        (Some("browser"), Some("web_composer")) => Some(LedgerChannel::Web),
        (Some("service_browser" | "browser"), Some("whatsapp_adapter")) => {
            Some(LedgerChannel::Whatsapp)
        }
        _ => None,
    };
    Ok(OwnerMessage {
        text: row.get("text"),
        accepted_ms: row.get("accepted_ms"),
        ledger_input: row.get("ledger_input"),
        session,
        source,
    })
}

pub(super) struct OwnerInput {
    pub text: String,
    pub context: Option<ReplyContext>,
    pub edit_notice: Option<String>,
    pub channel: LedgerChannel,
    pub accepted_ms: Option<i64>,
}

fn chat_source(found: &OwnerMessage) -> Result<LedgerChannel> {
    let channel = found.source.ok_or(NOT_OWNER)?;
    if note_header(&found.text, channel == LedgerChannel::Whatsapp) {
        return Err(NOT_OWNER);
    }
    Ok(channel)
}

/// Check provenance before interpreting any answer syntax. A revision must
/// target an eligible source and have a matching edit route and session.
/// An eligible input that was replaced or deleted has no current words.
pub(super) async fn binding_input(
    c: &mut Conn,
    owner: &str,
    conversation: &str,
    message: Uuid,
    found: OwnerMessage,
) -> Result<Option<OwnerInput>> {
    let id = message.to_string();
    let revision = sqlx::query("SELECT v.target_message_id,v.kind,v.text,v.source,v.part,EXISTS(SELECT 1 FROM message_revisions w WHERE w.target_message_id=v.target_message_id AND w.revision>v.revision) AS superseded FROM message_revisions v WHERE v.notice_message_id=?")
        .bind(&id).fetch_optional(&mut *c).await.map_err(unavailable)?;
    let (text, quoting, channel, edit_notice) = if let Some(revision) = revision {
        let target: String = revision.get("target_message_id");
        let original = owner_message(
            c,
            owner,
            conversation,
            Uuid::parse_str(&target).map_err(unavailable)?,
        )
        .await?;
        chat_source(&original)?;
        let channel = match (found.session.as_deref(), revision.get::<&str, _>("source")) {
            (Some("browser"), "web") => LedgerChannel::Web,
            (Some("service_browser" | "browser"), "whatsapp") => LedgerChannel::Whatsapp,
            _ => return Err(NOT_OWNER),
        };
        if revision.get::<&str, _>("kind") != "edit"
            || revision.get::<bool, _>("part")
            || revision.get::<bool, _>("superseded")
        {
            return Ok(None);
        }
        let text: String = revision.get("text");
        if note_header(&text, false) {
            return Err(NOT_OWNER);
        }
        (text, target, channel, Some(found.text))
    } else {
        let channel = chat_source(&found)?;
        let revised: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM message_revisions WHERE target_message_id=?)",
        )
        .bind(&id)
        .fetch_one(&mut *c)
        .await
        .map_err(unavailable)?;
        if revised {
            return Ok(None);
        }
        (found.text, id, channel, None)
    };
    let reply: Option<String> =
        sqlx::query_scalar("SELECT reply_to FROM message_reply_to WHERE message_id=?")
            .bind(quoting)
            .fetch_optional(c)
            .await
            .map_err(unavailable)?;
    let mut context: Option<ReplyContext> = reply.and_then(|json| serde_json::from_str(&json).ok());
    if let Some(ReplyContext::Whatsapp { whatsapp, .. }) = &context {
        if channel != LedgerChannel::Whatsapp || note_header(&whatsapp.text, false) {
            return Err(NOT_OWNER);
        }
    }
    if context
        .as_ref()
        .and_then(ReplyContext::quote_ref)
        .is_some_and(|quote| note_header(&quote.text, false))
    {
        if body(&text).trim().is_empty() || matches!(context, Some(ReplyContext::Whatsapp { .. })) {
            return Err(NOT_OWNER);
        }
        // An ordinary note quote cannot name a request for the owner's words.
        context = None;
    }
    Ok(Some(OwnerInput {
        text,
        context,
        edit_notice,
        channel,
        accepted_ms: found.accepted_ms,
    }))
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
) -> Result<OwnerInput> {
    let owner = caller.owner().to_string();
    let found = owner_message(c, &owner, conversation, message).await?;
    if found.ledger_input {
        return Err(ResourceError::Conflict("ledger_source_is_answer"));
    }
    let serving_run = match caller {
        Caller::Agent { run_id, input, .. } if *input != message => Some(run_id),
        _ => None,
    };
    if let Some(run_id) = serving_run {
        let current: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM reasoning_inbox WHERE conversation_id=?1 AND message_id=?2 AND admitted_run_id=?3 AND state='consumed') OR EXISTS(SELECT 1 FROM production_steering WHERE conversation_id=?1 AND message_id=?2 AND run_id=?3 AND state IN ('delivery_unknown','acknowledged'))")
                .bind(conversation).bind(message.to_string()).bind(run_id.to_string())
                .fetch_one(&mut *c).await.map_err(unavailable)?;
        if !current {
            return Err(ResourceError::Conflict("ledger_source_not_current"));
        }
    }
    binding_input(c, &owner, conversation, message, found)
        .await?
        .ok_or(NOT_OWNER)
}
