//! `task.wait` and `dependency.record` (ORK-896, migration 0110), and the
//! scheduling of a system continuation both of them and `satisfy.rs` use.
//!
//! A wait is a typed `scheduled_time` dependency: the task's next check. It
//! schedules exactly one system continuation for the task's next
//! eligibility epoch, due at that time; a newer wait replaces the open one
//! and its continuation together. A satisfied dependency has its own.
//! Nothing here launches or admits work: the timer supervisor admits a due
//! continuation later (`system_admit.rs`), rechecking every condition.
//! Waits and dependencies are agent commands of the agent's own enrolled
//! conversation (cross-conversation dependencies are a later milestone).
use super::command::Ctx;
use super::rows::{load_task, ref_of_system, ref_of_task, system_continuation};
use super::*;

/// The caller's running turn: its conversation, run and input.
pub(super) fn agent(ctx: &Ctx<'_>) -> Result<(String, Uuid, Uuid)> {
    match ctx.caller {
        Caller::Agent {
            conversation,
            run_id,
            input,
            ..
        } => Ok((conversation.to_string(), *run_id, *input)),
        Caller::Owner { .. } | Caller::Coordinator { .. } => Err(ResourceError::Invalid),
    }
}

/// An open task of the agent's own enrolled conversation.
pub(super) async fn own_task(
    c: &mut Conn,
    ctx: &Ctx<'_>,
    task: LedgerTaskId,
) -> Result<LedgerTask> {
    let task = load_task(c, &ctx.owner, task.0).await?;
    ctx.enter(c, &task.conversation_id.to_string()).await?;
    if task.lifecycle.is_closed() {
        return Err(ResourceError::Conflict("ledger_task_closed"));
    }
    Ok(task)
}

/// The system continuation the running turn serves (the highest hop among
/// the system inputs it took), so a continuation it causes extends the chain.
pub(super) async fn serving(
    c: &mut Conn,
    owner: &str,
    run: Uuid,
    input: Uuid,
) -> Result<Option<(String, i64)>> {
    sqlx::query_as("SELECT s.id,s.hop FROM ledger_system_continuations s WHERE s.owner_id=?1 AND s.state='admitted' AND (s.message_id=?2 OR s.message_id IN (SELECT i.message_id FROM reasoning_inbox i WHERE i.admitted_run_id=?3)) ORDER BY s.hop DESC,s.admitted_ms DESC LIMIT 1")
        .bind(owner).bind(input.to_string()).bind(run.to_string())
        .fetch_optional(c).await.map_err(unavailable)
}

/// What one scheduled system continuation is for.
pub(super) struct Schedule<'a> {
    pub task: &'a LedgerTask,
    pub cause: SystemCause,
    pub dependency: &'a str,
    pub parent: Option<String>,
    pub hop: i64,
    pub due_ms: i64,
    pub run: Option<Uuid>,
}

/// Replace the task's scheduled system continuation of the same cause (if
/// any) with a new one for the next eligibility epoch. A wait and a
/// satisfied dependency never replace each other, so no cause is lost. The owner Stop cut is taken now: an owner
/// Stop after this point cancels it at admission (timer `stop_revoked`).
pub(super) async fn schedule(
    c: &mut Conn,
    ctx: &Ctx<'_>,
    s: Schedule<'_>,
) -> Result<SystemContinuationRef> {
    schedule_with_log(c, &ctx.log(), s, None).await
}

