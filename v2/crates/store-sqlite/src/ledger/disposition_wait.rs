use super::*;

pub(super) async fn blocked(
    c: &mut Conn,
    owner: &str,
    task: LedgerTaskId,
    now: i64,
) -> Result<bool> {
    blocked_except(c, owner, task, now, None).await
}

pub(super) async fn blocked_except(
    c: &mut Conn,
    owner: &str,
    task: LedgerTaskId,
    now: i64,
    reached: Option<&str>,
) -> Result<bool> {
    sqlx::query_scalar("SELECT
        EXISTS(SELECT 1 FROM ledger_requests WHERE owner_id=?1 AND task_id=?2 AND blocking=1 AND state IN ('open','response_received') AND (expires_ms IS NULL OR expires_ms>?3))
        OR EXISTS(SELECT 1 FROM ledger_dependencies WHERE owner_id=?1 AND task_id=?2 AND state='waiting' AND id IS NOT ?4)
        OR EXISTS(SELECT 1 FROM ledger_work_fields WHERE owner_id=?1 AND task_id=?2
          AND (json_array_length(fields,'$.blockers')>0
            OR (json_extract(fields,'$.wait.kind')='conditions' AND json_array_length(fields,'$.wait.conditions')>0)
            OR json_extract(fields,'$.next_check.kind')='date'))")
        .bind(owner).bind(task.to_string()).bind(now).bind(reached).fetch_one(c).await.map_err(unavailable)
}

/// Every supplied reference must still be a live blocker. A valid dependency
/// or structured wait cannot conceal an expired request. Without references,
/// the current revision must contain a blocker, structured condition or review date.
/// A review date is advisory; it neither schedules a timer nor resumes work.
pub(super) async fn validate(
    c: &mut Conn,
    owner: &str,
    task: LedgerTaskId,
    request: Option<LedgerRequestId>,
    dependency: Option<&str>,
    now: i64,
    run: Option<Uuid>,
) -> Result<Option<String>> {
    if request.is_none() && dependency.is_none() {
        let recorded: bool = sqlx::query_scalar("SELECT EXISTS(
          SELECT 1 FROM ledger_work_fields WHERE owner_id=?1 AND task_id=?2
            AND (json_array_length(fields,'$.blockers')>0
              OR (json_extract(fields,'$.wait.kind')='conditions' AND json_array_length(fields,'$.wait.conditions')>0)
              OR json_extract(fields,'$.next_check.kind')='date'))")
            .bind(owner).bind(task.to_string()).fetch_one(&mut *c).await.map_err(unavailable)?;
        if !recorded {
            return Err(ResourceError::Conflict("ledger_turn_wait_unrecorded"));
        }
    }
    let request_state = if let Some(id) = request {
        let state: Option<String> = sqlx::query_scalar("SELECT state FROM ledger_requests WHERE owner_id=? AND task_id=? AND id=? AND blocking=1 AND state IN ('open','response_received') AND (expires_ms IS NULL OR expires_ms>?)")
            .bind(owner).bind(task.to_string()).bind(id.to_string()).bind(now)
            .fetch_optional(&mut *c).await.map_err(unavailable)?;
        let state = match (state, run) {
            (Some(state), _) => state,
            (None, Some(run)) if staged(c, owner, task, id, run, now).await? => "staged".into(),
            _ => return Err(ResourceError::Conflict("ledger_turn_wait_unrecorded")),
        };
        Some(state)
    } else {
        None
    };
    if let Some(key) = dependency {
        let exists: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM ledger_dependencies WHERE owner_id=? AND task_id=? AND dependency_key=? AND state='waiting')")
            .bind(owner).bind(task.to_string()).bind(key).fetch_one(c).await.map_err(unavailable)?;
        if !exists {
            return Err(ResourceError::Conflict("ledger_turn_wait_unrecorded"));
        }
    }
    Ok(request_state)
}

/// A prepared question is not yet an owner blocker. It can only defer this
/// exact active turn's disposition until accepted-source publication commits.
async fn staged(
    c: &mut Conn,
    owner: &str,
    task: LedgerTaskId,
    request: LedgerRequestId,
    run: Uuid,
    now: i64,
) -> Result<bool> {
    sqlx::query_scalar("SELECT EXISTS(
      SELECT 1 FROM ledger_command_receipts r
      JOIN ledger_tasks t ON t.owner_id=r.owner_id AND t.id=?2
      JOIN ledger_task_goal_links l ON l.owner_id=t.owner_id AND l.task_id=t.id
      JOIN ledger_goals g ON g.id=l.goal_id AND g.owner_id=t.owner_id AND g.conversation_id=t.conversation_id
      JOIN production_runs p ON p.id=?4 AND p.owner_id=t.owner_id AND p.conversation_id=t.conversation_id
      WHERE r.owner_id=?1 AND r.scope='agent:'||t.conversation_id AND r.kind='request.stage'
        AND json_extract(r.receipt,'$.applied')=1
        AND json_extract(r.receipt,'$.staged_question.id')=?3
        AND json_extract(r.receipt,'$.staged_question.run_id')=p.id
        AND json_extract(r.receipt,'$.staged_question.draft.task_id')=t.id
        AND json_extract(r.receipt,'$.staged_question.task_revision')=t.revision
        AND json_extract(r.receipt,'$.staged_question.goal_id')=g.id
        AND json_extract(r.receipt,'$.staged_question.goal_revision')=g.revision
        AND json_extract(r.receipt,'$.staged_question.draft.blocking')=1
        AND (json_extract(r.receipt,'$.staged_question.draft.expires_ms') IS NULL
          OR json_extract(r.receipt,'$.staged_question.draft.expires_ms')>?5)
        AND p.role='deep' AND p.deep_slot=0 AND p.state IN ('starting','running')
        AND t.lifecycle IN ('planned','active') AND t.control='enabled'
        AND json_extract(g.state,'$.status')='active'
        AND NOT EXISTS(SELECT 1 FROM ledger_requests q WHERE q.owner_id=t.owner_id
          AND q.conversation_id=t.conversation_id AND (q.id=?3
            OR q.request_key=json_extract(r.receipt,'$.staged_question.draft.request_key')))
    )")
        .bind(owner).bind(task.to_string()).bind(request.to_string()).bind(run.to_string()).bind(now)
        .fetch_one(c).await.map_err(unavailable)
}

/// Called only after full validation, in the same writer transaction.
pub(super) async fn publication_pending(
    c: &mut Conn,
    owner: &str,
    record: &TurnDispositionRecord,
) -> Result<bool> {
    for task in &record.tasks {
        let direct = (task.state == TaskWorkState::Waiting)
            .then_some(task.request_id)
            .flatten();
        let goal = match &task.goal_next {
            Some(GoalAfterTask::Waiting { request_id, .. }) => *request_id,
            _ => None,
        };
        for id in [direct, goal].into_iter().flatten() {
            let present: bool = sqlx::query_scalar(
                "SELECT EXISTS(SELECT 1 FROM ledger_requests WHERE owner_id=? AND id=?)",
            )
            .bind(owner)
            .bind(id.to_string())
            .fetch_one(&mut *c)
            .await
            .map_err(unavailable)?;
            if !present {
                return Ok(true);
            }
        }
    }
    Ok(false)
}
