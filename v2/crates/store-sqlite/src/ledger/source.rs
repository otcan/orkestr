//! Resolve the owner's words from a trusted chat intake or its edit.
use super::binding_text::{body, note_header};
use super::*;
use crate::intake::ReplyContext;
use sqlx::Row;

pub(super) const UNKNOWN: ResourceError = ResourceError::Conflict("ledger_source_unknown");
pub(super) const NOT_OWNER: ResourceError = ResourceError::Conflict("ledger_source_not_owner");

/// A message attributed to the owner, including generic API inputs.
pub(super) struct OwnerMessage {
    text: String,
    /// Acceptance time (UTC ms) of its `message_accepted` event.
    pub(super) accepted_ms: Option<i64>,
    adapter_session: bool,
    adapter_credential: Option<String>,
    web_composer: bool,
    adapter_input: bool,
    /// The input a web answer admitted (`continue_web.rs`, key `ledger:`).
    ledger_input: bool,
}

pub(super) async fn owner_message(
    c: &mut Conn,
    owner: &str,
    conversation: &str,
    message: Uuid,
) -> Result<OwnerMessage> {
    let row = sqlx::query("SELECT m.text,(SELECT CAST(ROUND(unixepoch(e.occurred_at,'subsec')*1000) AS INTEGER) FROM events e WHERE e.message_id=m.id AND e.kind='message_accepted') AS accepted_ms,s.session_kind,s.service_credential_id,s.owner_input_source,substr(m.request_key,1,7)='ledger:' AS ledger_input FROM messages m JOIN message_authors a ON a.message_id=m.id AND a.author='owner' LEFT JOIN message_request_sources s ON s.message_id=m.id AND s.owner_id=m.owner_id WHERE m.id=? AND m.owner_id=? AND m.conversation_id=? AND m.actor_kind='owner'")
        .bind(message.to_string()).bind(owner).bind(conversation)
        .fetch_optional(&mut *c).await.map_err(unavailable)?;
    let Some(row) = row else {
        // An id Core does not know in this conversation (a transport or V1
        // message id, or another chat's message) is not a refused owner
        // message: say so, so the caller can cite the Core message id.
        let known: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM messages WHERE id=? AND owner_id=? AND conversation_id=?)",
        )
        .bind(message.to_string())
        .bind(owner)
        .bind(conversation)
        .fetch_one(c)
        .await
        .map_err(unavailable)?;
        return Err(if known { NOT_OWNER } else { UNKNOWN });
    };
    let service_credential_id = row.get::<Option<String>, _>("service_credential_id");
    let adapter_session = row.get::<Option<&str>, _>("session_kind") == Some("service_browser")
        && service_credential_id.is_some();
    let adapter_input = adapter_session
        && row.get::<Option<&str>, _>("owner_input_source") == Some("whatsapp_adapter");
    Ok(OwnerMessage {
        text: row.get("text"),
        accepted_ms: row.get("accepted_ms"),
        ledger_input: row.get("ledger_input"),
        adapter_session,
        web_composer: row.get::<Option<&str>, _>("owner_input_source") == Some("web_composer")
            && row.get::<Option<&str>, _>("session_kind") == Some("browser")
            && service_credential_id.is_none(),
        adapter_credential: service_credential_id,
        adapter_input,
    })
}

impl OwnerMessage {
    pub(super) fn require_adapter_credential(&self, service: &str) -> Result<()> {
        if self.adapter_credential.as_deref() == Some(service) {
            Ok(())
        } else {
            Err(ResourceError::Unauthorized)
        }
    }

    /// A privileged setup instruction must occupy the entire owner input.
    /// The normal task parser also strips bracketed paragraphs from chat
    /// text. Never discard such a qualification for this operation.
    pub(super) fn exact_setup_instruction(&self, instruction: &str) -> bool {
        if self.text == instruction {
            return true;
        }
        self.adapter_input
            && self.text.split_once("\n\n").is_some_and(|(header, text)| {
                header.starts_with("[WhatsApp: ")
                    && header.ends_with(']')
                    && !header.contains(['\n', '\r'])
                    && text == instruction
            })
    }
}

pub(super) struct OwnerInput {
    pub channel: LedgerChannel,
    pub text: String,
    pub context: Option<ReplyContext>,
    pub edit_notice: Option<String>,
    pub accepted_ms: Option<i64>,
}

