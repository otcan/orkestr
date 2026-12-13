use super::*;

mod gate;
use crate::history_import::timers::input::stop_revoked;
pub(crate) use gate::admitted_is_current;
pub(in crate::ledger) use gate::{admission, Admission};

#[derive(sqlx::FromRow)]
struct Iteration {
    goal_id: String,
    evidence_id: String,
    task_id: String,
    policy_revision: i64,
    goal_revision: i64,
    task_revision: i64,
    result_run_id: String,
    result_input_id: String,
    stop_cut: i64,
    decision: Option<String>,
    planning_id: Option<String>,
    recovery_hold: Option<String>,
}

const ITERATION: &str = "SELECT goal_id,evidence_id,task_id,policy_revision,goal_revision,task_revision,
    result_run_id,result_input_id,stop_cut,decision,planning_id,recovery_hold FROM ledger_goal_iterations";

impl Iteration {
    async fn lookup(c: &mut Conn, owner: &str, goal: &str, evidence: &str) -> Result<Option<Self>> {
        sqlx::query_as(&format!(
            "{ITERATION} WHERE owner_id=? AND goal_id=? AND evidence_id=?"
        ))
        .bind(owner)
        .bind(goal)
        .bind(evidence)
        .fetch_optional(c)
        .await
        .map_err(unavailable)
    }

    async fn current(
        &self,
        c: &mut Conn,
        owner: &str,
        policy: &Scope,
        check_task_revision: bool,
    ) -> Result<bool> {
        let task = policy.task(c, owner).await?;
        let revoked: bool =
            sqlx::query_scalar(&format!("SELECT {}", stop_revoked("?1", "?2", "?3")))
                .bind(owner)
                .bind(&policy.conversation_id)
                .bind(self.stop_cut)
                .fetch_one(&mut *c)
                .await
                .map_err(unavailable)?;
        Ok(!revoked
            && policy.max_wakes > 0
            && policy.eligible
            && policy.task_id == self.task_id
            && policy.revision == self.policy_revision
            && policy.goal_revision == self.goal_revision
            && (!check_task_revision || task.revision == self.task_revision)
            && goals::enabled(c, owner, &policy.conversation_id).await?)
    }
}

pub(in crate::ledger) async fn pending(
    c: &mut Conn,
    owner: &str,
    goal: &str,
    run: Uuid,
    input: Uuid,
) -> Result<bool> {
    sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM ledger_goal_iterations i
         WHERE i.owner_id=?1 AND i.goal_id=?2 AND (
           (i.decision IS NULL AND i.recovery_hold IS NULL) OR EXISTS (
             SELECT 1 FROM ledger_system_continuations s LEFT JOIN ledger_continuations q ON q.id=s.id
             LEFT JOIN reasoning_inbox inbox ON inbox.message_id=q.message_id
             WHERE s.id IN (i.planning_id,i.execution_id)
               AND (s.state='scheduled' OR (q.state IN ('pending','queued')
                 AND inbox.admitted_run_id IS NOT ?3 AND q.message_id IS NOT ?4)))))")
        .bind(owner).bind(goal).bind(run.to_string()).bind(input.to_string())
        .fetch_one(c).await.map_err(unavailable)
}

