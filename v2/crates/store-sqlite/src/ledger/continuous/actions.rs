use super::*;

/// Prior approvals and refusals stay available as exact, task-scoped facts.
pub(super) async fn owner_decisions(
    c: &mut Conn,
    owner: &str,
    goal: &str,
    task: &str,
) -> Result<Vec<(String, String)>> {
    sqlx::query_as("SELECT coalesce(q.action_summary,json_extract(i.outcome,'$.alternate_action')),q.state
        FROM ledger_goal_iterations i JOIN ledger_requests q ON q.owner_id=i.owner_id
            AND q.id=json_extract(i.decision,'$.request_id') AND q.task_id=i.task_id
        WHERE i.owner_id=? AND i.goal_id=? AND i.task_id=?
            AND q.request_key LIKE 'continuous-no-progress:%'
            AND coalesce(q.action_summary,json_extract(i.outcome,'$.alternate_action')) IS NOT NULL")
        .bind(owner).bind(goal).bind(task).fetch_all(c).await.map_err(unavailable)
}

pub(super) async fn gates(
    c: &mut Conn,
    owner: &str,
    goal: &str,
    task: &str,
) -> Result<Vec<ActionGate>> {
    let goal = WorkSubject::Goal {
        id: LedgerGoalId(goal.parse().map_err(unavailable)?),
    };
    let task = WorkSubject::Task {
        id: LedgerTaskId(task.parse().map_err(unavailable)?),
    };
    let mut gates = super::super::work::effective_fields(c, owner, goal)
        .await?
        .gates;
    gates.extend(
        super::super::work::effective_fields(c, owner, task)
            .await?
            .gates,
    );
    Ok(gates)
}

/// A system-admitted execution already has a scoped action recorded.
pub(super) async fn execution_action(
    c: &mut Conn,
    owner: &str,
    goal: &str,
    input: Uuid,
) -> Result<Option<String>> {
    sqlx::query_scalar(
        "SELECT json_extract(i.decision,'$.action') FROM ledger_goal_iterations i
         JOIN ledger_system_continuations s ON s.id=i.execution_id AND s.owner_id=i.owner_id
         WHERE i.owner_id=? AND i.goal_id=? AND s.message_id=?
           AND json_extract(i.decision,'$.state')='continue'",
    )
    .bind(owner)
    .bind(goal)
    .bind(input.to_string())
    .fetch_optional(c)
    .await
    .map_err(unavailable)
}
