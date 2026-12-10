use super::*;

pub(in crate::ledger) async fn record_event(
    c: &mut Conn,
    ctx: &Ctx<'_>,
    cmd: &GoalEvent,
) -> Result<LedgerReceipt> {
    let conversation = agent_conversation(ctx)?;
    let stored = goal(c, &ctx.owner, &conversation, cmd.goal_id)
        .await?
        .ok_or(ResourceError::NotFound)?;
    let (event, run_state, recommendation) = match cmd.event_kind {
        GoalEventKind::Completed => (
            "goal.completed_event",
            "succeeded",
            "Review the result against the goal and identify the remaining work.",
        ),
        GoalEventKind::Failed => (
            "goal.failed_event",
            "failed",
            "Review the recorded failure and propose a recovery step.",
        ),
    };
    let key = format!(
        "{event}:{}:{}",
        cmd.run_id,
        cmd.tool_ref.as_deref().unwrap_or("")
    );
    let seen: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM ledger_goal_events WHERE goal_id=? AND source_key=?)",
    )
    .bind(cmd.goal_id.to_string())
    .bind(&key)
    .fetch_one(&mut *c)
    .await
    .map_err(unavailable)?;
    let mut receipt = ctx.receipt("goal.event");
    if seen {
        receipt.note = Some("unchanged".into());
        return Ok(receipt);
    }
    if cmd.tool_ref.is_some() {
        if ctx.caller.run() != Some(cmd.run_id) {
            return Err(ResourceError::Conflict("ledger_goal_tool_run_mismatch"));
        }
    } else {
        let known: Option<String> = sqlx::query_scalar(
            "SELECT state FROM production_runs WHERE owner_id=? AND conversation_id=? AND id=?",
        )
        .bind(&ctx.owner)
        .bind(&conversation)
        .bind(cmd.run_id.to_string())
        .fetch_optional(&mut *c)
        .await
        .map_err(unavailable)?;
        if known.as_deref() != Some(run_state) {
            return Err(ResourceError::Conflict("ledger_goal_run_result_unverified"));
        }
    }
    let previous = stored.failure()?;
    if cmd.event_kind == GoalEventKind::Failed
        && previous
            .as_ref()
            .is_some_and(|failure| failure.reason_code == cmd.reason_code)
    {
        receipt.note = Some("unchanged".into());
        return Ok(receipt);
    }
    let mut state = stored.state()?;
    let failure = match cmd.event_kind {
        GoalEventKind::Failed => {
            if !state.owner_authored
                && !matches!(state.status, GoalStatus::Paused | GoalStatus::Done)
            {
                state.status = GoalStatus::Failed;
            }
            Some(GoalFailure {
                run_id: cmd.run_id,
                tool_ref: cmd.tool_ref.clone(),
                reason_code: cmd.reason_code.clone(),
            })
        }
        GoalEventKind::Completed => {
            let had_failure = previous.is_some();
            let remaining = previous.filter(|failure| failure.tool_ref != cmd.tool_ref);
            if had_failure && remaining.is_none() && state.status == GoalStatus::Failed {
                state.status = GoalStatus::Unknown;
            }
            remaining
        }
    };
    if failure.is_none() || cmd.event_kind == GoalEventKind::Failed {
        state.next_recommendation = Some(recommendation.into());
    }
    state.as_of_ms = Some(ctx.now);
    let revision = save(c, ctx, &stored, &state, failure.as_ref()).await?;
    let fact = serde_json::to_string(cmd).map_err(unavailable)?;
    append(
        c,
        ctx,
        &conversation,
        Some((cmd.goal_id, revision)),
        event,
        Some((&key, &fact)),
    )
    .await?;
    receipt.applied = true;
    Ok(receipt)
}
