//! A canonical task handoff is acknowledged explicitly, never inferred from prose.
use super::*;
use orkestr_v2_contracts::{
    ledger::{LedgerTaskId, TaskControl, TaskLifecycle},
    ThreadHandoffCompletionWake, ThreadHandoffDecision, ThreadHandoffRequest, ThreadHandoffRespond,
    ThreadHandoffState, ThreadHandoffView,
};

mod decision;

pub(super) fn summary(handoff: &ThreadHandoffView) -> String {
    match handoff.state {
        ThreadHandoffState::Accepted => format!(
            "The receiver explicitly accepted responsibility into task {}. Task completion is tracked separately; it does not automatically wake the source thread. Record a timed task check when its later result is needed.",
            handoff.receiver_task_id.map_or_else(|| "unavailable".into(), |id| id.to_string()),
        ),
        ThreadHandoffState::Proposed => "Responsibility remains with the source thread until the receiver explicitly accepts.".into(),
        ThreadHandoffState::Declined => "The receiver declined the handoff. Responsibility remains with the source thread.".into(),
        ThreadHandoffState::Unavailable => "This handoff is unavailable. Responsibility remains with the source thread; inspect its recorded reason.".into(),
    }
}

impl Store {
    /// Internal projection with explicit caller authority. An agent's ledger
    /// grant does not bypass the relationship checks on fresh receiver state.
    pub(crate) async fn thread_handoff_projection(
        tx: &mut SqliteConnection,
        owner: &str,
        ask: Uuid,
        require_relationship: bool,
    ) -> R<Option<ThreadHandoffView>> {
        let row = sqlx::query("SELECT * FROM thread_asks WHERE id=? AND owner_id=?")
            .bind(ask.to_string())
            .bind(owner)
            .fetch_optional(&mut *tx)
            .await
            .map_err(unavailable)?;
        match row {
            Some(row) => view_in(tx, &row, require_relationship).await,
            None => Ok(None),
        }
    }
}

pub(super) fn request_digest(request: &ThreadAskRequest) -> R<String> {
    Ok(match &request.handoff {
        None => crate::digest(&request.text),
        Some(handoff) => {
            crate::digest(&serde_json::to_string(&(&request.text, handoff)).map_err(unavailable)?)
        }
    })
}

pub(super) async fn existing(
    tx: &mut SqliteConnection,
    caller: &Caller,
    source: &ConversationId,
    request: &ThreadAskRequest,
) -> R<Option<SqliteRow>> {
    let Some(handoff) = &request.handoff else {
        return Ok(None);
    };
    directory::target_access(tx, caller, source, &request.target_conversation_id).await?;
    let row = sqlx::query(
        "SELECT a.* FROM thread_ask_handoffs h JOIN thread_asks a ON a.id=h.ask_id AND a.owner_id=h.owner_id
         WHERE h.owner_id=? AND a.source_conversation_id=? AND h.source_task_id=? AND h.source_task_revision=?
         AND a.target_conversation_id=? AND a.text_digest=? ORDER BY a.created_ms DESC,a.id DESC LIMIT 1",
    )
    .bind(caller.owner.to_string()).bind(source.to_string())
    .bind(handoff.source_task_id.to_string()).bind(handoff.expected_source_task_revision)
    .bind(request.target_conversation_id.to_string()).bind(request_digest(request)?)
    .fetch_optional(&mut *tx).await.map_err(unavailable)?;
    if row.is_some() {
        return Ok(row);
    }
    let active: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM thread_ask_handoffs h JOIN thread_asks a ON a.id=h.ask_id AND a.owner_id=h.owner_id
         WHERE h.owner_id=? AND a.source_conversation_id=? AND h.source_task_id=? AND h.source_task_revision=? AND h.decision IS NOT 'declined')",
    ).bind(caller.owner.to_string()).bind(source.to_string())
        .bind(handoff.source_task_id.to_string()).bind(handoff.expected_source_task_revision)
        .fetch_one(tx).await.map_err(unavailable)?;
    if active {
        return Err(ResourceError::Conflict("thread_handoff_already_proposed"));
    }
    Ok(None)
}

pub(super) async fn task_current(
    tx: &mut SqliteConnection,
    owner: &str,
    conversation: &str,
    task: LedgerTaskId,
    revision: i64,
) -> R<()> {
    let row = sqlx::query(
        "SELECT t.revision,t.lifecycle,t.control FROM ledger_tasks t
         JOIN ledger_enrollments e ON e.owner_id=t.owner_id AND e.conversation_id=t.conversation_id
         WHERE t.owner_id=? AND t.conversation_id=? AND t.id=?",
    )
    .bind(owner)
    .bind(conversation)
    .bind(task.to_string())
    .fetch_optional(tx)
    .await
    .map_err(unavailable)?
    .ok_or(ResourceError::NotFound)?;
    if row.get::<i64, _>("revision") != revision {
        return Err(ResourceError::Conflict("thread_handoff_task_revision"));
    }
    if row.get::<&str, _>("control") != "enabled"
        || !matches!(row.get::<&str, _>("lifecycle"), "active" | "planned")
    {
        return Err(ResourceError::Conflict("thread_handoff_task_unavailable"));
    }
    Ok(())
}

