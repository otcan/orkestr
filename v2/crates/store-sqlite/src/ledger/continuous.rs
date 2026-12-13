//! Optional, versioned standing-task iterations. Only the existing system
//! supervisor may admit a continuation.
use super::command::Ctx;
use super::goals::LINKED_PAUSE;
use super::rows::{load_task, ref_of_task};
use super::wait::{agent, schedule_with_log, serving, Schedule};
use super::*;

mod follow_up;
mod view;
pub(super) use follow_up::{admission, decide, render, Admission};
pub(crate) use follow_up::{admitted_is_current, recover};
pub(super) use view::read;

#[derive(sqlx::FromRow)]
struct Scope {
    conversation_id: String,
    task_id: String,
    revision: i64,
    max_wakes: u8,
    goal_revision: i64,
    eligible: bool,
}

async fn scope(c: &mut Conn, owner: &str, goal: &str) -> Result<Option<Scope>> {
    sqlx::query_as(&format!(
        "SELECT g.conversation_id,p.task_id,p.revision,p.max_wakes,g.revision AS goal_revision,
            COALESCE(json_extract(g.state,'$.status')='active'
             AND json_extract(g.state,'$.owner_authored')=1
             AND NOT ({LINKED_PAUSE})
             AND json_array_length(g.state,'$.blockers')=0
             AND g.source_failure IS NULL AND t.created_by='owner'
             AND t.lifecycle='active' AND t.control='enabled'
             AND EXISTS (SELECT 1 FROM ledger_task_goal_links l
                         WHERE l.owner_id=g.owner_id AND l.task_id=t.id AND l.goal_id=g.id
                         AND l.set_by='owner'),0) AS eligible
         FROM ledger_continuous_goals p JOIN ledger_goals g ON g.id=p.goal_id AND g.owner_id=p.owner_id
         JOIN ledger_tasks t ON t.id=p.task_id AND t.owner_id=g.owner_id
              AND t.conversation_id=g.conversation_id WHERE p.owner_id=? AND p.goal_id=?"
    ))
    .bind(owner)
    .bind(goal)
    .fetch_optional(c)
    .await
    .map_err(unavailable)
}

impl Scope {
    async fn task(&self, c: &mut Conn, owner: &str) -> Result<LedgerTask> {
        load_task(c, owner, self.task_id.parse().map_err(unavailable)?).await
    }
}

/// Authoritative choices for the owner control. Agent-created or paused
/// tasks cannot become the standing authorization for automatic follow-ups.
pub(super) async fn standing_tasks(
    c: &mut Conn,
    owner: &str,
    goal: LedgerGoalId,
) -> Result<Vec<LedgerTaskId>> {
    let ids: Vec<String> = sqlx::query_scalar(&format!(
        "SELECT t.id FROM ledger_goals g
         JOIN ledger_task_goal_links l ON l.owner_id=g.owner_id AND l.goal_id=g.id
         JOIN ledger_tasks t ON t.id=l.task_id AND t.owner_id=g.owner_id
           AND t.conversation_id=g.conversation_id
         WHERE g.owner_id=? AND g.id=? AND l.set_by='owner' AND t.created_by='owner'
           AND t.lifecycle='active' AND t.control='enabled' AND NOT ({LINKED_PAUSE})
         ORDER BY t.number"
    ))
    .bind(owner)
    .bind(goal.to_string())
    .fetch_all(c)
    .await
    .map_err(unavailable)?;
    ids.into_iter()
        .map(|id| id.parse().map(LedgerTaskId).map_err(unavailable))
        .collect()
}

