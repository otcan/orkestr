use super::*;
use crate::{
    coordinator_attachment::Heartbeat,
    ledger::{bind_through, note_header},
    production_runtime::retired_inputs::{retire_if_unstarted, InputRetirement},
};

const REASON: &str = InputDisposition::COORDINATOR_ATTACHED;

pub(super) async fn disposition(
    tx: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
    owner: &OwnerId,
    conversation: &ConversationId,
    input: &MessageInput,
    admission: &Admission,
    heartbeat: Option<Heartbeat>,
) -> Result<Option<InputDisposition>> {
    let message = &admission.receipt.message_id;
    if admission.duplicate {
        let retired: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM owner_input_retirements WHERE message_id=? AND reason=?)",
        )
        .bind(message.to_string())
        .bind(REASON)
        .fetch_one(&mut **tx)
        .await
        .map_err(db)?;
        return Ok(retired.then_some(InputDisposition::CoordinatorAttached));
    }
    if !heartbeat.is_some_and(|heartbeat| heartbeat.is_live())
        || input.client_message_id.starts_with("ledger:")
        || !matches!(message_origin(&input.client_message_id), "web" | "api")
    {
        return Ok(None);
    }

    // A terminal message is routed only. Its request key never promotes a
    // browser session into a web-composer or WhatsApp ledger author.
    let terminal = input
        .client_message_id
        .strip_prefix("cli-attach-")
        .is_some_and(|s| uuid::Uuid::parse_str(s).is_ok_and(|id| id.to_string() == s));
    // Both markers were set by authenticated intake. The WhatsApp service
    // also relays some legacy notes with owner authorship and a reserved header.
    let source: Option<String> = sqlx::query_scalar(
        "SELECT coalesce(s.owner_input_source,'terminal') FROM message_request_sources s
         JOIN message_authors a ON a.message_id=s.message_id AND a.author='owner'
         WHERE s.message_id=? AND s.owner_id=? AND (
           ((s.owner_input_source='web_composer' OR (s.owner_input_source IS NULL AND ?)) AND s.session_kind='browser' AND s.service_credential_id IS NULL)
           OR (s.owner_input_source='whatsapp_adapter' AND s.session_kind='service_browser' AND s.service_credential_id IS NOT NULL))",
    )
    .bind(message.to_string())
    .bind(owner.to_string())
    .bind(terminal)
    .fetch_optional(&mut **tx)
    .await
    .map_err(db)?;
    let Some(source) = source else {
        return Ok(None);
    };
    if contains_note(&input.text, source == "whatsapp_adapter") {
        return Ok(None);
    }

    // The ordered ledger pass can use the accepted event and quote/footer
    // evidence just recorded by intake. Commit binding and retirement together.
    bind_through(
        tx,
        &owner.to_string(),
        &conversation.to_string(),
        admission.receipt.sequence,
    )
    .await
    .map_err(db)?;
    let retired = retire_if_unstarted(
        tx,
        owner,
        conversation,
        message,
        &format!("{REASON}:{message}"),
        REASON,
    )
    .await
    .map_err(db)?;
    Ok((retired == InputRetirement::Retired).then_some(InputDisposition::CoordinatorAttached))
}

pub(crate) fn contains_note(text: &str, whatsapp: bool) -> bool {
    if note_header(text, whatsapp) {
        return true;
    }
    if !whatsapp {
        return false;
    }
    // Legacy companion mode can pack multiple sources into one Core input.
    // A batch carrying a reserved note is not entirely owner-typed.
    let text = text.trim_start();
    let text = crate::production_runtime::fast_rules::leading_line(text)
        .map_or(text, |line| text[line.len()..].trim_start());
    text.split_once("\n\n").is_some_and(|(header, parts)| {
        header.starts_with('[')
            && header.contains(" messages arrived together and are delivered as one turn.")
            && parts.split("\n\n").any(|part| note_header(part, true))
    })
}
