//! Compatibility projection of the canonical per-turn obligation. Historical
//! work-turn events remain an audit, never a competing outcome for a new turn.
use super::{CardWork, Conn, Outcome, Result, WorkTurnRepair, WorkTurnRepairReason, PREFIX};
use crate::ledger::{disposition, disposition_wait, rows, unavailable};
use orkestr_v2_contracts::ledger::{TaskControl, TaskWorkState};

async fn available(c: &mut Conn) -> Result<bool> {
    sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE name='ledger_turn_dispositions' AND type='table')")
        .fetch_one(c).await.map_err(unavailable)
}

/// Returns true when the run belongs to the canonical obligation protocol,
/// including idempotent repeated observations. The runtime has set its state.
pub(super) async fn record(c: &mut Conn, run: &str) -> Result<bool> {
    if !available(c).await? {
        return Ok(false);
    }
    let scope: Option<(String, String, bool)> = sqlx::query_as(&format!(
        "SELECT r.owner_id,r.state,EXISTS(SELECT 1 FROM ledger_enrollments n
           WHERE n.owner_id=r.owner_id AND n.conversation_id=r.conversation_id AND {})
         FROM production_runs r WHERE r.id=? AND r.role='deep' AND r.deep_slot=0
           AND r.state IN ('succeeded','failed','blocked','cancelled')",
        crate::ledger::enrollment::PARTICIPATING,
    ))
    .bind(run)
    .fetch_optional(&mut *c)
    .await
    .map_err(unavailable)?;
    let Some((owner, state, participating)) = scope else {
        return Ok(false);
    };
    let Some(turn) = disposition::load(c, &owner, run).await? else {
        return Ok(false);
    };
    let now = crate::ledger::now_ms();
    let read_only = turn.record.as_ref().is_some_and(|record| record.no_change)
        && sqlx::query_scalar::<_, bool>(
            "SELECT d.mutation_count=0 AND NOT EXISTS(
               SELECT 1 FROM ledger_requests q WHERE q.owner_id=d.owner_id AND q.opened_run_id=d.run_id
                 AND q.state IN ('open','response_received'))
             FROM ledger_turn_dispositions d WHERE d.owner_id=? AND d.run_id=?",
        )
        .bind(&owner)
        .bind(run)
        .fetch_one(&mut *c)
        .await
        .map_err(unavailable)?;
    // A verified read-only receipt is allowed without inventing task progress.
    // Otherwise preserve upstream's exact input/steer/continuation association,
    // including work that never reached an agent mutation before interruption.
    if participating && !read_only {
        sqlx::query(include_str!("work_turn_scope.sql"))
            .bind(run)
            .execute(&mut *c)
            .await
            .map_err(unavailable)?;
    }
    disposition::finish(c, &owner, run, &state, now).await?;
    if participating {
        audit(c, &owner, run, now).await?;
    }
    Ok(true)
}

