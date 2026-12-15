use super::*;
use crate::ledger::system_limits::{insert_direction, Direction};

#[derive(sqlx::FromRow)]
struct Missing {
    goal_id: String,
    evidence_id: String,
    run: String,
    input: String,
    action: Option<String>,
}

async fn missing(c: &mut Conn, owner: &str) -> Result<Vec<Missing>> {
    let revoked = stop_revoked("i.owner_id", "i.conversation_id", "i.stop_cut");
    sqlx::query_as(&format!(
        "SELECT i.goal_id,i.evidence_id,r.id AS run,s.message_id AS input,
           json_extract(i.decision,'$.action') AS action
         FROM ledger_goal_iterations i
         JOIN ledger_continuous_goals p ON p.owner_id=i.owner_id AND p.goal_id=i.goal_id
           AND p.max_wakes>0 AND p.revision=i.policy_revision
         JOIN ledger_goals g ON g.id=i.goal_id AND g.owner_id=i.owner_id AND g.revision=i.goal_revision
         JOIN ledger_tasks t ON t.id=i.task_id AND t.owner_id=i.owner_id
           AND t.id=p.task_id AND t.revision=i.task_revision
         JOIN ledger_goal_settings settings ON settings.owner_id=i.owner_id
           AND settings.conversation_id=i.conversation_id
         JOIN ledger_enrollments enrolled ON enrolled.owner_id=i.owner_id
           AND enrolled.conversation_id=i.conversation_id
         JOIN ledger_system_continuations s ON s.id=i.execution_id AND s.owner_id=i.owner_id
           AND s.task_epoch=t.eligibility_epoch
         JOIN reasoning_inbox q ON q.message_id=s.message_id
         JOIN production_runs r ON r.id=q.admitted_run_id AND r.owner_id=i.owner_id
           AND r.conversation_id=i.conversation_id AND r.role='deep' AND r.deep_slot=0
         WHERE i.owner_id=? AND r.state IN ('succeeded','failed') AND NOT {revoked}
           AND ({ELIGIBLE}) AND NOT ({LINKED_PAUSE})
           AND i.rowid=(SELECT max(last.rowid) FROM ledger_goal_iterations last
             WHERE last.owner_id=i.owner_id AND last.goal_id=i.goal_id)
         ORDER BY i.rowid LIMIT 4"
    )).bind(owner).fetch_all(c).await.map_err(unavailable)
}

pub(crate) async fn recovery_needed(c: &mut Conn, owner: &str) -> Result<bool> {
    let undecided: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM ledger_goal_iterations
         WHERE owner_id=? AND decision IS NULL AND recovery_hold IS NULL)",
    )
    .bind(owner)
    .fetch_one(&mut *c)
    .await
    .map_err(unavailable)?;
    Ok(undecided || !missing(c, owner).await?.is_empty())
}

async fn record_missing(c: &mut Conn, owner: &str, now: i64) -> Result<()> {
    for row in missing(c, owner).await? {
        let policy = scope(c, owner, &row.goal_id)
            .await?
            .ok_or(ResourceError::NotFound)?;
        let iteration = Iteration::lookup(c, owner, &row.goal_id, &row.evidence_id)
            .await?
            .ok_or(ResourceError::NotFound)?;
        if !iteration.current(c, owner, &policy, true).await? {
            continue;
        }
        let task = policy.task(c, owner).await?;
        let log = Log {
            owner,
            actor: LedgerActor::System,
            channel: LedgerChannel::System,
            command_id: &row.run,
            now,
        };
        let evidence = evidence::record_attempt(
            c,
            &log,
            &task,
            row.run.parse().map_err(unavailable)?,
            row.action.as_deref().unwrap_or(&task.title),
        )
        .await?;
        let mut score = score::evaluate(
            c,
            &log,
            &row.goal_id,
            &policy,
            IterationOutcome::Inconclusive,
            &IterationAudit {
                attempted_action: row.action.clone(),
                ..IterationAudit::default()
            },
            evidence,
        )
        .await?;
        let (request, hold) = score::stop(c, &log, &task, evidence, &mut score, false).await?;
        let decision = score::owner_decision(request.as_ref())?;
        sqlx::query("INSERT INTO ledger_goal_iterations
            (owner_id,conversation_id,goal_id,evidence_id,task_id,policy_revision,goal_revision,task_revision,
             result_run_id,result_input_id,stop_cut,outcome,recorded_ms,decision,recovery_hold)
            VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?,?,?)")
            .bind(owner).bind(&policy.conversation_id).bind(&row.goal_id).bind(evidence.to_string())
            .bind(&policy.task_id).bind(iteration.policy_revision).bind(iteration.goal_revision)
            .bind(iteration.task_revision).bind(&row.run).bind(&row.input).bind(iteration.stop_cut)
            .bind(serde_json::to_string(&score).map_err(unavailable)?).bind(now).bind(decision).bind(hold)
            .execute(&mut *c).await.map_err(unavailable)?;
        log.append(
            c,
            &policy.conversation_id,
            "task",
            &policy.task_id,
            task.revision,
            "task.continuous_result_recorded",
        )
        .await?;
    }
    Ok(())
}

