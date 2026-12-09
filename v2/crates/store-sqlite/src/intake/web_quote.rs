//! Resolve a browser quote under the same write lock that admits the reply.
use super::*;
use crate::production_runtime::{accepted_quote, update_quote};

pub(super) async fn resolve(
    tx: &mut sqlx::SqliteConnection,
    owner: &OwnerId,
    conversation: &ConversationId,
    input: &MessageInput,
    requested: &ReplyTo,
) -> Result<(MessageInput, Option<ReplyTo>)> {
    let body = without_headers(&input.text, false);
    orkestr_v2_domain::message(&input.client_message_id, &body).map_err(|_| StoreError::Invalid)?;
    let Some(id) = requested
        .message_id
        .as_deref()
        .and_then(|id| Uuid::parse_str(id).ok())
        .filter(|id| !id.is_nil())
        .map(|id| id.to_string())
    else {
        return Ok((with_text(input, body), None));
    };

    // Replays compare against the original admission even if the quoted
    // message has since been edited or removed.
    let prior = sqlx::query("SELECT m.text,r.reply_to FROM messages m LEFT JOIN message_reply_to r ON r.message_id=m.id WHERE m.owner_id=? AND m.conversation_id=? AND m.request_key=?")
        .bind(owner.to_string()).bind(conversation.to_string()).bind(&input.client_message_id)
        .fetch_optional(&mut *tx).await.map_err(db)?;
    if let Some(prior) = prior {
        let stored: String = prior.get("text");
        let quote = prior
            .get::<Option<String>, _>("reply_to")
            .and_then(|json| serde_json::from_str::<ReplyContext>(&json).ok())
            .and_then(ReplyContext::quote);
        match quote {
            Some(quote) if quote.message_id.as_deref() == Some(id.as_str()) => {
                if matches_stored_reply(&stored, &body, &id, &quote) {
                    return Ok((with_text(input, stored), Some(quote)));
                }
                return Err(StoreError::Conflict);
            }
            None if stored == body => return Ok((with_text(input, body), None)),
            _ => return Err(StoreError::Conflict),
        }
    }

    let Some(quote) = lookup(tx, owner, conversation, &id).await? else {
        // A foreign, unknown or malformed ID contributes no quote data.
        return Ok((with_text(input, body), None));
    };
    let text = format!("{}\n\n{body}", reply_line(&id, &quote));
    Ok((with_text(input, text), Some(quote)))
}

fn with_text(input: &MessageInput, text: String) -> MessageInput {
    MessageInput {
        client_message_id: input.client_message_id.clone(),
        text,
    }
}

async fn lookup(
    tx: &mut sqlx::SqliteConnection,
    owner: &OwnerId,
    conversation: &ConversationId,
    id: &str,
) -> Result<Option<ReplyTo>> {
    let sql = format!(
        "SELECT m.id,m.sequence,m.actor_kind,m.text,m.request_key,r.reply_to,{},{}
         FROM messages m LEFT JOIN message_reply_to r ON r.message_id=m.id {}
         WHERE m.id=? AND m.owner_id=? AND m.conversation_id=?",
        crate::message_revisions::SNAPSHOT_COLUMNS,
        crate::message_retries::COLUMN,
        crate::message_revisions::SNAPSHOT_JOINS,
    );
    if let Some(row) = sqlx::query(&sql)
        .bind(id)
        .bind(owner.to_string())
        .bind(conversation.to_string())
        .fetch_optional(&mut *tx)
        .await
        .map_err(db)?
    {
        let message = crate::snapshot_page::snapshot_message(&row)?;
        let state = message.revisions.as_ref();
        if state.is_some_and(|state| state.notice_for.is_some()) {
            return Ok(None);
        }
        let latest = state.and_then(|state| state.latest.as_ref());
        let author = match message.actor_kind.as_str() {
            "owner" | "v1_owner" => "owner",
            "v1_agent" => "orkestr",
            _ => "participant",
        };
        let text = if latest.is_some_and(|revision| revision.kind == MessageRevisionKind::Delete) {
            None
        } else {
            Some(without_headers(
                latest
                    .and_then(|revision| revision.text.as_deref())
                    .unwrap_or(&message.text),
                true,
            ))
        };
        return Ok(Some(quote(id, author, text.as_deref())));
    }
    if let Some(text) = accepted_quote(tx, owner, conversation, id)
        .await
        .map_err(db)?
    {
        return Ok(Some(quote(id, "orkestr", text.as_deref())));
    }
    if let Some(text) = update_quote(tx, owner, conversation, id)
        .await
        .map_err(db)?
    {
        return Ok(Some(quote(id, "orkestr", text.as_deref())));
    }
    let post: Option<String> = sqlx::query_scalar(
        "SELECT text FROM conversation_posts WHERE id=? AND owner_id=? AND conversation_id=?",
    )
    .bind(id)
    .bind(owner.to_string())
    .bind(conversation.to_string())
    .fetch_optional(tx)
    .await
    .map_err(db)?;
    Ok(post.as_deref().map(|text| quote(id, "orkestr", Some(text))))
}

