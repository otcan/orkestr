//! Catch up recent, committed agent completions whose reconciliation did
//! not run. The timer supervisor owns the writer transaction. The old run's
//! authority is limited to the exact completion already authenticated by Core.
use super::*;
use crate::history_import::timers::input::stop_revoked;

const RECOVERY_LIMIT: i64 = 8;
const RECOVERY_HORIZON_MS: i64 = 86_400_000;
const RECOVERY_RETRY_MS: i64 = 300_000;

#[derive(sqlx::FromRow)]
pub(super) struct Source {
    sequence: i64,
    occurred_ms: i64,
    run_id: String,
    message_id: String,
    input_sequence: i64,
    receipt: String,
}

impl Source {
    pub(super) fn occurred_ms(&self) -> i64 {
        self.occurred_ms
    }

    pub(super) async fn still_authorized(
        &self,
        c: &mut Conn,
        owner: &str,
        conversation: &str,
        task: &TaskRef,
        candidate: &Candidate,
    ) -> Result<bool> {
        // A newly edited/relinked task, changed goal, replaced dependency, or
        // newer Stop must not acquire authority from an old completion.
        // The original run's closing audit only records what Core observed.
        let revoked = stop_revoked("?1", "?2", "cut.sequence");
        let safe = sqlx::query_scalar(&format!(
            "WITH cut AS (
               SELECT coalesce(max(e.sequence),0) AS sequence
               FROM production_stop_boundaries b JOIN events e ON e.id=b.event_id
               WHERE b.owner_id=?1 AND b.conversation_id=?2 AND e.sequence<?3
             )
             SELECT NOT {revoked}
               AND NOT EXISTS(SELECT 1 FROM ledger_dependencies d
                   WHERE d.owner_id=?1 AND d.conversation_id=?2 AND d.upstream_task_id=?4
                     AND d.updated_ms>?8)
               AND NOT EXISTS(SELECT 1 FROM ledger_events previous
                   JOIN ledger_dependencies d ON d.task_id=previous.entity_id
                     AND d.owner_id=previous.owner_id AND d.upstream_task_id=?4
                   WHERE previous.owner_id=?1 AND previous.conversation_id=?2
                     AND previous.entity='task' AND previous.event='dependency.satisfied'
                     AND previous.command_id GLOB ('t32:'||?9||':*'))
               AND NOT EXISTS(SELECT 1 FROM ledger_events e
                   WHERE e.owner_id=?1 AND e.conversation_id=?2 AND e.entity='task'
                     AND e.entity_id IN (?4,?5) AND e.sequence>?9
                     AND NOT (e.actor='system' AND e.channel='system' AND (
                       e.event IN ('task.goal_completion_reconciled','task.goal_completion_deferred') OR (
                         e.event GLOB 'task.work_turn_*'
                         AND coalesce(e.command_id,'')='work-turn:'||?10))))
               AND EXISTS(SELECT 1 FROM ledger_goal_events g
                   WHERE g.owner_id=?1 AND g.conversation_id=?2 AND g.goal_id=?6
                     AND g.goal_revision=?7 AND g.occurred_ms<?8)
             FROM cut"
        ))
        .bind(owner)
        .bind(conversation)
        .bind(self.input_sequence)
        .bind(task.id.to_string())
        .bind(&candidate.target)
        .bind(&candidate.goal)
        .bind(candidate.goal_revision)
        .bind(self.occurred_ms)
        .bind(self.sequence)
        .bind(&self.run_id)
        .fetch_one(c)
        .await
        .map_err(unavailable)?;
        Ok(safe)
    }
}

