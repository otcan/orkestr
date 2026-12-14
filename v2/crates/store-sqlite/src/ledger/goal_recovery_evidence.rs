//! Reuse an authenticated completion only while its original scope is current.
//! Runtime completion is a recovery eligibility check, never task evidence.
//! An exact authenticated disposition audit is not a later task mutation.
use super::goal_completion::{ReadySuccessor, DEFERRED, RECONCILED};
use super::*;

pub(super) async fn current(
    c: &mut Conn,
    owner: &str,
    conversation: &str,
    source: LedgerTaskId,
    sequence: i64,
    candidate: Option<&ReadySuccessor>,
    now: i64,
) -> Result<bool> {
    sqlx::query_scalar(
        "SELECT EXISTS(
          SELECT 1 FROM ledger_tasks t
          JOIN ledger_events e ON e.owner_id=t.owner_id AND e.conversation_id=t.conversation_id
            AND e.entity='task' AND e.entity_id=t.id AND e.event='task.completed'
            AND e.entity_revision=t.revision
          JOIN ledger_command_receipts r ON r.owner_id=e.owner_id AND r.command_id=e.command_id
            AND r.kind='task.complete' AND r.created_ms=e.occurred_ms
            AND json_extract(r.receipt,'$.applied')=1
            AND json_extract(r.receipt,'$.event_sequence')=e.sequence
            AND json_extract(r.receipt,'$.task.id')=t.id
            AND json_extract(r.receipt,'$.task.revision')=t.revision
          JOIN ledger_enrollments enrollment ON enrollment.owner_id=e.owner_id
            AND enrollment.conversation_id=e.conversation_id AND enrollment.enrolled_ms<=e.occurred_ms
          WHERE t.owner_id=?1 AND t.conversation_id=?2 AND t.id=?3 AND e.sequence=?4
            AND t.lifecycle='completed'
            AND json_extract(t.completion,'$.completed_ms')=e.occurred_ms
            AND ((e.actor='owner' AND r.scope='owner') OR (
              e.actor='agent' AND e.channel='agent' AND r.scope='agent:'||e.conversation_id
              AND EXISTS(SELECT 1 FROM production_runs run
                JOIN session_bindings binding ON binding.id=run.session_id
                  AND binding.owner_id=run.owner_id AND binding.deep_slot=0
                JOIN ledger_task_runs tr ON tr.task_id=t.id AND tr.owner_id=t.owner_id
                  AND tr.run_id=run.id
                WHERE run.id=json_extract(t.completion,'$.run_id')
                  AND run.owner_id=e.owner_id AND run.conversation_id=e.conversation_id
                  AND run.role='deep' AND run.state='succeeded')
              AND EXISTS(SELECT 1 FROM agent_timer_grants witness
                WHERE witness.owner_id=e.owner_id AND witness.conversation_id=e.conversation_id
                  AND witness.grant_hash IS NOT NULL AND witness.issued_ms<=e.occurred_ms)))
            AND NOT EXISTS(SELECT 1 FROM ledger_events changed
              WHERE changed.owner_id=e.owner_id AND changed.conversation_id=e.conversation_id
                AND changed.entity='task' AND changed.entity_id IN (?3,?5)
                AND changed.sequence>e.sequence
                AND NOT((changed.actor='system' AND changed.channel='system' AND (
                  changed.event IN (?8,?9) OR (
                    changed.event GLOB 'task.work_turn_*'
                    AND coalesce(changed.command_id,'')='work-turn:'||json_extract(t.completion,'$.run_id'))))
                  OR (changed.actor='agent' AND changed.channel='agent'
                    AND changed.event='task.turn_disposition'
                    AND EXISTS(SELECT 1 FROM ledger_command_receipts audit
                      JOIN production_runs audit_run
                        ON audit_run.id=json_extract(audit.receipt,'$.turn_disposition.run_id')
                        AND audit_run.owner_id=changed.owner_id
                        AND audit_run.conversation_id=changed.conversation_id
                      JOIN ledger_tasks audited_task ON audited_task.id=changed.entity_id
                        AND audited_task.owner_id=changed.owner_id
                        AND audited_task.conversation_id=changed.conversation_id
                        AND audited_task.revision=changed.entity_revision
                      JOIN json_each(audit.receipt,'$.turn_disposition.record.tasks') outcome
                      WHERE audit.owner_id=changed.owner_id AND audit.command_id=changed.command_id
                        AND audit.kind='turn.disposition'
                        AND audit.scope='agent:'||changed.conversation_id
                        AND audit.created_ms=changed.occurred_ms
                        AND json_extract(audit.receipt,'$.applied')=1
                        AND json_extract(audit.receipt,'$.event_sequence')>=changed.sequence
                        AND json_extract(audit.receipt,'$.turn_disposition.status')='recorded'
                        AND audit_run.id=json_extract(t.completion,'$.run_id')
                        AND audit_run.role='deep' AND audit_run.state='succeeded'
                        AND audit_run.message_id=json_extract(audit.receipt,'$.turn_disposition.input_message_id')
                        AND audit_run.id=json_extract(audit.receipt,'$.turn_disposition.record.run_id')
                        AND audit_run.message_id=json_extract(audit.receipt,'$.turn_disposition.record.input_message_id')
                        AND json_extract(outcome.value,'$.task_id')=changed.entity_id
                        AND json_extract(outcome.value,'$.expected_revision')=changed.entity_revision))))
            AND NOT EXISTS(SELECT 1 FROM ledger_dependencies d
              WHERE d.owner_id=e.owner_id AND d.conversation_id=e.conversation_id
                AND d.upstream_task_id=t.id AND d.updated_ms>e.occurred_ms)
            AND (?6 IS NULL OR EXISTS(SELECT 1 FROM ledger_goal_events g
              WHERE g.owner_id=e.owner_id AND g.conversation_id=e.conversation_id
                AND g.goal_id=?6 AND g.goal_revision=?7 AND g.occurred_ms<=e.occurred_ms))
            AND NOT EXISTS(SELECT 1 FROM ledger_events claim
              WHERE claim.owner_id=e.owner_id AND claim.conversation_id=e.conversation_id
                AND claim.entity='task' AND claim.entity_id=t.id
                AND claim.actor='system' AND claim.channel='system'
                AND claim.command_id='t32:'||e.sequence||':reconcile'
                AND (claim.event=?8 OR (claim.event=?9 AND claim.occurred_ms>?10))))",
    )
    .bind(owner)
    .bind(conversation)
    .bind(source.to_string())
    .bind(sequence)
    .bind(candidate.map_or(source, |value| value.target).to_string())
    // No candidate permits only source-authenticated readback. The caller
    // cannot schedule from it, and disposition::record rechecks the goal.
    .bind(candidate.map(|value| value.goal.as_str()))
    .bind(candidate.map(|value| value.goal_revision))
    .bind(RECONCILED)
    .bind(DEFERRED)
    .bind(now - 300_000)
    .fetch_one(c)
    .await
    .map_err(unavailable)
}
