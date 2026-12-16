//! Receiver-authenticated acknowledgment of an exact handoff.
use super::*;

pub(super) async fn pending_refusal(
    tx: &mut SqliteConnection,
    ask: &SqliteRow,
    handoff: &SqliteRow,
) -> R<Option<&'static str>> {
    if ask.get::<Option<&str>, _>("outcome") == Some("failed") {
        return Ok(Some("thread_handoff_ask_failed"));
    }
    if now_ms() - ask.get::<i64, _>("created_ms") > THREAD_ASK_EXPIRY_MS {
        return Ok(Some("thread_handoff_expired"));
    }
    if let Some(reason) = relationship_refusal(tx, ask, handoff).await? {
        return Ok(Some(reason));
    }
    match task_current(
        tx,
        ask.get("owner_id"),
        ask.get("source_conversation_id"),
        LedgerTaskId(uuid(handoff.get("source_task_id"))?),
        handoff.get("source_task_revision"),
    )
    .await
    {
        Ok(()) => Ok(None),
        Err(ResourceError::Conflict(code)) => Ok(Some(code)),
        Err(ResourceError::NotFound) => Ok(Some("thread_handoff_task_unavailable")),
        Err(error) => Err(error),
    }
}

/// A fixed acceptance remains historical fact after authority changes. Fresh
/// receiver state still requires this relationship's grant and Stop fences.
pub(super) async fn relationship_refusal(
    tx: &mut SqliteConnection,
    ask: &SqliteRow,
    handoff: &SqliteRow,
) -> R<Option<&'static str>> {
    let owner = OwnerId(uuid(ask.get("owner_id"))?);
    let source: String = ask.get("source_conversation_id");
    let target: String = ask.get("target_conversation_id");
    if unavailable_conversation(tx, &owner, &source).await?
        || unavailable_conversation(tx, &owner, &target).await?
    {
        return Ok(Some("thread_handoff_conversation_unavailable"));
    }
    let allowed: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM thread_ask_grants WHERE owner_id=? AND conversation_id=?
         AND generation=? AND grant_hash IS NOT NULL
         AND (targets_json IS NULL OR ? IN (SELECT value FROM json_each(targets_json))))",
    )
    .bind(owner.to_string())
    .bind(&source)
    .bind(ask.get::<i64, _>("grant_generation"))
    .bind(&target)
    .fetch_one(&mut *tx)
    .await
    .map_err(unavailable)?;
    if !allowed {
        return Ok(Some("thread_handoff_grant_changed"));
    }
    for (conversation, cut) in [
        (&source, handoff.get::<i64, _>("source_stop_sequence")),
        (&target, handoff.get::<i64, _>("target_stop_sequence")),
    ] {
        let revoked: bool = sqlx::query_scalar(&format!(
            "SELECT {}",
            crate::history_import::timers::input::stop_revoked("?1", "?2", "?3"),
        ))
        .bind(owner.to_string())
        .bind(conversation)
        .bind(cut)
        .fetch_one(&mut *tx)
        .await
        .map_err(unavailable)?;
        if revoked {
            return Ok(Some("thread_handoff_owner_stop"));
        }
    }
    Ok(None)
}

async fn incoming(
    tx: &mut SqliteConnection,
    caller: &Caller,
    conversation: &ConversationId,
    ask: Uuid,
) -> R<(SqliteRow, SqliteRow)> {
    directory::available_source(tx, caller, conversation).await?;
    let row = sqlx::query(
        "SELECT * FROM thread_asks WHERE id=? AND owner_id=? AND target_conversation_id=?",
    )
    .bind(ask.to_string())
    .bind(caller.owner.to_string())
    .bind(conversation.to_string())
    .fetch_optional(&mut *tx)
    .await
    .map_err(unavailable)?
    .ok_or(ResourceError::NotFound)?;
    let handoff = sqlx::query("SELECT * FROM thread_ask_handoffs WHERE ask_id=? AND owner_id=?")
        .bind(ask.to_string())
        .bind(caller.owner.to_string())
        .fetch_optional(tx)
        .await
        .map_err(unavailable)?
        .ok_or(ResourceError::NotFound)?;
    Ok((row, handoff))
}

impl Store {
    /// The receiver reads exactly the task scope shared in this ask. It does
    /// not get general access to the source conversation or its history.
    pub async fn thread_handoff(
        &self,
        grant: &str,
        conversation: &ConversationId,
        ask: Uuid,
    ) -> R<ThreadHandoffView> {
        let (mut tx, caller) = self.thread_ask_scope(grant, conversation, false).await?;
        directory::available_source(&mut tx, &caller, conversation).await?;
        let row = sqlx::query("SELECT * FROM thread_asks WHERE id=? AND owner_id=? AND (target_conversation_id=?3 OR source_conversation_id=?3)")
            .bind(ask.to_string()).bind(caller.owner.to_string()).bind(conversation.to_string())
            .fetch_optional(&mut *tx).await.map_err(unavailable)?.ok_or(ResourceError::NotFound)?;
        if row.get::<String, _>("source_conversation_id") == conversation.to_string() {
            directory::target_access(
                &mut tx,
                &caller,
                conversation,
                &ConversationId(uuid(row.get("target_conversation_id"))?),
            )
            .await?;
        }
        let result = view(&mut tx, &row).await?.ok_or(ResourceError::NotFound)?;
        tx.commit().await.map_err(unavailable)?;
        Ok(result)
    }

