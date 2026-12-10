use super::*;

pub(in crate::ledger) async fn record_progress(
    c: &mut Conn,
    ctx: &Ctx<'_>,
    command: &WorkProgressRecord,
) -> Result<LedgerReceipt> {
    const KIND: &str = "work.progress.record";
    let subject = command.subject;
    let row = enter(c, ctx, subject, command.expected_revision).await?;
    let proof = evidence::check_source(c, ctx, &row, &command.evidence).await?;
    let fingerprint = fingerprint(c, ctx, &row, command, proof.as_ref()).await?;
    let verified = proof.is_some();
    let occurred_ms = proof.map_or(command.evidence.source_ms.min(ctx.now), |fact| {
        fact.occurred_ms
    });
    let existing: Option<String> = sqlx::query_scalar(
        "SELECT evidence_id FROM ledger_progress_marks WHERE owner_id=? AND subject_kind=?
          AND subject_id=? AND kind=? AND fingerprint=? AND verified>=? ORDER BY verified DESC LIMIT 1",
    )
    .bind(&ctx.owner).bind(subject.kind()).bind(subject.id().to_string())
    .bind(command.progress_kind.as_str()).bind(&fingerprint).bind(verified)
    .fetch_optional(&mut *c).await.map_err(unavailable)?;
    if let Some(id) = existing {
        return Ok(receipt(
            ctx,
            KIND,
            subject,
            row.revision,
            Some(Uuid::parse_str(&id).map_err(unavailable)?),
            false,
        ));
    }

    let evidence = evidence::insert(c, ctx, subject, &row, &command.evidence).await?;
    sqlx::query(
        "INSERT INTO ledger_progress_marks(owner_id,conversation_id,subject_kind,subject_id,
         evidence_id,kind,fingerprint,verified,occurred_ms,summary) VALUES(?,?,?,?,?,?,?,?,?,?)",
    )
    .bind(&ctx.owner)
    .bind(&row.conversation_id)
    .bind(subject.kind())
    .bind(subject.id().to_string())
    .bind(evidence.to_string())
    .bind(command.progress_kind.as_str())
    .bind(fingerprint)
    .bind(verified)
    .bind(occurred_ms)
    .bind(&command.summary)
    .execute(&mut *c)
    .await
    .map_err(unavailable)?;
    advance(c, ctx, subject, &row, KIND, Some(evidence)).await
}

async fn fingerprint(
    c: &mut Conn,
    ctx: &Ctx<'_>,
    row: &Target,
    command: &WorkProgressRecord,
    proof: Option<&evidence::ReceiptFact>,
) -> Result<String> {
    let source = &command.evidence;
    let invalid = ResourceError::Conflict("ledger_progress_unsubstantiated");
    match command.progress_kind {
        ProgressKind::Checkpoint => {
            let checkpoint = row.checkpoint.as_deref().ok_or(invalid)?;
            if let Verification::Verified { receipt } = source.verification {
                if !checkpoint_receipt(c, &ctx.owner, command.subject, receipt).await? {
                    return Err(invalid);
                }
            }
            // Source IDs, timestamps and summaries can change while the
            // actual checkpoint stays the same.
            Ok(crate::digest(checkpoint.trim()))
        }
        ProgressKind::Deliverable => {
            if proof.is_some_and(|fact| {
                let subject = command.subject.id().to_string();
                let exact_subject = fact.entity_id == subject
                    || (source.kind == WorkEvidenceKind::Task
                        && source.source_id == fact.entity_id);
                !exact_subject
                    || !matches!(
                        fact.event.as_str(),
                        "task.completed" | "goal.completed_event"
                    )
            }) {
                return Err(invalid);
            }
            let allowed = matches!(
                source.kind,
                WorkEvidenceKind::Message | WorkEvidenceKind::PullRequest
            ) || settled(c, ctx, &row.conversation_id, source, true).await?;
            if !allowed {
                return Err(invalid);
            }
            Ok(source_fingerprint(source))
        }
        ProgressKind::BlockerResolution => {
            if !settled(c, ctx, &row.conversation_id, source, false).await? {
                return Err(invalid);
            }
            Ok(source_fingerprint(source))
        }
    }
}

fn source_fingerprint(source: &EvidenceInput) -> String {
    crate::digest(&format!("{}:{}", source.kind.as_str(), source.source_id))
}

async fn settled(
    c: &mut Conn,
    ctx: &Ctx<'_>,
    conversation: &str,
    source: &EvidenceInput,
    deliverable: bool,
) -> Result<bool> {
    let query = match (deliverable, source.kind) {
        (true, WorkEvidenceKind::Task) => {
            "SELECT lifecycle='completed' FROM ledger_tasks WHERE owner_id=? AND id=?"
        }
        (false, WorkEvidenceKind::Dependency) => {
            "SELECT state='satisfied' FROM ledger_dependencies WHERE owner_id=? AND id=?"
        }
        (false, WorkEvidenceKind::Request) => {
            "SELECT state='satisfied' FROM ledger_requests WHERE owner_id=? AND id=?"
        }
        (_, WorkEvidenceKind::Receipt) => {
            let receipt =
                EvidenceReceipt::from_source_id(&source.source_id).ok_or(ResourceError::Invalid)?;
            let fact = evidence::receipt_event(c, &ctx.owner, conversation, receipt).await?;
            return Ok(if deliverable {
                matches!(
                    fact.event.as_str(),
                    "task.completed" | "goal.completed_event"
                )
            } else {
                fact.event == "request.satisfied"
            });
        }
        _ => return Ok(false),
    };
    Ok(sqlx::query_scalar(query)
        .bind(&ctx.owner)
        .bind(&source.source_id)
        .fetch_optional(c)
        .await
        .map_err(unavailable)?
        .unwrap_or(false))
}

async fn checkpoint_receipt(
    c: &mut Conn,
    owner: &str,
    subject: WorkSubject,
    receipt: EvidenceReceipt,
) -> Result<bool> {
    let (query, sequence) = match (subject, receipt) {
        (WorkSubject::Task { .. }, EvidenceReceipt::LedgerEvent { sequence }) => (
            "SELECT max(sequence) FROM ledger_events WHERE owner_id=? AND entity='task'
             AND entity_id=? AND event='task.checkpointed'",
            sequence,
        ),
        (WorkSubject::Goal { .. }, EvidenceReceipt::GoalEvent { sequence }) => (
            "SELECT max(sequence) FROM ledger_goal_events WHERE owner_id=? AND goal_id=?
             AND event='goal.updated'",
            sequence,
        ),
        _ => return Ok(false),
    };
    let latest: Option<i64> = sqlx::query_scalar(query)
        .bind(owner)
        .bind(subject.id().to_string())
        .fetch_one(c)
        .await
        .map_err(unavailable)?;
    Ok(latest == Some(sequence))
}