pub(super) async fn validate(
    tx: &mut SqliteConnection,
    caller: &Caller,
    source: &ConversationId,
    request: &ThreadAskRequest,
) -> R<()> {
    let Some(handoff) = &request.handoff else {
        return Ok(());
    };
    task_current(
        tx,
        &caller.owner.to_string(),
        &source.to_string(),
        handoff.source_task_id,
        handoff.expected_source_task_revision,
    )
    .await?;
    let target_enrolled: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM ledger_enrollments WHERE owner_id=? AND conversation_id=?)",
    )
    .bind(caller.owner.to_string())
    .bind(request.target_conversation_id.to_string())
    .fetch_one(&mut *tx)
    .await
    .map_err(unavailable)?;
    if !target_enrolled {
        return Err(ResourceError::Conflict(
            "thread_handoff_target_not_enrolled",
        ));
    }
    for evidence in &handoff.evidence_ids {
        let found: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM ledger_evidence_refs WHERE owner_id=? AND conversation_id=? AND task_id=? AND id=?)",
        ).bind(caller.owner.to_string()).bind(source.to_string())
            .bind(handoff.source_task_id.to_string()).bind(evidence.to_string())
            .fetch_one(&mut *tx).await.map_err(unavailable)?;
        if !found {
            return Err(ResourceError::NotFound);
        }
    }
    Ok(())
}

pub(super) async fn record(
    tx: &mut SqliteConnection,
    owner: &OwnerId,
    source: &ConversationId,
    target: &ConversationId,
    ask: Uuid,
    handoff: Option<&ThreadHandoffRequest>,
) -> R<()> {
    let Some(handoff) = handoff else {
        return Ok(());
    };
    let cut = |conversation: &ConversationId| {
        sqlx::query_scalar::<_, i64>(
            "SELECT coalesce(max(e.sequence),0) FROM production_stop_boundaries b JOIN events e ON e.id=b.event_id
             WHERE b.owner_id=? AND b.conversation_id=?",
        ).bind(owner.to_string()).bind(conversation.to_string())
    };
    let source_cut = cut(source).fetch_one(&mut *tx).await.map_err(unavailable)?;
    let target_cut = cut(target).fetch_one(&mut *tx).await.map_err(unavailable)?;
    sqlx::query(
        "INSERT INTO thread_ask_handoffs(ask_id,owner_id,source_task_id,source_task_revision,desired_result,evidence_ids,source_stop_sequence,target_stop_sequence)
         VALUES(?,?,?,?,?,?,?,?)",
    ).bind(ask.to_string()).bind(owner.to_string()).bind(handoff.source_task_id.to_string())
        .bind(handoff.expected_source_task_revision).bind(&handoff.desired_result)
        .bind(serde_json::to_string(&handoff.evidence_ids).map_err(unavailable)?)
        .bind(source_cut).bind(target_cut).execute(tx).await.map_err(unavailable)?;
    Ok(())
}

pub(super) async fn view(
    tx: &mut SqliteConnection,
    ask: &SqliteRow,
) -> R<Option<ThreadHandoffView>> {
    view_in(tx, ask, true).await
}

async fn view_in(
    tx: &mut SqliteConnection,
    ask: &SqliteRow,
    require_relationship: bool,
) -> R<Option<ThreadHandoffView>> {
    let row = sqlx::query("SELECT h.*,t.lifecycle AS receiver_lifecycle,t.control AS receiver_control FROM thread_ask_handoffs h LEFT JOIN ledger_tasks t ON t.owner_id=h.owner_id AND t.id=h.receiver_task_id WHERE h.ask_id=? AND h.owner_id=?")
        .bind(ask.get::<String, _>("id")).bind(ask.get::<String, _>("owner_id"))
        .fetch_optional(&mut *tx).await.map_err(unavailable)?;
    let Some(row) = row else { return Ok(None) };
    let refusal = if row.get::<Option<&str>, _>("decision").is_none() {
        decision::pending_refusal(tx, ask, &row).await?
    } else if require_relationship && row.get::<Option<&str>, _>("decision") == Some("accepted") {
        decision::relationship_refusal(tx, ask, &row).await?
    } else {
        None
    };
    let state = match row.get::<Option<&str>, _>("decision") {
        Some("accepted") => ThreadHandoffState::Accepted,
        Some("declined") => ThreadHandoffState::Declined,
        None if refusal.is_some() => ThreadHandoffState::Unavailable,
        None => ThreadHandoffState::Proposed,
        _ => return Err(ResourceError::Unavailable),
    };
    let receiver = row
        .get::<Option<&str>, _>("receiver_task_id")
        .map(uuid)
        .transpose()?
        .map(LedgerTaskId);
    Ok(Some(ThreadHandoffView {
        ask_id: uuid(ask.get("id"))?,
        revision: row.get("revision"),
        state,
        source_task_id: LedgerTaskId(uuid(row.get("source_task_id"))?),
        source_task_revision: row.get("source_task_revision"),
        desired_result: row.get("desired_result"),
        evidence_ids: serde_json::from_str(row.get("evidence_ids")).map_err(unavailable)?,
        responsible_conversation_id: ConversationId(uuid(ask.get(
            if state == ThreadHandoffState::Accepted {
                "target_conversation_id"
            } else {
                "source_conversation_id"
            },
        ))?),
        receiver_task_id: receiver,
        receiver_task_revision: row.get("receiver_task_revision"),
        receiver_task_lifecycle: if refusal.is_none() {
            row.get::<Option<&str>, _>("receiver_lifecycle")
                .map(|state| TaskLifecycle::parse(state).ok_or(ResourceError::Unavailable))
                .transpose()?
        } else {
            None
        },
        receiver_task_control: if refusal.is_none() {
            row.get::<Option<&str>, _>("receiver_control")
                .map(|state| TaskControl::parse(state).ok_or(ResourceError::Unavailable))
                .transpose()?
        } else {
            None
        },
        decision_run_id: row
            .get::<Option<&str>, _>("decision_run_id")
            .map(uuid)
            .transpose()?,
        decided_ms: row.get("decided_ms"),
        reason: row
            .get::<Option<String>, _>("reason")
            .or_else(|| refusal.map(str::to_owned)),
        completion_wake: ThreadHandoffCompletionWake::None,
    }))
}
