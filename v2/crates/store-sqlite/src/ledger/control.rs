//! `task.control`: pause, resume, cancel and reopen.
//!
//! Owner authority comes from an owner caller, or from an agent relaying a
//! verified owner-authored message of the task's conversation that is an
//! input of its running Deep turn (never an older message). Without it an
//! agent may pause (as itself), resume only its own pause, and cancel only a
//! task it created; it can never reopen.
use super::command::{
    cancel_continuations, cancel_requests, check_revision, shift_continuations, Ctx, Shift,
};
use super::retire::{settle_queued, Settle, CANCELLED};
use super::rows::{load_task, ref_of_task};
use super::*;

pub(super) async fn task_control(
    c: &mut Conn,
    ctx: &Ctx<'_>,
    command: &TaskControlCommand,
) -> Result<LedgerReceipt> {
    let task = load_task(c, &ctx.owner, command.task_id.0).await?;
    let conversation = task.conversation_id.to_string();
    ctx.enter(c, &conversation).await?;
    let relayed = match command.source_message_id {
        Some(message) => {
            relayed_message(c, ctx.caller, &conversation, message).await?;
            true
        }
        None => false,
    };
    let owner_authority = ctx.caller.is_owner() || relayed;
    check_revision(command.expected_revision, task.revision)?;
    let mut receipt = ctx.receipt("task.control");
    let applied = match command.operation {
        TaskControlOp::Pause => pause(c, ctx, &task, owner_authority, command.until_ms).await?,
        TaskControlOp::Resume => resume(c, ctx, &task, owner_authority).await?,
        TaskControlOp::Cancel => cancel(c, ctx, &task, owner_authority).await?,
        TaskControlOp::Reopen => reopen(c, ctx, &task, owner_authority).await?,
    };
    match applied {
        Err(note) => receipt.note = Some(note.into()),
        Ok(note) => {
            receipt.applied = true;
            receipt.note = note.map(Into::into);
        }
    }
    ctx.link(c, task.id).await?;
    let task = load_task(c, &ctx.owner, task.id.0).await?;
    receipt.task = Some(ref_of_task(&task));
    Ok(receipt)
}

/// `Ok(Err(note))`: nothing to change (not applied, with its note);
/// `Ok(Ok(note))`: applied, with a note when a queued input stays.
type Outcome = Result<std::result::Result<Option<&'static str>, &'static str>>;

async fn bump(
    c: &mut Conn,
    ctx: &Ctx<'_>,
    task: &LedgerTask,
    set: &str,
    event: &str,
) -> Result<()> {
    sqlx::query(&format!(
        "UPDATE ledger_tasks SET {set},revision=revision+1,updated_ms=? WHERE id=?"
    ))
    .bind(ctx.now)
    .bind(task.id.to_string())
    .execute(&mut *c)
    .await
    .map_err(unavailable)?;
    let id = task.id.to_string();
    ctx.log()
        .append(
            c,
            &task.conversation_id.to_string(),
            "task",
            &id,
            task.revision + 1,
            event,
        )
        .await
}

async fn pause(
    c: &mut Conn,
    ctx: &Ctx<'_>,
    task: &LedgerTask,
    owner_authority: bool,
    until_ms: Option<i64>,
) -> Outcome {
    if task.lifecycle.is_closed() {
        return Err(ResourceError::Conflict("ledger_task_closed"));
    }
    let by = if owner_authority {
        LedgerActor::Owner
    } else {
        LedgerActor::Agent
    };
    // An owner pause over an agent (or system) pause takes it over, so the
    // agent can no longer lift it; anything else leaves the pause as it is.
    if task.control == TaskControl::Paused
        && (by != LedgerActor::Owner || task.paused_by == Some(LedgerActor::Owner))
    {
        return Ok(Err("already_paused"));
    }
    sqlx::query(
        "UPDATE ledger_tasks SET control='paused',paused_by=?,paused_until_ms=? WHERE id=?",
    )
    .bind(by.as_str())
    .bind(until_ms)
    .bind(task.id.to_string())
    .execute(&mut *c)
    .await
    .map_err(unavailable)?;
    bump(c, ctx, task, "control='paused'", "task.paused").await?;
    let held = Shift {
        state: ContinuationState::Held,
        hold: Some(ContinuationHold::Paused),
        run: None,
        message: None,
    };
    shift_continuations(
        c,
        &ctx.log(),
        task,
        "state='pending'",
        held,
        "continuation.held",
    )
    .await?;
    // A queued one is held only once its input is retired (`retire.rs`).
    Ok(Ok(settle_queued(c, ctx, task, Settle::Pause).await?))
}

