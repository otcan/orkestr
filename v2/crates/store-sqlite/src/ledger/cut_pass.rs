//! A task ledger input that a release cut passed over (ORK-902: retired with
//! `cut-pass:` because it could not be put back in line before the cut's
//! deadline) never runs. Core asks the owner once, from the cut pass's own
//! transaction (`production_runtime/cut_release.rs`), in a savepoint: a
//! failure here is logged and never undoes the pass.
//!
//! - A system continuation (ORK-896): its dependency was already met at
//!   admission, so nothing would ask again. One blocking `direction` request
//!   for its task (`system-cut:<id>`, or the task's open direction request);
//!   nothing is scheduled again by itself, and the observer cancels it.
//! - An owner's web answer (M1, a `ledger:` input): the observer holds its
//!   continuation `source_superseded`, so the task's Resume by the owner
//!   admits it once more (`continue_web.rs`), as for any stranded answer
//!   (`rebind.rs`). One non-blocking notice (`answer-cut:<id>`) in Needs you
//!   says so (without a task, only that he can answer again). It is closed
//!   once the answer moves on: the Resume or a newer answer admitted it
//!   again, or his own message carries a newer answer
//!   ([`close_answer_notice`]), so it never invites a second run.
//!
//! Both are idempotent per continuation (their request key). A failed ask is
//! logged as an ALERT and not retried: the input stays retired.
use super::rows::{load_request, load_task};
use super::system_admit::SYSTEM_INPUT_KEY;
use super::system_limits::{insert_direction, next_step, Direction};
use super::*;

/// Ask the owner about the ledger input `message` the cut pass just
/// retired, if it carries an open continuation. Never fails the pass: an
/// error is rolled back to the savepoint and logged.
pub(crate) async fn passed_over_at_cut(c: &mut SqliteConnection, owner: &str, message: &str) {
    let failed = match sqlx::Connection::begin(&mut *c).await {
        Ok(mut point) => match ask(&mut point, owner, message, now_ms()).await {
            Ok(()) => point.commit().await.err().map(|e| format!("{e:?}")),
            Err(error) => {
                let _ = point.rollback().await;
                Some(format!("{error:?}"))
            }
        },
        Err(error) => Some(format!("{error:?}")),
    };
    if let Some(reason) = failed {
        eprintln!(
            "ALERT orkestr-v2-server ledger_cut_pass_ask_failed message={message} reason={reason}: the owner was not asked; the input stays retired and is not retried"
        );
    }
}

#[derive(sqlx::FromRow)]
struct Passed {
    id: String,
    conversation_id: String,
    task_id: Option<String>,
    request_id: Option<String>,
    request_key: String,
}

async fn ask(c: &mut Conn, owner: &str, message: &str, now: i64) -> Result<()> {
    let found: Vec<Passed> = sqlx::query_as("SELECT k.id,k.conversation_id,k.task_id,k.request_id,m.request_key FROM ledger_continuations k JOIN messages m ON m.id=k.message_id AND m.owner_id=k.owner_id WHERE k.message_id=? AND k.owner_id=? AND k.state IN ('queued','held')")
        .bind(message).bind(owner)
        .fetch_all(&mut *c).await.map_err(unavailable)?;
    for k in found {
        let task = match &k.task_id {
            Some(task) => {
                Some(load_task(c, owner, Uuid::parse_str(task).map_err(unavailable)?).await?)
            }
            None => None,
        };
        if task.as_ref().is_some_and(|t| t.lifecycle.is_closed()) {
            continue;
        }
        if k.request_key.starts_with(SYSTEM_INPUT_KEY) {
            if let Some(task) = &task {
                system_direction(c, owner, &k.id, task, now).await?;
            }
        } else if k.request_key.starts_with("ledger:") {
            answer_notice(c, owner, &k, task.as_ref(), now).await?;
        }
    }
    Ok(())
}

