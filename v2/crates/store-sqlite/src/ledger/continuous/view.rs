use super::*;

#[derive(sqlx::FromRow)]
struct Latest {
    evidence_id: String,
    summary: String,
    outcome: String,
    recorded_ms: i64,
    decision: Option<String>,
    continuation_id: Option<String>,
    continuation_state: Option<String>,
    closed: Option<String>,
    deferral: Option<String>,
    run_id: Option<String>,
    run_state: Option<String>,
    result_missing: bool,
    request_unpublished: bool,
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
    let count = used(c, owner, &goal).await?;
    let latest: Option<Latest> = sqlx::query_as(
        "SELECT i.evidence_id,p.summary,i.outcome,i.recorded_ms,i.decision,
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
               AND q.task_id=i.task_id AND q.id=json_extract(i.decision,'$.request_id')),0) AS request_unpublished
         FROM ledger_goal_iterations i JOIN ledger_progress_marks p
              ON p.owner_id=i.owner_id AND p.evidence_id=i.evidence_id
         LEFT JOIN ledger_system_continuations s ON s.id=coalesce(i.execution_id,i.planning_id)
         LEFT JOIN ledger_continuations k ON k.id=s.id AND k.owner_id=s.owner_id
         LEFT JOIN reasoning_inbox inbox ON inbox.message_id=s.message_id
         LEFT JOIN production_runs r ON r.id=coalesce(inbox.admitted_run_id,k.run_id)
            AND r.owner_id=i.owner_id AND r.conversation_id=i.conversation_id
            AND r.role='deep' AND r.deep_slot=0
         WHERE i.owner_id=? AND i.goal_id=? ORDER BY i.recorded_ms DESC,i.rowid DESC LIMIT 1",
    )
    .bind(owner)
    .bind(&goal)
    .fetch_optional(&mut *c)
    .await
    .map_err(unavailable)?;
    let hold = if policy.max_wakes == 0 {
        Some("disabled".into())
    } else if !policy.eligible || !goals::enabled(c, owner, &policy.conversation_id).await? {
        Some("standing_work_ineligible".into())
    } else if latest.as_ref().is_some_and(|row| row.result_missing) {
        Some("continuous_execution_result_missing".into())
    } else if count >= i64::from(policy.max_wakes) {
        Some("continuous_budget_exhausted".into())
    } else if super::super::system_limits::limits_in(c, owner, &policy.conversation_id)
        .await?
        .0
        .disabled()
    {
        Some("continuous_conversation_limits_disabled".into())
    } else if follow_up::held(c, owner, &policy, &goal, now).await? {
        Some("continuous_work_waiting".into())
    } else {
        latest.as_ref().and_then(|row| {
            row.recovery_hold
                .clone()
                .or_else(|| row.closed.clone())
                .or_else(|| row.deferral.clone())
        })
    };
    Ok(Some(ContinuousGoalStatus {
        task_id: LedgerTaskId(policy.task_id.parse().map_err(unavailable)?),
        policy_revision: policy.revision,
        max_wakes: policy.max_wakes,
        wakes_used: count.try_into().map_err(unavailable)?,
        hold,
        latest: latest
            .map(|row| -> Result<_> {
                Ok(ContinuousIteration {
                    evidence_id: row.evidence_id.parse().map_err(unavailable)?,
                    result: row.summary,
                    outcome: serde_json::from_str(&row.outcome).map_err(unavailable)?,
                    recorded_ms: row.recorded_ms,
                    decision: row
                        .decision
                        .as_deref()
                        .map(serde_json::from_str)
                        .transpose()
                        .map_err(unavailable)?,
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
