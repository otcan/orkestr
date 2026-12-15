use super::*;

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
