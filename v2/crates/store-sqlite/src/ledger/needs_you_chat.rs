use super::{binding::discussion, binding_text::body, unavailable, Conn, Result};
use crate::intake::{contains_relay_note, message_origin};
use orkestr_v2_contracts::{ledger::HISTORICAL_QUESTION_KEY_PREFIX, InputDisposition};
use std::collections::BTreeMap;

#[derive(Default, serde::Serialize)]
pub(super) struct ChatTimes {
    chat_ms: Option<i64>,
    reply_ms: Option<i64>,
}

fn historical_request() -> String {
    format!("r.delivery='web_only' AND r.request_key GLOB '{HISTORICAL_QUESTION_KEY_PREFIX}*'")
}

/// A later owner chat message clears the information reminder. Explicit
/// decisions still use the request and its current revision.
pub(super) fn reminder_needed(chat_times: &str) -> String {
    let historical = historical_request();
    format!(
        "NOT (r.kind='information' AND r.state='open' AND coalesce(CASE WHEN {historical}
          THEN json_extract({chat_times},'$.reply_ms') ELSE json_extract({chat_times},'$.chat_ms') END,0)
          >max(r.updated_ms,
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
) -> Result<BTreeMap<String, ChatTimes>> {
    let historical = historical_request();
    let threads: Vec<(String, i64, bool)> = sqlx::query_as(&format!(
        "SELECT r.conversation_id,min(r.updated_ms),max({historical}) FROM ledger_requests r
         WHERE r.owner_id=?1 AND r.state='open' AND r.kind='information'
           AND (?2 IS NULL OR r.conversation_id=?2) GROUP BY r.conversation_id",
    ))
    .bind(owner)
    .bind(thread)
    .fetch_all(&mut *c)
    .await
    .map_err(unavailable)?;
    let mut latest = BTreeMap::new();
    for (thread, since, has_historical) in threads {
        let times = newest_chat(c, owner, &thread, since, has_historical).await?;
        if times.chat_ms.is_some() {
            latest.insert(thread, times);
        }
    }
    Ok(latest)
}

async fn newest_chat(
    c: &mut Conn,
    owner: &str,
    thread: &str,
    since: i64,
    has_historical: bool,
) -> Result<ChatTimes> {
    let mut times = ChatTimes::default();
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
            break;
        };
        before = sequence;
        if matches!(message_origin(&key), "web" | "api") && !contains_relay_note(&text, whatsapp) {
            times.chat_ms.get_or_insert(accepted);
            if !has_historical {
                break;
            }
            // A clarification on an adopted question keeps its exact source
            // available in Needs you. Look for an actual reply behind it.
            if !discussion(if whatsapp { body(&text) } else { &text }) {
                times.reply_ms = Some(accepted);
                break;
            }
        }
    }
    Ok(times)
}
