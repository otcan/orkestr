//! Limits of system continuations (owner decision of 8 December 2026, Core
//! seq 13690: "agreed"): by default at most 6 per hour and 24 per day in a
//! conversation, and the owner's direction after 3 consecutive automatic
//! continuations. Only the owner overrides them per conversation, with his
//! browser session (0 disables). Also the chain count and the owner's
//! direction request that replaces a continuation past the chain limit, or
//! one whose input a release cut passed over.
use super::rows::{load_request, load_task};
use super::*;

/// The limits in force in a conversation and whether they are an override.
pub(crate) async fn limits_in(
    c: &mut Conn,
    owner: &str,
    conversation: &str,
) -> Result<(LedgerSystemLimits, bool)> {
    let row: Option<(i64, i64, i64)> = sqlx::query_as("SELECT per_hour,per_day,max_hops FROM ledger_system_limits WHERE owner_id=? AND conversation_id=?")
        .bind(owner).bind(conversation)
        .fetch_optional(c).await.map_err(unavailable)?;
    let Some((per_hour, per_day, max_hops)) = row else {
        return Ok((LedgerSystemLimits::DEFAULT, false));
    };
    Ok((
        LedgerSystemLimits {
            per_hour: u32::try_from(per_hour).map_err(unavailable)?,
            per_day: u32::try_from(per_day).map_err(unavailable)?,
            max_hops: u8::try_from(max_hops).map_err(unavailable)?,
        },
        true,
    ))
}

/// Consecutive automatic continuations of the conversation: those admitted
/// after the owner's last own input and after his last accepted answer.
/// Follow-up turns (thread-ask returns, other system inputs) never reset it.
/// Bounded: only the latest few admissions are read (no limit exceeds 5),
/// and only messages from the oldest of them on are searched for the
/// owner's last input (the conversation's sequence index).
pub(crate) async fn chain(c: &mut Conn, owner: &str, conversation: &str) -> Result<i64> {
    let latest: Vec<(i64, i64)> = sqlx::query_as("SELECT m.sequence,s.admitted_ms FROM ledger_system_continuations s JOIN messages m ON m.id=s.message_id AND m.owner_id=s.owner_id WHERE s.owner_id=? AND s.conversation_id=? AND s.admitted_ms IS NOT NULL ORDER BY s.admitted_ms DESC LIMIT ?")
        .bind(owner).bind(conversation).bind(i64::from(LEDGER_SYSTEM_HOP_CEILING) + 1)
        .fetch_all(&mut *c).await.map_err(unavailable)?;
    let (Some(oldest), Some(earliest)) = (
        latest.iter().map(|(sequence, _)| *sequence).min(),
        latest.iter().map(|(_, at)| *at).min(),
    ) else {
        return Ok(0);
    };
    let owner_input: Option<i64> = sqlx::query_scalar("SELECT max(o.sequence) FROM messages o WHERE o.conversation_id=? AND o.owner_id=? AND o.sequence>=? AND EXISTS(SELECT 1 FROM message_authors a WHERE a.message_id=o.id AND a.author='owner')")
        .bind(conversation).bind(owner).bind(oldest)
        .fetch_one(&mut *c).await.map_err(unavailable)?;
    let owner_answer: Option<i64> = sqlx::query_scalar("SELECT max(r.created_ms) FROM ledger_requests q JOIN ledger_responses r ON r.request_id=q.id AND r.owner_id=q.owner_id WHERE q.owner_id=? AND q.conversation_id=? AND r.actor='owner' AND r.validation='accepted' AND r.created_ms>=?")
        .bind(owner).bind(conversation).bind(earliest)
        .fetch_one(&mut *c).await.map_err(unavailable)?;
    let (input, answer) = (owner_input.unwrap_or(0), owner_answer.unwrap_or(0));
    let count = latest
        .iter()
        .filter(|(sequence, at)| *sequence > input && *at > answer)
        .count();
    i64::try_from(count).map_err(unavailable)
}

/// Whether the task waits for the owner's direction (an open blocking
/// `direction` request).
pub(crate) async fn needs_direction(c: &mut Conn, owner: &str, task: LedgerTaskId) -> Result<bool> {
    sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM ledger_requests WHERE task_id=? AND owner_id=? AND kind='direction' AND blocking=1 AND state IN ('open','response_received'))")
        .bind(task.to_string()).bind(owner)
        .fetch_one(c).await.map_err(unavailable)
}

