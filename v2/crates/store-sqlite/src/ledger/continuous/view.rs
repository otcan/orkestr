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
    recovery_hold: Option<String>,
}

pub(in crate::ledger) async fn read(
    c: &mut Conn,
    owner: &str,
    goal: LedgerGoalId,
) -> Result<Option<ContinuousGoalStatus>> {
    let goal = goal.to_string();
    let Some(policy) = scope(c, owner, &goal).await? else {
        return Ok(None);
    };
    let count = used(c, owner, &goal).await?;
    let latest: Option<Latest> = sqlx::query_as(
        "SELECT i.evidence_id,p.summary,i.outcome,i.recorded_ms,i.decision,
          s.id AS continuation_id,coalesce(k.state,s.state) AS continuation_state,s.closed,s.deferral,
          k.run_id,r.state AS run_state,i.recovery_hold
         FROM ledger_goal_iterations i JOIN ledger_progress_marks p
              ON p.owner_id=i.owner_id AND p.evidence_id=i.evidence_id
         LEFT JOIN ledger_system_continuations s ON s.id=coalesce(i.execution_id,i.planning_id)
         LEFT JOIN ledger_continuations k ON k.id=s.id AND k.owner_id=s.owner_id
         LEFT JOIN production_runs r ON r.id=k.run_id AND r.owner_id=i.owner_id AND r.conversation_id=i.conversation_id
         WHERE i.owner_id=? AND i.goal_id=? ORDER BY i.recorded_ms DESC,i.evidence_id DESC LIMIT 1",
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
    } else if count >= i64::from(policy.max_wakes) {
        Some("continuous_budget_exhausted".into())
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
                })
            })
            .transpose()?,
    }))
}
