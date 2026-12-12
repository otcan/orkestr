//! Semantic outcome of a terminal primary turn for work with a verified task
//! association. A final message can be accepted while a task still needs repair.
//! These records do not change the task, run state, scheduler or delivery.
use super::{command::Ctx, command_digest, unavailable, Conn, ResourceError, Result};
use orkestr_v2_contracts::{
    ledger::{LedgerCommand, LedgerTaskId, TaskCheckpoint},
    task_center::{InternalTaskWork, WorkTurnRepair, WorkTurnRepairReason},
};
use uuid::Uuid;

const PREFIX: &str = "work-turn:";
const CHECKPOINT: &str = "task.work_turn_checkpoint";
// Advisory dates describe a recorded review. They do not admit a timer.
const STRUCTURED_WAIT: &str = "EXISTS(
    SELECT 1 FROM ledger_work_fields w WHERE w.owner_id=t.owner_id
      AND w.conversation_id=t.conversation_id AND w.task_id=t.id
      AND (json_extract(w.fields,'$.wait.kind')='conditions'
        OR json_extract(w.fields,'$.next_check.kind')='date')
)";

#[path = "work_turn_disposition.rs"]
mod canonical;

/// Mark a newly written, changed checkpoint with a next action and the exact
/// authenticated run. The ordinary checkpoint event remains the command's
/// receipt and continues to own the activity timestamp.
pub(super) async fn checkpoint(
    c: &mut Conn,
    ctx: &Ctx<'_>,
    conversation: &str,
    task: &str,
    revision: i64,
) -> Result<()> {
    if let Some(run) = ctx.caller.run() {
        sqlx::query("INSERT INTO ledger_events(owner_id,conversation_id,entity,entity_id,entity_revision,event,actor,channel,command_id,occurred_ms)
                     VALUES(?,?,'task',?,?,?,'agent','agent',?,?)")
            .bind(&ctx.owner)
            .bind(conversation)
            .bind(task)
            .bind(revision)
            .bind(CHECKPOINT)
            .bind(format!("{PREFIX}{run}"))
            .bind(ctx.now)
            .execute(c)
            .await
            .map_err(unavailable)?;
    }
    Ok(())
}

/// The runtime calls this inside its existing terminal transaction, after
/// recording the production outcome. A stable run key and the writer
/// transaction make this safe if more than one retirement path sees a run.
pub(crate) async fn record(c: &mut Conn, run: &str, interrupted: bool) -> Result<()> {
    // Historical runtime test fixtures exercise terminal transitions against
    // pre-ledger schemas. Normal stores complete the migrations before serving.
    #[cfg(test)]
    if !schema_present(c).await? {
        return Ok(());
    }
    // New obligations have one authority. The historical event-only path below
    // applies only to turns that predate a canonical disposition obligation.
    if canonical::record(c, run).await? {
        return Ok(());
    }
    let event_key = format!("{PREFIX}{run}");
    let now = super::now_ms();
    sqlx::query(&format!(
        "WITH eligible AS (
            SELECT r.owner_id,r.conversation_id,r.id,r.message_id,r.scope_sequence
            FROM production_runs r
            WHERE r.id=?1 AND r.role='deep' AND r.deep_slot=0
              AND ((?4=0 AND r.state='succeeded')
                   OR (?4=1 AND r.state IN ('failed','blocked','cancelled')))
              AND EXISTS(SELECT 1 FROM ledger_enrollments n
                          WHERE r.owner_id=n.owner_id AND r.conversation_id=n.conversation_id
                            AND {})
        ), sources AS (
            SELECT owner_id,conversation_id,message_id FROM eligible
            UNION
            SELECT r.owner_id,r.conversation_id,i.message_id FROM eligible r
            JOIN reasoning_inbox i ON i.conversation_id=r.conversation_id
                 AND i.admitted_run_id=r.id AND i.state='consumed' AND i.sequence>=r.scope_sequence
            UNION
            SELECT r.owner_id,r.conversation_id,s.message_id FROM eligible r
            JOIN production_steering s ON s.owner_id=r.owner_id AND s.conversation_id=r.conversation_id
                 AND s.run_id=r.id AND s.state='acknowledged'
        ), associated AS (
            SELECT l.task_id FROM eligible r
            JOIN ledger_task_runs l ON l.owner_id=r.owner_id AND l.run_id=r.id
            UNION
            SELECT l.task_id FROM sources r
            JOIN ledger_task_message_links l ON l.owner_id=r.owner_id AND l.message_id=r.message_id
            UNION
            SELECT l.task_id FROM sources r
            JOIN ledger_continuations l ON l.owner_id=r.owner_id AND l.conversation_id=r.conversation_id
                 AND l.message_id=r.message_id AND l.task_id IS NOT NULL
            UNION
            SELECT l.task_id FROM sources r
            JOIN ledger_system_continuations l ON l.owner_id=r.owner_id AND l.conversation_id=r.conversation_id
                 AND l.message_id=r.message_id AND l.state='admitted'
        )
        INSERT INTO ledger_events (owner_id,conversation_id,entity,entity_id,entity_revision,event,
                                   actor,channel,command_id,occurred_ms)
        SELECT t.owner_id,t.conversation_id,'task',t.id,t.revision,
               CASE
                 WHEN t.lifecycle='completed' AND json_extract(t.completion,'$.run_id')=r.id
                   THEN 'task.work_turn_completed'
                 WHEN t.lifecycle IN ('completed','cancelled') THEN 'task.work_turn_already_closed'
                 WHEN t.control='paused' OR EXISTS(
                   SELECT 1 FROM ledger_dependencies d
                   WHERE d.owner_id=t.owner_id AND d.task_id=t.id AND d.conversation_id=t.conversation_id
                     AND d.state='waiting'
                 ) OR EXISTS(
                   SELECT 1 FROM ledger_requests q
                   WHERE q.owner_id=t.owner_id AND q.task_id=t.id AND q.conversation_id=t.conversation_id
                     AND q.state='open' AND q.blocking=1 AND (q.expires_ms IS NULL OR q.expires_ms>?3)
                 ) OR {STRUCTURED_WAIT} THEN 'task.work_turn_waiting'
                 WHEN EXISTS(
                   SELECT 1 FROM ledger_events e
                   WHERE e.owner_id=t.owner_id AND e.conversation_id=t.conversation_id
                     AND e.entity='task' AND e.entity_id=t.id
                     AND e.entity_revision=(
                         SELECT p.entity_revision FROM ledger_events p
                         WHERE p.owner_id=t.owner_id AND p.conversation_id=t.conversation_id
                           AND p.entity='task' AND p.entity_id=t.id AND p.event='task.checkpointed'
                         ORDER BY p.sequence DESC LIMIT 1
                     )
                     AND e.event=?5 AND e.command_id=?2
                 ) THEN 'task.work_turn_continuing'
                 WHEN ?4 THEN 'task.work_turn_interrupted'
                 ELSE 'task.work_turn_repair_required'
               END,
               'system','system',?2,?3
        FROM eligible r JOIN associated l
        JOIN ledger_tasks t ON t.id=l.task_id AND t.owner_id=r.owner_id AND t.conversation_id=r.conversation_id
        WHERE NOT EXISTS(
            SELECT 1 FROM ledger_events e
            WHERE e.owner_id=t.owner_id AND e.conversation_id=t.conversation_id
              AND e.entity='task' AND e.entity_id=t.id AND e.command_id=?2
              AND e.event IN ('task.work_turn_completed','task.work_turn_already_closed',
                'task.work_turn_waiting','task.work_turn_continuing','task.work_turn_interrupted',
                'task.work_turn_repair_required')
        )",
        super::enrollment::PARTICIPATING,
    ))
    .bind(run)
    .bind(event_key)
    .bind(now)
    .bind(interrupted)
    .bind(CHECKPOINT)
    .execute(c)
    .await
    .map_err(unavailable)?;
    Ok(())
}

