//! Completion-time Stop ordering uses runtime sequence numbers, never clocks
//! or the unrelated ledger-event sequence. Old completions without a captured
//! cut can use their authentic run input as a conservative lower watermark.
use super::*;

pub(super) async fn record(
    c: &mut Conn,
    owner: &str,
    task: &LedgerTask,
    revision: i64,
) -> Result<()> {
    sqlx::query(
        "INSERT INTO ledger_goal_completion_fences(owner_id,conversation_id,task_id,task_revision,stop_cut)
         SELECT ?1,?2,?3,?4,COALESCE(max(e.sequence),0)
         FROM production_stop_boundaries b JOIN events e ON e.id=b.event_id
         WHERE b.owner_id=?1 AND b.conversation_id=?2",
    )
    .bind(owner)
    .bind(task.conversation_id.to_string())
    .bind(task.id.to_string())
    .bind(revision)
    .execute(c)
    .await
    .map_err(unavailable)?;
    Ok(())
}

pub(super) async fn cut(c: &mut Conn, owner: &str, task: &LedgerTask) -> Result<Option<i64>> {
    let captured: Option<i64> = sqlx::query_scalar(
        "SELECT stop_cut FROM ledger_goal_completion_fences
         WHERE owner_id=? AND conversation_id=? AND task_id=? AND task_revision=?",
    )
    .bind(owner)
    .bind(task.conversation_id.to_string())
    .bind(task.id.to_string())
    .bind(task.revision)
    .fetch_optional(&mut *c)
    .await
    .map_err(unavailable)?;
    if captured.is_some() {
        return Ok(captured);
    }
    let Some(run) = task.completion.as_ref().and_then(|done| done.run_id) else {
        // Historical owner completions have no trustworthy runtime position.
        // Keep them unreconciled instead of inventing permission to resume.
        return Ok(None);
    };
    // Both sides use this conversation's canonical runtime sequence. A Stop
    // after the input remains effective even if it preceded completion; this
    // conservative fallback cannot revive an earlier stopped run.
    let input_sequence: Option<i64> = sqlx::query_scalar(
        "SELECT m.sequence FROM production_runs r
         JOIN messages m ON m.id=r.message_id AND m.owner_id=r.owner_id
           AND m.conversation_id=r.conversation_id
         WHERE r.id=? AND r.owner_id=? AND r.conversation_id=?",
    )
    .bind(run.to_string())
    .bind(owner)
    .bind(task.conversation_id.to_string())
    .fetch_optional(&mut *c)
    .await
    .map_err(unavailable)?;
    let Some(input_sequence) = input_sequence else {
        return Ok(None);
    };
    let cut = sqlx::query_scalar(
        "SELECT COALESCE(max(e.sequence),0) FROM production_stop_boundaries b
         JOIN events e ON e.id=b.event_id
         WHERE b.owner_id=? AND b.conversation_id=? AND e.sequence<=?",
    )
    .bind(owner)
    .bind(task.conversation_id.to_string())
    .bind(input_sequence)
    .fetch_one(c)
    .await
    .map_err(unavailable)?;
    Ok(Some(cut))
}