pub(crate) async fn recover(c: &mut Conn, owner: &str, now: i64) -> Result<u32> {
    record_missing(c, owner, now).await?;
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
        let outcome = if !iteration.current(c, owner, &policy, true).await? {
            Err(ResourceError::Conflict("continuous_iteration_stale"))
        } else {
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
    ask_after_planning(c, owner, now).await?;
    // A revoked or replaced planning input cannot ask for another action.
    sqlx::query("UPDATE ledger_goal_iterations AS i SET recovery_hold='continuous_planning_ended'
        WHERE i.owner_id=? AND i.planning_id IS NOT NULL AND i.decision IS NULL AND i.recovery_hold IS NULL
          AND EXISTS(SELECT 1 FROM ledger_system_continuations s
             JOIN ledger_tasks t ON t.id=s.task_id AND t.owner_id=s.owner_id
             LEFT JOIN reasoning_inbox q ON q.message_id=s.message_id
             LEFT JOIN production_runs r ON r.id=q.admitted_run_id
             WHERE s.id=i.planning_id AND (s.state IN ('cancelled','superseded') OR q.state='retired'
               OR r.state IN ('cancelled','blocked')
               OR (s.task_epoch<>t.eligibility_epoch AND r.state IN ('succeeded','failed'))))")
        .bind(owner).execute(c).await.map_err(unavailable)?;
    Ok(recovered)
}

async fn ask_after_planning(c: &mut Conn, owner: &str, now: i64) -> Result<()> {
    let ended: Vec<Iteration> = sqlx::query_as(&format!(
        "{ITERATION} i WHERE i.owner_id=? AND i.decision IS NULL AND i.recovery_hold IS NULL
          AND EXISTS(SELECT 1 FROM ledger_system_continuations s
            JOIN ledger_tasks t ON t.id=s.task_id AND t.owner_id=s.owner_id AND t.eligibility_epoch=s.task_epoch
            JOIN reasoning_inbox q ON q.message_id=s.message_id
            JOIN production_runs r ON r.id=q.admitted_run_id AND r.owner_id=i.owner_id AND r.conversation_id=i.conversation_id
            WHERE s.id=i.planning_id AND s.state='admitted' AND r.state IN ('succeeded','failed'))
          ORDER BY i.rowid LIMIT 4"
    )).bind(owner).fetch_all(&mut *c).await.map_err(unavailable)?;
    for iteration in ended {
        let policy = scope(c, owner, &iteration.goal_id)
            .await?
            .ok_or(ResourceError::NotFound)?;
        if !iteration.current(c, owner, &policy, true).await? {
            sqlx::query(
                "UPDATE ledger_goal_iterations SET recovery_hold='continuous_iteration_stale'
                WHERE owner_id=? AND goal_id=? AND evidence_id=?",
            )
            .bind(owner)
            .bind(&iteration.goal_id)
            .bind(&iteration.evidence_id)
            .execute(&mut *c)
            .await
            .map_err(unavailable)?;
            continue;
        }
        let task = policy.task(c, owner).await?;
        let existing: Option<String> = sqlx::query_scalar(
            "SELECT id FROM ledger_requests WHERE owner_id=? AND task_id=? AND blocking=1
               AND state IN ('open','response_received') AND (expires_ms IS NULL OR expires_ms>?)
             ORDER BY number LIMIT 1",
        )
        .bind(owner)
        .bind(&iteration.task_id)
        .bind(now)
        .fetch_optional(&mut *c)
        .await
        .map_err(unavailable)?;
        let request_id = if let Some(id) = existing {
            LedgerRequestId(id.parse().map_err(unavailable)?)
        } else {
            let request_key = format!("continuous-direction:{}", iteration.evidence_id);
            let question = format!("What should “{}” try next?", task.title);
            insert_direction(c, owner, &policy.conversation_id, Some(task.id), &Direction {
                request_key: &request_key,
                question: &question,
                context: "The planning turn could not select a next action after the recorded result.",
                after_answer: "Continue the standing task with the owner's direction.",
                blocking: true,
            }, None, None, now).await?.id
        };
        let decision = serde_json::to_string(&IterationDecision::OwnerRequest { request_id })
            .map_err(unavailable)?;
        sqlx::query("UPDATE ledger_goal_iterations SET decision=? WHERE owner_id=? AND goal_id=? AND evidence_id=?")
            .bind(decision).bind(owner).bind(&iteration.goal_id).bind(&iteration.evidence_id)
            .execute(&mut *c).await.map_err(unavailable)?;
    }
    Ok(())
}
