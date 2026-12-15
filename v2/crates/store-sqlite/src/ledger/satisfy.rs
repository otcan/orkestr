//! `dependency.satisfy` (ORK-896): an agent marks one recorded dependency
//! of a task in its own conversation as met, with evidence and its reason.
//! Who satisfied it (actor, run, and the system continuation that run
//! served) is stored with it.
//!
//! When nothing else blocks the task (no other waiting dependency, no open
//! blocking request) and no open continuation already carries it (a
//! pending or queued one, this very turn, or a scheduled one of the same
//! cause), this schedules one system continuation, due now. Loop bounds:
//! the chain counts automatic continuations since the owner's last input or
//! answer (`system_limits::chain`); at the conversation's limit (default 3)
//! the owner gets a `direction` request instead, and one run causes at most
//! `LEDGER_SYSTEM_PER_RUN_MAX` continuations.
use super::command::{blockers, Ctx};
use super::rows::{load_task, ref_of_request, ref_of_task};
use super::system_limits::{chain, limits_in, open_direction};
use super::wait::{agent, own_task, schedule_with_log, serving, Schedule};
use super::*;

pub(super) async fn satisfy(
    c: &mut Conn,
    ctx: &Ctx<'_>,
    command: &DependencySatisfy,
) -> Result<LedgerReceipt> {
    let (_, run, input) = agent(ctx)?;
    let task = own_task(c, ctx, command.task_id).await?;
    let mut receipt = ctx.receipt("dependency.satisfy");
    let row: Option<(String, String, Option<String>, String)> = sqlx::query_as("SELECT id,kind,upstream_task_id,state FROM ledger_dependencies WHERE owner_id=? AND task_id=? AND dependency_key=?")
        .bind(&ctx.owner).bind(task.id.to_string()).bind(&command.dependency_key)
        .fetch_optional(&mut *c).await.map_err(unavailable)?;
    let (dependency, kind, upstream, state) = row.ok_or(ResourceError::NotFound)?;
    if kind == DependencyKind::ScheduledTime.as_str() {
        return Err(ResourceError::Conflict("ledger_dependency_is_wait"));
    }
    match DependencyState::parse(&state).ok_or(ResourceError::Unavailable)? {
        DependencyState::Waiting => {}
        DependencyState::Satisfied => {
            ctx.link(c, task.id).await?;
            receipt.note = Some("already_satisfied".into());
            receipt.task = Some(ref_of_task(&task));
            return Ok(receipt);
        }
        _ => return Err(ResourceError::Conflict("ledger_dependency_closed")),
    }
    let version = match upstream {
        Some(upstream) => {
            let upstream = load_task(
                c,
                &ctx.owner,
                Uuid::parse_str(&upstream).map_err(unavailable)?,
            )
            .await?;
            if upstream.lifecycle != TaskLifecycle::Completed {
                return Err(ResourceError::Conflict("ledger_upstream_not_completed"));
            }
            Some(upstream.revision)
        }
        None => None,
    };
    let caused: i64 = sqlx::query_scalar("SELECT count(*) FROM ledger_system_continuations WHERE owner_id=? AND created_run_id=? AND cause='dependency_satisfied'")
        .bind(&ctx.owner).bind(run.to_string())
        .fetch_one(&mut *c).await.map_err(unavailable)?;
    if caused >= i64::from(LEDGER_SYSTEM_PER_RUN_MAX) {
        return Err(ResourceError::Conflict("ledger_run_budget_spent"));
    }
    let parent = serving(c, &ctx.owner, run, input).await?;
    let evidence = serde_json::to_string(&command.evidence).map_err(unavailable)?;
    sqlx::query("UPDATE ledger_dependencies SET state='satisfied',satisfied_by=?,satisfied_run_id=?,satisfied_system_id=?,satisfied_version=?,evidence=?,satisfied_reason=?,satisfied_ms=?,updated_ms=? WHERE id=? AND state='waiting'")
        .bind(ctx.caller.actor().as_str()).bind(run.to_string()).bind(parent.as_ref().map(|(id, _)| id))
        .bind(version).bind(&evidence).bind(&command.reason).bind(ctx.now).bind(ctx.now).bind(&dependency)
        .execute(&mut *c).await.map_err(unavailable)?;
    let conversation = task.conversation_id.to_string();
    ctx.log()
        .append(
            c,
            &conversation,
            "task",
            &task.id.to_string(),
            task.revision,
            "dependency.satisfied",
        )
        .await?;
    ctx.link(c, task.id).await?;
    receipt.applied = true;
    receipt.task = Some(ref_of_task(&task));
    let continuous =
        super::continuous::waiting::pending(c, &ctx.owner, task.id, &command.dependency_key)
            .await?;
    // Still blocked: the owner's open blocking requests, other dependencies.
    receipt.remaining_blockers = blockers(c, &ctx.owner, task.id, None).await?;
    let waiting: i64 = sqlx::query_scalar("SELECT count(*) FROM ledger_dependencies WHERE task_id=? AND owner_id=? AND state='waiting' AND kind<>'scheduled_time'")
        .bind(task.id.to_string()).bind(&ctx.owner)
        .fetch_one(&mut *c).await.map_err(unavailable)?;
    if continuous.is_none() && (!receipt.remaining_blockers.is_empty() || waiting > 0) {
        receipt.note = Some("still_waiting".into());
        return Ok(receipt);
    }
    // Already carried: this turn continues the task, or an owner/system
    // continuation of it is pending, queued or scheduled and will see it.
    let carried: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM ledger_continuations k WHERE k.task_id=?1 AND k.owner_id=?2 AND (k.state IN ('pending','queued') OR (k.state IN ('carried','started') AND (k.run_id=?3 OR k.message_id=?4)))) OR EXISTS(SELECT 1 FROM ledger_system_continuations s WHERE s.task_id=?1 AND s.owner_id=?2 AND s.state='scheduled' AND s.cause='dependency_satisfied')")
        .bind(task.id.to_string()).bind(&ctx.owner).bind(run.to_string()).bind(input.to_string())
        .fetch_one(&mut *c).await.map_err(unavailable)?;
    if carried && continuous.is_none() {
        receipt.note = Some("carried_by_open_continuation".into());
        return Ok(receipt);
    }
    let (limits, _) = limits_in(c, &ctx.owner, &conversation).await?;
    if limits.disabled() {
        // The owner turned system continuations off here: recorded only.
        receipt.note = Some("system_continuations_off".into());
        return Ok(receipt);
    }
    let hop = chain(c, &ctx.owner, &conversation).await?;
    if continuous.is_none() && hop >= i64::from(limits.max_hops) {
        let step = format!(
            "\"{}\" was met ({})",
            command.dependency_key, command.reason
        );
        let request = open_direction(
            c,
            &ctx.owner,
            &task,
            &dependency,
            &step,
            limits.max_hops,
            Some(run),
            Some(ctx.command_id),
            ctx.now,
        )
        .await?;
        receipt.request = Some(ref_of_request(&request));
        receipt.note = Some("hop_limit_direction_requested".into());
        return Ok(receipt);
    }
    let scheduled = schedule_with_log(
        c,
        &ctx.log(),
        Schedule {
            task: &task,
            cause: SystemCause::DependencySatisfied,
            dependency: &dependency,
            parent: parent.map(|(id, _)| id),
            hop: hop.min(i64::from(LEDGER_SYSTEM_HOP_CEILING)),
            due_ms: ctx.now,
            run: Some(run),
        },
        continuous.as_ref().map(|(_, stop_cut)| *stop_cut),
    )
    .await?;
    if let Some((evidence, _)) = continuous {
        super::continuous::waiting::attach(c, &ctx.owner, &evidence, scheduled.id).await?;
    }
    receipt.system_continuation = Some(scheduled);
    Ok(receipt)
}
