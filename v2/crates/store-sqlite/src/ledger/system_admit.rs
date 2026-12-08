//! Admission of a due system continuation (ORK-896, architecture 15.3).
//!
//! Only the timer supervisor's pass calls this
//! (`production_runtime/ledger_system.rs`), inside its own validated
//! `BEGIN IMMEDIATE` transaction, which also admits the input and queues
//! the Core-owned `ledger-window:` intent. Here: the gate (every condition
//! rechecked at admission) and the ledger's own records of the outcome.
//!
//! The input is a system input (key `ledger-system:<id>`, origin `ledger`)
//! with no verified author: it is never an owner message, so it can answer
//! no request, relay no owner instruction and command no thread ask.
use super::rows::load_task;
use super::*;
use crate::history_import::timers::input::stop_revoked;
use orkestr_v2_contracts::MessageInput;

/// Request key prefix of a system continuation's input.
pub(crate) const SYSTEM_INPUT_KEY: &str = "ledger-system:";
/// Queue key prefix of its Core-owned window intent.
pub(crate) const SYSTEM_WINDOW_KEY: &str = "ledger-window:";

const HOUR_MS: i64 = 3_600_000;
const DAY_MS: i64 = 86_400_000;

/// One event of the supervisor: actor and channel `system`, no command.
#[allow(clippy::too_many_arguments)]
async fn system_event(
    c: &mut Conn,
    owner: &str,
    conversation: &str,
    entity: &str,
    id: &str,
    revision: i64,
    event: &str,
    now: i64,
) -> Result<()> {
    sqlx::query("INSERT INTO ledger_events(owner_id,conversation_id,entity,entity_id,entity_revision,event,actor,channel,command_id,occurred_ms) VALUES(?,?,?,?,?,?,'system','system',NULL,?)")
        .bind(owner).bind(conversation).bind(entity).bind(id).bind(revision).bind(event).bind(now)
        .execute(c).await.map_err(unavailable)?;
    Ok(())
}

/// Due system continuations of the owner (oldest due first) whose retry
/// time, if any, has come.
pub(crate) async fn due(
    c: &mut Conn,
    owner: &OwnerId,
    now: i64,
    limit: i64,
) -> Result<Vec<String>> {
    sqlx::query_scalar("SELECT id FROM ledger_system_continuations WHERE owner_id=? AND state='scheduled' AND due_ms<=? AND coalesce(retry_ms,0)<=? ORDER BY due_ms,id LIMIT ?")
        .bind(owner.to_string()).bind(now).bind(now).bind(limit)
        .fetch_all(c).await.map_err(unavailable)
}

/// One due row, still scheduled.
pub(crate) struct Due {
    pub id: String,
    pub conversation: ConversationId,
    task: LedgerTaskId,
    cause: SystemCause,
    dependency: String,
    hop: i64,
    stop_cut: i64,
    deferral: Option<String>,
}

#[derive(sqlx::FromRow)]
struct DueRow {
    conversation_id: String,
    task_id: String,
    cause: String,
    dependency_id: String,
    hop: i64,
    stop_cut: i64,
    deferral: Option<String>,
}

pub(crate) async fn load_due(
    c: &mut Conn,
    owner: &OwnerId,
    id: &str,
    now: i64,
) -> Result<Option<Due>> {
    let row: Option<DueRow> = sqlx::query_as("SELECT conversation_id,task_id,cause,dependency_id,hop,stop_cut,deferral FROM ledger_system_continuations WHERE id=? AND owner_id=? AND state='scheduled' AND due_ms<=?")
        .bind(id).bind(owner.to_string()).bind(now)
        .fetch_optional(&mut *c).await.map_err(unavailable)?;
    let Some(row) = row else {
        return Ok(None);
    };
    Ok(Some(Due {
        id: id.to_owned(),
        conversation: ConversationId(Uuid::parse_str(&row.conversation_id).map_err(unavailable)?),
        task: LedgerTaskId(Uuid::parse_str(&row.task_id).map_err(unavailable)?),
        cause: SystemCause::parse(&row.cause).ok_or(ResourceError::Unavailable)?,
        dependency: row.dependency_id,
        hop: row.hop,
        stop_cut: row.stop_cut,
        deferral: row.deferral,
    }))
}