pub(in crate::ledger) async fn decide(
    c: &mut Conn,
    ctx: &Ctx<'_>,
    command: &ContinuousGoalDecide,
) -> Result<LedgerReceipt> {
    let (conversation, run, input) = agent(ctx)?;
    let owner = &ctx.owner;
    let goal = command.goal_id.to_string();
    let policy = scope(c, owner, &goal)
        .await?
        .filter(|row| row.conversation_id == conversation)
        .ok_or(ResourceError::NotFound)?;
    ctx.enter(c, &conversation).await?;
    let task = policy.task(c, owner).await?;
    let iteration = Iteration::lookup(c, owner, &goal, &command.evidence_id.to_string())
        .await?
        .ok_or(ResourceError::NotFound)?;
    // Only the result turn or the supervisor-admitted planning continuation
    // can decide. An unrelated turn cannot adopt a pending result.
    let planning_run = if let Some(id) = &iteration.planning_id {
        sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM ledger_system_continuations s
          LEFT JOIN reasoning_inbox i ON i.message_id=s.message_id
          WHERE s.id=? AND s.owner_id=? AND s.state='admitted'
            AND (s.message_id=? OR i.admitted_run_id=?))",
        )
        .bind(id)
        .bind(owner)
        .bind(input.to_string())
        .bind(run.to_string())
        .fetch_one(&mut *c)
        .await
        .map_err(unavailable)?
    } else {
        false
    };
    if !planning_run && iteration.result_run_id != run.to_string() {
        return Err(ResourceError::Unauthorized);
    }
    let mut receipt = ctx.receipt("goal.iteration_decide");
    receipt.task = Some(ref_of_task(&task));
    let value = serde_json::to_string(&command.decision).map_err(unavailable)?;
    if let Some(previous) = &iteration.decision {
        if previous == &value {
            receipt.note = Some("continuous_decision_already_recorded".into());
            return Ok(receipt);
        }
        return Err(ResourceError::Conflict("continuous_decision_conflict"));
    }
    if iteration.recovery_hold.is_some()
        || (!matches!(command.decision, IterationDecision::Complete { .. })
            && !iteration
                .current(
                    c,
                    owner,
                    &policy,
                    !matches!(command.decision, IterationDecision::Wait { .. }),
                )
                .await?)
    {
        return Err(ResourceError::Conflict("continuous_iteration_stale"));
    }
    let continuation =
        match &command.decision {
            IterationDecision::Continue { action, .. } => {
                let previous: bool = sqlx::query_scalar(
                "SELECT EXISTS(SELECT 1 FROM ledger_goal_iterations WHERE owner_id=? AND goal_id=?
                 AND json_extract(decision,'$.state')='continue'
                 AND lower(trim(json_extract(decision,'$.action')))=lower(trim(?)))",
            ).bind(owner).bind(&goal).bind(action).fetch_one(&mut *c).await.map_err(unavailable)?;
                if previous {
                    return Err(ResourceError::Conflict(
                        "continuous_action_already_attempted",
                    ));
                }
                Some(wake(c, &ctx.log(), &policy, &iteration, run, input, false).await?)
            }
            IterationDecision::OwnerRequest { request_id } => {
                super::super::disposition_wait::validate(
                    c,
                    owner,
                    task.id,
                    Some(*request_id),
                    None,
                    ctx.now,
                    Some(run),
                )
                .await?;
                None
            }
            IterationDecision::Complete {
                expected_goal_revision,
            } => {
                if policy.task_id != iteration.task_id
                    || policy.revision != iteration.policy_revision
                {
                    return Err(ResourceError::Conflict("continuous_iteration_stale"));
                }
                super::super::disposition_goal::validate(
                    c,
                    owner,
                    &conversation,
                    task.id,
                    &GoalAfterTask::Completed {
                        goal_id: command.goal_id,
                        expected_goal_revision: *expected_goal_revision,
                    },
                    ctx.now,
                    run,
                )
                .await?;
                None
            }
            IterationDecision::Wait { dependency_key, .. } => {
                super::super::disposition_wait::validate(
                    c,
                    owner,
                    task.id,
                    None,
                    dependency_key.as_deref(),
                    ctx.now,
                    Some(run),
                )
                .await?;
                None
            }
            IterationDecision::Stop { .. } => None,
        };
    sqlx::query(
        "UPDATE ledger_goal_iterations SET decision=?,decision_run_id=?,execution_id=?
        WHERE owner_id=? AND goal_id=? AND evidence_id=? AND decision IS NULL",
    )
    .bind(value)
    .bind(run.to_string())
    .bind(continuation.as_ref().map(|value| value.id.to_string()))
    .bind(owner)
    .bind(&goal)
    .bind(&iteration.evidence_id)
    .execute(&mut *c)
    .await
    .map_err(unavailable)?;
    ctx.link(c, task.id).await?;
    ctx.log()
        .append(
            c,
            &conversation,
            "task",
            &policy.task_id,
            task.revision,
            "task.continuous_decision_recorded",
        )
        .await?;
    receipt.applied = true;
    receipt.system_continuation = continuation;
    Ok(receipt)
}

