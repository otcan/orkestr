use super::*;

const SUBJECT_EVIDENCE_LIMIT: i64 = 500;

pub(in crate::ledger) async fn record_evidence(
    c: &mut Conn,
    ctx: &Ctx<'_>,
    command: &WorkEvidenceRecord,
) -> Result<LedgerReceipt> {
    const KIND: &str = "work.evidence.record";
    let subject = command.subject;
    let row = enter(c, ctx, subject, command.expected_revision).await?;
    check_source(c, ctx, &row, &command.evidence).await?;
    if let Some(id) = existing(c, ctx, subject, &command.evidence).await? {
        return Ok(receipt(ctx, KIND, subject, row.revision, Some(id), false));
    }
    let id = insert(c, ctx, subject, &row, &command.evidence).await?;
    advance(c, ctx, subject, &row, KIND, Some(id)).await
}

#[derive(sqlx::FromRow)]
pub(in crate::ledger) struct ReceiptFact {
    pub event: String,
    pub entity_id: String,
    pub occurred_ms: i64,
    digest: Option<String>,
}

/// Join the requested event to its applied command receipt. Satisfaction
/// events can precede the continuation event at the receipt's final sequence.
pub(in crate::ledger) async fn receipt_event(
    c: &mut Conn,
    owner: &str,
    conversation: &str,
    receipt: EvidenceReceipt,
) -> Result<ReceiptFact> {
    let (query, sequence) = match receipt {
        EvidenceReceipt::LedgerEvent { sequence } => (
            "SELECT e.event,e.entity_id,e.occurred_ms,r.digest FROM ledger_events e
             JOIN ledger_command_receipts r ON r.owner_id=e.owner_id AND r.command_id=e.command_id
               AND r.created_ms=e.occurred_ms
             JOIN ledger_events receipt_end ON receipt_end.sequence=json_extract(r.receipt,'$.event_sequence')
               AND receipt_end.owner_id=e.owner_id AND receipt_end.conversation_id=e.conversation_id
               AND receipt_end.command_id=e.command_id AND receipt_end.occurred_ms=e.occurred_ms
             WHERE e.sequence=?1 AND e.owner_id=?2 AND e.conversation_id=?3
               AND r.kind NOT LIKE 'work.%' AND r.kind NOT LIKE 'goal.%'
               AND json_extract(r.receipt,'$.applied')=1
               AND (receipt_end.sequence=e.sequence OR (receipt_end.sequence>e.sequence AND (
                 (e.event='dependency.satisfied' AND r.kind='dependency.satisfy'
                   AND r.scope='agent:'||e.conversation_id)
                 OR (e.event='request.satisfied' AND r.kind IN ('request.respond','request.bind_message')
                   AND json_extract(r.receipt,'$.request.id')=e.entity_id))))",
            sequence,
        ),
        EvidenceReceipt::GoalEvent { sequence } => (
            "SELECT e.event,e.goal_id AS entity_id,e.occurred_ms,NULL AS digest FROM ledger_goal_events e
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

/// Dependency satisfaction events use the task as their entity. Match the
/// exact command digest to recover the dependency identity from that history.
async fn dependency_receipt_matches(
    c: &mut Conn,
    owner: &str,
    conversation: &str,
    source_id: &str,
    fact: &ReceiptFact,
) -> Result<bool> {
    if fact.event != "dependency.satisfied" {
        return Ok(false);
    }
    let Some((key, evidence, reason)) = sqlx::query_as::<_, (String, String, String)>(
        "SELECT dependency_key,evidence,satisfied_reason FROM ledger_dependencies
         WHERE owner_id=? AND conversation_id=? AND id=? AND task_id=? AND state='satisfied'
           AND satisfied_by='agent' AND satisfied_ms=?",
    )
    .bind(owner)
    .bind(conversation)
    .bind(source_id)
    .bind(&fact.entity_id)
    .bind(fact.occurred_ms)
    .fetch_optional(c)
    .await
    .map_err(unavailable)?
    else {
        return Ok(false);
    };
    let command = LedgerCommand::DependencySatisfy(DependencySatisfy {
        task_id: LedgerTaskId(Uuid::parse_str(&fact.entity_id).map_err(unavailable)?),
        dependency_key: key,
        evidence: serde_json::from_str(&evidence).map_err(unavailable)?,
        reason,
    });
    let digest = command_digest(&command)?;
    Ok(fact.digest.as_deref() == Some(digest.as_str()))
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
            if evidence.verification != (Verification::Verified { receipt }) {
                receipt_event(c, &ctx.owner, &target.conversation_id, receipt).await?;
            }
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
    let exists: bool = sqlx::query_scalar(&format!(
        "SELECT EXISTS(SELECT 1 FROM {table} WHERE id=?1 AND owner_id=?2
           AND {conversation}=?3)"
    ))
    .bind(&evidence.source_id)
    .bind(&ctx.owner)
    .bind(&target.conversation_id)
    .fetch_one(&mut *c)
    .await
    .map_err(unavailable)?;
    if !exists {
        return Err(ResourceError::NotFound);
    }
    if let Some(fact) = &verified {
        let matches = match evidence.kind {
            WorkEvidenceKind::Request => {
                fact.event == "request.satisfied" && fact.entity_id == evidence.source_id
            }
            WorkEvidenceKind::Dependency => {
                dependency_receipt_matches(
                    c,
                    &ctx.owner,
                    &target.conversation_id,
                    &evidence.source_id,
                    fact,
                )
                .await?
            }
            _ => true,
        };
        if !matches {
            return Err(ResourceError::Conflict("ledger_progress_unsubstantiated"));
        }
    }
    Ok(verified)
}

fn receipt_sequences(verification: Verification) -> (Option<i64>, Option<i64>) {
    match verification {
        Verification::Reported => (None, None),
        Verification::Verified {
            receipt: EvidenceReceipt::LedgerEvent { sequence },
        } => (Some(sequence), None),
        Verification::Verified {
            receipt: EvidenceReceipt::GoalEvent { sequence },
        } => (None, Some(sequence)),
    }
}

async fn existing(
    c: &mut Conn,
    ctx: &Ctx<'_>,
    subject: WorkSubject,
    evidence: &EvidenceInput,
) -> Result<Option<Uuid>> {
    let column = subject_column(subject);
    let (ledger, goal) = receipt_sequences(evidence.verification);
    let id: Option<String> = sqlx::query_scalar(&format!(
        "SELECT id FROM ledger_evidence_refs WHERE owner_id=? AND {column}=?
         AND kind=? AND source_id=? AND receipt_sequence IS ? AND goal_receipt_sequence IS ?
         ORDER BY sequence LIMIT 1"
    ))
    .bind(&ctx.owner)
    .bind(subject.id().to_string())
    .bind(evidence.kind.as_str())
    .bind(&evidence.source_id)
    .bind(ledger)
    .bind(goal)
    .fetch_optional(c)
    .await
    .map_err(unavailable)?;
    id.map(|id| Uuid::parse_str(&id).map_err(unavailable))
        .transpose()
}

pub(super) async fn insert(
    c: &mut Conn,
    ctx: &Ctx<'_>,
    subject: WorkSubject,
    row: &Target,
    evidence: &EvidenceInput,
) -> Result<Uuid> {
    let column = subject_column(subject);
    let capped: bool = sqlx::query_scalar(&format!(
        "SELECT EXISTS(SELECT 1 FROM ledger_evidence_refs WHERE owner_id=? AND {column}=?
         LIMIT 1 OFFSET ?)"
    ))
    .bind(&ctx.owner)
    .bind(subject.id().to_string())
    .bind(SUBJECT_EVIDENCE_LIMIT - 1)
    .fetch_one(&mut *c)
    .await
    .map_err(unavailable)?;
    if capped {
        return Err(ResourceError::Conflict("ledger_evidence_limit"));
    }
    let id = Uuid::new_v4();
    let (task, goal) = subject_ids(subject);
    let (receipt_sequence, goal_receipt_sequence) = receipt_sequences(evidence.verification);
    sqlx::query("INSERT INTO ledger_evidence_refs(id,owner_id,conversation_id,task_id,goal_id,kind,
          source_id,source_ms,reason,receipt_sequence,goal_receipt_sequence,recorded_by,recorded_ms,command_id)
          VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?,?)")
        .bind(id.to_string()).bind(&ctx.owner).bind(&row.conversation_id).bind(task).bind(goal)
        .bind(evidence.kind.as_str()).bind(&evidence.source_id).bind(evidence.source_ms)
        .bind(&evidence.reason).bind(receipt_sequence).bind(goal_receipt_sequence).bind(ctx.caller.actor().as_str())
        .bind(ctx.now).bind(ctx.command_id).execute(c).await.map_err(unavailable)?;
    Ok(id)
}
