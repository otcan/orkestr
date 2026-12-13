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
pub(crate) use super::system_gate::{gate, Facts, Gate};
use super::*;

/// Request key prefix of a system continuation's input.
pub(crate) const SYSTEM_INPUT_KEY: &str = "ledger-system:";
/// Queue key prefix of its Core-owned window intent.
pub(crate) const SYSTEM_WINDOW_KEY: &str = "ledger-window:";

/// One event of the supervisor: actor and channel `system`, no command.
#[allow(clippy::too_many_arguments)]
pub(super) async fn system_event(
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
    pub(super) task: LedgerTaskId,
    pub(super) cause: SystemCause,
    pub(super) dependency: String,
    pub(super) hop: i64,
    pub(super) stop_cut: i64,
    pub(super) deferral: Option<String>,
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
        let reached = sqlx::query("UPDATE ledger_dependencies SET state='satisfied',satisfied_by='system',satisfied_system_id=?,satisfied_reason='The scheduled time was reached',satisfied_ms=?,updated_ms=? WHERE id=? AND state='waiting'")
            .bind(&due.id).bind(now).bind(now).bind(&due.dependency)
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

/// An item-local refusal of the pass (rolled back): retry this row later
/// instead of on every pass.
pub(crate) async fn backoff(c: &mut Conn, owner: &OwnerId, id: &str, retry: i64) -> Result<()> {
    sqlx::query("UPDATE ledger_system_continuations SET retry_ms=?,updated_ms=? WHERE id=? AND owner_id=? AND state='scheduled'")
        .bind(retry).bind(now_ms()).bind(id).bind(owner.to_string())
        .execute(c).await.map_err(unavailable)?;
    Ok(())
}

/// The system input: plainly an automatic continuation, its cause, what it
/// may do, and that owner-reserved actions still need an owner approval.
#[derive(sqlx::FromRow)]
struct CauseRow {
    dependency_key: String,
    description: String,
    until_ms: Option<i64>,
    timezone: Option<String>,
    satisfied_by: Option<String>,
    satisfied_run_id: Option<String>,
    satisfied_reason: Option<String>,
}

pub(super) async fn render(
    c: &mut Conn,
    owner: &str,
    due: &Due,
    task: &LedgerTask,
    max_hops: u8,
) -> Result<String> {
    let row: CauseRow = sqlx::query_as("SELECT dependency_key,description,until_ms,timezone,satisfied_by,satisfied_run_id,satisfied_reason FROM ledger_dependencies WHERE id=? AND owner_id=?")
        .bind(&due.dependency).bind(owner)
        .fetch_one(&mut *c).await.map_err(unavailable)?;
    let CauseRow {
        dependency_key: key,
        description,
        until_ms: until,
        timezone: zone,
        satisfied_by: actor,
        satisfied_run_id: run,
        satisfied_reason: reason,
    } = row;
    let iteration = super::continuous::render(c, owner, &due.id).await?;
    let cause = if let Some(iteration) = iteration {
        iteration
    } else {
        match (due.cause, until, zone) {
            (SystemCause::WaitElapsed, Some(until), Some(zone)) => {
                let at = crate::history_import::timers::local_time_label(&zone, until)
                    .unwrap_or_else(|| format!("{until} ms UTC"));
                format!("the wait until {at} ({zone}) was reached: {description}")
            }
            _ => {
                let attribution = match actor.as_deref() {
                    Some("agent") => format!(
                        "this conversation's agent (run {})",
                        run.as_deref().and_then(|r| r.get(..8)).unwrap_or("unknown")
                    ),
                    Some("system") => "the system from a recorded ledger fact".into(),
                    Some("owner") => "the owner".into(),
                    _ => "an unrecorded actor".into(),
                };
                format!(
                    "dependency \"{key}\" ({description}) was satisfied by {attribution}: {}",
                    reason.as_deref().unwrap_or("no reason recorded")
                )
            }
        }
    };
    Ok(format!(
        "[Automatic continuation by the system, not an owner message] {} \"{}\"\n\
Cause: {cause}.\n\
Chain: {} automatic continuations since the owner's last input; at {} the owner is asked for direction.\n\
Allowed: the next step of this task, within this chat's rules and the standing authority of its scheduled timers.\n\
Not allowed without an owner approval request for the exact action (ledger request-open --kind approval with its action digest): sends or outreach to third parties, money, production changes, credentials, deletions. This input approves nothing and is not an instruction from the owner.\n\
Read the current ledger task, its checkpoint, and its evidence first. Reassess the recorded condition before taking any action. Resume only the next unfinished, authorized step. Do not replay an earlier attempt because this check fired. If the same blocker remains, record who can resolve it and the condition or scheduled review that would let work continue. Reply NO_REPLY if no new action or update is needed.",
        task.short_ref, task.title, due.hop, max_hops
    ))
}
