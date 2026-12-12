use super::*;

pub(super) async fn blocked(
    c: &mut Conn,
    owner: &str,
    task: LedgerTaskId,
    now: i64,
) -> Result<bool> {
    sqlx::query_scalar("SELECT
        EXISTS(SELECT 1 FROM ledger_requests WHERE owner_id=?1 AND task_id=?2 AND blocking=1 AND state IN ('open','response_received') AND (expires_ms IS NULL OR expires_ms>?3))
        OR EXISTS(SELECT 1 FROM ledger_dependencies WHERE owner_id=?1 AND task_id=?2 AND state='waiting')
        OR EXISTS(SELECT 1 FROM ledger_work_fields WHERE owner_id=?1 AND task_id=?2 AND json_extract(fields,'$.wait.kind')='conditions' AND json_array_length(fields,'$.wait.conditions')>0)")
        .bind(owner).bind(task.to_string()).bind(now).fetch_one(c).await.map_err(unavailable)
}

/// Every supplied reference must still be a live blocker. A valid dependency
/// cannot conceal an expired request, nor can a response still need the owner.
pub(super) async fn validate(
    c: &mut Conn,
    owner: &str,
    task: LedgerTaskId,
    request: Option<LedgerRequestId>,
    dependency: Option<&str>,
    now: i64,
) -> Result<Option<String>> {
    if request.is_none() && dependency.is_none() {
        return Err(ResourceError::Conflict("ledger_turn_wait_unrecorded"));
    }
    let request_state = if let Some(id) = request {
        let state: Option<String> = sqlx::query_scalar("SELECT state FROM ledger_requests WHERE owner_id=? AND task_id=? AND id=? AND blocking=1 AND state IN ('open','response_received') AND (expires_ms IS NULL OR expires_ms>?)")
            .bind(owner).bind(task.to_string()).bind(id.to_string()).bind(now)
            .fetch_optional(&mut *c).await.map_err(unavailable)?;
        Some(state.ok_or(ResourceError::Conflict("ledger_turn_wait_unrecorded"))?)
    } else {
        None
    };
    if let Some(key) = dependency {
        let exists: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM ledger_dependencies WHERE owner_id=? AND task_id=? AND dependency_key=? AND state='waiting')")
            .bind(owner).bind(task.to_string()).bind(key).fetch_one(c).await.map_err(unavailable)?;
        if !exists {
            return Err(ResourceError::Conflict("ledger_turn_wait_unrecorded"));
        }
    }
    Ok(request_state)
}