fn check_adapter_input(found: &OwnerMessage) -> Result<()> {
    if !found.adapter_input || note_header(&found.text, true) {
        return Err(NOT_OWNER);
    }
    Ok(())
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
    if found.web_composer {
        if found.ledger_input || note_header(&found.text, false) {
            return Err(NOT_OWNER);
        }
        // The intake resolves web quotes itself. Natural replies still need
        // an exact canonical question source; quoted text confers no authority.
        let Some(input) = task_input(c, message, &found).await? else {
            return Ok(None);
        };
        if super::binding_web::form(&input.text).is_none()
            && !input
                .context
                .as_ref()
                .and_then(ReplyContext::quote_ref)
                .is_some_and(|quote| quote.is_own_reply && !quote.unavailable)
        {
            return Err(NOT_OWNER);
        }
        return Ok(Some(input));
    }
    let revision = sqlx::query("SELECT v.target_message_id,v.kind,v.text,v.source,v.part,EXISTS(SELECT 1 FROM message_revisions w WHERE w.target_message_id=v.target_message_id AND w.revision>v.revision) AS superseded FROM message_revisions v WHERE v.notice_message_id=?")
        .bind(&id).fetch_optional(&mut *c).await.map_err(unavailable)?;
    let (text, quoting, edit_notice) = if let Some(revision) = revision {
        let target: String = revision.get("target_message_id");
        let original = owner_message(
            c,
            owner,
            conversation,
            Uuid::parse_str(&target).map_err(unavailable)?,
        )
        .await?;
        check_adapter_input(&original)?;
        if !found.adapter_session || revision.get::<&str, _>("source") != "whatsapp" {
            return Err(NOT_OWNER);
        }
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
        (text, target, Some(found.text))
    } else {
        check_adapter_input(&found)?;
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
        (found.text, id, None)
    };
    let reply: Option<String> =
        sqlx::query_scalar("SELECT reply_to FROM message_reply_to WHERE message_id=?")
            .bind(quoting)
            .fetch_optional(c)
            .await
            .map_err(unavailable)?;
    let mut context: Option<ReplyContext> = reply.and_then(|json| serde_json::from_str(&json).ok());
    if let Some(ReplyContext::Whatsapp { whatsapp, .. }) = &context {
        if note_header(&whatsapp.text, false) {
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
        channel: LedgerChannel::Whatsapp,
        text,
        context,
        edit_notice,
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
    let found = served_owner_message(c, caller, conversation, message).await?;
    binding_input(c, &owner, conversation, message, found)
        .await?
        .ok_or(NOT_OWNER)
}

pub(super) async fn served_owner_message(
    c: &mut Conn,
    caller: &Caller,
    conversation: &str,
    message: Uuid,
) -> Result<OwnerMessage> {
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
    Ok(found)
}

/// Genuine composer or adapter words and the intact reply context of the
/// original message. Imported text and edit notices never register tasks.
pub(super) async fn task_input(
    c: &mut Conn,
    message: Uuid,
    found: &OwnerMessage,
) -> Result<Option<OwnerInput>> {
    if found.ledger_input
        || (!found.web_composer && !found.adapter_input)
        || note_header(&found.text, found.adapter_input)
    {
        return Ok(None);
    }
    let id = message.to_string();
    let revised: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM message_revisions WHERE target_message_id=?1 OR notice_message_id=?1)",
    ).bind(&id).fetch_one(&mut *c).await.map_err(unavailable)?;
    if revised {
        return Ok(None);
    }
    let reply: Option<String> =
        sqlx::query_scalar("SELECT reply_to FROM message_reply_to WHERE message_id=?")
            .bind(id)
            .fetch_optional(c)
            .await
            .map_err(unavailable)?;
    let context: Option<ReplyContext> = reply.and_then(|json| serde_json::from_str(&json).ok());
    let visible_web_quote = found.web_composer
        && context.as_ref().and_then(ReplyContext::quote_ref).is_some()
        && found.text.trim_start().starts_with("[Replying to ");
    let text = if found.adapter_input || visible_web_quote {
        body(&found.text)
    } else {
        &found.text
    };
    Ok(Some(OwnerInput {
        channel: task_channel(found),
        text: text.to_owned(),
        context,
        edit_notice: None,
        accepted_ms: found.accepted_ms,
    }))
}

pub(super) fn task_channel(found: &OwnerMessage) -> LedgerChannel {
    if found.adapter_input {
        LedgerChannel::Whatsapp
    } else {
        LedgerChannel::Web
    }
}

pub(super) fn require_adapter_input(found: &OwnerMessage) -> Result<()> {
    check_adapter_input(found)
}
