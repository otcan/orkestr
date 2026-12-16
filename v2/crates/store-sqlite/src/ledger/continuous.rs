//! Optional, versioned standing-task iterations. Only the existing system
//! supervisor may admit a continuation.
use super::command::Ctx;
use super::goals::LINKED_PAUSE;
use super::rows::{load_task, ref_of_request, ref_of_task};
use super::wait::{agent, schedule_with_log, serving, Schedule};
use super::*;

mod actions;
mod evidence;
mod follow_up;
pub(super) mod fuse;
mod score;
mod view;
pub(super) mod waiting;
pub(super) use follow_up::{admission, decide, render, Admission};
pub(crate) use follow_up::{admitted_is_current, recover, recovery_needed};
pub(super) use view::read;

const BUDGET_EXHAUSTED: &str = "continuous_budget_exhausted";

#[derive(sqlx::FromRow)]
struct Scope {
    conversation_id: String,
    task_id: String,
    revision: i64,
    max_wakes: u8,
    goal_revision: i64,
    done: bool,
    eligible: bool,
}

/// A mandate can be any current owner message checked and cited as the task's
/// source. Eligibility only makes the task a candidate for bounded continuation
/// and grants no authority. Spending, outreach, and credential use stay gated.
fn eligible() -> String {
    let revoked = crate::history_import::timers::input::owner_stopped_after(
        "t.owner_id",
        "t.conversation_id",
        "accepted.sequence",
    );
    format!(
        "json_extract(g.state,'$.status')='active'
         AND json_extract(g.state,'$.owner_authored')=1 AND g.source_failure IS NULL
         AND t.lifecycle='active' AND t.control='enabled'
         AND EXISTS (SELECT 1 FROM ledger_task_goal_links l
           WHERE l.owner_id=g.owner_id AND l.task_id=t.id AND l.goal_id=g.id
             AND ((t.created_by='owner' AND l.set_by='owner')
              OR (t.created_by='agent' AND EXISTS (
               SELECT 1 FROM ledger_work_authority_sources a
               JOIN events accepted ON accepted.message_id=a.message_id
                 AND accepted.owner_id=a.owner_id AND accepted.conversation_id=a.conversation_id
                 AND accepted.kind='message_accepted'
               WHERE a.owner_id=t.owner_id AND a.conversation_id=t.conversation_id
                 AND a.task_id=t.id AND a.goal_id=g.id AND NOT {revoked}
                 AND NOT EXISTS(SELECT 1 FROM owner_input_retirements r WHERE r.message_id=a.message_id)
                 AND NOT EXISTS(SELECT 1 FROM message_revisions r WHERE r.target_message_id=a.message_id)
              ))))"
    )
}