    /// A target turn explicitly takes responsibility into its own canonical
    /// task, or declines. This records no approval and starts no extra turn.
    pub async fn respond_thread_handoff(
        &self,
        grant: &str,
        conversation: &ConversationId,
        ask: Uuid,
        request: &ThreadHandoffRespond,
    ) -> R<ThreadHandoffView> {
        if ask.is_nil() || !request.is_valid() {
            return Err(ResourceError::Invalid);
        }
        let (mut tx, caller) = self.thread_ask_scope(grant, conversation, true).await?;
        let (row, handoff) = incoming(&mut tx, &caller, conversation, ask).await?;
        let digest = crate::digest(&serde_json::to_string(request).map_err(unavailable)?);
        if handoff.get::<Option<String>, _>("decision").is_some() {
            if handoff.get::<Option<&str>, _>("decision_key") != Some(request.request_key.as_str())
                || handoff.get::<Option<&str>, _>("decision_digest") != Some(digest.as_str())
            {
                return Err(ResourceError::Conflict("thread_handoff_decision_fixed"));
            }
            let result = view(&mut tx, &row).await?.ok_or(ResourceError::NotFound)?;
            tx.commit().await.map_err(unavailable)?;
            return Ok(result);
        }
        if handoff.get::<i64, _>("revision") != request.expected_revision {
            return Err(ResourceError::Conflict("thread_handoff_revision"));
        }
        if let Some(code) = pending_refusal(&mut tx, &row, &handoff).await? {
            return Err(ResourceError::Conflict(code));
        }
        let (run, input) = running_deep(&mut tx, &caller.owner, conversation)
            .await?
            .ok_or(ResourceError::Conflict("thread_ask_no_running_turn"))?;
        let received: String = row.get("input_message_id");
        let scoped = input == received || sqlx::query_scalar::<_, bool>(
            "SELECT EXISTS(SELECT 1 FROM production_steering WHERE owner_id=? AND conversation_id=?
             AND run_id=? AND message_id=? AND state='acknowledged')",
        ).bind(caller.owner.to_string()).bind(conversation.to_string()).bind(&run).bind(&received)
            .fetch_one(&mut *tx).await.map_err(unavailable)?;
        if !scoped {
            return Err(ResourceError::Conflict("thread_handoff_not_current_input"));
        }
        let (decision, receiver, receiver_revision, reason) = match &request.response {
            ThreadHandoffDecision::Accept {
                task_id,
                expected_task_revision,
            } => {
                task_current(
                    &mut tx,
                    &caller.owner.to_string(),
                    &conversation.to_string(),
                    *task_id,
                    *expected_task_revision,
                )
                .await?;
                let linked: bool = sqlx::query_scalar(
                    "SELECT EXISTS(SELECT 1 FROM ledger_task_runs WHERE owner_id=? AND task_id=? AND run_id=?)",
                ).bind(caller.owner.to_string()).bind(task_id.to_string()).bind(&run)
                    .fetch_one(&mut *tx).await.map_err(unavailable)?;
                if !linked {
                    return Err(ResourceError::Conflict("thread_handoff_task_not_current"));
                }
                (
                    "accepted",
                    Some(task_id.to_string()),
                    Some(*expected_task_revision),
                    None,
                )
            }
            ThreadHandoffDecision::Decline { reason } => {
                ("declined", None, None, Some(reason.as_str()))
            }
        };
        sqlx::query(
            "UPDATE thread_ask_handoffs SET revision=2,decision=?,decision_key=?,decision_digest=?,decision_run_id=?,receiver_task_id=?,receiver_task_revision=?,reason=?,decided_ms=?
             WHERE ask_id=? AND owner_id=? AND revision=? AND decision IS NULL",
        ).bind(decision).bind(&request.request_key).bind(digest).bind(run).bind(receiver)
            .bind(receiver_revision).bind(reason).bind(now_ms()).bind(ask.to_string())
            .bind(caller.owner.to_string()).bind(request.expected_revision)
            .execute(&mut *tx).await.map_err(unavailable)?;
        let result = view(&mut tx, &row).await?.ok_or(ResourceError::NotFound)?;
        tx.commit().await.map_err(unavailable)?;
        Ok(result)
    }
}