#[cfg(test)]
async fn schema_present(c: &mut Conn) -> Result<bool> {
    sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM pragma_table_info('production_runs') WHERE name='deep_slot')
            AND (SELECT count(*) FROM sqlite_schema WHERE type='table' AND name IN (
              'ledger_enrollments','ledger_enrollment_policy','ledger_tasks','ledger_task_runs',
              'ledger_task_message_links','ledger_continuations','ledger_system_continuations',
              'ledger_dependencies','ledger_requests','ledger_events','production_steering',
              'ledger_work_fields'
            ))=12",
    )
    .fetch_one(c)
    .await
    .map_err(unavailable)
}

/// Only current unresolved outcomes appear on cards. Later task edits or a
/// later settled outcome cannot be overruled by a historical runtime failure.
pub(super) async fn repair(
    c: &mut Conn,
    owner: &str,
    task: &str,
    now: i64,
) -> Result<Option<WorkTurnRepair>> {
    if let Some(value) = canonical::card(c, owner, task, now).await? {
        return Ok(value.repair);
    }
    match outcome(c, owner, task, now).await? {
        Some(row) => row.repair(),
        None => Ok(None),
    }
}

#[derive(Default)]
pub(super) struct CardWork {
    pub repair: Option<WorkTurnRepair>,
    pub continuing: Option<InternalTaskWork>,
}

