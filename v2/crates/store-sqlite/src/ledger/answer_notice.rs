//! Non-blocking Needs you notices for web answers that could not run.
use super::rows::{load_request, load_task};
use super::system_limits::{insert_direction, Direction};
use super::*;

const GRACE_MS: i64 = 10 * 60 * 1000;

// Start with the owner so the existing (owner_id,state,updated_ms) index
// bounds the search to aged holds. Use the admitted web input or a recorded
// answer whose admission was refused. A replacement can name a newer request.
const CANDIDATES: &str = "SELECT k.id,k.owner_id,k.conversation_id,k.task_id,coalesce(l.request_id,k.request_id) AS request_id
 FROM ledger_continuations k
 LEFT JOIN messages m ON m.id=k.message_id AND m.owner_id=k.owner_id AND m.conversation_id=k.conversation_id
 LEFT JOIN ledger_message_links l ON l.owner_id=m.owner_id AND l.message_id=m.id
 WHERE k.owner_id=(SELECT id FROM owners WHERE singleton=1)
  AND k.state='held' AND k.hold='source_superseded' AND k.updated_ms<=?
  AND (k.response_id IS NOT NULL OR l.response_id IS NOT NULL)
  AND (k.message_id IS NULL OR substr(m.request_key,1,7)='ledger:')
  AND NOT EXISTS(SELECT 1 FROM ledger_requests q WHERE q.owner_id=k.owner_id AND q.conversation_id=k.conversation_id
    AND q.request_key IN ('answer-cut:'||k.id,'answer-held:'||k.id))
 ORDER BY k.updated_ms,k.id LIMIT ?";

#[derive(sqlx::FromRow)]
pub(super) struct Answer {
    pub id: String,
    owner_id: String,
    conversation_id: String,
    pub task_id: Option<String>,
    request_id: Option<String>,
}

enum Reason {
    Cut,
    Held,
}

/// Check without taking a write lock when the observer has no other work.
pub(super) async fn due(pool: &sqlx::SqlitePool, now: i64) -> bool {
    match sqlx::query(CANDIDATES)
        .bind(now - GRACE_MS)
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

/// Recheck under the observer's write lock. Each insert and its event
/// share a savepoint so a failed notice does not undo observation.
pub(super) async fn notice_held(c: &mut Conn, now: i64, limit: i64) -> Vec<Answer> {
    let found = sqlx::query_as::<_, Answer>(CANDIDATES)
        .bind(now - GRACE_MS)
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
            "ledger_stranded_answer_noticed conversation={} continuation={}",
            self.conversation_id, self.id
        );
    }
}

/// A cut pass may arrive after the grace period. Respect either notice
/// already recorded for the continuation, even if it is closed.
pub(super) async fn notice_cut(c: &mut Conn, answer: &Answer, now: i64) -> Result<()> {
    let existing: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM ledger_requests WHERE owner_id=? AND conversation_id=? AND request_key IN (?,?))",
    )
    .bind(&answer.owner_id)
    .bind(&answer.conversation_id)
    .bind(format!("answer-cut:{}", answer.id))
    .bind(format!("answer-held:{}", answer.id))
    .fetch_one(&mut *c)
    .await
    .map_err(unavailable)?;
    if !existing {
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
    let (prefix, why, context) = match reason {
        Reason::Cut => (
            "answer-cut",
            " during an Orkestr update",
            "It waited behind the update and could not be put back in line in time, so it did not run.",
        ),
        Reason::Held => (
            "answer-held",
            " (its turn ended before it was picked up)",
            "The turn it was queued for ended before the answer could run.",
        ),
    };
    let recovery = if task.is_some() {
        "Resuming the task runs it once; nothing retries it by itself."
    } else {
        "Nothing retries it by itself."
    };
    let request_key = format!("{prefix}:{}", answer.id);
    let question = format!("Your answer{answered} could not run{why}; {next}.");
    let context = format!("{context} {recovery}");
    let asked = Direction {
        request_key: &request_key,
        question: &question,
        context: &context,
        after_answer: "Continue the task as you direct.",
        blocking: false,
    };
    insert_direction(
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
    let notices: Vec<(String, i64)> = sqlx::query_as("UPDATE ledger_requests SET state='cancelled',updated_ms=? WHERE owner_id=? AND conversation_id=? AND request_key IN (?,?) AND state IN ('open','response_received') RETURNING id,revision")
        .bind(log.now)
        .bind(log.owner)
        .bind(conversation)
        .bind(format!("answer-cut:{continuation}"))
        .bind(format!("answer-held:{continuation}"))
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
