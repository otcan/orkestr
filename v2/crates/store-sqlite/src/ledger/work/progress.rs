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
            ) || completed_source(c, ctx, &row.conversation_id, source).await?;
            if !allowed {
                return Err(invalid);
            }
            Ok(source_fingerprint(source))
        }
        ProgressKind::BlockerResolution => {
            if !resolved_blocker(c, ctx, row, command, proof).await? {
                return Err(invalid);
            }
            Ok(source_fingerprint(source))
        }
    }
}

fn source_fingerprint(source: &EvidenceInput) -> String {
    crate::digest(&format!("{}:{}", source.kind.as_str(), source.source_id))
}

async fn completed_source(
    c: &mut Conn,
    ctx: &Ctx<'_>,
    conversation: &str,
    source: &EvidenceInput,
) -> Result<bool> {
    match source.kind {
        WorkEvidenceKind::Task => sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM ledger_tasks WHERE owner_id=? AND conversation_id=?
                 AND id=? AND lifecycle='completed')",
        )
        .bind(&ctx.owner)
        .bind(conversation)
        .bind(&source.source_id)
        .fetch_one(c)
        .await
        .map_err(unavailable),
        WorkEvidenceKind::Receipt => {
            let receipt =
                EvidenceReceipt::from_source_id(&source.source_id).ok_or(ResourceError::Invalid)?;
            let fact = evidence::receipt_event(c, &ctx.owner, conversation, receipt).await?;
            Ok(matches!(
                fact.event.as_str(),
                "task.completed" | "goal.completed_event"
            ))
        }
        _ => Ok(false),
    }
}

async fn resolved_blocker(
    c: &mut Conn,
    ctx: &Ctx<'_>,
    row: &Target,
    command: &WorkProgressRecord,
    proof: Option<&evidence::ReceiptFact>,
) -> Result<bool> {
    let source = &command.evidence;
    let reported;
    let (kind, id) = if source.kind == WorkEvidenceKind::Receipt {
        let receipt =
            EvidenceReceipt::from_source_id(&source.source_id).ok_or(ResourceError::Invalid)?;
        let fact = if let Some(fact) = proof {
            if source.verification != (Verification::Verified { receipt }) {
                return Ok(false);
            }
            fact
        } else {
            reported =
                evidence::receipt_event(c, &ctx.owner, &row.conversation_id, receipt).await?;
            &reported
        };
        if fact.event != "request.satisfied" {
            return Ok(false);
        }
        (WorkEvidenceKind::Request, fact.entity_id.as_str())
    } else {
        (source.kind, source.source_id.as_str())
    };
    let origins = match kind {
        WorkEvidenceKind::Dependency => {
            "SELECT task_id,NULL AS goal_id FROM ledger_dependencies
             WHERE owner_id=?1 AND id=?2 AND conversation_id=?3 AND state='satisfied'"
        }
        WorkEvidenceKind::Request => {
            "SELECT r.task_id,p.goal_id FROM ledger_requests r
             LEFT JOIN ledger_goal_proposals p ON p.request_id=r.id
             WHERE r.owner_id=?1 AND r.id=?2 AND r.conversation_id=?3 AND r.state='satisfied'"
        }
        _ => return Ok(false),
    };
    let query = format!(
        "WITH origins AS ({origins})
         SELECT EXISTS(SELECT 1 FROM origins o WHERE
           (?4='task' AND o.task_id=?5)
           OR (?4='goal' AND (
                o.goal_id=?5 OR EXISTS(SELECT 1 FROM ledger_work_fields f
                  WHERE f.owner_id=?1 AND f.task_id=o.task_id AND f.linked_goal_id=?5)
                OR EXISTS(SELECT 1 FROM ledger_goals g JOIN json_each(g.state,'$.linked_task_ids') t
                  WHERE g.owner_id=?1 AND g.id=?5 AND t.value=o.task_id)
           )))"
    );
    sqlx::query_scalar(&query)
        .bind(&ctx.owner)
        .bind(id)
        .bind(&row.conversation_id)
        .bind(command.subject.kind())
        .bind(command.subject.id().to_string())
        .fetch_one(c)
        .await
        .map_err(unavailable)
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
