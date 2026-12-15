use super::*;

/// A continuous wait needs an actual trigger. A keyless command can use
/// the existing timed check for this task.
pub(in crate::ledger) async fn dependency(
    c: &mut Conn,
    owner: &str,
    task: LedgerTaskId,
    key: Option<&str>,
) -> Result<(String, Option<String>)> {
    sqlx::query_as(
        "SELECT d.dependency_key,s.id FROM ledger_dependencies d
         LEFT JOIN ledger_system_continuations s ON s.owner_id=d.owner_id
           AND s.dependency_id=d.id AND s.state='scheduled'
         WHERE d.owner_id=?1 AND d.task_id=?2 AND d.state='waiting'
           AND (d.dependency_key=?3 OR (?3 IS NULL AND d.kind='scheduled_time'))
           AND (d.kind<>'scheduled_time' OR s.id IS NOT NULL)",
    )
    .bind(owner)
    .bind(task.to_string())
    .bind(key)
    .fetch_optional(c)
    .await
    .map_err(unavailable)?
    .ok_or(ResourceError::Conflict(
        "continuous_wait_requires_dependency",
    ))
}

/// Connect the canonical dependency wake to the latest wait, with the
/// original authorization and Stop fence. Superseded iterations stay closed.
pub(in crate::ledger) async fn pending(
    c: &mut Conn,
    owner: &str,
    task: LedgerTaskId,
    key: &str,
) -> Result<Option<(String, i64)>> {
    sqlx::query_as(
        "SELECT i.evidence_id,i.stop_cut FROM ledger_goal_iterations i
         WHERE i.owner_id=?1 AND i.task_id=?2 AND i.execution_id IS NULL
           AND json_extract(i.decision,'$.state')='wait'
           AND json_extract(i.decision,'$.dependency_key')=?3
           AND i.rowid=(SELECT max(newer.rowid) FROM ledger_goal_iterations newer
             WHERE newer.owner_id=i.owner_id AND newer.goal_id=i.goal_id)
         ORDER BY i.rowid DESC LIMIT 1",
    )
    .bind(owner)
    .bind(task.to_string())
    .bind(key)
    .fetch_optional(c)
    .await
    .map_err(unavailable)
}

pub(in crate::ledger) async fn attach(
    c: &mut Conn,
    owner: &str,
    evidence: &str,
    continuation: LedgerContinuationId,
) -> Result<()> {
    sqlx::query(
        "UPDATE ledger_goal_iterations SET execution_id=? WHERE owner_id=? AND evidence_id=?",
    )
    .bind(continuation.to_string())
    .bind(owner)
    .bind(evidence)
    .execute(c)
    .await
    .map_err(unavailable)?;
    Ok(())
}