fn quote(id: &str, author: &str, text: Option<&str>) -> ReplyTo {
    ReplyTo {
        message_id: Some(id.to_owned()),
        author: Some(author.to_owned()),
        sent_at: None,
        text: text.map_or_else(String::new, |text| clip(text, ReplyTo::TEXT_MAX)),
        is_own_reply: author == "orkestr",
        unavailable: text.is_none(),
    }
}

fn clip(text: &str, max: usize) -> String {
    let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
    match text.char_indices().nth(max - 1) {
        Some((end, ch)) if end + ch.len_utf8() < text.len() => {
            format!("{}…", text[..end].trim_end())
        }
        _ => text,
    }
}

fn reply_header(quote: &ReplyTo) -> String {
    format_reply_header(quote, &quote.header_snippet())
}

fn format_reply_header(quote: &ReplyTo, snippet: &str) -> String {
    if quote.unavailable {
        return "[Replying to an unavailable message]".into();
    }
    let who = match quote.author.as_deref() {
        Some("orkestr") => "Orkestr message",
        Some("owner") => "your message",
        _ => "earlier message",
    };
    format!("[Replying to {who}: \"{snippet}\"]")
}

fn reply_line(id: &str, quote: &ReplyTo) -> String {
    format!("{} [quoted message id: {id}]", reply_header(quote))
}

fn matches_stored_reply(stored: &str, body: &str, id: &str, quote: &ReplyTo) -> bool {
    let Some((header, stored_body)) = stored.split_once("\n\n") else {
        return false;
    };
    if stored_body != body {
        return false;
    }
    // Keep retries of previously admitted quotes, including earlier formats
    // that omitted the ID or used the excerpt before delimiter escaping.
    let marker = format!(" [quoted message id: {id}]");
    let header = header.strip_suffix(&marker).unwrap_or(header);
    header == reply_header(quote)
        || header == format_reply_header(quote, &clip(&quote.text, ReplyTo::SNIPPET_MAX))
}

/// Discard quote headers supplied by older clients. When reading a quoted
/// original, use its message body without its transport labels or rules.
fn without_headers(text: &str, strip_routing: bool) -> String {
    let mut prefix = true;
    text.split("\n\n")
        .filter(|paragraph| {
            let line = paragraph.trim();
            if prefix && line.is_empty() {
                return true;
            }
            if prefix && !line.contains('\n') && line.ends_with(']') {
                if line.starts_with("[Replying to ") {
                    return false;
                }
                if line.starts_with("[Chat rules v") || line.starts_with("[WhatsApp: ") {
                    return !strip_routing;
                }
            }
            prefix = false;
            true
        })
        .collect::<Vec<_>>()
        .join("\n\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn existing_headers_with_unescaped_text_still_get_their_receipt() {
        let id = "00000000-0000-4000-8000-000000000022";
        let quote = quote(id, "owner", Some("Old [quoted text] \"x\""));
        let legacy = "[Replying to your message: \"Old [quoted text] \"x\"\"]";
        for header in [
            legacy.to_owned(),
            format!("{legacy} [quoted message id: {id}]"),
            reply_line(id, &quote),
        ] {
            let stored = format!("{header}\n\nBody");
            assert!(matches_stored_reply(&stored, "Body", id, &quote));
            assert!(!matches_stored_reply(&stored, "Changed body", id, &quote));
        }
    }
}
