use super::*;
use crate::ledger::task_wait_label::current_wait;

#[derive(sqlx::FromRow)]
struct Latest {
    evidence_id: String,
    summary: String,
    outcome: String,
    recorded_ms: i64,
    decision: Option<String>,
    source_continuation_id: Option<String>,
    continuation_id: Option<String>,
    continuation_state: Option<String>,
    closed: Option<String>,
    deferral: Option<String>,
    run_id: Option<String>,
    run_state: Option<String>,
    result_missing: bool,
    request_unpublished: bool,
    request_open: bool,
    owner_question: Option<String>,
    wait_open: bool,
    wait_until_ms: Option<i64>,
    recovery_hold: Option<String>,
}

pub(in crate::ledger) async fn read(
    c: &mut Conn,
    owner: &str,
    goal: LedgerGoalId,
    now: i64,
) -> Result<Option<ContinuousGoalStatus>> {
    let goal = goal.to_string();
    let Some(policy) = scope(c, owner, &goal).await? else {
        return Ok(None);
    };
    let wakes_used = used(c, owner, &goal).await?;
    let latest: Option<Latest> = sqlx::query_as(concat!(
        "SELECT i.evidence_id,coalesce(p.summary,e.reason) AS summary,i.outcome,i.recorded_ms,i.decision,
          (SELECT source.id FROM ledger_system_continuations source
           JOIN ledger_goal_iterations previous ON previous.owner_id=i.owner_id
             AND previous.goal_id=i.goal_id AND previous.execution_id=source.id
           WHERE source.owner_id=i.owner_id AND source.conversation_id=i.conversation_id
             AND source.message_id=i.result_input_id AND source.state='admitted'
             AND previous.rowid<i.rowid
           ORDER BY previous.rowid DESC LIMIT 1) AS source_continuation_id,
          s.id AS continuation_id,
          CASE WHEN k.state='queued' AND inbox.admitted_run_id=r.id
                AND r.state IN ('starting','running') THEN 'started'
               ELSE coalesce(k.state,s.state) END AS continuation_state,
          s.closed,s.deferral,
          r.id AS run_id,r.state AS run_state,i.recovery_hold,
          coalesce(i.execution_id=s.id AND r.state IN ('succeeded','failed','cancelled','blocked')
            AND NOT EXISTS (SELECT 1 FROM ledger_goal_iterations next WHERE next.owner_id=i.owner_id
              AND next.goal_id=i.goal_id AND next.result_run_id=r.id),0) AS result_missing,
          coalesce(json_extract(i.decision,'$.state')='owner_request'
            AND NOT EXISTS(SELECT 1 FROM ledger_requests q WHERE q.owner_id=i.owner_id
               AND q.task_id=i.task_id AND q.id=json_extract(i.decision,'$.request_id')),0) AS request_unpublished,
          EXISTS(SELECT 1 FROM ledger_requests q WHERE q.owner_id=i.owner_id AND q.task_id=i.task_id
               AND q.id=json_extract(i.decision,'$.request_id') AND q.state IN ('open','response_received')
               AND (q.expires_ms IS NULL OR q.expires_ms>?3)) AS request_open,
          (SELECT q.question FROM ledger_requests q WHERE q.owner_id=i.owner_id AND q.task_id=i.task_id
               AND q.id=json_extract(i.decision,'$.request_id') AND q.state='open'
               AND (q.expires_ms IS NULL OR q.expires_ms>?3)) AS owner_question,
          coalesce((w.state='waiting' OR s.state='scheduled') AND (", current_wait!(), "),0) AS wait_open,
          w.until_ms AS wait_until_ms
         FROM ledger_goal_iterations i JOIN ledger_evidence_refs e
              ON e.owner_id=i.owner_id AND e.id=i.evidence_id
         LEFT JOIN ledger_progress_marks p
              ON p.owner_id=i.owner_id AND p.evidence_id=i.evidence_id
         LEFT JOIN ledger_dependencies w ON w.owner_id=i.owner_id AND w.task_id=i.task_id
              AND w.dependency_key=json_extract(i.decision,'$.dependency_key')
         LEFT JOIN ledger_system_continuations s ON s.id=coalesce(i.execution_id,i.planning_id)
         LEFT JOIN ledger_continuations k ON k.id=s.id AND k.owner_id=s.owner_id
         LEFT JOIN reasoning_inbox inbox ON inbox.message_id=s.message_id
         LEFT JOIN production_runs r ON r.id=coalesce(inbox.admitted_run_id,k.run_id)
            AND r.owner_id=i.owner_id AND r.conversation_id=i.conversation_id
            AND r.role='deep' AND r.deep_slot=0
         WHERE i.owner_id=?1 AND i.goal_id=?2 AND i.policy_revision=?4
         ORDER BY i.recorded_ms DESC,i.rowid DESC LIMIT 1",
    ))
    .bind(owner)
    .bind(&goal)
    .bind(now)
    .bind(policy.revision)
    .fetch_optional(&mut *c)
    .await
    .map_err(unavailable)?;
    let decision = latest
        .as_ref()
        .and_then(|row| row.decision.as_deref())
        .map(serde_json::from_str::<IterationDecision>)
        .transpose()
        .map_err(unavailable)?;
    let score = latest
        .as_ref()
        .map(|row| score::Score::decode(&row.outcome))
        .transpose()?;
    let mut status_line = None;
    let mut held_alternate = None;
    let mut owner_question = latest.as_ref().and_then(|row| row.owner_question.clone());
    let hold = if policy.max_wakes == 0 {
        Some("disabled".into())
    } else if policy.done {
        status_line = Some("Done. Goal completion is recorded.".into());
        Some("continuous_done".into())
    } else if !policy.eligible || !goals::enabled(c, owner, &policy.conversation_id).await? {
        Some("standing_work_ineligible".into())
    } else if super::super::system_limits::limits_in(c, owner, &policy.conversation_id)
        .await?
        .0
        .disabled()
    {
        Some("continuous_conversation_limits_disabled".into())
    } else if let Some(active) = score::active_hold(c, owner, &goal, policy.revision).await? {
        let active_score = score::Score::decode(&active.outcome)?;
        held_alternate = active_score.alternate_action;
        owner_question = active.question;
        status_line = Some(if active_score.unchanged {
            CONTINUOUS_NO_PROGRESS_LINE.into()
        } else {
            format!(
                "No progress after two attempts. Last tried: {}.",
                active.summary
            )
        });
        Some(CONTINUOUS_NO_PROGRESS.into())
    } else {
        let (reason, line) = outcome(c, owner, &policy, latest.as_ref(), decision.as_ref()).await?;
        status_line = line.or_else(|| {
            Some(if latest.as_ref().is_some_and(|row| row.result_missing) {
                "Unknown".into()
            } else {
                score
                    .as_ref()
                    .map_or("Unknown", score::Score::status)
                    .into()
            })
        });
        if reason.is_none() && wakes_used >= i64::from(policy.max_wakes) {
            status_line = Some("The goal's authorized follow-up allowance is exhausted.".into());
            Some(BUDGET_EXHAUSTED.into())
        } else if reason.is_none() && follow_up::held(c, owner, &policy, &goal, now, None).await? {
            Some("continuous_work_waiting".into())
        } else {
            reason
        }
    };
    Ok(Some(ContinuousGoalStatus {
        task_id: LedgerTaskId(policy.task_id.parse().map_err(unavailable)?),
        policy_revision: policy.revision,
        max_wakes: policy.max_wakes,
        wakes_used: wakes_used.min(i64::from(u32::MAX)) as u32,
        hold,
        status_line,
        owner_question,
        latest: latest
            .zip(score)
            .map(|(row, score)| -> Result<_> {
                Ok(ContinuousIteration {
                    evidence_id: row.evidence_id.parse().map_err(unavailable)?,
                    result: row.summary,
                    outcome: score.outcome,
                    kind: score.audit.kind,
                    verified_outcome_change: score.verified_outcome_change,
                    source_continuation_id: row
                        .source_continuation_id
                        .as_deref()
                        .map(str::parse)
                        .transpose()
                        .map_err(unavailable)?
                        .map(LedgerContinuationId),
                    outcome_metric: score.audit.outcome_metric,
                    priorities: score.audit.priorities,
                    no_progress_passes: score.no_progress_passes,
                    alternate_action: held_alternate.or(score.alternate_action),
                    recorded_ms: row.recorded_ms,
                    decision,
                    continuation_id: row
                        .continuation_id
                        .as_deref()
                        .map(str::parse)
                        .transpose()
                        .map_err(unavailable)?
                        .map(LedgerContinuationId),
                    continuation_state: row.continuation_state,
                    run_id: row
                        .run_id
                        .as_deref()
                        .map(str::parse)
                        .transpose()
                        .map_err(unavailable)?,
                    run_state: row.run_state,
                    request_unpublished: row.request_unpublished,
                })
            })
            .transpose()?,
    }))
}