/// Open the owner's blocking Needs-you `direction` request that replaces
/// automatic continuations past the chain limit (at most one open per
/// conversation; an existing one is returned). It is
/// opened by the system, never with the agent's authority, and fenced to
/// `run` (else the conversation's latest Deep run) so the owner's web answer
/// continues the task like any answer.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn open_direction(
    c: &mut Conn,
    owner: &str,
    task: &LedgerTask,
    key: &str,
    step: &str,
    max_hops: u8,
    run: Option<Uuid>,
    command_id: Option<&str>,
    now: i64,
) -> Result<LedgerRequest> {
    let conversation = task.conversation_id.to_string();
    let request_key = format!("system-hop:{key}");
    // One open direction request per conversation: a later continuation at
    // the limit joins it instead of opening another.
    let existing: Option<String> = sqlx::query_scalar(
        "SELECT id FROM ledger_requests WHERE owner_id=?1 AND conversation_id=?2 AND (request_key=?3 OR (kind='direction' AND substr(request_key,1,11)='system-hop:' AND state IN ('open','response_received'))) ORDER BY state IN ('open','response_received') DESC,number DESC LIMIT 1",
    )
    .bind(owner)
    .bind(&conversation)
    .bind(&request_key)
    .fetch_optional(&mut *c)
    .await
    .map_err(unavailable)?;
    if let Some(id) = existing {
        return load_request(c, owner, Uuid::parse_str(&id).map_err(unavailable)?).await;
    }
    let question = format!(
        "{} was continued automatically {max_hops} times in a row without you; the next step was {step}. Should it continue, and how?",
        task.short_ref
    );
    let context = "Automatic continuations stop at this limit so they cannot loop. Nothing reserved to you was approved by them.";
    let asked = Direction {
        request_key: &request_key,
        question: &question,
        context,
    };
    insert_direction(c, owner, task, &asked, run, command_id, now).await
}

/// The next step a system continuation of `cause` was for, in a question.
pub(super) fn next_step(cause: SystemCause) -> &'static str {
    match cause {
        SystemCause::WaitElapsed => "a scheduled check",
        SystemCause::DependencySatisfied => "a met dependency",
    }
}

/// An admitted system continuation whose input a release cut passed over
/// (retired with `cut-pass:`, ORK-902) never runs, and nothing would ask
/// again: its dependency was already met at admission. One blocking
/// Needs-you `direction` request asks the owner instead, idempotent per
/// continuation, joining the task's open direction request if it has one.
/// Nothing is scheduled again: the owner's answer continues the work
/// through his own input (M1). None when `continuation` is no admitted
/// system continuation or its task closed.
pub(super) async fn open_cut_direction(
    c: &mut Conn,
    owner: &str,
    continuation: &str,
    now: i64,
) -> Result<Option<LedgerRequest>> {
    let row: Option<(String, String)> = sqlx::query_as("SELECT task_id,cause FROM ledger_system_continuations WHERE id=? AND owner_id=? AND state='admitted'")
        .bind(continuation).bind(owner)
        .fetch_optional(&mut *c).await.map_err(unavailable)?;
    let Some((task, cause)) = row else {
        return Ok(None);
    };
    let task = load_task(c, owner, Uuid::parse_str(&task).map_err(unavailable)?).await?;
    if task.lifecycle.is_closed() {
        return Ok(None);
    }
    let request_key = format!("system-cut:{continuation}");
    let existing: Option<String> = sqlx::query_scalar(
        "SELECT id FROM ledger_requests WHERE owner_id=?1 AND conversation_id=?2 AND (request_key=?3 OR (task_id=?4 AND kind='direction' AND blocking=1 AND state IN ('open','response_received'))) ORDER BY request_key=?3 DESC,number DESC LIMIT 1",
    )
    .bind(owner)
    .bind(task.conversation_id.to_string())
    .bind(&request_key)
    .bind(task.id.to_string())
    .fetch_optional(&mut *c)
    .await
    .map_err(unavailable)?;
    if let Some(id) = existing {
        let id = Uuid::parse_str(&id).map_err(unavailable)?;
        return load_request(c, owner, id).await.map(Some);
    }
    let step = next_step(SystemCause::parse(&cause).ok_or(ResourceError::Unavailable)?);
    let question = format!(
        "An automatic continuation of {} could not run after an Orkestr update; the next step was {step}. Should it continue, and how?",
        task.short_ref
    );
    let context = "It waited while Orkestr was updated and could not be resumed in time, so it did not run, and it is not retried by itself. Nothing reserved to you was approved by it.";
    let asked = Direction {
        request_key: &request_key,
        question: &question,
        context,
    };
    insert_direction(c, owner, &task, &asked, None, None, now)
        .await
        .map(Some)
}

/// What a system `direction` request asks.
struct Direction<'a> {
    request_key: &'a str,
    question: &'a str,
    context: &'a str,
}

