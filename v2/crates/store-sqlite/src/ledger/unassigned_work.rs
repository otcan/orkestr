//! An explicit primary-agent declaration, scoped to one original owner
//! input. It records unresolved task association without inferring work from
//! ordinary text or granting any new task, goal, approval or dispatch authority.
use super::{command::Ctx, *};

const KIND: &str = "work.unassigned";

#[cfg(test)]
#[path = "unassigned_work_tests.rs"]
mod tests;

/// Check the exact current primary input even before returning a replay.
pub(super) async fn authorize(c: &mut Conn, ctx: &Ctx<'_>, command: &WorkUnassigned) -> Result<()> {
    let Caller::Agent {
        conversation,
        run_id,
        input,
        ..
    } = ctx.caller
    else {
        return Err(ResourceError::Unauthorized);
    };
    if *run_id != command.run_id || *input != command.source_message_id {
        return Err(ResourceError::Conflict("ledger_unassigned_source_mismatch"));
    }
    let here = conversation.to_string();
    ctx.enter(c, &here).await?;
    let primary: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM production_runs r
         JOIN session_bindings b ON b.id=r.session_id AND b.owner_id=r.owner_id
           AND b.conversation_id=r.conversation_id AND b.role='deep' AND b.deep_slot=0
         WHERE r.owner_id=?1 AND r.conversation_id=?2 AND r.id=?3 AND r.message_id=?4
           AND r.role='deep' AND r.deep_slot=0 AND r.dispatch_state='delivery_unknown'
           AND r.state IN ('starting','running'))",
    )
    .bind(&ctx.owner)
    .bind(&here)
    .bind(run_id.to_string())
    .bind(input.to_string())
    .fetch_one(&mut *c)
    .await
    .map_err(unavailable)?;
    if !primary {
        return Err(ResourceError::Unauthorized);
    }
    let found = super::source::served_owner_message(c, ctx.caller, &here, *input).await?;
    if super::source::task_input(c, *input, &found)
        .await?
        .is_none()
    {
        return Err(ResourceError::Conflict(
            "ledger_unassigned_source_unverified",
        ));
    }
    Ok(())
}

// Each subquery uses the same canonical source. A run can serve grouped
// inputs, so merely touching another task in that run cannot resolve it.
const SOURCE_ASSIGNED: &str = "(
   EXISTS(SELECT 1 FROM ledger_task_message_links m
     JOIN ledger_tasks t ON t.id=m.task_id AND t.owner_id=m.owner_id
     WHERE m.owner_id=r.owner_id AND t.conversation_id=r.conversation_id AND m.message_id=r.message_id)
   OR EXISTS(SELECT 1 FROM ledger_continuations k
     WHERE k.owner_id=r.owner_id AND k.conversation_id=r.conversation_id
       AND k.message_id=r.message_id AND k.task_id IS NOT NULL)
   OR EXISTS(SELECT 1 FROM ledger_system_continuations s
     WHERE s.owner_id=r.owner_id AND s.conversation_id=r.conversation_id
       AND s.message_id=r.message_id AND s.state='admitted')
   OR EXISTS(SELECT 1 FROM ledger_command_receipts control
     WHERE control.owner_id=r.owner_id AND control.scope='message:'||r.message_id
       AND control.kind='task.not_a_task' AND json_extract(control.receipt,'$.applied')=1)
   OR EXISTS(SELECT 1 FROM ledger_tasks t
     JOIN ledger_events e ON e.owner_id=t.owner_id AND e.conversation_id=t.conversation_id
       AND e.entity_id=t.id AND e.entity='task' AND e.event='task.not_a_task'
     WHERE t.owner_id=r.owner_id AND t.conversation_id=r.conversation_id
       AND t.task_key='auto:'||r.message_id AND e.actor='owner')
)";

pub(super) async fn record(
    c: &mut Conn,
    ctx: &Ctx<'_>,
    command: &WorkUnassigned,
) -> Result<LedgerReceipt> {
    let (already_assigned, sequence): (bool, i64) = sqlx::query_as(&format!(
        "SELECT {SOURCE_ASSIGNED},m.sequence FROM production_runs r
         JOIN messages m ON m.id=r.message_id AND m.owner_id=r.owner_id
           AND m.conversation_id=r.conversation_id
         WHERE r.id=?1 AND r.owner_id=?2"
    ))
    .bind(command.run_id.to_string())
    .bind(&ctx.owner)
    .fetch_one(c)
    .await
    .map_err(unavailable)?;
    if already_assigned {
        return Err(ResourceError::Conflict("ledger_unassigned_existing_work"));
    }
    let mut receipt = ctx.receipt(KIND);
    receipt.applied = true;
    receipt.unassigned_work = Some(UnassignedWork {
        run_id: command.run_id,
        source_message_id: command.source_message_id,
        source_sequence: sequence,
        declared_ms: ctx.now,
        next_action: command.next_action.clone(),
    });
    Ok(receipt)
}

/// A bounded indexed lookup used by scoped current work and the owner
/// directory projection. The expressions passed here are static SQL.
pub(super) fn projection_sql(conversation: &str, limit: &str) -> String {
    format!(
        "SELECT json_extract(d.receipt,'$.unassigned_work') FROM ledger_command_receipts d
      JOIN production_runs r ON r.id=json_extract(d.receipt,'$.unassigned_work.run_id')
         AND r.owner_id=d.owner_id AND d.scope='agent:'||r.conversation_id
         AND r.message_id=json_extract(d.receipt,'$.unassigned_work.source_message_id')
      WHERE d.owner_id=?1 AND d.scope='agent:'||{conversation} AND d.kind='{KIND}'
        AND d.command_id GLOB 'unassigned-work:*'
        AND r.role='deep' AND r.deep_slot=0
        AND json_extract(d.receipt,'$.applied')=1 AND NOT {SOURCE_ASSIGNED}
        AND NOT EXISTS(SELECT 1 FROM message_revisions m
            WHERE m.target_message_id=r.message_id OR m.notice_message_id=r.message_id)
      ORDER BY d.created_ms DESC,d.rowid DESC LIMIT {limit}"
    )
}

pub(super) async fn unresolved(
    c: &mut Conn,
    owner: &str,
    conversation: &str,
    limit: i64,
) -> Result<Vec<UnassignedWork>> {
    let declarations: Vec<String> = sqlx::query_scalar(&projection_sql("?2", "?3"))
        .bind(owner)
        .bind(conversation)
        .bind(limit)
        .fetch_all(c)
        .await
        .map_err(unavailable)?;
    declarations
        .iter()
        .map(|payload| serde_json::from_str(payload).map_err(unavailable))
        .collect()
}