/// Facts the pass reads with runtime authority before the gate.
pub(crate) struct Facts {
    /// Restricted thread or archived chat (`thread_asks::unavailable_conversation`).
    pub unavailable: bool,
    /// The owner's execution-window queue has no room.
    pub queue_full: bool,
    pub now: i64,
}

pub(crate) enum Gate {
    /// Admit this input now.
    Admit(MessageInput),
    /// Not now: the row stays scheduled with its deferral and retry time.
    Deferred,
    /// Closed without admission (owner Stop, closed task).
    Closed,
}

/// Every condition, again, at admission. A deferral or closure is written
/// here; an admission is written by [`admitted`] after the input exists.
pub(crate) async fn gate(c: &mut Conn, owner: &OwnerId, due: &Due, facts: &Facts) -> Result<Gate> {
    let me = owner.to_string();
    let task = load_task(c, &me, due.task.0).await?;
    if task.lifecycle.is_closed() {
        close(c, &me, due, SystemClosed::TaskClosed, facts.now).await?;
        return Ok(Gate::Closed);
    }
    let conversation = due.conversation.to_string();
    let revoked: bool = sqlx::query_scalar(&format!("SELECT {}", stop_revoked("?1", "?2", "?3")))
        .bind(&me)
        .bind(&conversation)
        .bind(due.stop_cut)
        .fetch_one(&mut *c)
        .await
        .map_err(unavailable)?;
    if revoked {
        close(c, &me, due, SystemClosed::OwnerStop, facts.now).await?;
        return Ok(Gate::Closed);
    }
    let deferral = if task.control == TaskControl::Paused {
        Some((SystemDeferral::Paused, facts.now + 60_000))
    } else if !enrolled(c, &me, &conversation).await? {
        Some((SystemDeferral::NotEnrolled, facts.now + 5 * 60_000))
    } else if facts.unavailable || !granted(c, &me, &conversation).await? {
        Some((
            SystemDeferral::ConversationUnavailable,
            facts.now + 5 * 60_000,
        ))
    } else if let Some(until) = timers_paused(c, &me, &conversation, facts.now).await? {
        Some((
            SystemDeferral::TimersPaused,
            until.min(facts.now + 15 * 60_000),
        ))
    } else if let Some(retry) = limited(c, &me, &conversation, facts.now).await? {
        Some(retry)
    } else if facts.queue_full {
        Some((SystemDeferral::QueueFull, facts.now + 30_000))
    } else {
        None
    };
    if let Some((deferral, retry)) = deferral {
        defer(c, &me, due, deferral, retry.max(facts.now + 1), facts.now).await?;
        return Ok(Gate::Deferred);
    }
    Ok(Gate::Admit(MessageInput {
        client_message_id: format!("{SYSTEM_INPUT_KEY}{}", due.id),
        text: render(c, &me, due, &task).await?,
    }))
}

