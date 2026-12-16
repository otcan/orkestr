use super::*;

mod gate;
mod recovery;
use crate::history_import::timers::input::stop_revoked;
pub(crate) use gate::admitted_is_current;
pub(in crate::ledger) use gate::{admission, Admission};
pub(crate) use recovery::{recover, recovery_needed};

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
    outcome: String,
    decision: Option<String>,
    planning_id: Option<String>,
    recovery_hold: Option<String>,
}

const ITERATION: &str = "SELECT goal_id,evidence_id,task_id,policy_revision,goal_revision,task_revision,
    result_run_id,result_input_id,stop_cut,outcome,decision,planning_id,recovery_hold FROM ledger_goal_iterations";

impl Iteration {
    async fn needs_action_approval(&self, c: &mut Conn, owner: &str, action: &str) -> Result<bool> {
        if score::Score::decode(&self.outcome)?
            .audit
            .authority(action)
            .and_then(ActionAuthority::decision)
            .is_some()
        {
            return Ok(true);
        }
        // The normal owner approval continuation carries authorization for
        // one exact action. Standing follow-ups cannot replay that action.
        Ok(
            actions::owner_decisions(c, owner, &self.goal_id, &self.task_id)
                .await?
                .iter()
                .any(|(asked, _)| same_action(asked, action)),
        )
    }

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
    let stopping = matches!(command.decision, IterationDecision::Stop { .. });
    let completing = matches!(command.decision, IterationDecision::Complete { .. });
    if iteration.recovery_hold.as_deref() == Some(CONTINUOUS_NO_PROGRESS) && !stopping {
        receipt.note = Some(CONTINUOUS_NO_PROGRESS.into());
        return Ok(receipt);
    }
    let mut decision = command.decision.clone();
    let value = serde_json::to_string(&decision).map_err(unavailable)?;
    if let Some(previous) = &iteration.decision {
        let same_timed_wait =
            matches!(
                decision,
                IterationDecision::Wait {
                    dependency_key: None,
                    ..
                }
            ) && serde_json::from_str::<IterationDecision>(previous).is_ok_and(|mut recorded| {
                if let IterationDecision::Wait { dependency_key, .. } = &mut recorded {
                    *dependency_key = None;
                }
                recorded == decision
            });
        if previous == &value || same_timed_wait {
            receipt.note = Some("continuous_decision_already_recorded".into());
            return Ok(receipt);
        }
        return Err(ResourceError::Conflict("continuous_decision_conflict"));
    }
    if iteration.recovery_hold.as_deref() == Some(BUDGET_EXHAUSTED) && !stopping && !completing {
        receipt.note = Some(BUDGET_EXHAUSTED.into());
        return Ok(receipt);
    }
    if iteration
        .recovery_hold
        .as_deref()
        .is_some_and(|hold| {
            !(hold == CONTINUOUS_NO_PROGRESS && stopping
                || hold == BUDGET_EXHAUSTED && (stopping || completing))
        })
        || (!completing && !iteration.current(c, owner, &policy, true).await?)
    {
        return Err(ResourceError::Conflict("continuous_iteration_stale"));
    }
    let mut scheduled_wait = None;
    let continuation = match &mut decision {
        IterationDecision::Continue { action, .. } => {
            if iteration.needs_action_approval(c, owner, action).await? {
                return Err(ResourceError::Conflict(
                    "continuous_exact_approval_required",
                ));
            }
            if actions::gates(c, owner, &goal, &policy.task_id)
                .await?
                .iter()
                .any(|gate| gate.blocks(action))
            {
                return Err(ResourceError::Conflict("continuous_action_gated"));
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
            if policy.task_id != iteration.task_id || policy.revision != iteration.policy_revision {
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
            let (key, scheduled) =
                super::waiting::dependency(c, owner, task.id, dependency_key.as_deref()).await?;
            if dependency_key.is_none() {
                *dependency_key = Some(key);
            }
            scheduled_wait = scheduled;
            None
        }
        IterationDecision::Stop { .. } => {
            receipt.note = Some("continuous_stopped".into());
            None
        }
    };
    sqlx::query(
        "UPDATE ledger_goal_iterations SET decision=?,decision_run_id=?,execution_id=?
        WHERE owner_id=? AND goal_id=? AND evidence_id=? AND decision IS NULL",
    )
    .bind(serde_json::to_string(&decision).map_err(unavailable)?)
    .bind(run.to_string())
    .bind(
        continuation
            .as_ref()
            .map(|value| value.id.to_string())
            .or(scheduled_wait),
    )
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
    reached: Option<&str>,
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
    super::super::disposition_wait::blocked_except(c, owner, task, now, reached).await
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
        return Err(ResourceError::Conflict(BUDGET_EXHAUSTED));
    }
    if held(c, owner, policy, &iteration.goal_id, log.now, None).await?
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

pub(in crate::ledger) async fn render(
    c: &mut Conn,
    owner: &str,
    id: &str,
) -> Result<Option<String>> {
    let row: Option<(String, String, String, Option<String>, bool)> = sqlx::query_as(
        "SELECT i.goal_id,i.evidence_id,coalesce(p.summary,e.reason),i.decision,i.planning_id IS ?2
         FROM ledger_goal_iterations i JOIN ledger_evidence_refs e
           ON e.owner_id=i.owner_id AND e.id=i.evidence_id
         LEFT JOIN ledger_progress_marks p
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
        match decision {
            IterationDecision::Continue { action, reason, .. } =>
                format!("Selected next action: {action}\nReason: {reason}"),
            IterationDecision::Wait { actor, condition, .. } =>
                format!("The recorded wait has reached its trigger: {condition}. Responsible: {actor}. Check the condition and resume the standing task."),
            _ => return Err(ResourceError::Unavailable),
        }
    };
    Ok(Some(format!("Continuous goal {goal}; result evidence {evidence}.\nLast recorded result: {summary}\n{action}")))
}
