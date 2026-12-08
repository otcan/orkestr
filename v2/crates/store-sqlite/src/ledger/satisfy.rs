//! `dependency.satisfy` (ORK-896): an agent marks one recorded dependency
//! of a task in its own conversation as met, with evidence and its reason.
//! Who satisfied it (actor, run, and the system continuation that run
//! served) is stored with it.
//!
//! When nothing else blocks the task (no other waiting dependency, no open
//! blocking request) and no open continuation already carries it, this
//! schedules one system continuation, due now. Loop bounds: a turn that
//! serves a system continuation extends its chain by one hop; past
//! `LEDGER_SYSTEM_HOP_MAX` the owner gets a `direction` request instead,
//! and one run causes at most `LEDGER_SYSTEM_PER_RUN_MAX` continuations.
use super::command::{blockers, Ctx};
use super::rows::{load_request, load_task, ref_of_request, ref_of_task};
use super::wait::{agent, own_task, schedule, serving, Schedule};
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
    // Still blocked: the owner's open blocking requests, other dependencies.
    receipt.remaining_blockers = blockers(c, &ctx.owner, task.id, None).await?;
    let waiting: i64 = sqlx::query_scalar("SELECT count(*) FROM ledger_dependencies WHERE task_id=? AND owner_id=? AND state='waiting' AND kind<>'scheduled_time'")
        .bind(task.id.to_string()).bind(&ctx.owner)
        .fetch_one(&mut *c).await.map_err(unavailable)?;
    if !receipt.remaining_blockers.is_empty() || waiting > 0 {
        receipt.note = Some("still_waiting".into());
        return Ok(receipt);
    }
    // Already carried: this turn continues the task, or an owner/system
    // continuation of it is pending or queued and will see the new state.
    let carried: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM ledger_continuations k WHERE k.task_id=?1 AND k.owner_id=?2 AND (k.state IN ('pending','queued') OR (k.state IN ('carried','started') AND (k.run_id=?3 OR k.message_id=?4))))")
        .bind(task.id.to_string()).bind(&ctx.owner).bind(run.to_string()).bind(input.to_string())
        .fetch_one(&mut *c).await.map_err(unavailable)?;
    if carried {
        receipt.note = Some("carried_by_open_continuation".into());
        return Ok(receipt);
    }
    let hop = parent.as_ref().map_or(0, |(_, hop)| hop + 1);
    if hop > i64::from(LEDGER_SYSTEM_HOP_MAX) {
        let request = direction(c, ctx, &task, &dependency, &command.dependency_key, run).await?;
        receipt.request = Some(ref_of_request(&request));
        receipt.note = Some("hop_limit_direction_requested".into());
        return Ok(receipt);
    }
    let scheduled = schedule(
        c,
        ctx,
        Schedule {
            task: &task,
            cause: SystemCause::DependencySatisfied,
            dependency: &dependency,
            parent: parent.map(|(id, _)| id),
            hop,
            due_ms: ctx.now,
            run,
        },
    )
    .await?;
    receipt.system_continuation = Some(scheduled);
    Ok(receipt)
}

/// The owner's Needs-you `direction` request that replaces a continuation
/// past the hop limit. Opened by the system (never by the agent's own
/// authority), blocking, fenced to the satisfying run so the owner's web
/// answer continues the task like any answer (M1).
async fn direction(
    c: &mut Conn,
    ctx: &Ctx<'_>,
    task: &LedgerTask,
    dependency: &str,
    key: &str,
    run: Uuid,
) -> Result<LedgerRequest> {
    let log = Log {
        actor: LedgerActor::System,
        channel: LedgerChannel::System,
        ..ctx.log()
    };
    let request_key = format!("system-hop:{dependency}");
    let existing: Option<String> = sqlx::query_scalar(
        "SELECT id FROM ledger_requests WHERE owner_id=? AND conversation_id=? AND request_key=?",
    )
    .bind(&ctx.owner)
    .bind(task.conversation_id.to_string())
    .bind(&request_key)
    .fetch_optional(&mut *c)
    .await
    .map_err(unavailable)?;
    if let Some(id) = existing {
        return load_request(c, &ctx.owner, Uuid::parse_str(&id).map_err(unavailable)?).await;
    }
    let id = Uuid::new_v4();
    let number = next_number(c, true, &ctx.owner).await?;
    let question = format!(
        "{} was unblocked automatically {} times in a row; the last step was \"{key}\". Should it continue, and how?",
        task.short_ref, LEDGER_SYSTEM_HOP_MAX
    );
    let context = "Automatic continuations stop after this many steps that unblock each other, so they cannot loop. Nothing reserved to you was approved by them.";
    let conversation = task.conversation_id.to_string();
    sqlx::query("INSERT INTO ledger_requests(id,owner_id,conversation_id,task_id,number,request_key,kind,question,context,after_answer,blocking,state,revision,delivery,opened_run_id,created_ms,updated_ms) VALUES(?,?,?,?,?,?,'direction',?,?,?,1,'open',1,'web_only',?,?,?)")
        .bind(id.to_string()).bind(&ctx.owner).bind(&conversation).bind(task.id.to_string())
        .bind(number).bind(&request_key).bind(&question).bind(context)
        .bind("Continue the task as you direct.").bind(run.to_string()).bind(ctx.now).bind(ctx.now)
        .execute(&mut *c).await.map_err(unavailable)?;
    log.append(
        c,
        &conversation,
        "request",
        &id.to_string(),
        1,
        "request.opened",
    )
    .await?;
    load_request(c, &ctx.owner, id).await
}
