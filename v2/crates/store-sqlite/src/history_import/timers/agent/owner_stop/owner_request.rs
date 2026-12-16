use super::*;

pub(super) struct OwnerRequest {
    sequence: i64,
    subject: String,
}

impl OwnerRequest {
    pub(super) fn authorizes(&self, timer: &Timer, boundary: i64) -> bool {
        self.sequence > boundary
            && (self.subject == label_key(&timer.label)
                || self.subject == label_key(&timer.namespace))
    }
}

/// Recognize explicit commands addressed to a timer. A mention, a question
/// or a qualification in the same message cannot supply restart authority.
fn subject(text: &str) -> Option<String> {
    let folded = fold_text(text);
    if folded.contains(['\n', '\r', '?']) {
        return None;
    }
    let text = folded.trim_end_matches(['.', '!']).trim_end();
    let subject = ["resume ", "restart ", "enable ", "create "]
        .into_iter()
        .find_map(|verb| text.strip_prefix(verb))
        .or_else(|| text.strip_prefix("do ")?.strip_suffix(" again"))?;
    let subject = subject.strip_prefix("the ").unwrap_or(subject);
    let subject = subject.strip_suffix(" timer").unwrap_or(subject);
    (!subject.trim().is_empty()).then(|| label_key(subject))
}

/// Only a trusted owner input actually served by this run can lift a Stop.
/// Exclude generated inputs and messages since replaced by an edit or delete.
pub(super) async fn owner_request(
    tx: &mut Transaction<'_, Sqlite>,
    run: &str,
) -> Step<Option<OwnerRequest>> {
    let message: Option<(i64, String, String, bool)> = sqlx::query_as(
        "SELECT m.sequence,m.text,m.request_key,COALESCE(s.owner_input_source='whatsapp_adapter',0)
         FROM production_runs r
         JOIN messages m ON m.id=r.message_id AND m.owner_id=r.owner_id
            AND m.conversation_id=r.conversation_id
         JOIN message_authors a ON a.message_id=m.id AND a.author='owner'
         LEFT JOIN message_request_sources s ON s.message_id=m.id AND s.owner_id=m.owner_id
         WHERE r.id=? AND substr(m.request_key,1,7)!='ledger:'
           AND NOT EXISTS(SELECT 1 FROM source_admission_fences f WHERE f.message_id=m.id)
           AND NOT EXISTS(SELECT 1 FROM message_revisions v WHERE v.target_message_id=m.id)",
    )
    .bind(run)
    .fetch_optional(&mut **tx)
    .await
    .map_err(db)?;
    let Some((sequence, text, key, whatsapp)) = message else {
        return Ok(None);
    };
    if !matches!(crate::intake::message_origin(&key), "web" | "api") {
        return Ok(None);
    }
    let text = if whatsapp {
        text.split_once("\n\n")
            .filter(|(header, _)| {
                header.starts_with("[WhatsApp: ")
                    && header.ends_with(']')
                    && !header.contains(['\n', '\r'])
            })
            .map_or(text.as_str(), |(_, body)| body)
    } else {
        &text
    };
    Ok(subject(text).map(|subject| OwnerRequest { sequence, subject }))
}
