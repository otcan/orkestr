use super::{unavailable, Conn, Result};
use crate::intake::{contains_relay_note, message_origin};
use orkestr_v2_contracts::InputDisposition;
use std::collections::BTreeMap;

/// A later owner chat message clears the information reminder. Explicit
/// decisions still use the request and its current revision.
pub(super) fn reminder_needed(last_chat_ms: &str) -> String {
    format!(
        "NOT (r.kind='information' AND r.state='open' AND coalesce({last_chat_ms},0)>max(r.updated_ms,
          coalesce((SELECT s.created_ms FROM ledger_request_sources s
            WHERE s.owner_id=r.owner_id AND s.request_id=r.id AND s.request_revision=r.revision),0),
          coalesce((SELECT a.resurfaced_ms FROM ledger_work_attention a
            WHERE a.owner_id=r.owner_id AND a.request_id=r.id AND a.request_revision=r.revision),0)))"
    )
}

/// Look for chat only in threads with an open information request, and only
/// after the oldest current revision. The caller shares its read transaction.
pub(super) async fn latest(
    c: &mut Conn,
    owner: &str,
    thread: Option<&str>,
) -> Result<BTreeMap<String, i64>> {
    let threads: Vec<(String, i64)> = sqlx::query_as(
        "SELECT conversation_id,min(updated_ms) FROM ledger_requests
         WHERE owner_id=?1 AND state='open' AND kind='information'
           AND (?2 IS NULL OR conversation_id=?2) GROUP BY conversation_id",
    )
    .bind(owner)
    .bind(thread)
    .fetch_all(&mut *c)
    .await
    .map_err(unavailable)?;
    let mut latest = BTreeMap::new();
    for (thread, since) in threads {
        if let Some(at) = newest_chat(c, owner, &thread, since).await? {
            latest.insert(thread, at);
        }
    }
    Ok(latest)
}

async fn newest_chat(c: &mut Conn, owner: &str, thread: &str, since: i64) -> Result<Option<i64>> {
    let mut before = i64::MAX;
    loop {
        let candidate: Option<(i64, String, String, bool, i64)> = sqlx::query_as(
            "SELECT m.sequence,m.request_key,m.text,s.owner_input_source='whatsapp_adapter',
                    CAST(ROUND(unixepoch(e.occurred_at,'subsec')*1000) AS INTEGER) AS accepted_ms
             FROM messages m
             JOIN message_authors a ON a.message_id=m.id AND a.author='owner'
             JOIN message_request_sources s ON s.message_id=m.id AND s.owner_id=m.owner_id
             JOIN events e ON e.message_id=m.id AND e.kind='message_accepted'
             WHERE m.owner_id=?1 AND m.conversation_id=?2 AND m.sequence<?3 AND accepted_ms>?4
               AND s.owner_input_source IN ('web_composer','whatsapp_adapter')
               AND substr(m.request_key,1,7)<>'ledger:'
               AND NOT EXISTS(SELECT 1 FROM owner_input_retirements x WHERE x.message_id=m.id AND x.reason<>?5)
               AND NOT EXISTS(SELECT 1 FROM message_revisions v WHERE v.notice_message_id=m.id)
               AND coalesce((SELECT v.kind FROM message_revisions v WHERE v.target_message_id=m.id
                 AND v.part=0 ORDER BY v.revision DESC LIMIT 1),'')<>'delete'
             ORDER BY m.sequence DESC LIMIT 1",
        )
        .bind(owner)
        .bind(thread)
        .bind(before)
        .bind(since)
        .bind(InputDisposition::COORDINATOR_ATTACHED)
        .fetch_optional(&mut *c)
        .await
        .map_err(unavailable)?;
        let Some((sequence, key, text, whatsapp, accepted)) = candidate else {
            return Ok(None);
        };
        if matches!(message_origin(&key), "web" | "api") && !contains_relay_note(&text, whatsapp) {
            return Ok(Some(accepted));
        }
        before = sequence;
    }
}