pub(super) async fn card(c: &mut Conn, owner: &str, task: &str, now: i64) -> Result<CardWork> {
    if let Some(value) = canonical::card(c, owner, task, now).await? {
        return Ok(value);
    }
    let Some(row) = outcome(c, owner, task, now).await? else {
        return Ok(CardWork::default());
    };
    Ok(CardWork {
        repair: row.repair()?,
        continuing: if row.event == "task.work_turn_continuing" {
            continuing(c, owner, task, now, row).await?
        } else {
            None
        },
    })
}

#[derive(sqlx::FromRow)]
struct Outcome {
    event: String,
    command_id: String,
    sequence: i64,
    occurred_ms: i64,
}

impl Outcome {
    fn run(&self) -> Result<Uuid> {
        self.command_id
            .strip_prefix(PREFIX)
            .and_then(|value| Uuid::parse_str(value).ok())
            .ok_or(ResourceError::Unavailable)
    }

    fn repair(&self) -> Result<Option<WorkTurnRepair>> {
        let reason = match self.event.as_str() {
            "task.work_turn_repair_required" => WorkTurnRepairReason::MissingDisposition,
            "task.work_turn_interrupted" => WorkTurnRepairReason::InterruptedWithoutDisposition,
            _ => return Ok(None),
        };
        Ok(Some(WorkTurnRepair {
            reason,
            run_id: self.run()?,
            event_sequence: self.sequence,
            occurred_ms: self.occurred_ms,
        }))
    }
}

async fn outcome(c: &mut Conn, owner: &str, task: &str, now: i64) -> Result<Option<Outcome>> {
    sqlx::query_as(&format!(
        "SELECT e.event,e.command_id,e.sequence,e.occurred_ms
         FROM ledger_tasks t JOIN ledger_events e ON e.entity_id=t.id AND e.owner_id=t.owner_id
               AND e.conversation_id=t.conversation_id AND e.entity_revision=t.revision
         WHERE t.owner_id=?1 AND t.id=?2 AND t.lifecycle IN ('planned','active') AND t.control='enabled'
           AND NOT EXISTS(SELECT 1 FROM ledger_requests q WHERE q.owner_id=t.owner_id
                 AND q.conversation_id=t.conversation_id AND q.task_id=t.id AND q.state='open'
                 AND q.blocking=1 AND (q.expires_ms IS NULL OR q.expires_ms>?3))
           AND NOT EXISTS(SELECT 1 FROM ledger_dependencies d WHERE d.owner_id=t.owner_id
                 AND d.conversation_id=t.conversation_id AND d.task_id=t.id AND d.state='waiting')
           AND NOT {STRUCTURED_WAIT}
           AND e.entity='task' AND e.event IN ('task.work_turn_completed','task.work_turn_already_closed',
                'task.work_turn_waiting','task.work_turn_continuing','task.work_turn_interrupted',
                'task.work_turn_repair_required')
         ORDER BY e.sequence DESC LIMIT 1",
    ))
    .bind(owner)
    .bind(task)
    .bind(now)
    .fetch_optional(c)
    .await
    .map_err(unavailable)
}

