use super::*;

pub(in crate::ledger) async fn record_evidence(
    c: &mut Conn,
    ctx: &Ctx<'_>,
    command: &WorkEvidenceRecord,
) -> Result<LedgerReceipt> {
    let subject = command.subject;
    let row = enter(c, ctx, subject, command.expected_revision).await?;
    let _proof = check_source(c, ctx, &row, &command.evidence).await?;
    let id = insert(c, ctx, subject, &row, &command.evidence).await?;
    advance(c, ctx, subject, &row, "work.evidence.record", Some(id)).await
}

#[derive(sqlx::FromRow)]
pub(super) struct ReceiptFact {
    pub event: String,
    pub entity_id: String,
    pub occurred_ms: i64,
}

/// Return only exact persisted receipts, joined to an event bearing the same
/// command and owner. Snapshot sequences echoed by unrelated no-ops cannot
/// masquerade as their own receipt.
pub(super) async fn receipt_event(
    c: &mut Conn,
    owner: &str,
    conversation: &str,
    receipt: EvidenceReceipt,
) -> Result<ReceiptFact> {
    let (query, sequence) = match receipt {
        EvidenceReceipt::LedgerEvent { sequence } => (
            "SELECT e.event,e.entity_id,e.occurred_ms FROM ledger_events e
             WHERE e.sequence=?1 AND e.owner_id=?2 AND e.conversation_id=?3
              AND EXISTS(SELECT 1 FROM ledger_command_receipts r WHERE r.owner_id=e.owner_id
               AND r.command_id=e.command_id AND r.kind NOT LIKE 'work.%'
               AND r.kind NOT LIKE 'goal.%' AND json_extract(r.receipt,'$.applied')=1
               AND json_extract(r.receipt,'$.event_sequence')=e.sequence)",
            sequence,
        ),
        EvidenceReceipt::GoalEvent { sequence } => (
            "SELECT e.event,e.goal_id AS entity_id,e.occurred_ms FROM ledger_goal_events e
             WHERE e.sequence=?1 AND e.owner_id=?2 AND e.conversation_id=?3
              AND e.goal_id IS NOT NULL AND e.event IN ('goal.updated','goal.completed_event','goal.failed_event')
              AND EXISTS(SELECT 1 FROM ledger_command_receipts r WHERE r.owner_id=e.owner_id
               AND r.scope='agent:'||e.conversation_id AND r.command_id=e.command_id
               AND r.created_ms=e.occurred_ms AND r.kind IN ('goal.update','goal.event')
               AND json_extract(r.receipt,'$.applied')=1)",
            sequence,
        ),
    };
    sqlx::query_as(query)
        .bind(sequence)
        .bind(owner)
        .bind(conversation)
        .fetch_optional(c)
        .await
        .map_err(unavailable)?
        .ok_or(ResourceError::NotFound)
}

pub(super) async fn check_source(
    c: &mut Conn,
    ctx: &Ctx<'_>,
    target: &Target,
    evidence: &EvidenceInput,
) -> Result<Option<ReceiptFact>> {
    let verified = if let Verification::Verified { receipt } = evidence.verification {
        if !matches!(
            ctx.caller,
            Caller::Owner {
                source_message: None,
                channel: LedgerChannel::Web,
                ..
            }
        ) {
            return Err(ResourceError::Unauthorized);
        }
        Some(receipt_event(c, &ctx.owner, &target.conversation_id, receipt).await?)
    } else {
        None
    };
    match evidence.kind {
        // An external URL is an assertion scoped to this record. Core does
        // not dereference it or treat its content as owner authorization.
        WorkEvidenceKind::PullRequest => return Ok(verified),
        WorkEvidenceKind::Receipt => {
            let receipt = EvidenceReceipt::from_source_id(&evidence.source_id)
                .ok_or(ResourceError::Invalid)?;
            receipt_event(c, &ctx.owner, &target.conversation_id, receipt).await?;
            return Ok(verified);
        }
        _ => {}
    }
    let (table, conversation) = match evidence.kind {
        WorkEvidenceKind::Message => ("messages", "conversation_id"),
        WorkEvidenceKind::Run => ("production_runs", "conversation_id"),
        WorkEvidenceKind::Task => ("ledger_tasks", "conversation_id"),
        WorkEvidenceKind::Request => ("ledger_requests", "conversation_id"),
        WorkEvidenceKind::Dependency => ("ledger_dependencies", "conversation_id"),
        WorkEvidenceKind::ThreadAsk => ("thread_asks", "source_conversation_id"),
        _ => unreachable!("non-UUID sources were handled above"),
    };
    let local =
        matches!(ctx.caller, Caller::Agent { .. }) || evidence.kind == WorkEvidenceKind::ThreadAsk;
    let exists: bool = sqlx::query_scalar(&format!(
        "SELECT EXISTS(SELECT 1 FROM {table} WHERE id=?1 AND owner_id=?2
           AND (?3 IS NULL OR {conversation}=?3))"
    ))
    .bind(&evidence.source_id)
    .bind(&ctx.owner)
    .bind(local.then_some(&target.conversation_id))
    .fetch_one(c)
    .await
    .map_err(unavailable)?;
    if exists {
        Ok(verified)
    } else {
        Err(ResourceError::NotFound)
    }
}

pub(super) async fn insert(
    c: &mut Conn,
    ctx: &Ctx<'_>,
    subject: WorkSubject,
    row: &Target,
    evidence: &EvidenceInput,
) -> Result<Uuid> {
    let id = Uuid::new_v4();
    let (task, goal) = subject_ids(subject);
    let (receipt_sequence, goal_receipt_sequence) = match evidence.verification {
        Verification::Reported => (None, None),
        Verification::Verified {
            receipt: EvidenceReceipt::LedgerEvent { sequence },
        } => (Some(sequence), None),
        Verification::Verified {
            receipt: EvidenceReceipt::GoalEvent { sequence },
        } => (None, Some(sequence)),
    };
    sqlx::query("INSERT INTO ledger_evidence_refs(id,owner_id,conversation_id,task_id,goal_id,kind,
          source_id,source_ms,reason,receipt_sequence,goal_receipt_sequence,recorded_by,recorded_ms,command_id)
          VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?,?)")
        .bind(id.to_string()).bind(&ctx.owner).bind(&row.conversation_id).bind(task).bind(goal)
        .bind(evidence.kind.as_str()).bind(&evidence.source_id).bind(evidence.source_ms)
        .bind(&evidence.reason).bind(receipt_sequence).bind(goal_receipt_sequence).bind(ctx.caller.actor().as_str())
        .bind(ctx.now).bind(ctx.command_id).execute(c).await.map_err(unavailable)?;
    Ok(id)
}
