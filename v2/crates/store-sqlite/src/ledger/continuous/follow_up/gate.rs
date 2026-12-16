//! Validate a continuous continuation both before queueing and before inference.
use super::*;

#[derive(PartialEq, Eq)]
pub(in crate::ledger) enum Admission {
    Unrelated,
    Ready,
    Stale,
    Held,
}

pub(in crate::ledger) async fn admission(
    c: &mut Conn,
    owner: &str,
    id: &str,
    now: i64,
) -> Result<Admission> {
    let iteration: Option<Iteration> = sqlx::query_as(&format!(
        "{ITERATION} WHERE owner_id=? AND (planning_id=?2 OR execution_id=?2)"
    ))
    .bind(owner)
    .bind(id)
    .fetch_optional(&mut *c)
    .await
    .map_err(unavailable)?;
    let Some(iteration) = iteration else {
        return Ok(Admission::Unrelated);
    };
    check_admission(c, owner, id, now, &iteration, false).await
}

/// A supervisor-admitted intent can still wait behind other inputs. Recheck
/// its exact goal iteration during the window and provider run transactions.
pub(crate) async fn admitted_is_current(
    c: &mut Conn,
    owner: &str,
    conversation: &str,
    message: &str,
    now: i64,
) -> Result<Option<bool>> {
    let id: Option<String> = sqlx::query_scalar(
        "SELECT s.id FROM ledger_system_continuations s
         WHERE s.owner_id=?1 AND s.conversation_id=?2 AND s.message_id=?3 AND s.state='admitted'
           AND EXISTS (SELECT 1 FROM ledger_goal_iterations i WHERE i.owner_id=s.owner_id
             AND (i.planning_id=s.id OR i.execution_id=s.id))",
    )
    .bind(owner)
    .bind(conversation)
    .bind(message)
    .fetch_optional(&mut *c)
    .await
    .map_err(unavailable)?;
    let Some(id) = id else {
        return Ok(None);
    };
    let iteration: Iteration = sqlx::query_as(&format!(
        "{ITERATION} WHERE owner_id=? AND (planning_id=?2 OR execution_id=?2)"
    ))
    .bind(owner)
    .bind(&id)
    .fetch_one(&mut *c)
    .await
    .map_err(unavailable)?;
    let ready = check_admission(c, owner, &id, now, &iteration, true).await? == Admission::Ready;
    let granted = super::super::super::system_gate::granted(c, owner, conversation).await?;
    let timer_pause =
        super::super::super::system_gate::timers_paused(c, owner, conversation, now).await?;
    let limits = super::super::super::system_limits::limits_in(c, owner, conversation)
        .await?
        .0;
    Ok(Some(
        ready
            && granted
            && timer_pause.is_none()
            && !limits.disabled()
            && enrolled(c, owner, conversation).await?,
    ))
}

async fn check_admission(
    c: &mut Conn,
    owner: &str,
    id: &str,
    now: i64,
    iteration: &Iteration,
    already_admitted: bool,
) -> Result<Admission> {
    let policy = scope(c, owner, &iteration.goal_id)
        .await?
        .ok_or(ResourceError::NotFound)?;
    let planning = iteration.planning_id.as_deref() == Some(id);
    let consumed = used(c, owner, &iteration.goal_id).await?;
    let maximum = i64::from(policy.max_wakes);
    let over_budget = if already_admitted {
        consumed > maximum
    } else {
        consumed >= maximum
    };
    // An ordinary scheduled wait advances eligibility_epoch without editing
    // the task revision. A newer continuation supersedes this old action;
    // reaching that wait must never make this action runnable again.
    let dependency: Option<String> = sqlx::query_scalar(
        "SELECT s.dependency_id FROM ledger_system_continuations s JOIN ledger_tasks t
         ON t.id=s.task_id AND t.owner_id=s.owner_id
         WHERE s.id=? AND s.owner_id=? AND s.task_epoch=t.eligibility_epoch",
    )
    .bind(id)
    .bind(owner)
    .fetch_optional(&mut *c)
    .await
    .map_err(unavailable)?;
    if dependency.is_none()
        || !iteration.current(c, owner, &policy, true).await?
        || iteration.recovery_hold.is_some()
        || planning == iteration.decision.is_some()
        || over_budget
    {
        return Ok(Admission::Stale);
    }
    let decision = iteration
        .decision
        .as_deref()
        .map(serde_json::from_str::<IterationDecision>)
        .transpose()
        .map_err(unavailable)?;
    if let Some(IterationDecision::Continue { action, .. }) = &decision {
        if iteration.needs_action_approval(c, owner, action).await?
            || actions::gates(c, owner, &iteration.goal_id, &policy.task_id)
                .await?
                .iter()
                .any(|gate| gate.blocks(action))
        {
            return Ok(Admission::Stale);
        }
    }
    let reached = decision
        .filter(|decision| matches!(decision, IterationDecision::Wait { .. }))
        .and(dependency.as_deref());
    if held(c, owner, &policy, &iteration.goal_id, now, reached).await? {
        return Ok(Admission::Held);
    }
    Ok(Admission::Ready)
}