async fn scope(c: &mut Conn, owner: &str, goal: &str) -> Result<Option<Scope>> {
    sqlx::query_as(&format!(
        "SELECT g.conversation_id,p.task_id,p.revision,p.max_wakes,g.revision AS goal_revision,
            COALESCE(json_extract(g.state,'$.status')='done'
              AND json_array_length(g.state,'$.evidence')>0,0) AS done,
            COALESCE(({}) AND NOT ({LINKED_PAUSE}),0) AS eligible
         FROM ledger_continuous_goals p JOIN ledger_goals g ON g.id=p.goal_id AND g.owner_id=p.owner_id
         JOIN ledger_tasks t ON t.id=p.task_id AND t.owner_id=g.owner_id
              AND t.conversation_id=g.conversation_id WHERE p.owner_id=? AND p.goal_id=?",
        eligible()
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

async fn used(c: &mut Conn, owner: &str, goal: &str) -> Result<i64> {
    // Admission spends the goal's allowance, including cancelled or abandoned
    // runs. Policy edits, replacement tasks and fuse resets retain that history.
    sqlx::query_scalar(
        "SELECT count(DISTINCT s.id) FROM ledger_goal_iterations i
         JOIN ledger_system_continuations s ON s.owner_id=i.owner_id
           AND s.id IN (i.planning_id,i.execution_id)
         WHERE i.owner_id=? AND i.goal_id=? AND s.state='admitted'",
    )
    .bind(owner)
    .bind(goal)
    .fetch_one(c)
    .await
    .map_err(unavailable)
}

/// Choices for the owner's bounded follow-up policy. An agent-created task
/// needs a current, independently validated owner mandate for the same goal.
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
         WHERE g.owner_id=? AND g.id=? AND ({}) AND NOT ({LINKED_PAUSE})
         ORDER BY t.number",
        eligible()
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
    let policy = scope(c, owner, &goal)
        .await?
        .filter(|row| row.conversation_id == conversation)
        .ok_or(ResourceError::NotFound)?;
    let task = policy.task(c, owner).await?;
    ctx.enter(c, &conversation).await?;
    let command_digest = crate::digest(&serde_json::to_string(command).map_err(unavailable)?);
    let mut receipt = ctx.receipt("goal.iteration_result");
    receipt.task = Some(ref_of_task(&task));
    let old: Option<(String, String, i64, i64, i64)> = sqlx::query_as(
        "SELECT evidence_id,outcome,policy_revision,goal_revision,task_revision FROM ledger_goal_iterations
         WHERE owner_id=? AND goal_id=? AND result_run_id=?",
    ).bind(owner).bind(&goal).bind(run.to_string()).fetch_optional(&mut *c).await.map_err(unavailable)?;
    if let Some((id, previous, policy_rev, goal_rev, task_rev)) = old {
        let previous = score::Score::decode(&previous)?;
        if (previous.outcome, policy_rev, goal_rev, task_rev)
            != (
                command.outcome,
                command.expected_policy_revision,
                command.expected_goal_revision,
                command.expected_task_revision,
            )
            || previous
                .command_digest
                .as_ref()
                .is_some_and(|digest| digest != &command_digest)
        {
            return Err(ResourceError::Conflict("continuous_result_conflict"));
        }
        receipt.work = Some(evidence::result_ref(
            task.id,
            task_rev,
            id.parse().map_err(unavailable)?,
        ));
        receipt.note = Some("continuous_result_already_recorded".into());
        return Ok(receipt);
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
    let mut prior_hold = None;
    if let Some(hold) = score::active_hold(c, owner, &goal, policy.revision).await? {
        if command.iteration.kind == IterationKind::Unknown {
            prior_hold = Some(score::Score::decode(&hold.outcome)?);
        } else if !score::resume(c, ctx, &conversation, input, &hold).await? {
            return Err(ResourceError::Conflict("continuous_no_progress_held"));
        }
    }
    // A previous decision that is still actionable belongs to its original
    // iteration. A second result must not displace its scheduled work.
    let pending = follow_up::pending(c, owner, &goal, run, input).await?;
    if pending {
        return Err(ResourceError::Conflict("continuous_iteration_pending"));
    }
    let evidence = evidence::for_iteration(c, ctx, command, &task, run, input).await?;
    let log = ctx.log();
    let mut audit = command.iteration.clone();
    if audit.attempted_action.is_none() {
        audit.attempted_action = actions::execution_action(c, owner, &goal, input).await?;
    }
    let mut score =
        score::evaluate(c, &log, &goal, &policy, command.outcome, &audit, evidence).await?;
    score.command_digest = Some(command_digest);
    let already_held = prior_hold.is_some();
    if let Some(held) = prior_hold {
        score.alternate_action = held.alternate_action;
    }
    let (decision_request, hold) = if used(c, owner, &goal).await? >= i64::from(policy.max_wakes) {
        (None, Some(BUDGET_EXHAUSTED))
    } else {
        score::stop(c, &log, &task, evidence, &mut score, already_held).await?
    };
    let decision = score::owner_decision(decision_request.as_ref())?;
    receipt.request = decision_request.as_ref().map(ref_of_request);
    let outcome = serde_json::to_string(&score).map_err(unavailable)?;
    sqlx::query("INSERT INTO ledger_goal_iterations
        (owner_id,conversation_id,goal_id,evidence_id,task_id,policy_revision,goal_revision,task_revision,
         result_run_id,result_input_id,stop_cut,outcome,recorded_ms,decision,recovery_hold) VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?,?,?)")
        .bind(owner).bind(&conversation).bind(&goal).bind(evidence.to_string()).bind(&policy.task_id)
        .bind(policy.revision).bind(policy.goal_revision).bind(task.revision).bind(run.to_string())
        .bind(input.to_string()).bind(cut).bind(outcome).bind(ctx.now).bind(decision).bind(hold)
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
    receipt.work = Some(evidence::result_ref(task.id, task.revision, evidence));
    if let Some(action) = score.automatic_alternate() {
        let decision = follow_up::decide(
            c,
            ctx,
            &ContinuousGoalDecide {
                goal_id: command.goal_id,
                evidence_id: evidence,
                decision: IterationDecision::Continue {
                    action: action.to_owned(),
                    reason:
                        "Two passes left the outcome unchanged. Trying the next authorized action."
                            .into(),
                    alternatives: Vec::new(),
                },
            },
        )
        .await?;
        receipt.system_continuation = decision.system_continuation;
        receipt.note = Some("continuous_alternate_scheduled".into());
        return Ok(receipt);
    }
    receipt.note = Some(hold.unwrap_or("continuous_decision_pending").into());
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