/// One immutable compatibility event per affected task. Outcomes are read from
/// the validated canonical record, never inferred from provider success.
async fn audit(c: &mut Conn, owner: &str, run: &str, now: i64) -> Result<()> {
    sqlx::query(
        "INSERT INTO ledger_events(owner_id,conversation_id,entity,entity_id,entity_revision,
             event,actor,channel,command_id,occurred_ms)
         SELECT d.owner_id,d.conversation_id,'task',t.id,t.revision,
           CASE
             WHEN d.status='unreconciled' AND d.observed_run_state<>'succeeded' THEN 'task.work_turn_interrupted'
             WHEN d.status<>'recorded' THEN 'task.work_turn_repair_required'
             WHEN json_extract(j.value,'$.state')='completed' THEN 'task.work_turn_completed'
             WHEN json_extract(j.value,'$.state')='cancelled' THEN 'task.work_turn_already_closed'
             WHEN json_extract(j.value,'$.state') IN ('waiting','paused') THEN 'task.work_turn_waiting'
             WHEN json_extract(j.value,'$.state')='working_internally' THEN 'task.work_turn_continuing'
             ELSE 'task.work_turn_repair_required'
           END,'system','system',?3,?4
         FROM ledger_turn_dispositions d
         JOIN ledger_turn_affected_tasks a ON a.run_id=d.run_id
         JOIN ledger_tasks t ON t.id=a.task_id AND t.owner_id=d.owner_id AND t.conversation_id=d.conversation_id
         LEFT JOIN json_each(d.record,'$.tasks') j ON json_extract(j.value,'$.task_id')=t.id
           AND json_extract(j.value,'$.expected_revision')=t.revision
         WHERE d.owner_id=?1 AND d.run_id=?2 AND d.observed_run_state IS NOT NULL
           AND NOT EXISTS(SELECT 1 FROM ledger_events e
             WHERE e.owner_id=t.owner_id AND e.conversation_id=t.conversation_id AND e.entity='task'
               AND e.entity_id=t.id AND e.command_id=?3 AND e.event IN (
                 'task.work_turn_completed','task.work_turn_already_closed','task.work_turn_waiting',
                 'task.work_turn_continuing','task.work_turn_interrupted','task.work_turn_repair_required'))",
    )
    .bind(owner)
    .bind(run)
    .bind(format!("{PREFIX}{run}"))
    .bind(now)
    .execute(c)
    .await
    .map_err(unavailable)?;
    Ok(())
}

/// Some(empty) means a canonical turn is authoritative but has no compatible
/// current card fact. It must suppress all historical event-only inference.
pub(super) async fn card(
    c: &mut Conn,
    owner: &str,
    task: &str,
    now: i64,
) -> Result<Option<CardWork>> {
    if !available(c).await? {
        return Ok(None);
    }
    let task_id = task.parse().map_err(unavailable)?;
    let current = rows::load_task(c, owner, task_id).await?;
    let Some(view) = disposition::task_view(c, owner, task, current.revision).await? else {
        return Ok(None);
    };
    let mut result = CardWork::default();
    if current.lifecycle.is_closed()
        || current.control == TaskControl::Paused
        || disposition_wait::blocked(c, owner, current.id, now).await?
        || view.observed_run_state.is_none()
    {
        return Ok(Some(result));
    }
    let outcome: Option<Outcome> = sqlx::query_as(
        "SELECT event,command_id,sequence,occurred_ms FROM ledger_events
         WHERE owner_id=? AND entity='task' AND entity_id=? AND entity_revision=?
           AND command_id=? AND event IN ('task.work_turn_completed','task.work_turn_already_closed',
             'task.work_turn_waiting','task.work_turn_continuing','task.work_turn_interrupted',
             'task.work_turn_repair_required') ORDER BY sequence DESC LIMIT 1",
    )
    .bind(owner)
    .bind(task)
    .bind(current.revision)
    .bind(format!("{PREFIX}{}", view.run_id))
    .fetch_optional(&mut *c)
    .await
    .map_err(unavailable)?;
    let Some(outcome) = outcome else {
        return Ok(Some(result));
    };
    if view.status == "unreconciled" {
        result.repair = Some(WorkTurnRepair {
            reason: if matches!(
                view.observed_run_state.as_deref(),
                Some("failed" | "blocked" | "cancelled")
            ) {
                WorkTurnRepairReason::InterruptedWithoutDisposition
            } else {
                WorkTurnRepairReason::MissingDisposition
            },
            run_id: view.run_id,
            event_sequence: outcome.sequence,
            occurred_ms: view.updated_ms,
        });
    } else if view.status == "recorded"
        && view
            .task
            .as_ref()
            .is_some_and(|task| task.state == TaskWorkState::WorkingInternally)
    {
        // Keep the older field's exact checkpoint-receipt proof. The canonical
        // task disposition is also exposed directly, including continuations
        // that truthfully reuse an older checkpoint without inventing progress.
        result.continuing = super::continuing(c, owner, task, now, outcome).await?;
        if result.continuing.as_ref().is_some_and(|legacy| {
            view.task
                .as_ref()
                .and_then(|task| task.next_action.as_deref())
                != Some(legacy.next_action.as_str())
        }) {
            result.continuing = None;
        }
    }
    Ok(Some(result))
}