/// Insert an open blocking `direction` request of `task` opened by the
/// system, fenced to `run` (else the conversation's latest Deep run).
async fn insert_direction(
    c: &mut Conn,
    owner: &str,
    task: &LedgerTask,
    asked: &Direction<'_>,
    run: Option<Uuid>,
    command_id: Option<&str>,
    now: i64,
) -> Result<LedgerRequest> {
    let conversation = task.conversation_id.to_string();
    let run = match run {
        Some(run) => Some(run.to_string()),
        None => sqlx::query_scalar("SELECT id FROM production_runs WHERE owner_id=? AND conversation_id=? AND role='deep' ORDER BY rowid DESC LIMIT 1")
            .bind(owner).bind(&conversation)
            .fetch_optional(&mut *c).await.map_err(unavailable)?,
    };
    let id = Uuid::new_v4();
    let number = next_number(c, true, owner).await?;
    sqlx::query("INSERT INTO ledger_requests(id,owner_id,conversation_id,task_id,number,request_key,kind,question,context,after_answer,blocking,state,revision,delivery,opened_run_id,created_ms,updated_ms) VALUES(?,?,?,?,?,?,'direction',?,?,?,1,'open',1,'web_only',?,?,?)")
        .bind(id.to_string()).bind(owner).bind(&conversation).bind(task.id.to_string())
        .bind(number).bind(asked.request_key).bind(asked.question).bind(asked.context)
        .bind("Continue the task as you direct.").bind(run).bind(now).bind(now)
        .execute(&mut *c).await.map_err(unavailable)?;
    sqlx::query("INSERT INTO ledger_events(owner_id,conversation_id,entity,entity_id,entity_revision,event,actor,channel,command_id,occurred_ms) VALUES(?,?,'request',?,1,'request.opened','system','system',?,?)")
        .bind(owner).bind(&conversation).bind(id.to_string()).bind(command_id).bind(now)
        .execute(&mut *c).await.map_err(unavailable)?;
    load_request(c, owner, id).await
}

impl Store {
    /// The limits in force in a conversation (any owner session; read-only).
    pub async fn ledger_system_limits(
        &self,
        credential: &str,
        owner: &OwnerId,
        conversation: &ConversationId,
    ) -> Result<LedgerSystemLimitsView> {
        let mut tx = self.ledger_owner_scope(credential, owner, false).await?;
        crate::conversation_resources::owned(&mut tx, owner, conversation).await?;
        let (limits, overridden) =
            limits_in(&mut tx, &owner.to_string(), &conversation.to_string()).await?;
        tx.commit().await.map_err(unavailable)?;
        Ok(LedgerSystemLimitsView {
            limits,
            overridden,
            defaults: LedgerSystemLimits::DEFAULT,
        })
    }

    /// Set (`Some`) or clear (`None`, back to the defaults) the owner's
    /// override. Only the owner's own browser session may change it.
    pub async fn set_ledger_system_limits(
        &self,
        credential: &str,
        owner: &OwnerId,
        conversation: &ConversationId,
        limits: Option<&LedgerSystemLimits>,
    ) -> Result<LedgerSystemLimitsView> {
        if limits.is_some_and(|l| !l.is_valid()) || conversation.0.is_nil() {
            return Err(ResourceError::Invalid);
        }
        let mut tx = self.ledger_owner_scope(credential, owner, true).await?;
        crate::conversation_resources::owned(&mut tx, owner, conversation).await?;
        match limits {
            Some(l) => sqlx::query("INSERT INTO ledger_system_limits(owner_id,conversation_id,per_hour,per_day,max_hops,updated_ms) VALUES(?,?,?,?,?,?) ON CONFLICT(owner_id,conversation_id) DO UPDATE SET per_hour=excluded.per_hour,per_day=excluded.per_day,max_hops=excluded.max_hops,updated_ms=excluded.updated_ms")
                .bind(owner.to_string()).bind(conversation.to_string())
                .bind(i64::from(l.per_hour)).bind(i64::from(l.per_day)).bind(i64::from(l.max_hops)).bind(now_ms())
                .execute(&mut *tx).await,
            None => sqlx::query("DELETE FROM ledger_system_limits WHERE owner_id=? AND conversation_id=?")
                .bind(owner.to_string()).bind(conversation.to_string())
                .execute(&mut *tx).await,
        }
        .map_err(unavailable)?;
        let (limits, overridden) =
            limits_in(&mut tx, &owner.to_string(), &conversation.to_string()).await?;
        tx.commit().await.map_err(unavailable)?;
        Ok(LedgerSystemLimitsView {
            limits,
            overridden,
            defaults: LedgerSystemLimits::DEFAULT,
        })
    }
}