pub(crate) async fn recover(
    c: &mut Transaction<'_, Sqlite>,
    owner: &OwnerId,
    conversation: &ConversationId,
    now: i64,
) -> Result<()> {
    let owner_key = owner.to_string();
    let conversation_key = conversation.to_string();
    if !enrolled(c, &owner_key, &conversation_key).await? {
        return Ok(());
    }
    let sources: Vec<Source> = sqlx::query_as(
        "SELECT e.sequence,e.occurred_ms,run.id AS run_id,run.message_id,
                input.sequence AS input_sequence,r.receipt
         FROM ledger_tasks t
         JOIN ledger_events e ON e.entity_id=t.id AND e.entity='task'
           AND e.owner_id=t.owner_id AND e.conversation_id=t.conversation_id
           AND e.entity_revision=t.revision AND e.event='task.completed'
           AND e.actor='agent' AND e.channel='agent'
         JOIN ledger_command_receipts r ON r.owner_id=e.owner_id
           AND r.scope='agent:'||e.conversation_id AND r.command_id=e.command_id
           AND r.kind='task.complete' AND r.created_ms=e.occurred_ms
           AND json_extract(r.receipt,'$.applied')=1
           AND json_extract(r.receipt,'$.event_sequence')=e.sequence
           AND json_extract(r.receipt,'$.task.id')=t.id
           AND json_extract(r.receipt,'$.task.revision')=t.revision
         JOIN production_runs run ON run.id=json_extract(t.completion,'$.run_id')
           AND run.owner_id=e.owner_id AND run.conversation_id=e.conversation_id
           AND run.role='deep' AND run.state='succeeded'
         JOIN session_bindings binding ON binding.id=run.session_id
           AND binding.owner_id=run.owner_id AND binding.deep_slot=0
         JOIN events input ON input.id=run.event_id AND input.owner_id=run.owner_id
           AND input.conversation_id=run.conversation_id
         JOIN ledger_task_runs tr ON tr.task_id=t.id AND tr.owner_id=t.owner_id
           AND tr.run_id=run.id
         JOIN ledger_enrollments enrollment ON enrollment.owner_id=e.owner_id
           AND enrollment.conversation_id=e.conversation_id AND enrollment.enrolled_ms<=e.occurred_ms
         JOIN ledger_goal_settings settings ON settings.owner_id=e.owner_id
           AND settings.conversation_id=e.conversation_id
         JOIN agent_timer_grants grant_witness ON grant_witness.owner_id=e.owner_id
           AND grant_witness.conversation_id=e.conversation_id AND grant_witness.grant_hash IS NOT NULL
           AND grant_witness.issued_ms<=e.occurred_ms
         WHERE t.owner_id=?1 AND t.conversation_id=?2 AND t.lifecycle='completed'
           AND t.updated_ms>?3 AND e.occurred_ms<=?4
           AND json_extract(t.completion,'$.reported_by')='agent'
           AND json_extract(t.completion,'$.completed_ms')=e.occurred_ms
           AND EXISTS(SELECT 1 FROM ledger_dependencies d
               WHERE d.owner_id=t.owner_id AND d.upstream_task_id=t.id AND d.state='waiting')
           AND NOT EXISTS(SELECT 1 FROM ledger_events claim
               WHERE claim.entity_id=t.id AND claim.owner_id=t.owner_id
                 AND claim.conversation_id=t.conversation_id AND claim.entity='task'
                 AND claim.actor='system' AND claim.channel='system'
                 AND (claim.event=?5 OR (claim.event=?6 AND claim.occurred_ms>?7))
                 AND claim.command_id='t32:'||e.sequence||':reconcile')
         ORDER BY e.sequence LIMIT ?8",
    )
    .bind(owner_key)
    .bind(conversation_key)
    .bind(now - RECOVERY_HORIZON_MS)
    .bind(now)
    .bind(RECONCILED)
    .bind(DEFERRED)
    .bind(now - RECOVERY_RETRY_MS)
    .bind(RECOVERY_LIMIT)
    .fetch_all(&mut **c)
    .await
    .map_err(unavailable)?;
    for source in sources {
        let receipt: LedgerReceipt = serde_json::from_str(&source.receipt).map_err(unavailable)?;
        let task = receipt.task.as_ref().ok_or(ResourceError::Unavailable)?;
        let caller = Caller::Agent {
            owner: owner.clone(),
            conversation: conversation.clone(),
            run_id: Uuid::parse_str(&source.run_id).map_err(unavailable)?,
            input: Uuid::parse_str(&source.message_id).map_err(unavailable)?,
        };
        reconcile(c, &caller, conversation, &receipt, task, Some(&source)).await?;
    }
    Ok(())
}
