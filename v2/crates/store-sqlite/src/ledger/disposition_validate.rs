use super::*;

pub(super) async fn validate(
    c: &mut Conn,
    owner: &str,
    conversation: &str,
    record: &TurnDispositionRecord,
    now: i64,
) -> Result<()> {
    let affected: Vec<String> = sqlx::query_scalar("SELECT t.task_id FROM ledger_turn_affected_tasks t JOIN ledger_turn_dispositions d ON d.run_id=t.run_id WHERE d.owner_id=? AND t.run_id=?")
        .bind(owner).bind(record.run_id.to_string()).fetch_all(&mut *c).await.map_err(unavailable)?;
    if affected.iter().any(|id| {
        !record
            .tasks
            .iter()
            .any(|task| task.task_id.to_string() == *id)
    }) {
        return Err(ResourceError::Conflict("ledger_turn_tasks_missing"));
    }
    if record.no_change {
        no_change(c, owner, record.run_id).await?;
    }
    for item in &record.tasks {
        validate_task(c, owner, conversation, record.run_id, item, now).await?;
    }
    Ok(())
}

/// A read-only receipt cannot erase canonical work, including taskless work.
/// Use the same check for the current turn and every older turn it repairs.
pub(super) async fn no_change(c: &mut Conn, owner: &str, run: Uuid) -> Result<()> {
    let mutations: i64 = sqlx::query_scalar(
        "SELECT mutation_count FROM ledger_turn_dispositions WHERE owner_id=? AND run_id=?",
    )
    .bind(owner)
    .bind(run.to_string())
    .fetch_one(&mut *c)
    .await
    .map_err(unavailable)?;
    if mutations > 0 {
        return Err(ResourceError::Conflict("ledger_turn_changed"));
    }
    let requests: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM ledger_requests WHERE owner_id=? AND opened_run_id=? AND state IN ('open','response_received'))")
        .bind(owner).bind(run.to_string()).fetch_one(&mut *c).await.map_err(unavailable)?;
    if requests {
        return Err(ResourceError::Conflict("ledger_turn_tasks_missing"));
    }
    Ok(())
}

async fn validate_task(
    c: &mut Conn,
    owner: &str,
    conversation: &str,
    run: Uuid,
    item: &TaskTurnDisposition,
    now: i64,
) -> Result<()> {
    let task = rows::load_task(c, owner, item.task_id.0).await?;
    if task.conversation_id.to_string() != conversation {
        return Err(ResourceError::NotFound);
    }
    command::check_revision(Some(item.expected_revision), task.revision)?;
    if let ResponsibleParty::Agent { conversation_id }
    | ResponsibleParty::Thread { conversation_id } = &item.responsible
    {
        if conversation_id.to_string() != conversation {
            return Err(ResourceError::NotFound);
        }
    }
    if task.control == TaskControl::Paused
        && !matches!(
            item.state,
            TaskWorkState::Paused | TaskWorkState::Unreconciled
        )
    {
        return Err(ResourceError::Conflict("ledger_owner_paused"));
    }
    match item.state {
        TaskWorkState::Completed => {
            if task.lifecycle != TaskLifecycle::Completed
                || task
                    .completion
                    .as_ref()
                    .is_none_or(|done| done.evidence.is_empty())
            {
                return Err(ResourceError::Conflict("ledger_turn_completion_unverified"));
            }
        }
        TaskWorkState::Cancelled if task.lifecycle != TaskLifecycle::Cancelled => {
            return Err(ResourceError::Conflict("ledger_turn_state_mismatch"))
        }
        TaskWorkState::Paused if task.control != TaskControl::Paused => {
            return Err(ResourceError::Conflict("ledger_turn_state_mismatch"))
        }
        TaskWorkState::WorkingInternally => {
            if !matches!(
                task.lifecycle,
                TaskLifecycle::Planned | TaskLifecycle::Active
            ) || task
                .checkpoint
                .as_deref()
                .is_none_or(|v| v.trim().is_empty())
            {
                return Err(ResourceError::Conflict("ledger_turn_checkpoint_missing"));
            }
            if !matches!(
                item.responsible,
                ResponsibleParty::Agent { .. } | ResponsibleParty::Thread { .. }
            ) {
                return Err(ResourceError::Conflict(
                    "ledger_turn_internal_owner_required",
                ));
            }
            if super::disposition_wait::blocked(c, owner, task.id, now).await? {
                return Err(ResourceError::Conflict("ledger_turn_internal_blocked"));
            }
        }
        TaskWorkState::Waiting => {
            if !matches!(
                task.lifecycle,
                TaskLifecycle::Planned | TaskLifecycle::Active
            ) {
                return Err(ResourceError::Conflict("ledger_task_closed"));
            }
            let request_state = super::disposition_wait::validate(
                c,
                owner,
                task.id,
                item.request_id,
                item.dependency_key.as_deref(),
                now,
                Some(run),
            )
            .await?;
            if matches!(request_state.as_deref(), Some("open" | "staged"))
                && item.responsible != ResponsibleParty::Owner
                || request_state.as_deref() == Some("response_received")
                    && !matches!(
                        item.responsible,
                        ResponsibleParty::Agent { .. } | ResponsibleParty::Thread { .. }
                    )
            {
                return Err(ResourceError::Conflict("ledger_turn_wait_owner_mismatch"));
            }
        }
        _ => {}
    }
    if let Some(goal_next) = &item.goal_next {
        super::disposition_goal::validate(
            c,
            owner,
            conversation,
            item.task_id,
            goal_next,
            now,
            run,
        )
        .await?;
    }
    if let Some(id) = item.continuation_id {
        let exists: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM ledger_continuations WHERE owner_id=? AND conversation_id=? AND task_id=? AND id=? AND state IN ('pending','queued','carried','started')) OR EXISTS(SELECT 1 FROM ledger_system_continuations WHERE owner_id=? AND task_id=? AND id=? AND state IN ('scheduled','admitted'))")
            .bind(owner).bind(conversation).bind(task.id.to_string()).bind(id.to_string()).bind(owner).bind(task.id.to_string()).bind(id.to_string())
            .fetch_one(c).await.map_err(unavailable)?;
        if !exists {
            return Err(ResourceError::Conflict("ledger_turn_continuation_missing"));
        }
    }
    Ok(())
}