pub(super) async fn held(
    c: &mut Conn,
    owner: &str,
    policy: &Scope,
    goal: &str,
    now: i64,
) -> Result<bool> {
    let goal_wait: bool = sqlx::query_scalar("SELECT EXISTS(
        SELECT 1 FROM ledger_goal_proposals p JOIN ledger_requests q ON q.id=p.request_id
        WHERE p.goal_id=?1 AND q.owner_id=?2 AND q.blocking=1
          AND q.state IN ('open','response_received') AND (q.expires_ms IS NULL OR q.expires_ms>?3))
        OR EXISTS(SELECT 1 FROM ledger_work_fields WHERE owner_id=?2 AND goal_id=?1
          AND ((json_extract(fields,'$.wait.kind')='conditions' AND json_array_length(fields,'$.wait.conditions')>0)
            OR json_extract(fields,'$.next_check.kind')='date'))")
        .bind(goal).bind(owner).bind(now).fetch_one(&mut *c).await.map_err(unavailable)?;
    if goal_wait {
        return Ok(true);
    }
    let task = LedgerTaskId(policy.task_id.parse().map_err(unavailable)?);
    super::super::disposition_wait::blocked(c, owner, task, now).await
}

async fn wake(
    c: &mut Conn,
    log: &Log<'_>,
    policy: &Scope,
    iteration: &Iteration,
    run: Uuid,
    input: Uuid,
    planning: bool,
) -> Result<SystemContinuationRef> {
    let owner = log.owner;
    let task = policy.task(c, owner).await?;
    if used(c, owner, &iteration.goal_id).await? >= i64::from(policy.max_wakes) {
        return Err(ResourceError::Conflict("continuous_budget_exhausted"));
    }
    if held(c, owner, policy, &iteration.goal_id, log.now).await?
        || super::super::system_limits::limits_in(c, owner, &policy.conversation_id)
            .await?
            .0
            .disabled()
    {
        return Err(ResourceError::Conflict("continuous_wait_or_limits"));
    }
    let existing: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM ledger_system_continuations
        WHERE owner_id=?1 AND (task_id=?2 AND state='scheduled' OR (NOT ?5 AND created_run_id=?3)))
        OR EXISTS(SELECT 1 FROM ledger_continuations q LEFT JOIN reasoning_inbox inbox ON inbox.message_id=q.message_id
                  WHERE q.owner_id=?1 AND q.task_id=?2 AND q.state IN ('pending','queued')
                    AND inbox.admitted_run_id IS NOT ?3 AND q.message_id IS NOT ?4)",
    )
    .bind(owner)
    .bind(&policy.task_id)
    .bind(run.to_string())
    .bind(input.to_string())
    .bind(planning)
    .fetch_one(&mut *c)
    .await
    .map_err(unavailable)?;
    if existing {
        return Err(ResourceError::Conflict("continuous_wake_already_carried"));
    }

    // The durable fact is that Core has a verified iteration result. It
    // reuses the ordinary dependency-backed continuation and admission caps.
    let dependency = Uuid::new_v4().to_string();
    let purpose = if planning { "plan" } else { "next" };
    sqlx::query(
        "INSERT INTO ledger_dependencies
        (id,owner_id,conversation_id,task_id,dependency_key,kind,description,state,satisfied_by,
         satisfied_run_id,satisfied_ms,satisfied_reason,created_ms,updated_ms)
        VALUES(?,?,?,?,?,'fact','The standing task has a recorded iteration result','satisfied',
               'system',?,?,'Core verified the source of the recorded evidence.',?,?)",
    )
    .bind(&dependency)
    .bind(owner)
    .bind(&policy.conversation_id)
    .bind(&policy.task_id)
    .bind(format!("continuous:{purpose}:{}", iteration.evidence_id))
    .bind(run.to_string())
    .bind(log.now)
    .bind(log.now)
    .bind(log.now)
    .execute(&mut *c)
    .await
    .map_err(unavailable)?;
    let parent = serving(c, owner, run, input).await?.map(|(id, _)| id);
    let hop = super::super::system_limits::chain(c, owner, &policy.conversation_id).await?;
    schedule_with_log(
        c,
        log,
        Schedule {
            task: &task,
            cause: SystemCause::DependencySatisfied,
            dependency: &dependency,
            parent,
            hop: hop.min(i64::from(LEDGER_SYSTEM_HOP_CEILING)),
            due_ms: log.now,
            run: Some(run),
        },
        Some(iteration.stop_cut),
    )
    .await
}