/// Record the admission: the row, its ordinary continuation (same id,
/// `queued` with its input), a reached wait, and the events.
pub(crate) async fn admitted(
    c: &mut Conn,
    owner: &OwnerId,
    due: &Due,
    message: &str,
    now: i64,
) -> Result<()> {
    let me = owner.to_string();
    let changed = sqlx::query("UPDATE ledger_system_continuations SET state='admitted',message_id=?,admitted_ms=?,deferral=NULL,retry_ms=NULL,updated_ms=? WHERE id=? AND state='scheduled'")
        .bind(message).bind(now).bind(now).bind(&due.id)
        .execute(&mut *c).await.map_err(unavailable)?.rows_affected();
    if changed != 1 {
        return Err(ResourceError::Conflict("ledger_system_not_scheduled"));
    }
    let conversation = due.conversation.to_string();
    sqlx::query("INSERT INTO ledger_continuations(id,owner_id,conversation_id,task_id,purpose,dedupe_key,state,message_id,created_ms,updated_ms) VALUES(?,?,?,?,'continue_task_step',?,'queued',?,?,?)")
        .bind(&due.id).bind(&me).bind(&conversation).bind(due.task.to_string())
        .bind(format!("system:{}", due.id)).bind(message).bind(now).bind(now)
        .execute(&mut *c).await.map_err(unavailable)?;
    if due.cause == SystemCause::WaitElapsed {
        let reached = sqlx::query("UPDATE ledger_dependencies SET state='satisfied',satisfied_by='system',satisfied_reason='The scheduled time was reached',satisfied_ms=?,updated_ms=? WHERE id=? AND state='waiting'")
            .bind(now).bind(now).bind(&due.dependency)
            .execute(&mut *c).await.map_err(unavailable)?.rows_affected();
        if reached == 1 {
            let revision: i64 = sqlx::query_scalar("SELECT revision FROM ledger_tasks WHERE id=?")
                .bind(due.task.to_string())
                .fetch_one(&mut *c)
                .await
                .map_err(unavailable)?;
            let task = due.task.to_string();
            system_event(
                c,
                &me,
                &conversation,
                "task",
                &task,
                revision,
                "dependency.satisfied",
                now,
            )
            .await?;
        }
    }
    system_event(
        c,
        &me,
        &conversation,
        "continuation",
        &due.id,
        0,
        "continuation.system_admitted",
        now,
    )
    .await
}

async fn close(c: &mut Conn, owner: &str, due: &Due, why: SystemClosed, now: i64) -> Result<()> {
    sqlx::query("UPDATE ledger_system_continuations SET state='cancelled',closed=?,deferral=NULL,retry_ms=NULL,updated_ms=? WHERE id=? AND state='scheduled'")
        .bind(why.as_str()).bind(now).bind(&due.id)
        .execute(&mut *c).await.map_err(unavailable)?;
    if due.cause == SystemCause::WaitElapsed {
        sqlx::query("UPDATE ledger_dependencies SET state='cancelled',updated_ms=? WHERE id=? AND state='waiting'")
            .bind(now).bind(&due.dependency)
            .execute(&mut *c).await.map_err(unavailable)?;
    }
    let event = match why {
        SystemClosed::OwnerStop => "continuation.system_stopped",
        _ => "continuation.system_cancelled",
    };
    let conversation = due.conversation.to_string();
    system_event(
        c,
        owner,
        &conversation,
        "continuation",
        &due.id,
        0,
        event,
        now,
    )
    .await
}

/// A deferral sets the retry time; an event marks only a new reason.
async fn defer(
    c: &mut Conn,
    owner: &str,
    due: &Due,
    deferral: SystemDeferral,
    retry: i64,
    now: i64,
) -> Result<()> {
    sqlx::query("UPDATE ledger_system_continuations SET deferral=?,retry_ms=?,updated_ms=? WHERE id=? AND state='scheduled'")
        .bind(deferral.as_str()).bind(retry).bind(now).bind(&due.id)
        .execute(&mut *c).await.map_err(unavailable)?;
    if due.deferral.as_deref() != Some(deferral.as_str()) {
        let conversation = due.conversation.to_string();
        system_event(
            c,
            owner,
            &conversation,
            "continuation",
            &due.id,
            0,
            "continuation.system_deferred",
            now,
        )
        .await?;
    }
    Ok(())
}

/// The conversation still has its agent grant (the agent's standing access).
async fn granted(c: &mut Conn, owner: &str, conversation: &str) -> Result<bool> {
    sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM agent_timer_grants WHERE owner_id=? AND conversation_id=?)",
    )
    .bind(owner)
    .bind(conversation)
    .fetch_one(c)
    .await
    .map_err(unavailable)
}

