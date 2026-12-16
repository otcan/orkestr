use super::{
    binding::discussion,
    binding_text::{after_leading_ref, answer_text, body, request_numbers},
    unavailable, Conn, Result,
};
use crate::intake::{contains_relay_note, message_origin, ReplyContext};
use orkestr_v2_contracts::InputDisposition;
use std::collections::BTreeMap;

const OPEN_REMINDER: &str = "r.kind='information' AND r.state='open' AND r.blocking=0";

pub(super) fn reminder_needed(answers: &str) -> String {
    format!("NOT ({OPEN_REMINDER} AND json_extract({answers},'$.'||r.id) IS NOT NULL)")
}

#[derive(sqlx::FromRow)]
struct Candidate {
    request_id: String,
    number: i64,
    revision: i64,
    request_key: String,
    text: String,
    whatsapp: bool,
    reply_to: String,
}

impl Candidate {
    fn answers(&self) -> bool {
        if !matches!(message_origin(&self.request_key), "web" | "api")
            || contains_relay_note(&self.text, self.whatsapp)
        {
            return false;
        }
        let context = serde_json::from_str::<ReplyContext>(&self.reply_to).ok();
        let words = match context {
            Some(ReplyContext::Quote(_)) if !self.whatsapp => body(&self.text),
            Some(ReplyContext::Whatsapp { whatsapp, .. })
                if self.whatsapp
                    && super::whatsapp_binding::words_match(&self.text, &whatsapp.text) =>
            {
                let Some((item, words)) = super::whatsapp_binding::form(&whatsapp, &whatsapp.text)
                else {
                    return false;
                };
                if item.number != self.number || item.revision != self.revision {
                    return false;
                }
                return plausible_answer(words, self.number);
            }
            _ => return false,
        };
        if let Some((number, revision, operation, answer)) = super::binding_web::form(words) {
            return number == self.number
                && revision == self.revision
                && operation == "answer"
                && plausible_answer(answer, number);
        }
        plausible_answer(words, self.number)
    }
}

fn plausible_answer(words: &str, number: i64) -> bool {
    let answer = after_leading_ref(words, number).trim();
    !discussion(answer)
        && request_numbers(words).iter().all(|named| *named == number)
        && !["stop", "pause"].iter().any(|command| {
            answer
                .trim_end_matches(['.', '!'])
                .eq_ignore_ascii_case(command)
        })
        && answer_text(answer).is_some()
}

/// Find later owner replies scoped to a current information reminder. The
/// quote or delivered footer supplies the scope, and the reply body must read
/// like an answer. These matches affect visibility without recording a response.
pub(super) async fn answered(c: &mut Conn, owner: &str, thread: Option<&str>) -> Result<String> {
    let candidates: Vec<Candidate> = sqlx::query_as(&format!(
        "SELECT r.id AS request_id,r.number,r.revision,m.request_key,m.text,
                s.owner_input_source='whatsapp_adapter' AS whatsapp,q.reply_to
         FROM ledger_requests r
         LEFT JOIN ledger_request_sources src ON src.request_id=r.id AND src.owner_id=r.owner_id
           AND src.conversation_id=r.conversation_id AND src.request_revision=r.revision
         JOIN messages m ON m.owner_id=r.owner_id AND m.conversation_id=r.conversation_id
         JOIN message_reply_to q ON q.message_id=m.id
         JOIN message_authors a ON a.message_id=m.id AND a.author='owner'
         JOIN message_request_sources s ON s.message_id=m.id AND s.owner_id=m.owner_id
         JOIN events e ON e.message_id=m.id AND e.kind='message_accepted'
         WHERE r.owner_id=?1 AND (?2 IS NULL OR r.conversation_id=?2)
           AND {OPEN_REMINDER}
           AND ((s.owner_input_source='web_composer'
                 AND src.source_id=json_extract(q.reply_to,'$.message_id')
                 AND json_extract(q.reply_to,'$.is_own_reply')=1
                 AND coalesce(json_extract(q.reply_to,'$.unavailable'),0)=0
                 AND NOT EXISTS(SELECT 1 FROM ledger_request_sources other
                   WHERE other.owner_id=src.owner_id AND other.conversation_id=src.conversation_id
                     AND other.source_id=src.source_id
                     AND (other.request_id<>src.request_id OR other.request_revision<>src.request_revision)))
                OR (s.owner_input_source='whatsapp_adapter' AND EXISTS(
                  SELECT 1 FROM json_each(q.reply_to,'$.whatsapp.items') item
                  WHERE json_extract(item.value,'$.number')=r.number
                    AND json_extract(item.value,'$.revision')=r.revision)))
           AND CAST(ROUND(unixepoch(e.occurred_at,'subsec')*1000) AS INTEGER)>max(
             r.updated_ms,coalesce(src.created_ms,0),
             coalesce((SELECT a.resurfaced_ms FROM ledger_work_attention a
               WHERE a.owner_id=r.owner_id AND a.request_id=r.id AND a.request_revision=r.revision),0))
           AND substr(m.request_key,1,7)<>'ledger:'
           AND NOT EXISTS(SELECT 1 FROM owner_input_retirements x WHERE x.message_id=m.id AND x.reason<>?3)
           AND NOT EXISTS(SELECT 1 FROM message_revisions v
             WHERE v.notice_message_id=m.id OR v.target_message_id=m.id)"
    ))
    .bind(owner)
    .bind(thread)
    .bind(InputDisposition::COORDINATOR_ATTACHED)
    .fetch_all(c)
    .await
    .map_err(unavailable)?;
    let answers: BTreeMap<_, _> = candidates
        .into_iter()
        .filter(Candidate::answers)
        .map(|candidate| (candidate.request_id, true))
        .collect();
    serde_json::to_string(&answers).map_err(unavailable)
}