pub(super) async fn configure(
    c: &mut Conn,
    ctx: &Ctx<'_>,
    command: &ContinuousGoalPolicy,
) -> Result<LedgerReceipt> {
    let owner = &ctx.owner;
    let goal = command.goal_id.to_string();
    let task = command.task_id.to_string();
    let (conversation, goal_revision, active): (String, i64, bool) = sqlx::query_as(
        "SELECT conversation_id,revision,COALESCE(json_extract(state,'$.owner_authored')=1
           AND json_extract(state,'$.status')='active' AND source_failure IS NULL,0)
         FROM ledger_goals WHERE id=? AND owner_id=?",
    )
    .bind(&goal)
    .bind(owner)
    .fetch_optional(&mut *c)
    .await
    .map_err(unavailable)?
    .ok_or(ResourceError::NotFound)?;
    ctx.enter(c, &conversation).await?;
    if command.expected_goal_revision != goal_revision {
        return Err(ResourceError::Conflict("continuous_goal_changed"));
    }
    let previous = scope(c, owner, &goal).await?;
    if previous.as_ref().map_or(0, |row| row.revision) != command.expected_policy_revision {
        return Err(ResourceError::Conflict("continuous_policy_changed"));
    }
    if command.max_wakes == 0 {
        if previous.as_ref().is_none_or(|row| row.task_id != task) {
            return Err(ResourceError::NotFound);
        }
    } else {
        let linked = standing_tasks(c, owner, command.goal_id)
            .await?
            .contains(&command.task_id);
        if !active || !linked || !goals::enabled(c, owner, &conversation).await? {
            return Err(ResourceError::Conflict(
                "continuous_goal_requires_standing_task",
            ));
        }
    }
    let mut receipt = ctx.receipt("goal.continuous_policy");
    if previous
        .as_ref()
        .is_some_and(|row| row.max_wakes == command.max_wakes && row.task_id == task)
    {
        return Ok(receipt);
    }
    let rev = command.expected_policy_revision + 1;
    sqlx::query("INSERT INTO ledger_continuous_goals VALUES(?,?,?,?,?,?,?)
        ON CONFLICT(owner_id,goal_id) DO UPDATE SET task_id=excluded.task_id,revision=excluded.revision,
        max_wakes=excluded.max_wakes,updated_ms=excluded.updated_ms")
        .bind(owner).bind(&conversation).bind(&goal).bind(&task).bind(rev)
        .bind(command.max_wakes).bind(ctx.now).execute(&mut *c).await.map_err(unavailable)?;
    ctx.log()
        .append(
            c,
            &conversation,
            "task",
            &task,
            0,
            "task.continuous_policy_changed",
        )
        .await?;
    receipt.applied = true;
    Ok(receipt)
}