#[derive(sqlx::FromRow)]
struct Checkpoint {
    checkpoint: String,
    next_step: String,
    digest: String,
    revision: i64,
    sequence: i64,
}

async fn continuing(
    c: &mut Conn,
    owner: &str,
    task: &str,
    now: i64,
    turn: Outcome,
) -> Result<Option<InternalTaskWork>> {
    let row: Option<Checkpoint> = sqlx::query_as(&format!(
        "SELECT t.checkpoint,t.next_step,r.digest,p.entity_revision AS revision,p.sequence
         FROM ledger_tasks t
         JOIN ledger_events p ON p.sequence=(
           SELECT e.sequence FROM ledger_events e
           WHERE e.owner_id=t.owner_id AND e.conversation_id=t.conversation_id
             AND e.entity='task' AND e.entity_id=t.id AND e.event='task.checkpointed'
           ORDER BY e.sequence DESC LIMIT 1
         )
         JOIN ledger_command_receipts r ON r.owner_id=t.owner_id AND r.scope='agent:'||t.conversation_id
           AND r.kind='task.checkpoint' AND r.command_id=p.command_id AND r.created_ms=p.occurred_ms
           AND json_extract(r.receipt,'$.applied')=1 AND json_extract(r.receipt,'$.event_sequence')=p.sequence
           AND json_extract(r.receipt,'$.task.id')=t.id
           AND json_extract(r.receipt,'$.task.revision')=p.entity_revision
         WHERE t.owner_id=?1 AND t.id=?2 AND t.lifecycle='active'
           AND t.checkpoint IS NOT NULL AND t.next_step IS NOT NULL AND p.sequence<?3
           AND EXISTS(SELECT 1 FROM ledger_enrollments n WHERE n.owner_id=t.owner_id
               AND n.conversation_id=t.conversation_id AND {})
           AND EXISTS(SELECT 1 FROM ledger_events m WHERE m.owner_id=t.owner_id
               AND m.conversation_id=t.conversation_id AND m.entity='task' AND m.entity_id=t.id
               AND m.entity_revision=p.entity_revision AND m.event=?4 AND m.command_id=?5
               AND m.actor='agent' AND m.channel='agent' AND m.sequence<p.sequence)
           AND NOT EXISTS(SELECT 1 FROM ledger_requests q WHERE q.owner_id=t.owner_id
               AND q.conversation_id=t.conversation_id AND q.task_id=t.id AND q.state='response_received'
               AND q.blocking=1 AND (q.expires_ms IS NULL OR q.expires_ms>?6))
           AND NOT EXISTS(SELECT 1 FROM ledger_work_fields w WHERE w.owner_id=t.owner_id
               AND w.conversation_id=t.conversation_id AND w.task_id=t.id
               AND json_extract(w.fields,'$.responsible.kind') IN ('owner','external'))",
        super::enrollment::PARTICIPATING,
    ))
    .bind(owner)
    .bind(task)
    .bind(turn.sequence)
    .bind(CHECKPOINT)
    .bind(&turn.command_id)
    .bind(now)
    .fetch_optional(c)
    .await
    .map_err(unavailable)?;
    let Some(row) = row else {
        return Ok(None);
    };
    let mut command = TaskCheckpoint {
        task_id: LedgerTaskId(Uuid::parse_str(task).map_err(unavailable)?),
        expected_revision: Some(row.revision - 1),
        checkpoint: row.checkpoint,
        next_step: Some(row.next_step.clone()),
    };
    if command_digest(&LedgerCommand::TaskCheckpoint(command.clone()))? != row.digest {
        // Legacy agents may omit the optimistic revision.
        command.expected_revision = None;
        if command_digest(&LedgerCommand::TaskCheckpoint(command))? != row.digest {
            return Ok(None);
        }
    }
    Ok(Some(InternalTaskWork {
        run_id: turn.run()?,
        checkpoint_event_sequence: row.sequence,
        next_action: row.next_step,
    }))
}

#[cfg(test)]
#[path = "work_turn_tests.rs"]
mod tests;
