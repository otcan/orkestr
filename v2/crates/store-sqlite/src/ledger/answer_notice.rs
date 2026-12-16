//! Non-blocking Needs you notices for web answers that could not run.
use super::rows::{load_request, load_task};
use super::system_limits::{insert_system_request, SystemRequest};
use super::{enrollment::PARTICIPATING, *};
use crate::production_runtime::cut_release::{occurred_ms, release_stop, CUT_RELEASE_SLACK_MS};

const GRACE_MS: i64 = 10 * 60 * 1000;

// Either kind covers this input permanently and an open notice covers the
// continuation. Older keys omitted the input ID. For those, compare the
// notice event with the last web admission, which replaced the input.
const NOTICE_EXISTS: &str = "EXISTS(
 SELECT 1 FROM ledger_requests q WHERE q.owner_id=k.owner_id AND q.conversation_id=k.conversation_id
 AND (q.request_key IN ('answer-cut:'||k.id,'answer-held:'||k.id)
   OR q.request_key GLOB 'answer-cut:'||k.id||':*'
   OR q.request_key GLOB 'answer-held:'||k.id||':*')
 AND (q.state IN ('open','response_received')
   OR q.request_key IN ('answer-cut:'||k.id||':'||k.message_id,'answer-held:'||k.id||':'||k.message_id)
   OR (q.request_key IN ('answer-cut:'||k.id,'answer-held:'||k.id)
     AND EXISTS(SELECT 1 FROM ledger_events e WHERE e.entity_id=q.id AND e.entity='request'
       AND e.event IN ('request.opened','request.revised')
       AND e.sequence>coalesce((SELECT max(a.sequence) FROM ledger_events a WHERE a.entity_id=k.id
         AND a.entity='continuation' AND a.event='continuation.queued'),0)))))";

// The owner, state and age use the existing continuation index. The cut's
// durable timestamp bounds suppression even if the server never accepts it.
fn candidates_sql() -> String {
    let cut_ms = occurred_ms("cut");
    let release_cut = release_stop("sc");
    format!("SELECT k.id,k.owner_id,k.conversation_id,k.task_id,k.message_id,coalesce(l.request_id,k.request_id) AS request_id
 FROM ledger_continuations k
 JOIN ledger_enrollments n ON n.owner_id=k.owner_id AND n.conversation_id=k.conversation_id
 JOIN messages m ON m.id=k.message_id AND m.owner_id=k.owner_id AND m.conversation_id=k.conversation_id
 JOIN reasoning_inbox i ON i.message_id=m.id AND i.conversation_id=m.conversation_id
 LEFT JOIN ledger_message_links l ON l.owner_id=m.owner_id AND l.message_id=m.id
 WHERE k.owner_id=(SELECT id FROM owners WHERE singleton=1)
  AND {PARTICIPATING}
  AND k.state='held' AND k.hold='source_superseded' AND k.updated_ms<=?
  AND (k.response_id IS NOT NULL OR l.response_id IS NOT NULL)
  AND substr(m.request_key,1,7)='ledger:'
  AND NOT {NOTICE_EXISTS}
  AND NOT EXISTS(SELECT 1 FROM production_held_inputs h
    JOIN production_stop_boundaries b ON b.event_id=h.boundary_event_id AND b.conversation_id=h.conversation_id
    JOIN production_cancellations sc ON sc.event_id=b.event_id AND sc.run_id=b.run_id
    JOIN events cut ON cut.id=b.event_id
    WHERE h.event_id=i.event_id AND b.owner_id=k.owner_id AND h.reason='stop_boundary'
      AND {release_cut} AND {cut_ms}>=?)
 ORDER BY k.updated_ms,k.id LIMIT ?")
}

#[derive(sqlx::FromRow)]
pub(super) struct Answer {
    pub id: String,
    owner_id: String,
    conversation_id: String,
    pub task_id: Option<String>,
    message_id: String,
    request_id: Option<String>,
}

enum Reason {
    Cut,
    Held,
}

/// Check without taking a write lock when the observer has no other work.
pub(super) async fn due(pool: &sqlx::SqlitePool, now: i64) -> bool {
    match sqlx::query(&candidates_sql())
        .bind(now - GRACE_MS)
        .bind(now - CUT_RELEASE_SLACK_MS)
        .bind(1)
        .fetch_optional(pool)
        .await
    {
        Ok(row) => row.is_some(),
        Err(error) => {
            eprintln!(
                "ALERT orkestr-v2-server ledger_stranded_answer_notice_failed error={error:?}"
            );
            false
        }
    }
}

/// Recheck under the observer's write lock. Each notice and its event
/// share a savepoint so a failed notice does not undo observation.
pub(super) async fn notice_held(c: &mut Conn, now: i64, limit: i64) -> Vec<Answer> {
    let found = sqlx::query_as::<_, Answer>(&candidates_sql())
        .bind(now - GRACE_MS)
        .bind(now - CUT_RELEASE_SLACK_MS)
        .bind(limit)
        .fetch_all(&mut *c)
        .await;
    let found = match found {
        Ok(found) => found,
        Err(error) => {
            eprintln!(
                "ALERT orkestr-v2-server ledger_stranded_answer_notice_failed error={error:?}"
            );
            return Vec::new();
        }
    };
    let mut opened = Vec::new();
    for answer in found {
        match notice_in_savepoint(c, &answer, now).await {
            Ok(true) => opened.push(answer),
            Ok(false) => {}
            Err(error) => eprintln!(
                "ALERT orkestr-v2-server ledger_stranded_answer_notice_failed conversation={} continuation={} error={error:?}",
                answer.conversation_id, answer.id
            ),
        }
    }
    opened
}

async fn notice_in_savepoint(c: &mut Conn, answer: &Answer, now: i64) -> Result<bool> {
    let mut point = sqlx::Connection::begin(c).await.map_err(unavailable)?;
    match answer_notice(&mut point, answer, Reason::Held, now).await {
        Ok(opened) => {
            point.commit().await.map_err(unavailable)?;
            Ok(opened)
        }
        Err(error) => {
            point.rollback().await.map_err(unavailable)?;
            Err(error)
        }
    }
}

impl Answer {
    pub(super) fn log_opened(&self) {
        eprintln!(
            "orkestr-v2-server ledger_stranded_answer_noticed conversation={} continuation={}",
            self.conversation_id, self.id
        );
    }
}

/// A cut pass may arrive after the grace period. Respect an existing
/// notice for the input or an open notice for the continuation.
pub(super) async fn notice_cut(c: &mut Conn, answer: &Answer, now: i64) -> Result<()> {
    let eligible: bool = sqlx::query_scalar(&format!(
        "SELECT EXISTS(
        SELECT 1 FROM ledger_continuations k
        JOIN ledger_enrollments n ON n.owner_id=k.owner_id AND n.conversation_id=k.conversation_id
        WHERE k.id=? AND {PARTICIPATING} AND NOT {NOTICE_EXISTS})"
    ))
    .bind(&answer.id)
    .fetch_one(&mut *c)
    .await
    .map_err(unavailable)?;
    if eligible {
        answer_notice(c, answer, Reason::Cut, now).await?;
    }
    Ok(())
}

