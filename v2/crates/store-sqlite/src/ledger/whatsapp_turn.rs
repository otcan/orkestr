//! Present a recorded numbered WhatsApp answer on its original turn input.
use super::{binding_pass::bind_through, *};

fn marker(number: i64) -> String {
    format!("[Task ledger: This owner message answered R-{number}. Use the recorded answer.]")
}

/// Preserve the admitted source text and leave room for the marker.
pub(super) fn fits(text: &str, number: i64) -> bool {
    orkestr_v2_domain::message("whatsapp-answer", &format!("{text}\n\n{}", marker(number))).is_ok()
}

/// Bind the inputs of this dispatch in sequence before looking up the
/// accepted answers. The head also covers Fast, which consumes no Deep inbox.
pub(crate) async fn answers_for_dispatch(
    tx: &mut Transaction<'_, Sqlite>,
    owner: &str,
    conversation: &str,
    run: &str,
    head: &str,
    sequence: i64,
) -> Result<Vec<(String, i64)>> {
    let candidates: Vec<(String, i64)> = sqlx::query_as(
        "SELECT m.id,m.sequence FROM (
            SELECT ?3 AS message_id UNION
            SELECT i.message_id FROM reasoning_inbox i
              WHERE i.conversation_id=?2 AND i.sequence>=?5 AND i.admitted_run_id=?4 AND i.state='consumed'
        ) inputs JOIN messages m ON m.id=inputs.message_id
        JOIN message_reply_to p ON p.message_id=m.id
        WHERE m.owner_id=?1 AND m.conversation_id=?2 AND json_type(p.reply_to,'$.whatsapp')='object'
        ORDER BY m.sequence",
    )
    .bind(owner)
    .bind(conversation)
    .bind(head)
    .bind(run)
    .bind(sequence)
    .fetch_all(&mut **tx)
    .await
    .map_err(unavailable)?;
    let Some((_, through)) = candidates.last() else {
        return Ok(Vec::new());
    };
    bind_through(tx, owner, conversation, *through).await?;
    let mut answers = Vec::new();
    for (message, _) in candidates {
        let number: Option<i64> = sqlx::query_scalar(
            "SELECT q.number FROM ledger_message_links l
             JOIN ledger_responses r ON r.id=l.response_id AND r.owner_id=l.owner_id
             JOIN ledger_requests q ON q.id=r.request_id AND q.owner_id=r.owner_id
             WHERE l.owner_id=? AND l.conversation_id=? AND l.message_id=?
               AND r.source_message_id=l.message_id AND r.channel='whatsapp' AND r.validation='accepted'",
        )
        .bind(owner)
        .bind(conversation)
        .bind(&message)
        .fetch_optional(&mut **tx)
        .await
        .map_err(unavailable)?;
        if let Some(number) = number {
            answers.push((message, number));
        }
    }
    Ok(answers)
}

pub(crate) fn annotate(answers: &[(String, i64)], message: &str, text: String) -> String {
    match answers.iter().find(|(id, _)| id == message) {
        Some((_, number)) => format!("{text}\n\n{}", marker(*number)),
        None => text,
    }
}