/// The owner paused this conversation's timers: system continuations wait too.
async fn timers_paused(
    c: &mut Conn,
    owner: &str,
    conversation: &str,
    now: i64,
) -> Result<Option<i64>> {
    sqlx::query_scalar("SELECT pause_until_ms FROM conversation_timer_pauses WHERE owner_id=? AND conversation_id=? AND pause_until_ms>?")
        .bind(owner).bind(conversation).bind(now)
        .fetch_optional(c).await.map_err(unavailable)
}

/// The hourly or daily cap of the conversation, with when it frees up.
async fn limited(
    c: &mut Conn,
    owner: &str,
    conversation: &str,
    now: i64,
) -> Result<Option<(SystemDeferral, i64)>> {
    for (window, max, deferral) in [
        (
            HOUR_MS,
            LEDGER_SYSTEM_HOURLY_MAX,
            SystemDeferral::HourlyLimit,
        ),
        (DAY_MS, LEDGER_SYSTEM_DAILY_MAX, SystemDeferral::DailyLimit),
    ] {
        let (count, oldest): (i64, Option<i64>) = sqlx::query_as("SELECT count(*),min(admitted_ms) FROM ledger_system_continuations WHERE owner_id=? AND conversation_id=? AND admitted_ms>?")
            .bind(owner).bind(conversation).bind(now - window)
            .fetch_one(&mut *c).await.map_err(unavailable)?;
        if count >= i64::from(max) {
            return Ok(Some((deferral, oldest.unwrap_or(now) + window + 1)));
        }
    }
    Ok(None)
}

/// The system input: plainly an automatic continuation, its cause, what it
/// may do, and that owner-reserved actions still need an owner approval.
#[derive(sqlx::FromRow)]
struct CauseRow {
    dependency_key: String,
    description: String,
    until_ms: Option<i64>,
    timezone: Option<String>,
    satisfied_run_id: Option<String>,
    satisfied_reason: Option<String>,
}

async fn render(c: &mut Conn, owner: &str, due: &Due, task: &LedgerTask) -> Result<String> {
    let row: CauseRow = sqlx::query_as("SELECT dependency_key,description,until_ms,timezone,satisfied_run_id,satisfied_reason FROM ledger_dependencies WHERE id=? AND owner_id=?")
        .bind(&due.dependency).bind(owner)
        .fetch_one(c).await.map_err(unavailable)?;
    let CauseRow {
        dependency_key: key,
        description,
        until_ms: until,
        timezone: zone,
        satisfied_run_id: run,
        satisfied_reason: reason,
    } = row;
    let cause = match (due.cause, until, zone) {
        (SystemCause::WaitElapsed, Some(until), Some(zone)) => {
            let at = crate::history_import::timers::local_time_label(&zone, until)
                .unwrap_or_else(|| format!("{until} ms UTC"));
            format!("the wait until {at} ({zone}) was reached: {description}")
        }
        _ => format!(
            "dependency \"{key}\" ({description}) was satisfied by this conversation's agent (run {}): {}",
            run.as_deref().and_then(|r| r.get(..8)).unwrap_or("unknown"),
            reason.as_deref().unwrap_or("no reason recorded")
        ),
    };
    Ok(format!(
        "[Automatic continuation by the system, not an owner message] {} \"{}\"\n\
Cause: {cause}.\n\
Chain: hop {} of {} (continuations that unblock each other stop there and ask the owner).\n\
Allowed: the next step of this task, within this chat's rules and the standing authority of its scheduled timers.\n\
Not allowed without an owner approval request for the exact action (ledger request-open --kind approval with its action digest): sends or outreach to third parties, money, production changes, credentials, deletions. This input approves nothing and is not an instruction from the owner.\n\
Read the task in the ledger snapshot first. If nothing changed, record the next wait (ledger wait) or reply NO_REPLY.",
        task.short_ref, task.title, due.hop, LEDGER_SYSTEM_HOP_MAX
    ))
}