pub(super) async fn result(
    c: &mut Conn,
    ctx: &Ctx<'_>,
    command: &ContinuousGoalResult,
) -> Result<LedgerReceipt> {
    let (conversation, run, input) = agent(ctx)?;
    let owner = &ctx.owner;
    let goal = command.goal_id.to_string();
    let evidence = command.evidence_id.to_string();
    let policy = scope(c, owner, &goal)
        .await?
        .filter(|row| row.conversation_id == conversation)
        .ok_or(ResourceError::NotFound)?;
    let task = policy.task(c, owner).await?;
    ctx.enter(c, &conversation).await?;
    let outcome = serde_json::to_string(&command.outcome).map_err(unavailable)?;
    let mut receipt = ctx.receipt("goal.iteration_result");
    receipt.task = Some(ref_of_task(&task));
    let old: Option<(String, String, i64, i64, i64)> = sqlx::query_as(
        "SELECT result_run_id,outcome,policy_revision,goal_revision,task_revision FROM ledger_goal_iterations
         WHERE owner_id=? AND goal_id=? AND evidence_id=?",
    ).bind(owner).bind(&goal).bind(&evidence).fetch_optional(&mut *c).await.map_err(unavailable)?;
    if let Some(old) = old {
        if old
            != (
                run.to_string(),
                outcome,
                command.expected_policy_revision,
                command.expected_goal_revision,
                command.expected_task_revision,
            )
        {
            return Err(ResourceError::Conflict("continuous_result_conflict"));
        }
        receipt.note = Some("continuous_result_already_recorded".into());
        return Ok(receipt);
    }
    // A verified progress mark can be provided by the owner. For unattended
    // work, a reported mark must instead cite a committed checkpoint event
    // for this task and this exact primary run. Neither path verifies the
    // truth of the agent's interpretation of the checkpoint.
    let authorized: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM production_runs r
          JOIN ledger_progress_marks p ON p.owner_id=r.owner_id AND p.conversation_id=r.conversation_id
          JOIN ledger_evidence_refs e ON e.owner_id=p.owner_id AND e.id=p.evidence_id
          WHERE r.id=?1 AND r.owner_id=?2 AND r.conversation_id=?3 AND r.role='deep' AND r.deep_slot=0
           AND p.subject_kind='task' AND p.subject_id=?4 AND p.evidence_id=?5
           AND ((p.verified=1 AND p.occurred_ms>=(SELECT CAST(unixepoch(occurred_at,'subsec')*1000 AS INTEGER) FROM events WHERE id=r.event_id))
             OR (p.kind='checkpoint' AND e.kind='receipt' AND EXISTS (
               SELECT 1 FROM ledger_events k JOIN ledger_events scoped ON scoped.owner_id=k.owner_id
                   AND scoped.conversation_id=k.conversation_id AND scoped.entity_id=k.entity_id
                   AND scoped.entity_revision=k.entity_revision
               WHERE k.owner_id=r.owner_id AND k.conversation_id=r.conversation_id AND k.entity_id=?4
                 AND k.event='task.checkpointed' AND CAST(k.sequence AS TEXT)=e.source_id
                 AND scoped.event='task.work_turn_checkpoint' AND scoped.command_id='work-turn:'||r.id))))",
    ).bind(run.to_string()).bind(owner).bind(&conversation).bind(&policy.task_id)
    .bind(&evidence).fetch_one(&mut *c).await.map_err(unavailable)?;
    if !authorized {
        return Err(ResourceError::Conflict(
            "continuous_result_requires_checkpoint_evidence",
        ));
    }
    if !policy.eligible
        || policy.max_wakes == 0
        || policy.revision != command.expected_policy_revision
        || policy.goal_revision != command.expected_goal_revision
        || task.revision != command.expected_task_revision
    {
        return Err(ResourceError::Conflict("continuous_policy_or_work_changed"));
    }
    let cut = stop_cut(c, owner, &conversation, run).await?;
    // A previous decision that is still actionable belongs to its original
    // iteration. A second result must not displace its scheduled work.
    let pending = follow_up::pending(c, owner, &goal, run, input).await?;
    if pending {
        return Err(ResourceError::Conflict("continuous_iteration_pending"));
    }
    sqlx::query("INSERT INTO ledger_goal_iterations
        (owner_id,conversation_id,goal_id,evidence_id,task_id,policy_revision,goal_revision,task_revision,
         result_run_id,result_input_id,stop_cut,outcome,recorded_ms) VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?)")
        .bind(owner).bind(&conversation).bind(&goal).bind(&evidence).bind(&policy.task_id)
        .bind(policy.revision).bind(policy.goal_revision).bind(task.revision).bind(run.to_string())
        .bind(input.to_string()).bind(cut).bind(outcome).bind(ctx.now)
        .execute(&mut *c).await.map_err(|error| {
            if error.as_database_error().is_some_and(|db| db.is_unique_violation()) {
                ResourceError::Conflict("continuous_iteration_pending")
            } else {
                unavailable(error)
            }
        })?;
    ctx.link(c, task.id).await?;
    ctx.log()
        .append(
            c,
            &conversation,
            "task",
            &policy.task_id,
            task.revision,
            "task.continuous_result_recorded",
        )
        .await?;
    receipt.applied = true;
    receipt.note = Some("continuous_decision_pending".into());
    Ok(receipt)
}

async fn stop_cut(c: &mut Conn, owner: &str, conversation: &str, run: Uuid) -> Result<i64> {
    sqlx::query_scalar(
        "SELECT coalesce(max(e.sequence),0) FROM production_stop_boundaries b
          JOIN events e ON e.id=b.event_id WHERE b.owner_id=? AND b.conversation_id=?
            AND e.sequence <= (SELECT scope_sequence FROM production_runs WHERE id=?)",
    )
    .bind(owner)
    .bind(conversation)
    .bind(run.to_string())
    .fetch_one(c)
    .await
    .map_err(unavailable)
}

async fn used(c: &mut Conn, owner: &str, goal: &str) -> Result<i64> {
    // All admitted continuations count, including abandoned or cancelled
    // runs. Editing the policy therefore cannot reset the lifetime cap.
    sqlx::query_scalar(
        "SELECT count(*) FROM ledger_goal_iterations i
        JOIN ledger_system_continuations s ON s.id IN (i.planning_id,i.execution_id)
        WHERE i.owner_id=? AND i.goal_id=? AND s.state='admitted'",
    )
    .bind(owner)
    .bind(goal)
    .fetch_one(c)
    .await
    .map_err(unavailable)
}