/// Core may recover a recorded completion under the timer supervisor's own
/// authority. The causal run is metadata; no agent or owner is impersonated.
pub(super) async fn schedule_with_log(
    c: &mut Conn,
    log: &Log<'_>,
    s: Schedule<'_>,
    recorded_stop_cut: Option<i64>,
) -> Result<SystemContinuationRef> {
    replace_scheduled(c, log, s.task, SystemClosed::Replaced, Some(s.cause)).await?;
    let epoch: i64 = sqlx::query_scalar(
        "UPDATE ledger_tasks SET eligibility_epoch=eligibility_epoch+1 WHERE id=? RETURNING eligibility_epoch",
    )
    .bind(s.task.id.to_string())
    .fetch_one(&mut *c)
    .await
    .map_err(unavailable)?;
    let conversation = s.task.conversation_id.to_string();
    // The same Stop watermark a timer enable captures (timers `watermark`).
    let cut: i64 = sqlx::query_scalar("SELECT COALESCE(max(e.sequence),0) FROM production_stop_boundaries b JOIN events e ON e.id=b.event_id WHERE b.owner_id=? AND b.conversation_id=?")
        .bind(log.owner).bind(&conversation)
        .fetch_one(&mut *c).await.map_err(unavailable)?;
    let cut = recorded_stop_cut.unwrap_or(cut);
    let id = Uuid::new_v4().to_string();
    sqlx::query("INSERT INTO ledger_system_continuations(id,owner_id,conversation_id,task_id,task_epoch,cause,dependency_id,parent_id,hop,stop_cut,due_ms,state,created_by,created_run_id,created_ms,updated_ms) VALUES(?,?,?,?,?,?,?,?,?,?,?,'scheduled',?,?,?,?)")
        .bind(&id).bind(log.owner).bind(&conversation).bind(s.task.id.to_string()).bind(epoch)
        .bind(s.cause.as_str()).bind(s.dependency).bind(&s.parent).bind(s.hop).bind(cut).bind(s.due_ms)
        .bind(log.actor.as_str()).bind(s.run.map(|run| run.to_string())).bind(log.now).bind(log.now)
        .execute(&mut *c).await.map_err(unavailable)?;
    log.append(
        c,
        &conversation,
        "continuation",
        &id,
        0,
        "continuation.system_scheduled",
    )
    .await?;
    let row = sqlx::query("SELECT * FROM ledger_system_continuations WHERE id=?")
        .bind(&id)
        .fetch_one(&mut *c)
        .await
        .map_err(unavailable)?;
    Ok(ref_of_system(&system_continuation(&row)?))
}

/// Close the task's scheduled (not yet admitted) system continuations of
/// `cause` (all of them when `None`). A replaced wait's continuation takes
/// its wait along: the wait is superseded with it, never left without one.
pub(super) async fn replace_scheduled(
    c: &mut Conn,
    log: &Log<'_>,
    task: &LedgerTask,
    why: SystemClosed,
    cause: Option<SystemCause>,
) -> Result<()> {
    let state = match why {
        SystemClosed::Replaced => SystemContinuationState::Superseded,
        _ => SystemContinuationState::Cancelled,
    };
    let closed: Vec<(String, String)> = sqlx::query_as("UPDATE ledger_system_continuations SET state=?,closed=?,deferral=NULL,retry_ms=NULL,updated_ms=? WHERE task_id=? AND owner_id=? AND state='scheduled' AND cause=coalesce(?,cause) RETURNING id,dependency_id")
        .bind(state.as_str()).bind(why.as_str()).bind(log.now).bind(task.id.to_string()).bind(log.owner)
        .bind(cause.map(|c| c.as_str()))
        .fetch_all(&mut *c).await.map_err(unavailable)?;
    for (_, dependency) in &closed {
        sqlx::query("UPDATE ledger_dependencies SET state='superseded',updated_ms=? WHERE id=? AND kind='scheduled_time' AND state='waiting'")
            .bind(log.now).bind(dependency)
            .execute(&mut *c).await.map_err(unavailable)?;
    }
    let ids = closed.into_iter().map(|(id, _)| id);
    let event = match why {
        SystemClosed::Replaced => "continuation.system_replaced",
        _ => "continuation.system_cancelled",
    };
    let conversation = task.conversation_id.to_string();
    for id in ids {
        log.append(c, &conversation, "continuation", &id, 0, event)
            .await?;
    }
    Ok(())
}

/// A closing task (completed or cancelled) cancels its open waits,
/// dependencies and scheduled system continuation.
pub(super) async fn close_waits(c: &mut Conn, log: &Log<'_>, task: &LedgerTask) -> Result<()> {
    sqlx::query("UPDATE ledger_dependencies SET state='cancelled',updated_ms=? WHERE task_id=? AND owner_id=? AND state='waiting'")
        .bind(log.now).bind(task.id.to_string()).bind(log.owner)
        .execute(&mut *c).await.map_err(unavailable)?;
    replace_scheduled(c, log, task, SystemClosed::TaskClosed, None).await
}

