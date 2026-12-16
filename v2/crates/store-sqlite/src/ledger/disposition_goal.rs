use super::*;

pub(super) async fn validate(
    c: &mut Conn,
    owner: &str,
    conversation: &str,
    completed: LedgerTaskId,
    next: &GoalAfterTask,
    now: i64,
    run: Uuid,
) -> Result<()> {
    let (goal_id, expected) = match next {
        GoalAfterTask::RemainingTask {
            goal_id,
            expected_goal_revision,
            ..
        }
        | GoalAfterTask::Waiting {
            goal_id,
            expected_goal_revision,
            ..
        }
        | GoalAfterTask::Completed {
            goal_id,
            expected_goal_revision,
        } => (*goal_id, *expected_goal_revision),
        GoalAfterTask::Unreconciled { .. } => return Ok(()),
    };
    let (revision, raw): (i64, String) = sqlx::query_as(
        "SELECT revision,state FROM ledger_goals WHERE owner_id=? AND conversation_id=? AND id=?",
    )
    .bind(owner)
    .bind(conversation)
    .bind(goal_id.to_string())
    .fetch_optional(&mut *c)
    .await
    .map_err(unavailable)?
    .ok_or(ResourceError::NotFound)?;
    command::check_revision(Some(expected), revision)?;
    let state: GoalState = serde_json::from_str(&raw).map_err(unavailable)?;
    linked(c, owner, completed, goal_id).await?;
    if let GoalAfterTask::Completed { .. } = next {
        if state.status != GoalStatus::Done
            || state
                .objective
                .as_deref()
                .is_none_or(|value| value.trim().is_empty())
            || state.evidence.is_empty()
        {
            return Err(ResourceError::Conflict(
                "ledger_turn_goal_completion_unverified",
            ));
        }
        return Ok(());
    }
    if state.status != GoalStatus::Active {
        return Err(ResourceError::Conflict("ledger_turn_goal_not_active"));
    }
    let (task_id, expected_revision) = match next {
        GoalAfterTask::RemainingTask {
            task_id,
            expected_task_revision,
            ..
        }
        | GoalAfterTask::Waiting {
            task_id,
            expected_task_revision,
            ..
        } => (*task_id, *expected_task_revision),
        _ => unreachable!(),
    };
    let task = rows::load_task(c, owner, task_id.0).await?;
    if task.conversation_id.to_string() != conversation || task_id == completed {
        return Err(ResourceError::NotFound);
    }
    command::check_revision(Some(expected_revision), task.revision)?;
    if !matches!(
        task.lifecycle,
        TaskLifecycle::Planned | TaskLifecycle::Active
    ) || task.control == TaskControl::Paused
    {
        return Err(ResourceError::Conflict("ledger_turn_successor_unavailable"));
    }
    linked(c, owner, task_id, goal_id).await?;
    let gates = work::effective_fields(c, owner, WorkSubject::Goal { id: goal_id })
        .await?
        .gates;
    if matches!(next, GoalAfterTask::RemainingTask { .. })
        && held(c, owner, task_id, task.next_step.as_deref(), &gates, now).await?
    {
        return Err(ResourceError::Conflict("ledger_turn_successor_blocked"));
    }
    if let GoalAfterTask::Waiting {
        request_id,
        dependency_key,
        ..
    } = next
    {
        super::disposition_wait::validate(
            c,
            owner,
            task_id,
            *request_id,
            dependency_key.as_deref(),
            now,
            Some(run),
        )
        .await?;
        // A wait on one task does not settle the rest of the goal. Look for
        // a distinct linked task with a concrete next step and no live hold.
        let candidates: Vec<(String, String)> = sqlx::query_as(
            "SELECT t.id,t.next_step FROM ledger_task_goal_links l
             JOIN ledger_tasks t ON t.id=l.task_id AND t.owner_id=l.owner_id
             WHERE l.owner_id=? AND l.goal_id=? AND t.conversation_id=? AND t.id NOT IN (?,?)
               AND t.lifecycle IN ('planned','active') AND t.control='enabled'
               AND trim(t.next_step)<>'' ORDER BY t.priority DESC,t.number",
        )
        .bind(owner)
        .bind(goal_id.to_string())
        .bind(conversation)
        .bind(completed.to_string())
        .bind(task_id.to_string())
        .fetch_all(&mut *c)
        .await
        .map_err(unavailable)?;
        for (id, action) in candidates {
            if !held(
                c,
                owner,
                LedgerTaskId(id.parse().map_err(unavailable)?),
                Some(&action),
                &gates,
                now,
            )
            .await?
            {
                return Err(ResourceError::Conflict("ledger_turn_goal_work_remaining"));
            }
        }
    }
    Ok(())
}

async fn held(
    c: &mut Conn,
    owner: &str,
    task: LedgerTaskId,
    action: Option<&str>,
    goal_gates: &[ActionGate],
    now: i64,
) -> Result<bool> {
    if disposition_wait::blocked(c, owner, task, now).await? {
        return Ok(true);
    }
    let Some(action) = action else {
        return Ok(false);
    };
    let fields = work::effective_fields(c, owner, WorkSubject::Task { id: task }).await?;
    Ok(goal_gates
        .iter()
        .chain(&fields.gates)
        .any(|gate| gate.blocks(action)))
}

async fn linked(c: &mut Conn, owner: &str, task: LedgerTaskId, goal: LedgerGoalId) -> Result<()> {
    let linked: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM ledger_task_goal_links WHERE owner_id=? AND task_id=? AND goal_id=?)")
        .bind(owner).bind(task.to_string()).bind(goal.to_string()).fetch_one(c).await.map_err(unavailable)?;
    if !linked {
        return Err(ResourceError::Conflict("ledger_turn_goal_link_missing"));
    }
    Ok(())
}