/// Both callers check for an existing notice under the same write lock.
async fn answer_notice(c: &mut Conn, answer: &Answer, reason: Reason, now: i64) -> Result<bool> {
    let task = match &answer.task_id {
        Some(id) => {
            let task = load_task(
                c,
                &answer.owner_id,
                Uuid::parse_str(id).map_err(unavailable)?,
            )
            .await?;
            if task.lifecycle.is_closed() {
                return Ok(false);
            }
            Some(task.id)
        }
        None => None,
    };
    let answered = match &answer.request_id {
        Some(request) => {
            let request = Uuid::parse_str(request).map_err(unavailable)?;
            format!(
                " to {}",
                load_request(c, &answer.owner_id, request).await?.short_ref
            )
        }
        None => String::new(),
    };
    // Resume works per task: without one, the owner can only answer again.
    let next = if task.is_some() {
        "Resume it or answer again"
    } else {
        "answer again"
    };
    let (prefix, why, context) = match (reason, task.is_some()) {
        (Reason::Cut, true) => (
            "answer-cut:", " during an Orkestr update",
            "It waited behind the update and could not be put back in line in time, so it did not run. Resuming the task runs it once; nothing retries it by itself.",
        ),
        (Reason::Cut, false) => (
            "answer-cut:", " during an Orkestr update",
            "It waited behind the update and could not be put back in line in time, so it did not run, and nothing retries it by itself.",
        ),
        (Reason::Held, true) => (
            "answer-held:",
            " (its turn ended before it was picked up)",
            "The turn it was queued for ended before the answer could run. Resuming the task runs it once; nothing retries it by itself.",
        ),
        (Reason::Held, false) => (
            "answer-held:",
            " (its turn ended before it was picked up)",
            "The turn it was queued for ended before the answer could run. Nothing retries it by itself.",
        ),
    };
    let request_key = format!("{prefix}{}:{}", answer.id, answer.message_id);
    let question = format!("Your answer{answered} could not run{why}; {next}.");
    let asked = SystemRequest {
        action: None,
        request_key: &request_key,
        question: &question,
        context,
        after_answer: "Continue the task as you direct.",
        blocking: false,
    };
    insert_system_request(
        c,
        &answer.owner_id,
        &answer.conversation_id,
        task,
        &asked,
        None,
        None,
        now,
    )
    .await?;
    Ok(true)
}

/// The answer moved on. Close either notice so it no longer invites a retry.
pub(super) async fn close_answer_notice(
    c: &mut Conn,
    log: &Log<'_>,
    conversation: &str,
    continuation: &str,
) -> Result<()> {
    let notices: Vec<(String, i64)> = sqlx::query_as("UPDATE ledger_requests SET state='cancelled',updated_ms=? WHERE owner_id=? AND conversation_id=?
        AND state IN ('open','response_received') AND (request_key IN (?,?) OR request_key GLOB ? OR request_key GLOB ?) RETURNING id,revision")
        .bind(log.now)
        .bind(log.owner)
        .bind(conversation)
        .bind(format!("answer-cut:{continuation}"))
        .bind(format!("answer-held:{continuation}"))
        .bind(format!("answer-cut:{continuation}:*"))
        .bind(format!("answer-held:{continuation}:*"))
        .fetch_all(&mut *c).await.map_err(unavailable)?;
    for (id, revision) in notices {
        log.append(
            c,
            conversation,
            "request",
            &id,
            revision,
            "request.cancelled",
        )
        .await?;
    }
    Ok(())
}
