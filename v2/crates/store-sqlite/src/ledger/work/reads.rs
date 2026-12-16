use super::*;
use sqlx::Row;

pub(in crate::ledger) async fn load_fields(
    c: &mut Conn,
    owner: &str,
    subject: WorkSubject,
) -> Result<WorkFields> {
    let fields = stored_fields(c, owner, subject)
        .await?
        .map(|fields| serde_json::from_str(&fields).map_err(unavailable))
        .transpose()
        .map(Option::unwrap_or_default)?;
    with_task_goal(c, owner, subject, fields).await
}

// List summaries can still describe canonical task state when optional
// metadata was written by a different version or can no longer be decoded.
pub(in crate::ledger) async fn summary_fields(
    c: &mut Conn,
    owner: &str,
    subject: WorkSubject,
) -> Result<WorkFields> {
    let fields = stored_fields(c, owner, subject).await?;
    let fields = decode_summary_fields(fields.as_deref());
    let fields = with_task_goal(c, owner, subject, fields).await?;
    reconcile_gates(c, owner, subject, fields).await
}

pub(in crate::ledger) async fn effective_fields(
    c: &mut Conn,
    owner: &str,
    subject: WorkSubject,
) -> Result<WorkFields> {
    let fields = load_fields(c, owner, subject).await?;
    reconcile_gates(c, owner, subject, fields).await
}

async fn reconcile_gates(
    c: &mut Conn,
    owner: &str,
    subject: WorkSubject,
    mut fields: WorkFields,
) -> Result<WorkFields> {
    if fields.gates.is_empty() {
        return Ok(fields);
    }
    let id = subject.id().to_string();
    let last_delta: Option<i64> = sqlx::query_scalar(
        "SELECT max(at) FROM (
            SELECT occurred_ms AS at FROM ledger_progress_marks
             WHERE owner_id=?1 AND subject_kind=?2 AND subject_id=?3
               AND verified=1 AND kind IN ('deliverable','blocker_resolution')
            UNION ALL
            SELECT recorded_ms AS at FROM ledger_goal_iterations
             WHERE owner_id=?1 AND (CASE ?2 WHEN 'goal' THEN goal_id ELSE task_id END)=?3
               AND json_extract(outcome,'$.audit.kind')='outcome_delta'
               AND json_extract(outcome,'$.outcome')='progress'
               AND json_extract(outcome,'$.no_progress_passes')=0
        )",
    )
    .bind(owner)
    .bind(subject.kind())
    .bind(&id)
    .fetch_one(&mut *c)
    .await
    .map_err(unavailable)?;
    let legacy: Option<i64> = if fields.gates.iter().any(|gate| gate.recorded_ms.is_none()) {
        let query = match subject {
            WorkSubject::Task { .. } => {
                "SELECT max(occurred_ms) FROM ledger_events
                WHERE owner_id=? AND entity='task' AND entity_id=? AND event='work.fields.update'"
            }
            WorkSubject::Goal { .. } => {
                "SELECT max(occurred_ms) FROM ledger_goal_events
                WHERE owner_id=? AND goal_id=? AND event='work.fields.update'"
            }
        };
        sqlx::query_scalar(query)
            .bind(owner)
            .bind(&id)
            .fetch_one(&mut *c)
            .await
            .map_err(unavailable)?
    } else {
        None
    };
    for gate in std::mem::take(&mut fields.gates) {
        let mut superseded = gate.owner_policy.is_none()
            && last_delta
                .zip(gate.recorded_ms.or(legacy))
                .is_some_and(|(newer, recorded)| newer > recorded);
        if let Some(work) = gate
            .work_task_id
            .filter(|_| gate.owner_policy.is_none() && !superseded)
        {
            superseded = sqlx::query_scalar(
                "SELECT EXISTS(SELECT 1 FROM ledger_tasks
                    WHERE id=? AND owner_id=? AND lifecycle='completed'
                      AND json_array_length(completion,'$.evidence')>0)",
            )
            .bind(work.to_string())
            .bind(owner)
            .fetch_one(&mut *c)
            .await
            .map_err(unavailable)?;
        }
        if superseded {
            fields.superseded_gates.push(gate);
        } else {
            fields.gates.push(gate);
        }
    }
    Ok(fields)
}