/// The one blocking direction request for a system continuation's task.
async fn system_direction(
    c: &mut Conn,
    owner: &str,
    continuation: &str,
    task: &LedgerTask,
    now: i64,
) -> Result<()> {
    let cause: Option<String> = sqlx::query_scalar("SELECT cause FROM ledger_system_continuations WHERE id=? AND owner_id=? AND state='admitted'")
        .bind(continuation).bind(owner)
        .fetch_optional(&mut *c).await.map_err(unavailable)?;
    let Some(cause) = cause else {
        return Ok(());
    };
    let conversation = task.conversation_id.to_string();
    let request_key = format!("system-cut:{continuation}");
    let existing: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM ledger_requests WHERE owner_id=?1 AND conversation_id=?2 AND (request_key=?3 OR (task_id=?4 AND kind='direction' AND blocking=1 AND state IN ('open','response_received'))))",
    )
    .bind(owner)
    .bind(&conversation)
    .bind(&request_key)
    .bind(task.id.to_string())
    .fetch_one(&mut *c)
    .await
    .map_err(unavailable)?;
    if existing {
        return Ok(());
    }
    let step = next_step(SystemCause::parse(&cause).ok_or(ResourceError::Unavailable)?);
    let question = format!(
        "An automatic continuation of {} could not be put back in line during an Orkestr update; the next step was {step}. Should it continue, and how?",
        task.short_ref
    );
    let asked = Direction {
        request_key: &request_key,
        question: &question,
        context: "It waited behind the update and could not be put back in line in time, so it did not run, and nothing retries it by itself. Nothing reserved to you was approved by it.",
        after_answer: "Continue the task as you direct.",
        blocking: true,
    };
    let task_id = Some(task.id);
    insert_direction(c, owner, &conversation, task_id, &asked, None, None, now).await?;
    Ok(())
}

/// The one non-blocking notice for an owner's web answer.
async fn answer_notice(
    c: &mut Conn,
    owner: &str,
    k: &Passed,
    task: Option<&LedgerTask>,
    now: i64,
) -> Result<()> {
    let request_key = format!("answer-cut:{}", k.id);
    let existing: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM ledger_requests WHERE owner_id=? AND conversation_id=? AND request_key=?)",
    )
    .bind(owner)
    .bind(&k.conversation_id)
    .bind(&request_key)
    .fetch_one(&mut *c)
    .await
    .map_err(unavailable)?;
    if existing {
        return Ok(());
    }
    let answered = match &k.request_id {
        Some(request) => {
            let request = Uuid::parse_str(request).map_err(unavailable)?;
            format!(" to {}", load_request(c, owner, request).await?.short_ref)
        }
        None => String::new(),
    };
    // Resume works per task: without one, the owner can only answer again.
    let (next, context) = match task {
        Some(_) => ("Resume it or answer again", "It waited behind the update and could not be put back in line in time, so it did not run. Resuming the task runs it once; nothing retries it by itself."),
        None => ("answer again", "It waited behind the update and could not be put back in line in time, so it did not run, and nothing retries it by itself."),
    };
    let question = format!("Your answer{answered} could not run during an Orkestr update; {next}.");
    let asked = Direction {
        request_key: &request_key,
        question: &question,
        context,
        after_answer: "Continue the task as you direct.",
        blocking: false,
    };
    let task_id = task.map(|t| t.id);
    insert_direction(
        c,
        owner,
        &k.conversation_id,
        task_id,
        &asked,
        None,
        None,
        now,
    )
    .await?;
    Ok(())
}

/// The owner's answer of `continuation` moved on: the notice of an answer
/// passed over at a cut is closed (`cancelled`), so it never invites a
/// second run. Nothing without an open notice.
pub(super) async fn close_answer_notice(
    c: &mut Conn,
    log: &Log<'_>,
    conversation: &str,
    continuation: &str,
) -> Result<()> {
    let notice: Option<(String, i64)> = sqlx::query_as("SELECT id,revision FROM ledger_requests WHERE owner_id=? AND conversation_id=? AND request_key=? AND state IN ('open','response_received')")
        .bind(log.owner).bind(conversation).bind(format!("answer-cut:{continuation}"))
        .fetch_optional(&mut *c).await.map_err(unavailable)?;
    let Some((id, revision)) = notice else {
        return Ok(());
    };
    sqlx::query("UPDATE ledger_requests SET state='cancelled',updated_ms=? WHERE id=?")
        .bind(log.now)
        .bind(&id)
        .execute(&mut *c)
        .await
        .map_err(unavailable)?;
    log.append(
        c,
        conversation,
        "request",
        &id,
        revision,
        "request.cancelled",
    )
    .await
}