/// Lifts a pause. The owner's own resume is also his retry: it releases
/// every continuation held for another reason (superseded source, refused
/// conversation, full queue), also on a task that is not paused.
async fn resume(c: &mut Conn, ctx: &Ctx<'_>, task: &LedgerTask, owner_authority: bool) -> Outcome {
    // The running turn carries what the pause held; an owner's own message
    // carries it likewise; a web resume leaves it pending for the scheduler.
    let (shift, event) = match ctx.caller {
        Caller::Coordinator { .. } => return Err(ResourceError::Unauthorized),
        Caller::Agent { run_id, .. } => (
            Shift {
                state: ContinuationState::Carried,
                hold: None,
                run: Some(*run_id),
                message: None,
            },
            "continuation.carried",
        ),
        Caller::Owner {
            source_message: Some(message),
            ..
        } => (
            Shift {
                state: ContinuationState::Carried,
                hold: None,
                run: None,
                message: Some(*message),
            },
            "continuation.carried",
        ),
        Caller::Owner { .. } => (
            Shift {
                state: ContinuationState::Pending,
                hold: None,
                run: None,
                message: None,
            },
            "continuation.released",
        ),
    };
    let retry = ctx.caller.is_owner();
    if task.control != TaskControl::Paused {
        let held: i64 = sqlx::query_scalar("SELECT count(*) FROM ledger_continuations WHERE task_id=? AND owner_id=? AND state='held' AND hold<>'paused'")
            .bind(task.id.to_string()).bind(&ctx.owner)
            .fetch_one(&mut *c).await.map_err(unavailable)?;
        if !retry || held == 0 || task.lifecycle.is_closed() {
            return Ok(Err("not_paused"));
        }
        let other = "state='held' AND hold<>'paused'";
        shift_continuations(c, &ctx.log(), task, other, shift, event).await?;
        return Ok(Ok(Some("retried")));
    }
    if !owner_authority && task.paused_by != Some(LedgerActor::Agent) {
        return Err(ResourceError::Conflict("ledger_owner_paused"));
    }
    bump(
        c,
        ctx,
        task,
        "control='enabled',paused_by=NULL,paused_until_ms=NULL",
        "task.resumed",
    )
    .await?;
    let held = if retry {
        "state='held'"
    } else {
        "state='held' AND hold='paused'"
    };
    shift_continuations(c, &ctx.log(), task, held, shift, event).await?;
    Ok(Ok(None))
}

async fn cancel(c: &mut Conn, ctx: &Ctx<'_>, task: &LedgerTask, owner_authority: bool) -> Outcome {
    if !owner_authority && task.created_by != LedgerActor::Agent {
        return Err(ResourceError::Conflict("ledger_owner_task"));
    }
    match task.lifecycle {
        TaskLifecycle::Cancelled => return Ok(Err("already_cancelled")),
        TaskLifecycle::Completed => return Err(ResourceError::Conflict("ledger_task_closed")),
        _ => {}
    }
    bump(c, ctx, task, "lifecycle='cancelled'", "task.cancelled").await?;
    cancel_requests(c, &ctx.log(), task).await?;
    Ok(Ok(cancel_continuations(c, ctx, task, CANCELLED).await?))
}

async fn reopen(c: &mut Conn, ctx: &Ctx<'_>, task: &LedgerTask, owner_authority: bool) -> Outcome {
    if !owner_authority {
        return Err(ResourceError::Conflict("ledger_source_not_owner"));
    }
    if !task.lifecycle.is_closed() {
        return Ok(Err("not_closed"));
    }
    bump(
        c,
        ctx,
        task,
        "lifecycle='active',completion=NULL",
        "task.reopened",
    )
    .await?;
    Ok(Ok(None))
}