pub(in crate::ledger) fn decode_summary_fields(fields: Option<&str>) -> WorkFields {
    fields
        .and_then(|fields| serde_json::from_str(fields).ok())
        .unwrap_or_default()
}

async fn with_task_goal(
    c: &mut Conn,
    owner: &str,
    subject: WorkSubject,
    mut fields: WorkFields,
) -> Result<WorkFields> {
    if let WorkSubject::Task { id } = subject {
        fields.goal = task_links::goal_for_task(c, owner, &id.to_string())
            .await?
            .map_or(GoalLink::Unknown, |goal_id| GoalLink::Linked { goal_id });
    }
    Ok(fields)
}

async fn stored_fields(c: &mut Conn, owner: &str, subject: WorkSubject) -> Result<Option<String>> {
    let column = subject_column(subject);
    let row = sqlx::query(&format!(
        "SELECT fields FROM ledger_work_fields WHERE owner_id=? AND {column}=?"
    ))
    .bind(owner)
    .bind(subject.id().to_string())
    .fetch_optional(c)
    .await
    .map_err(unavailable)?;
    row.map(|row| row.try_get("fields").map_err(unavailable))
        .transpose()
}

pub(in crate::ledger) async fn local_evidence(
    c: &mut Conn,
    owner: &str,
    subject: WorkSubject,
    id: Uuid,
) -> Result<EvidenceRef> {
    let row = evidence_row(c, owner, subject, id)
        .await?
        .ok_or(ResourceError::NotFound)?;
    evidence_ref(&row)
}

pub(super) async fn summary_evidence(
    c: &mut Conn,
    owner: &str,
    subject: WorkSubject,
    id: Uuid,
) -> Result<Option<EvidenceRef>> {
    Ok(evidence_row(c, owner, subject, id)
        .await?
        .and_then(|row| evidence_ref(&row).ok()))
}

async fn evidence_row(
    c: &mut Conn,
    owner: &str,
    subject: WorkSubject,
    id: Uuid,
) -> Result<Option<sqlx::sqlite::SqliteRow>> {
    let column = subject_column(subject);
    sqlx::query(&format!(
        "SELECT * FROM ledger_evidence_refs WHERE owner_id=? AND {column}=? AND id=?"
    ))
    .bind(owner)
    .bind(subject.id().to_string())
    .bind(id.to_string())
    .fetch_optional(c)
    .await
    .map_err(unavailable)
}

pub(in crate::ledger) async fn evidence_page(
    c: &mut Conn,
    owner: &str,
    subject: WorkSubject,
) -> Result<(Vec<EvidenceRef>, u64)> {
    let column = subject_column(subject);
    let id = subject.id().to_string();
    let total: i64 = sqlx::query_scalar(&format!(
        "SELECT count(*) FROM ledger_evidence_refs WHERE owner_id=? AND {column}=?"
    ))
    .bind(owner)
    .bind(&id)
    .fetch_one(&mut *c)
    .await
    .map_err(unavailable)?;
    let rows = sqlx::query(&format!("SELECT * FROM ledger_evidence_refs WHERE owner_id=? AND {column}=? ORDER BY sequence DESC LIMIT 50"))
        .bind(owner).bind(&id).fetch_all(c).await.map_err(unavailable)?;
    Ok((
        rows.iter().map(evidence_ref).collect::<Result<_>>()?,
        total as u64,
    ))
}