async fn outcome(
    c: &mut Conn,
    owner: &str,
    policy: &Scope,
    latest: Option<&Latest>,
    decision: Option<&IterationDecision>,
) -> Result<(Option<String>, Option<String>)> {
    let Some(row) = latest else {
        return Ok((None, None));
    };
    if row.recovery_hold.as_deref() == Some("continuous_conversation_hop_limit") {
        return Ok((row.recovery_hold.clone(), Some(
            "Automatic follow-ups reached the conversation’s consecutive-run limit. A new task turn can record the next step.".into(),
        )));
    }
    if matches!(
        row.deferral.as_deref(),
        Some("hourly_limit" | "daily_limit")
    ) {
        return Ok((row.deferral.clone(), Some(
            "Waiting for room under the conversation’s automatic follow-up limit. The supervisor will retry.".into(),
        )));
    }
    if row.continuation_state.as_deref() == Some("scheduled") {
        if let Some(id) = row.continuation_id.as_deref() {
            if let Some(notice) = fuse::notice(c, owner, &policy.conversation_id, id).await? {
                return Ok((Some(fuse::HOLD.into()), Some(notice)));
            }
        }
    }
    let (reason, message) = match decision {
        Some(IterationDecision::Stop { reason }) => (
            "continuous_stopped",
            format!("Stopped: {reason}"),
        ),
        None if row.recovery_hold.as_deref() == Some("continuous_planning_stuck") => (
            "continuous_planning_stuck",
            "Continuous work is stuck. The planning turn ended with no next action.".into(),
        ),
        None if row.recovery_hold.as_deref() == Some(CONTINUOUS_NO_PROGRESS) => (
            CONTINUOUS_NO_PROGRESS,
            format!("No progress after two attempts. No authorized alternate was recorded. Last tried: {}.",
                score::Score::decode(&row.outcome)?.audit.attempted_action.as_deref().unwrap_or(&row.summary)),
        ),
        Some(IterationDecision::Continue { action, .. })
            if score::Score::decode(&row.outcome)?.automatic_alternate() == Some(action.as_str()) =>
        {
            return Ok((None, Some(format!("Two passes without progress. Continuing with {action}."))));
        }
        Some(IterationDecision::OwnerRequest { .. }) if row.request_open || row.request_unpublished => (
            "continuous_needs_owner",
            if row.request_unpublished { "Waiting for the question to appear in the thread." }
            else { "Needs you. Answer the linked question to continue." }.into(),
        ),
        Some(IterationDecision::Wait { actor, condition, .. }) if row.wait_open => {
            let check = row.wait_until_ms.and_then(super::super::brief::date)
                .map_or_else(String::new, |date| format!(" Next check {date}."));
            ("continuous_waiting", format!("Waiting for {actor} · {condition}.{check}"))
        }
        _ if row.recovery_hold.as_deref() == Some(BUDGET_EXHAUSTED) => (
            BUDGET_EXHAUSTED,
            "The goal's authorized follow-up allowance is exhausted.".into(),
        ),
        _ => return Ok((
            if row.result_missing { Some("continuous_execution_result_missing".into()) }
            else { row.recovery_hold.clone().filter(|reason| reason != CONTINUOUS_NO_PROGRESS && reason != "continuous_result_unknown")
                .or_else(|| row.closed.clone()).or_else(|| row.deferral.clone()) },
            None,
        )),
    };
    Ok((Some(reason.into()), Some(message)))
}
