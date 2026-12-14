use super::command::Ctx;
use super::*;

pub(super) async fn record(
    c: &mut Conn,
    ctx: &Ctx<'_>,
    command: &TurnDispositionRecord,
) -> Result<LedgerReceipt> {
    let Caller::Agent {
        conversation,
        run_id,
        input,
        ..
    } = ctx.caller
    else {
        return Err(ResourceError::Unauthorized);
    };
    if *run_id != command.run_id || *input != command.input_message_id {
        return Err(ResourceError::Conflict("ledger_turn_not_current"));
    }
    let here = conversation.to_string();
    let run = run_id.to_string();
    ctx.enter(c, &here).await?;
    disposition::start(c, &ctx.owner, &here, &run, &input.to_string(), ctx.now).await?;
    let current = disposition::load(c, &ctx.owner, &run)
        .await?
        .ok_or(ResourceError::NotFound)?;
    command::check_revision(Some(command.expected_revision), current.revision)?;
    if !matches!(
        current.status.as_str(),
        "pending" | "recorded" | "unreconciled"
    ) || current.observed_run_state.is_some()
    {
        return Err(ResourceError::Conflict("ledger_turn_closed"));
    }
    super::disposition_validate::validate(c, &ctx.owner, &here, command, ctx.now).await?;
    let pending = super::disposition_wait::publication_pending(c, &ctx.owner, command).await?;
    let reason = command.unreconciled_reason.as_deref().or_else(|| {
        command.tasks.iter().find_map(|task| match &task.goal_next {
            Some(GoalAfterTask::Unreconciled { reason }) => Some(reason.as_str()),
            _ if task.state == TaskWorkState::Unreconciled => Some(task.summary.as_str()),
            _ => None,
        })
    });
    if (reason.is_some() || pending) && !command.reconciles.is_empty() {
        return Err(ResourceError::Conflict("ledger_turn_repair_incomplete"));
    }
    for old in &command.reconciles {
        let prior = disposition::load(c, &ctx.owner, &old.run_id.to_string())
            .await?
            .ok_or(ResourceError::NotFound)?;
        if prior.conversation_id != conversation.0 {
            return Err(ResourceError::NotFound);
        }
        command::check_revision(Some(old.expected_revision), prior.revision)?;
        if prior.status != "unreconciled" {
            return Err(ResourceError::Conflict("ledger_turn_not_unreconciled"));
        }
        let affected: Vec<String> =
            sqlx::query_scalar("SELECT task_id FROM ledger_turn_affected_tasks WHERE run_id=?")
                .bind(old.run_id.to_string())
                .fetch_all(&mut *c)
                .await
                .map_err(unavailable)?;
        if affected
            .iter()
            .any(|id| !command.tasks.iter().any(|t| t.task_id.to_string() == *id))
        {
            return Err(ResourceError::Conflict("ledger_turn_tasks_missing"));
        }
        if command.no_change {
            super::disposition_validate::no_change(c, &ctx.owner, old.run_id).await?;
            if prior
                .record
                .as_ref()
                .is_some_and(|record| !record.no_change)
            {
                return Err(ResourceError::Conflict("ledger_turn_repair_incomplete"));
            }
        }
        sqlx::query("UPDATE ledger_turn_dispositions SET status='reconciled',reconciled_by_run_id=?,revision=revision+1,updated_ms=? WHERE owner_id=? AND run_id=? AND revision=?")
            .bind(&run).bind(ctx.now).bind(&ctx.owner).bind(old.run_id.to_string()).bind(old.expected_revision).execute(&mut *c).await.map_err(unavailable)?;
        disposition::event(
            c,
            &ctx.owner,
            &here,
            &old.run_id.to_string(),
            old.expected_revision + 1,
            "reconciled",
            ctx.now,
        )
        .await?;
    }
    for task in &command.tasks {
        ctx.link(c, task.task_id).await?;
        sqlx::query("INSERT OR IGNORE INTO ledger_turn_affected_tasks(run_id,task_id) VALUES(?,?)")
            .bind(&run)
            .bind(task.task_id.to_string())
            .execute(&mut *c)
            .await
            .map_err(unavailable)?;
        // A task event refreshes existing views; the task revision/lifecycle stays unchanged.
        ctx.log()
            .append(
                c,
                &here,
                "task",
                &task.task_id.to_string(),
                task.expected_revision,
                "task.turn_disposition",
            )
            .await?;
    }
    let raw = serde_json::to_string(command).map_err(unavailable)?;
    if raw.len() > 131_072 {
        return Err(ResourceError::Invalid);
    }
    let status = if reason.is_some() {
        "unreconciled"
    } else if pending {
        "pending"
    } else {
        "recorded"
    };
    let reason = reason.or(pending.then_some("staged_question_awaits_publication"));
    sqlx::query("UPDATE ledger_turn_dispositions SET status=?,record=?,reason=?,recorded_mutation_count=mutation_count,revision=revision+1,updated_ms=? WHERE owner_id=? AND run_id=? AND revision=?")
        .bind(status).bind(raw).bind(reason).bind(ctx.now).bind(&ctx.owner).bind(&run).bind(command.expected_revision)
        .execute(&mut *c).await.map_err(unavailable)?;
    disposition::event(
        c,
        &ctx.owner,
        &here,
        &run,
        command.expected_revision + 1,
        status,
        ctx.now,
    )
    .await?;
    let mut receipt = ctx.receipt("turn.disposition");
    receipt.applied = true;
    receipt.turn_disposition = disposition::load(c, &ctx.owner, &run).await?;
    Ok(receipt)
}