fn evidence_ref(row: &sqlx::sqlite::SqliteRow) -> Result<EvidenceRef> {
    let kind: String = row.try_get("kind").map_err(unavailable)?;
    let actor: String = row.try_get("recorded_by").map_err(unavailable)?;
    let receipt = match (
        row.try_get("receipt_sequence").map_err(unavailable)?,
        row.try_get("goal_receipt_sequence").map_err(unavailable)?,
    ) {
        (Some(sequence), None) => Some(EvidenceReceipt::LedgerEvent { sequence }),
        (None, Some(sequence)) => Some(EvidenceReceipt::GoalEvent { sequence }),
        (None, None) => None,
        (Some(_), Some(_)) => return Err(ResourceError::Unavailable),
    };
    Ok(EvidenceRef {
        id: Uuid::parse_str(row.try_get("id").map_err(unavailable)?).map_err(unavailable)?,
        recorded_by: LedgerActor::parse(&actor).ok_or(ResourceError::Unavailable)?,
        recorded_ms: row.try_get("recorded_ms").map_err(unavailable)?,
        evidence: EvidenceInput {
            kind: WorkEvidenceKind::parse(&kind).ok_or(ResourceError::Unavailable)?,
            source_id: row.try_get("source_id").map_err(unavailable)?,
            source_ms: row.try_get("source_ms").map_err(unavailable)?,
            reason: row.try_get("reason").map_err(unavailable)?,
            verification: receipt.map_or(Verification::Reported, |receipt| {
                Verification::Verified { receipt }
            }),
        },
    })
}

const PROGRESS: &str =
    "SELECT e.*,p.kind AS progress_kind,p.summary,p.occurred_ms,p.subject_kind,p.subject_id,
            m.sequence AS message_sequence
     FROM ledger_progress_marks p JOIN ledger_evidence_refs e
       ON e.owner_id=p.owner_id AND e.id=p.evidence_id
     LEFT JOIN messages m ON e.kind='message' AND m.id=e.source_id
       AND m.owner_id=p.owner_id AND m.conversation_id=p.conversation_id
       AND m.actor_kind='owner' AND NOT EXISTS(
           SELECT 1 FROM message_revisions rev
           WHERE rev.target_message_id=m.id OR rev.notice_message_id=m.id
       )";

pub(in crate::ledger) async fn progress_on_subject(
    c: &mut Conn,
    owner: &str,
    subject: WorkSubject,
    verified: bool,
) -> Result<Option<ProgressMark>> {
    let row = sqlx::query(&format!(
        "{PROGRESS} WHERE p.owner_id=? AND p.subject_kind=?
        AND p.subject_id=? AND p.verified=? ORDER BY p.occurred_ms DESC,p.sequence DESC LIMIT 1"
    ))
    .bind(owner)
    .bind(subject.kind())
    .bind(subject.id().to_string())
    .bind(verified)
    .fetch_optional(c)
    .await
    .map_err(unavailable)?;
    Ok(row.as_ref().and_then(|row| progress(row).ok()))
}

pub(in crate::ledger) async fn progress_in_thread(
    c: &mut Conn,
    owner: &str,
    conversation: &str,
    outcome_since_ms: Option<i64>,
) -> Result<Option<ProgressMark>> {
    let row = sqlx::query(&format!(
        "{PROGRESS} WHERE p.owner_id=? AND p.conversation_id=?
        AND p.verified=1 AND p.occurred_ms>=?3 AND (?4 OR p.kind<>'checkpoint')
        ORDER BY p.occurred_ms DESC,p.sequence DESC LIMIT 1"
    ))
    .bind(owner)
    .bind(conversation)
    .bind(outcome_since_ms.unwrap_or(i64::MIN))
    .bind(outcome_since_ms.is_none())
    .fetch_optional(c)
    .await
    .map_err(unavailable)?;
    Ok(row.as_ref().and_then(|row| progress(row).ok()))
}

fn progress(row: &sqlx::sqlite::SqliteRow) -> Result<ProgressMark> {
    let id =
        Uuid::parse_str(row.try_get("subject_id").map_err(unavailable)?).map_err(unavailable)?;
    let subject = match row.try_get("subject_kind").map_err(unavailable)? {
        "task" => WorkSubject::Task {
            id: LedgerTaskId(id),
        },
        "goal" => WorkSubject::Goal {
            id: LedgerGoalId(id),
        },
        _ => return Err(ResourceError::Unavailable),
    };
    let kind: String = row.try_get("progress_kind").map_err(unavailable)?;
    Ok(ProgressMark {
        subject,
        progress_kind: ProgressKind::parse(&kind).ok_or(ResourceError::Unavailable)?,
        occurred_ms: row.try_get("occurred_ms").map_err(unavailable)?,
        summary: row.try_get("summary").map_err(unavailable)?,
        evidence: evidence_ref(row)?,
        message_sequence: row.try_get("message_sequence").map_err(unavailable)?,
    })
}