pub(crate) async fn recover(c: &mut Conn, owner: &str, now: i64) -> Result<u32> {
    // At most one planning wake per result, and only after its scored run
    // has reached a terminal state. Neither path retries the scored work.
    let waiting: Vec<Iteration> = sqlx::query_as(&format!(
        "{ITERATION} i WHERE i.owner_id=?1 AND i.decision IS NULL AND i.recovery_hold IS NULL
           AND i.planning_id IS NULL AND EXISTS (SELECT 1 FROM production_runs r
             WHERE r.id=i.result_run_id AND r.owner_id=i.owner_id AND r.conversation_id=i.conversation_id
               AND r.state IN ('succeeded','failed','cancelled','blocked'))
           AND NOT EXISTS (SELECT 1 FROM ledger_system_limits lim
             WHERE lim.owner_id=i.owner_id AND lim.conversation_id=i.conversation_id
               AND (lim.per_hour=0 OR lim.per_day=0 OR lim.max_hops=0))
           AND NOT EXISTS (SELECT 1 FROM ledger_system_continuations s WHERE s.owner_id=i.owner_id
             AND s.task_id=i.task_id AND s.state='scheduled')
           AND NOT EXISTS (SELECT 1 FROM ledger_continuations q
             LEFT JOIN reasoning_inbox inbox ON inbox.message_id=q.message_id
             WHERE q.owner_id=i.owner_id AND q.task_id=i.task_id AND q.state IN ('pending','queued')
               AND inbox.admitted_run_id IS NOT i.result_run_id AND q.message_id IS NOT i.result_input_id)
           AND NOT EXISTS (SELECT 1 FROM ledger_dependencies d WHERE d.owner_id=i.owner_id
             AND d.task_id=i.task_id AND d.state='waiting')
           AND NOT EXISTS (SELECT 1 FROM ledger_requests q WHERE q.owner_id=i.owner_id AND q.blocking=1
             AND q.state IN ('open','response_received') AND (q.expires_ms IS NULL OR q.expires_ms>?2)
             AND (q.task_id=i.task_id OR EXISTS (SELECT 1 FROM ledger_goal_proposals p
               WHERE p.goal_id=i.goal_id AND p.request_id=q.id)))
           AND NOT EXISTS (SELECT 1 FROM ledger_work_fields w WHERE w.owner_id=i.owner_id
             AND (w.goal_id=i.goal_id OR w.task_id=i.task_id)
             AND ((json_extract(w.fields,'$.wait.kind')='conditions' AND json_array_length(w.fields,'$.wait.conditions')>0)
               OR json_extract(w.fields,'$.next_check.kind')='date'))
         ORDER BY i.recorded_ms,i.evidence_id LIMIT 4"))
         .bind(owner).bind(now).fetch_all(&mut *c).await.map_err(unavailable)?;
    let mut recovered = 0;
    for iteration in waiting {
        let policy = scope(c, owner, &iteration.goal_id)
            .await?
            .ok_or(ResourceError::NotFound)?;
        let command = format!("continuous:plan:{}", iteration.evidence_id);
        let log = Log {
            owner,
            actor: LedgerActor::System,
            channel: LedgerChannel::System,
            command_id: &command,
            now,
        };
        let outcome = if iteration.current(c, owner, &policy, true).await? {
            wake(
                c,
                &log,
                &policy,
                &iteration,
                iteration.result_run_id.parse().map_err(unavailable)?,
                iteration.result_input_id.parse().map_err(unavailable)?,
                true,
            )
            .await
        } else {
            Err(ResourceError::Conflict("continuous_iteration_stale"))
        };
        let (id, hold) = match outcome {
            Ok(ref_id) => {
                recovered += 1;
                (Some(ref_id.id.to_string()), None)
            }
            Err(ResourceError::Conflict(
                "continuous_wait_or_limits" | "continuous_wake_already_carried",
            )) => continue,
            Err(ResourceError::Conflict(reason)) => (None, Some(reason)),
            Err(error) => return Err(error),
        };
        sqlx::query(
            "UPDATE ledger_goal_iterations SET planning_id=?,recovery_hold=?
            WHERE owner_id=? AND goal_id=? AND evidence_id=?",
        )
        .bind(id)
        .bind(hold)
        .bind(owner)
        .bind(&iteration.goal_id)
        .bind(&iteration.evidence_id)
        .execute(&mut *c)
        .await
        .map_err(unavailable)?;
    }
    // A planning attempt is consumed once. Surface a visible failure on a
    // retired input or a terminal run that produced no decision.
    sqlx::query("UPDATE ledger_goal_iterations AS i SET recovery_hold='continuous_planning_ended'
        WHERE i.owner_id=? AND i.planning_id IS NOT NULL AND i.decision IS NULL AND i.recovery_hold IS NULL
          AND EXISTS(SELECT 1 FROM ledger_system_continuations s
             LEFT JOIN reasoning_inbox q ON q.message_id=s.message_id
             LEFT JOIN production_runs r ON r.id=q.admitted_run_id
             WHERE s.id=i.planning_id AND (s.state IN ('cancelled','superseded') OR q.state='retired'
               OR r.state IN ('succeeded','failed','cancelled','blocked')))")
        .bind(owner).execute(c).await.map_err(unavailable)?;
    Ok(recovered)
}

pub(in crate::ledger) async fn render(
    c: &mut Conn,
    owner: &str,
    id: &str,
) -> Result<Option<String>> {
    let row: Option<(String, String, String, Option<String>, bool)> = sqlx::query_as(
        "SELECT i.goal_id,i.evidence_id,p.summary,i.decision,i.planning_id IS ?2
         FROM ledger_goal_iterations i JOIN ledger_progress_marks p
           ON p.owner_id=i.owner_id AND p.evidence_id=i.evidence_id
         WHERE i.owner_id=?1 AND (i.planning_id=?2 OR i.execution_id=?2)",
    )
    .bind(owner)
    .bind(id)
    .fetch_optional(c)
    .await
    .map_err(unavailable)?;
    let Some((goal, evidence, summary, decision, planning)) = row else {
        return Ok(None);
    };
    let action = if planning {
        "Evaluate up to three distinct options and record one decision with goal-iteration-decide. Do not repeat the underlying task or perform the selected action in this planning turn.".to_owned()
    } else {
        let decision: IterationDecision =
            serde_json::from_str(decision.as_deref().ok_or(ResourceError::Unavailable)?)
                .map_err(unavailable)?;
        let IterationDecision::Continue { action, reason, .. } = decision else {
            return Err(ResourceError::Unavailable);
        };
        format!("Selected next action: {action}\nReason: {reason}")
    };
    Ok(Some(format!("Continuous goal {goal}; result evidence {evidence}.\nLast recorded result: {summary}\n{action}")))
}