/// `task.wait`: replace the task's open wait with a new timed check and
/// schedule its system continuation. An identical open wait is unchanged.
pub(super) async fn task_wait(
    c: &mut Conn,
    ctx: &Ctx<'_>,
    command: &TaskWait,
) -> Result<LedgerReceipt> {
    let (_, run, input) = agent(ctx)?;
    let task = own_task(c, ctx, command.task_id).await?;
    if command.until_ms <= ctx.now || command.until_ms > ctx.now + LEDGER_WAIT_MAX_MS {
        return Err(ResourceError::Conflict("ledger_wait_out_of_range"));
    }
    // The owner turned automatic continuations off here: a wait could never
    // continue the task, so it is refused plainly instead of kept silently.
    let (limits, _) =
        super::system_limits::limits_in(c, &ctx.owner, &task.conversation_id.to_string()).await?;
    if limits.disabled() {
        return Err(ResourceError::Conflict("ledger_system_continuations_off"));
    }
    let mut receipt = ctx.receipt("task.wait");
    let open: Option<(String, i64, String, String)> = sqlx::query_as("SELECT id,until_ms,timezone,description FROM ledger_dependencies WHERE task_id=? AND owner_id=? AND kind='scheduled_time' AND state='waiting'")
        .bind(task.id.to_string()).bind(&ctx.owner)
        .fetch_optional(&mut *c).await.map_err(unavailable)?;
    if let Some((id, until, zone, reason)) = &open {
        let scheduled: Option<sqlx::sqlite::SqliteRow> = sqlx::query(
            "SELECT * FROM ledger_system_continuations WHERE dependency_id=? AND state='scheduled'",
        )
        .bind(id)
        .fetch_optional(&mut *c)
        .await
        .map_err(unavailable)?;
        let same =
            *until == command.until_ms && *zone == command.timezone && *reason == command.reason;
        if let (true, Some(row)) = (same, scheduled) {
            receipt.system_continuation = Some(ref_of_system(&system_continuation(&row)?));
            receipt.note = Some("unchanged".into());
            ctx.link(c, task.id).await?;
            receipt.task = Some(ref_of_task(&task));
            return Ok(receipt);
        }
        // Changed, or the same wait without its continuation (never left
        // without one): a new wait with its own continuation.
        sqlx::query("UPDATE ledger_dependencies SET state='superseded',updated_ms=? WHERE id=?")
            .bind(ctx.now)
            .bind(id)
            .execute(&mut *c)
            .await
            .map_err(unavailable)?;
    }
    // The chain is counted at admission (`system_limits::chain`); the hop
    // recorded here is where the chain stands now.
    let parent = serving(c, &ctx.owner, run, input).await?.map(|(id, _)| id);
    let dependency = Uuid::new_v4().to_string();
    let key = format!("wait:{dependency}");
    let conversation = task.conversation_id.to_string();
    let hop = super::system_limits::chain(c, &ctx.owner, &conversation)
        .await?
        .min(i64::from(LEDGER_SYSTEM_HOP_CEILING));
    sqlx::query("INSERT INTO ledger_dependencies(id,owner_id,conversation_id,task_id,dependency_key,kind,description,until_ms,timezone,state,created_run_id,created_ms,updated_ms) VALUES(?,?,?,?,?,'scheduled_time',?,?,?,'waiting',?,?,?)")
        .bind(&dependency).bind(&ctx.owner).bind(&conversation).bind(task.id.to_string()).bind(&key)
        .bind(&command.reason).bind(command.until_ms).bind(&command.timezone).bind(run.to_string())
        .bind(ctx.now).bind(ctx.now)
        .execute(&mut *c).await.map_err(unavailable)?;
    ctx.log()
        .append(
            c,
            &conversation,
            "task",
            &task.id.to_string(),
            task.revision,
            "task.waiting",
        )
        .await?;
    let scheduled = schedule(
        c,
        ctx,
        Schedule {
            task: &task,
            cause: SystemCause::WaitElapsed,
            dependency: &dependency,
            parent,
            hop,
            due_ms: command.until_ms,
            run: Some(run),
        },
    )
    .await?;
    ctx.link(c, task.id).await?;
    receipt.applied = true;
    receipt.system_continuation = Some(scheduled);
    receipt.task = Some(ref_of_task(&load_task(c, &ctx.owner, task.id.0).await?));
    Ok(receipt)
}

