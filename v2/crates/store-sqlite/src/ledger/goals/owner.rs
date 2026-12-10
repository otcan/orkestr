use super::*;

pub(in crate::ledger) fn authorize_set(caller: &Caller) -> Result<()> {
    if matches!(
        caller,
        Caller::Owner {
            channel: LedgerChannel::Web,
            source_message: None,
            binding: None,
            ..
        }
    ) {
        Ok(())
    } else {
        Err(ResourceError::Unauthorized)
    }
}

pub(super) async fn check_agent_update(
    c: &mut Conn,
    owner: &str,
    old: &GoalState,
    cmd: &GoalUpdate,
) -> Result<()> {
    if cmd.title.as_ref().is_some_and(|title| title != &old.title)
        || cmd.status.is_some_and(|status| status != old.status)
        || cmd.owner.is_some_and(|owner| owner != old.owner)
    {
        return Err(ResourceError::Conflict("ledger_goal_owner_authored"));
    }
    if let Some(tasks) = &cmd.linked_task_ids {
        let existing = task_ids_for_goal(c, owner, cmd.goal_id).await?;
        if canonical(tasks) != canonical(&existing) {
            return Err(ResourceError::Conflict("ledger_goal_owner_authored"));
        }
    }
    Ok(())
}

pub(in crate::ledger) async fn set(
    c: &mut Conn,
    ctx: &Ctx<'_>,
    cmd: &GoalSet,
) -> Result<LedgerReceipt> {
    let (conversation, editing) = match &cmd.target {
        GoalSetTarget::Create { conversation_id } => (conversation_id.clone(), None),
        GoalSetTarget::Edit {
            goal_id,
            expected_revision,
        } => {
            let conversation: String = sqlx::query_scalar(
                "SELECT conversation_id FROM ledger_goals WHERE id=? AND owner_id=?",
            )
            .bind(goal_id.to_string())
            .bind(&ctx.owner)
            .fetch_optional(&mut *c)
            .await
            .map_err(unavailable)?
            .ok_or(ResourceError::NotFound)?;
            (
                ConversationId(Uuid::parse_str(&conversation).map_err(unavailable)?),
                Some((*goal_id, *expected_revision)),
            )
        }
    };
    super::super::task_center::visible_conversation(c, &ctx.owner, &conversation).await?;
    let conversation = conversation.to_string();
    if !enrolled(c, &ctx.owner, &conversation).await? {
        return Err(ResourceError::Conflict("ledger_not_enrolled"));
    }

    let mut receipt = ctx.receipt("goal.set");
    let order = order::normalize(c, &ctx.owner, &conversation).await?;
    let (id, revision) = if let Some((id, expected_revision)) = editing {
        let stored = goal(c, &ctx.owner, &conversation, id)
            .await?
            .ok_or(ResourceError::NotFound)?;
        super::super::command::check_revision(Some(expected_revision), stored.revision)?;
        let old = stored.state()?;
        let mut state = authored(&cmd.fields, old.clone());
        state.priority =
            Some(order::arrange(c, ctx, &conversation, order, id, cmd.position).await?);
        if state == old && !cmd.tell_thread {
            receipt.note = Some("unchanged".into());
            receipt.goal = Some(GoalRef {
                id,
                revision: stored.revision,
            });
            return Ok(receipt);
        }
        if state.title != old.title || state.objective != old.objective {
            cancel_previous_proposal(c, ctx, id).await?;
        }
        if cmd.tell_thread {
            state.notify_revision = Some(stored.revision + 1);
        }
        state.as_of_ms = Some(ctx.now);
        let failure = stored.failure()?;
        (id, save(c, ctx, &stored, &state, failure.as_ref()).await?)
    } else {
        if order.len() >= GOALS_PER_CONVERSATION {
            return Err(ResourceError::Conflict("ledger_goal_limit"));
        }
        let id = LedgerGoalId(Uuid::new_v4());
        let priority = order::arrange(c, ctx, &conversation, order, id, cmd.position).await?;
        let state = authored(
            &cmd.fields,
            GoalState {
                as_of_ms: Some(ctx.now),
                priority: Some(priority),
                notify_revision: cmd.tell_thread.then_some(1),
                ..Default::default()
            },
        );
        sqlx::query(
            "INSERT INTO ledger_goals(id,owner_id,conversation_id,state,revision,last_actor)
             VALUES(?,?,?,?,1,'owner')",
        )
        .bind(id.to_string())
        .bind(&ctx.owner)
        .bind(&conversation)
        .bind(serde_json::to_string(&state).map_err(unavailable)?)
        .execute(&mut *c)
        .await
        .map_err(unavailable)?;
        (id, 1)
    };
    let notice_key = format!("owner_notice:{revision}");
    let notice = cmd
        .tell_thread
        .then_some((notice_key.as_str(), r#"{"tell_thread":true}"#));
    append(
        c,
        ctx,
        &conversation,
        Some((id, revision)),
        "goal.set",
        notice,
    )
    .await?;
    receipt.applied = true;
    receipt.goal = Some(GoalRef { id, revision });
    Ok(receipt)
}

fn authored(fields: &GoalFields, previous: GoalState) -> GoalState {
    GoalState {
        title: fields.title.clone(),
        objective: Some(fields.objective.clone()),
        status: fields.status,
        owner: GoalOwner::Owner,
        owner_authored: true,
        progress: fields.progress.clone().or(previous.progress),
        next_recommendation: fields.next_step.clone().or(previous.next_recommendation),
        ..previous
    }
}

async fn cancel_previous_proposal(c: &mut Conn, ctx: &Ctx<'_>, id: LedgerGoalId) -> Result<()> {
    let latest = read::LATEST_PROPOSAL;
    let request: Option<String> = sqlx::query_scalar(&format!(
        "SELECT {latest} FROM ledger_goals g WHERE g.id=? AND g.owner_id=?"
    ))
    .bind(id.to_string())
    .bind(&ctx.owner)
    .fetch_one(&mut *c)
    .await
    .map_err(unavailable)?;
    if let Some(request) = request {
        super::super::request::cancel(
            c,
            ctx,
            &RequestCancel {
                request_id: LedgerRequestId(Uuid::parse_str(&request).map_err(unavailable)?),
                reason: Some("Owner edited the goal".into()),
            },
        )
        .await?;
    }
    Ok(())
}