/// `dependency.record`: a typed `task_outcome` or `fact` condition. An
/// identical repeat is unchanged; another condition under the key is a
/// conflict; an edge that closes a cycle of task outcomes is refused.
pub(super) async fn record(
    c: &mut Conn,
    ctx: &Ctx<'_>,
    command: &DependencyRecord,
) -> Result<LedgerReceipt> {
    let (_, run, _) = agent(ctx)?;
    let task = own_task(c, ctx, command.task_id).await?;
    let conversation = task.conversation_id.to_string();
    let mut receipt = ctx.receipt("dependency.record");
    let existing: Option<(String, Option<String>, String)> = sqlx::query_as("SELECT kind,upstream_task_id,description FROM ledger_dependencies WHERE owner_id=? AND task_id=? AND dependency_key=?")
        .bind(&ctx.owner).bind(task.id.to_string()).bind(&command.dependency_key)
        .fetch_optional(&mut *c).await.map_err(unavailable)?;
    if let Some((kind, upstream, description)) = existing {
        if kind != command.dependency_kind.as_str()
            || upstream != command.upstream_task_id.map(|u| u.to_string())
            || description != command.description
        {
            return Err(ResourceError::Conflict("ledger_dependency_key_conflict"));
        }
        ctx.link(c, task.id).await?;
        receipt.note = Some("unchanged".into());
        receipt.task = Some(ref_of_task(&task));
        return Ok(receipt);
    }
    if let Some(upstream) = command.upstream_task_id {
        let upstream = load_task(c, &ctx.owner, upstream.0).await?;
        if upstream.conversation_id != task.conversation_id {
            return Err(ResourceError::NotFound);
        }
        if closes_cycle(c, &ctx.owner, upstream.id, task.id).await? {
            return Err(ResourceError::Conflict("ledger_dependency_cycle"));
        }
    }
    sqlx::query("INSERT INTO ledger_dependencies(id,owner_id,conversation_id,task_id,dependency_key,kind,description,upstream_task_id,state,created_run_id,created_ms,updated_ms) VALUES(?,?,?,?,?,?,?,?,'waiting',?,?,?)")
        .bind(Uuid::new_v4().to_string()).bind(&ctx.owner).bind(&conversation).bind(task.id.to_string())
        .bind(&command.dependency_key).bind(command.dependency_kind.as_str()).bind(&command.description)
        .bind(command.upstream_task_id.map(|u| u.to_string())).bind(run.to_string()).bind(ctx.now).bind(ctx.now)
        .execute(&mut *c).await.map_err(unavailable)?;
    ctx.log()
        .append(
            c,
            &conversation,
            "task",
            &task.id.to_string(),
            task.revision,
            "dependency.recorded",
        )
        .await?;
    ctx.link(c, task.id).await?;
    receipt.applied = true;
    receipt.task = Some(ref_of_task(&task));
    Ok(receipt)
}

/// Whether `upstream` already depends (through task outcomes, any depth)
/// on `task`, so the new edge would let the two keep unblocking each other.
async fn closes_cycle(
    c: &mut Conn,
    owner: &str,
    upstream: LedgerTaskId,
    task: LedgerTaskId,
) -> Result<bool> {
    sqlx::query_scalar("WITH RECURSIVE up(id,depth) AS (SELECT ?1,0 UNION SELECT d.upstream_task_id,up.depth+1 FROM ledger_dependencies d JOIN up ON d.task_id=up.id WHERE d.owner_id=?3 AND d.upstream_task_id IS NOT NULL AND d.state IN ('waiting','satisfied') AND up.depth<64) SELECT EXISTS(SELECT 1 FROM up WHERE id=?2)")
        .bind(upstream.to_string()).bind(task.to_string()).bind(owner)
        .fetch_one(c).await.map_err(unavailable)
}
