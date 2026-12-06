//! A manager timeout may leave a running turn without a terminal observation.
//! The existing join receipt records which run hit that timeout. An immutable
//! message retry link bounds recovery even if the successor itself lapses.
use super::*;
#[path = "stall_resume_status.rs"]
mod status;
use orkestr_v2_contracts::{ExecutionControlRequest, MessageInput};

pub(super) const KEY: &str = "stall-resume:";
const PROMPT: &str = "Continue the interrupted owner turn from the saved conversation. Give the owner the outstanding answer once. Do not repeat a prior reply or perform any external action. If an action's outcome is unknown, say so.";

pub(crate) fn is_request_key(key: &str) -> bool {
    key.starts_with(KEY)
}

/// Replay the immutable public receipt with Core-local recovery evidence
/// removed. The public admission DTO rejects unknown fields.
pub(super) fn admission_receipt(raw: &str) -> Result<ExecutionWindowAdmission> {
    let mut value: serde_json::Value = serde_json::from_str(raw).map_err(db)?;
    let fields = value
        .as_object_mut()
        .ok_or(RuntimeStoreError::Unavailable)?;
    fields.remove("manager_stall_run");
    fields.remove("manager_stall_skip");
    fields.remove("manager_stall_owner_stop");
    fields.remove("manager_stall_release");
    #[cfg(any(test, all(debug_assertions, feature = "fixture-test-controls")))]
    fields.remove("manager_stall_fixture");
    serde_json::from_value(value).map_err(db)
}

impl Store {
    /// Trusted window runtime only. This records a failure hint, never a grant.
    pub async fn record_deep_manager_stall(&self, credential: &str, window: Uuid) -> Result<()> {
        self.worker_credential(credential)?;
        let c = self.context()?;
        let mut tx = self.begin_writer().await?;
        c.authenticate(&mut tx).await?;
        let marked = sqlx::query("UPDATE execution_window_inputs AS i
            SET receipt_json=json_set(receipt_json,'$.manager_stall_run',(
                SELECT r.id FROM production_runs r JOIN execution_windows w ON w.id=i.window_id
                WHERE r.event_id=i.event_id AND r.context_id=w.context_id AND r.incarnation_id=w.incarnation_id
                  AND r.role='deep' AND r.deep_slot=0 AND r.state='running' AND r.dispatch_state='delivery_unknown'
            ))
            WHERE i.window_id=? AND EXISTS(SELECT 1 FROM production_runs r
                WHERE r.event_id=i.event_id AND r.context_id=? AND r.incarnation_id=?
                  AND r.role='deep' AND r.deep_slot=0 AND r.state='running' AND r.dispatch_state='delivery_unknown')
              AND EXISTS(SELECT 1 FROM execution_windows w
                WHERE w.id=i.window_id AND w.context_id=? AND w.incarnation_id=?
                  AND w.credential_hash=? AND w.state='active')")
            .bind(window.to_string()).bind(&c.id).bind(&c.incarnation)
            .bind(&c.id).bind(&c.incarnation).bind(&c.token_hash)
            .execute(&mut *tx).await.map_err(db)?.rows_affected();
        if marked != 1 {
            return Err(RuntimeStoreError::Fenced);
        }
        tx.commit().await.map_err(db)
    }

    /// Persist the owner's exact Stop before waiting for a native scheduling
    /// lock. This veto can only prevent recovery. It issues no native control.
    /// A proven lapse changes the original's control revision once. The Stop
    /// already issued by the UI against the running original remains a veto.
    pub async fn veto_owner_stall_resume_authenticated(
        &self,
        credential: &str,
        conversation: &ConversationId,
        input: &ExecutionControlRequest,
    ) -> Result<()> {
        if !input.is_valid() {
            return Err(RuntimeStoreError::InvalidInput);
        }
        let mut tx = self.begin_writer().await?;
        let owner = browser_owner(self, &mut tx, credential).await?;
        sqlx::query("UPDATE execution_window_inputs AS i
            SET receipt_json=json_set(receipt_json,'$.manager_stall_owner_stop',?1)
            WHERE i.owner_id=?2 AND i.conversation_id=?3 AND EXISTS(
              SELECT 1 FROM production_runs r
              JOIN execution_windows w ON w.id=i.window_id AND w.context_id=r.context_id AND w.incarnation_id=r.incarnation_id
              JOIN execution_revisions e ON e.conversation_id=r.conversation_id
              JOIN production_control_revisions c ON c.run_id=r.id
              WHERE r.id=?1 AND r.event_id=i.event_id AND r.owner_id=i.owner_id AND r.conversation_id=i.conversation_id
                AND r.role='deep' AND r.deep_slot=0 AND ?4<=e.revision
                AND ((?5 IS NULL AND e.revision=?4) OR c.revision=?5
                     OR (c.revision=?5+1 AND r.state='cancelled'
                         AND json_extract(i.receipt_json,'$.manager_stall_run')=r.id
                         AND EXISTS(SELECT 1 FROM production_run_lapses l
                           WHERE l.run_id=r.id AND l.window_id=w.id AND l.prior_state='running'
                             AND l.cause='lease_expired_process_gone'
                             AND l.dispatch_fence=r.dispatch_fence)
                         AND NOT EXISTS(SELECT 1 FROM production_cancellations stop WHERE stop.run_id=r.id)))
                AND ((w.state!='closed' AND r.state IN ('starting','running','blocked'))
                     OR json_extract(i.receipt_json,'$.manager_stall_run')=r.id))")
            .bind(input.run_id.to_string()).bind(owner.to_string()).bind(conversation.to_string())
            .bind(input.expected_revision).bind(input.expected_control_revision)
            .execute(&mut *tx).await.map_err(db)?;
        tx.commit().await.map_err(db)
    }

    /// Keep a Root-recorded release on its own continuation path. The server
    /// supplies this grant only after checking the exact protected record.
    pub async fn veto_released_stall_resume_authenticated(
        &self,
        credential: &str,
        conversation: &ConversationId,
        grant: &crate::ReleasedContinuation,
    ) -> Result<bool> {
        let mut tx = self.begin_writer().await?;
        let owner = browser_owner(self, &mut tx, credential).await?;
        let veto = sqlx::query("UPDATE execution_window_inputs AS i
            SET receipt_json=json_set(receipt_json,'$.manager_stall_release',?1)
            WHERE i.owner_id=?2 AND i.conversation_id=?3 AND EXISTS(
              SELECT 1 FROM production_runs r
              JOIN execution_windows w ON w.id=i.window_id AND w.context_id=r.context_id AND w.incarnation_id=r.incarnation_id
              LEFT JOIN conversation_settings s ON s.owner_id=i.owner_id AND s.conversation_id=i.conversation_id
              WHERE r.id=?1 AND r.event_id=i.event_id AND r.owner_id=i.owner_id AND r.conversation_id=i.conversation_id
                AND r.role='deep' AND r.deep_slot=0 AND coalesce(s.provider_generation,0)=?4)")
            .bind(grant.source_run_id.to_string()).bind(owner.to_string()).bind(conversation.to_string())
            .bind(grant.provider_generation).execute(&mut *tx).await.map_err(db)?.rows_affected();
        tx.commit().await.map_err(db)?;
        Ok(veto != 0)
    }
}

/// A release cut can settle a marked run, but cannot move it onto a
/// different retry path that lacks the stall recovery checks.
pub(crate) async fn marked(
    tx: &mut SqliteConnection,
    run: &str,
) -> std::result::Result<bool, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM execution_window_inputs
        WHERE json_extract(receipt_json,'$.manager_stall_run')=?)",
    )
    .bind(run)
    .fetch_one(tx)
    .await
}

/// Check the original input and run again before a queued recovery can open or
/// claim a turn. Ordinary trusted continuations keep their existing fences.
async fn source_run(tx: &mut SqliteConnection, message: &MessageId) -> Result<Option<String>> {
    sqlx::query_scalar(
        "SELECT f.source_run_id
        FROM source_admission_fences f JOIN message_retries link ON link.message_id=f.message_id
        JOIN messages m ON m.id=f.message_id AND m.request_key=?2||f.source_run_id
        WHERE f.message_id=?1",
    )
    .bind(message.to_string())
    .bind(KEY)
    .fetch_optional(&mut *tx)
    .await
    .map_err(db)
}

pub(crate) async fn validate_input(tx: &mut SqliteConnection, message: &MessageId) -> Result<()> {
    if let Some(run) = source_run(tx, message).await? {
        if resume_unavailable(tx, &run).await? {
            return Err(RuntimeStoreError::Fenced);
        }
    }
    Ok(())
}

pub(in crate::production_runtime) async fn resume_prompt(
    tx: &mut SqliteConnection,
    message: &MessageId,
) -> Result<Option<String>> {
    if let Some(run) = source_run(tx, message).await? {
        if resume_unavailable(tx, &run).await? {
            return Err(RuntimeStoreError::Fenced);
        }
        Ok(Some(PROMPT.to_owned()))
    } else {
        Ok(None)
    }
}

async fn input_unavailable(tx: &mut SqliteConnection, run: &str) -> Result<bool> {
    sqlx::query_scalar("SELECT
        NOT EXISTS(SELECT 1 FROM reasoning_inbox i WHERE i.event_id=r.event_id AND i.state='consumed' AND i.admitted_run_id=r.id)
        OR EXISTS(SELECT 1 FROM production_cancellations c WHERE c.run_id=r.id)
        OR EXISTS(SELECT 1 FROM execution_window_inputs i WHERE i.event_id=r.event_id AND (
             json_extract(i.receipt_json,'$.manager_stall_owner_stop')=r.id
             OR json_extract(i.receipt_json,'$.manager_stall_release')=r.id))
        OR EXISTS(SELECT 1 FROM production_stop_boundaries s WHERE s.conversation_id=r.conversation_id
                    AND s.through_scope_sequence>=r.scope_sequence)
        OR EXISTS(SELECT 1 FROM reasoning_inbox member
            WHERE member.conversation_id=r.conversation_id AND member.admitted_run_id=r.id
              AND (member.state!='consumed'
                OR EXISTS(SELECT 1 FROM ordinary_input_holds h WHERE h.event_id=member.event_id)
                OR EXISTS(SELECT 1 FROM message_revisions mr WHERE mr.target_message_id=member.message_id)
                OR EXISTS(SELECT 1 FROM production_runs answered JOIN production_acceptances a ON a.run_id=answered.id
                          JOIN production_observations done ON done.event_id=a.completion_event_id AND done.run_id=answered.id
                          WHERE answered.owner_id=r.owner_id AND answered.conversation_id=r.conversation_id
                            AND answered.event_id=member.event_id AND answered.role='deep'
                            AND done.kind='completed_proposal' AND done.receipt_state='awaiting_acceptance'
                            AND NOT EXISTS(SELECT 1 FROM production_parallel_deep_deferrals d WHERE d.run_id=answered.id))))
        OR EXISTS(SELECT 1 FROM production_steering s WHERE s.run_id=r.id AND s.state!='queued')
        OR EXISTS(SELECT 1 FROM dormant_timer_inputs t WHERE t.event_id=r.event_id)
        OR EXISTS(SELECT 1 FROM thread_asks t WHERE t.input_event_id=r.event_id OR t.reply_event_id=r.event_id)
        OR EXISTS(SELECT 1 FROM source_admission_fences f WHERE f.message_id=r.message_id)
        OR EXISTS(SELECT 1 FROM restricted_threads t WHERE t.conversation_id=r.conversation_id AND t.enabled=1)
        FROM production_runs r WHERE r.id=?")
        .bind(run).fetch_one(tx).await.map_err(db)
}

// A provider kind, prompt, or disabled managed poll does not attest native
// effect visibility or restrict the successor's native tools. Every deployed
// Deep profile (including the bounded profiles) lacks at least one guarantee.
// Only the isolated Store tests and debug HTTP fixtures attest a synthetic provider.
async fn profile_eligible(_tx: &mut SqliteConnection, _run: &str) -> Result<bool> {
    #[cfg(any(test, all(debug_assertions, feature = "fixture-test-controls")))]
    {
        sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM execution_window_inputs
            WHERE json_extract(receipt_json,'$.manager_stall_run')=?1
              AND json_extract(receipt_json,'$.manager_stall_fixture')=1)",
        )
        .bind(_run)
        .fetch_one(_tx)
        .await
        .map_err(db)
    }
    #[cfg(not(any(test, all(debug_assertions, feature = "fixture-test-controls"))))]
    Ok(false)
}

async fn resume_unavailable(tx: &mut SqliteConnection, run: &str) -> Result<bool> {
    Ok(!profile_eligible(tx, run).await? || input_unavailable(tx, run).await?)
}

/// Runs under the same writer as the first provider write and durable vetoes.
/// Look up the immutable message key before touching recovery-only tables.
pub(in crate::production_runtime) async fn validate_provider_write(
    tx: &mut SqliteConnection,
    message: &str,
    external_release_publication: bool,
) -> Result<()> {
    let key: String = sqlx::query_scalar("SELECT request_key FROM messages WHERE id=?")
        .bind(message)
        .fetch_one(&mut *tx)
        .await
        .map_err(db)?;
    if is_request_key(&key) {
        // A filesystem publisher does not participate in this transaction.
        // No recovery write may coexist with that release protocol, even if a
        // successor had already consumed its dispatch before reaching here.
        if external_release_publication {
            return Err(RuntimeStoreError::Fenced);
        }
        validate_input(tx, &MessageId(message.parse().map_err(db)?)).await?;
    }
    Ok(())
}

async fn effect_or_reply(tx: &mut SqliteConnection, window: Uuid, run: &str) -> Result<bool> {
    // Core cannot distinguish an exported progress payload from the final
    // answer the owner already saw. Root helper completion alone likewise
    // cannot show that the result reached the saved native conversation.
    sqlx::query_scalar("SELECT
        EXISTS(SELECT 1 FROM production_observations WHERE run_id=?1 AND kind IN ('progress','completed_proposal'))
        OR EXISTS(SELECT 1 FROM managed_operations WHERE window_id=?2 AND run_id=?1 AND state!='cancelled')
        OR EXISTS(SELECT 1 FROM deep_desk_operations d LEFT JOIN deep_desk_results x ON x.operation_id=d.id
                  WHERE d.run_id=?1 AND (d.state!='cancelled' OR x.state='delivery_unknown'))
        OR EXISTS(SELECT 1 FROM worker_tool_delegations WHERE parent_run_id=?1)
        OR EXISTS(SELECT 1 FROM worker_provider_delegations WHERE parent_run_id=?1)
        OR EXISTS(SELECT 1 FROM workspace_exec_delegations WHERE parent_run_id=?1)
        OR EXISTS(SELECT 1 FROM local_file_requests WHERE run_id=?1 AND operation IN ('write','package'))
        OR EXISTS(SELECT 1 FROM thread_asks WHERE source_run_id=?1)
        OR EXISTS(SELECT 1 FROM automatic_reply_sends s JOIN production_runs r ON r.id=?1
                  WHERE s.context_id=r.context_id AND s.incarnation_id=r.incarnation_id)")
        .bind(run).bind(window.to_string()).fetch_one(tx).await.map_err(db)
}

pub(super) async fn report_unresolved(
    tx: &mut SqliteConnection,
    window: Uuid,
    run: &str,
    external_release_publication: bool,
) -> Result<()> {
    let marked: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM execution_window_inputs
        WHERE window_id=? AND json_extract(receipt_json,'$.manager_stall_run')=?)",
    )
    .bind(window.to_string())
    .bind(run)
    .fetch_one(&mut *tx)
    .await
    .map_err(db)?;
    if !marked {
        return Ok(());
    }
    let reason = if input_unavailable(tx, run).await? {
        "input_unavailable"
    } else if external_release_publication {
        "release_publication_unserialized"
    } else if !profile_eligible(tx, run).await? {
        "native_profile_unverified"
    } else if effect_or_reply(tx, window, run).await? {
        "effect_or_reply"
    } else {
        return Ok(());
    };
    record_skip(tx, window, run, reason).await
}

async fn record_skip(
    tx: &mut SqliteConnection,
    window: Uuid,
    run: &str,
    reason: &'static str,
) -> Result<()> {
    sqlx::query(
        "UPDATE execution_window_inputs
        SET receipt_json=json_set(receipt_json,'$.manager_stall_skip',?)
        WHERE window_id=? AND json_extract(receipt_json,'$.manager_stall_run')=?",
    )
    .bind(reason)
    .bind(window.to_string())
    .bind(run)
    .execute(tx)
    .await
    .map_err(db)?;
    eprintln!("INFO orkestr-v2-server event=deep_stall_resume state=blocked window={window} run={run} reason={reason}");
    Ok(())
}

pub(super) async fn enqueue(
    tx: &mut SqliteConnection,
    owner: &OwnerId,
    conversation: &ConversationId,
    window: Uuid,
    prior: &RunId,
    clock: i64,
    external_release_publication: bool,
) -> Result<()> {
    let run = prior.to_string();
    let Some(row) = sqlx::query("SELECT r.*,m.text,
                 json_extract(i.receipt_json,'$.manager_stall_skip') AS skipped,
                 coalesce(s.provider_generation,0) AS provider_generation
        FROM production_run_lapses l
        JOIN production_runs r ON r.id=l.run_id
        JOIN execution_window_inputs i ON i.window_id=l.window_id AND i.event_id=r.event_id
        JOIN messages m ON m.id=r.message_id
        LEFT JOIN conversation_settings s ON s.owner_id=r.owner_id AND s.conversation_id=r.conversation_id
        WHERE l.window_id=? AND r.id=? AND r.role='deep' AND r.deep_slot=0
          AND l.cause='lease_expired_process_gone' AND l.prior_state='running'
          AND json_extract(i.receipt_json,'$.manager_stall_run')=r.id")
        .bind(window.to_string()).bind(&run).fetch_optional(&mut *tx).await.map_err(db)?
    else { return Ok(()) };
    if row.get::<Option<String>, _>("skipped").is_some() {
        return Ok(());
    }
    let message: String = row.get("message_id");
    let already_retried: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM message_retries WHERE retry_of=? OR message_id=?)",
    )
    .bind(&message)
    .bind(&message)
    .fetch_one(&mut *tx)
    .await
    .map_err(db)?;
    let native_readiness: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM production_runs r
         JOIN production_readiness rd ON rd.session_id=r.session_id AND rd.context_id=r.context_id AND rd.incarnation_id=r.incarnation_id
         JOIN execution_windows w ON w.id=?2 AND w.terminal_run_id=r.id
         WHERE r.id=?1 AND w.state='closed' AND w.credential_bound=1)")
        .bind(&run).bind(window.to_string()).fetch_one(&mut *tx).await.map_err(db)?;
    // Use the same one-generation native binding fence that dispatch will
    // enforce. An already-admitted continuation of the old run can supersede it.
    let resumable = native_readiness
        && crate::source_context::source_binding_released_once(
            tx,
            owner,
            conversation,
            prior,
            None,
        )
        .await
        .map_err(|_| RuntimeStoreError::Unavailable)?;
    let queue_full: bool = sqlx::query_scalar(
        "SELECT count(*)>=? FROM execution_window_queue WHERE owner_id=? AND state='queued'",
    )
    .bind(i64::from(orkestr_v2_contracts::MAX_QUEUED_WINDOW_REQUESTS))
    .bind(owner.to_string())
    .fetch_one(&mut *tx)
    .await
    .map_err(db)?;
    let reason = if input_unavailable(tx, &run).await? {
        "input_unavailable"
    } else if external_release_publication {
        "release_publication_unserialized"
    } else if !profile_eligible(tx, &run).await? {
        "native_profile_unverified"
    } else if already_retried {
        "already_retried"
    } else if effect_or_reply(tx, window, &run).await? {
        "effect_or_reply"
    } else if !resumable {
        "native_session_unavailable"
    } else if queue_full {
        "queue_full"
    } else {
        ""
    };
    if !reason.is_empty() {
        return record_skip(tx, window, &run, reason).await;
    }
    let key = format!("{KEY}{run}");
    let key_taken: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM messages WHERE owner_id=?1 AND conversation_id=?2 AND request_key=?3)
          OR EXISTS(SELECT 1 FROM execution_window_queue WHERE owner_id=?1 AND conversation_id=?2 AND request_key=?3)
          OR EXISTS(SELECT 1 FROM execution_window_inputs WHERE owner_id=?1 AND conversation_id=?2 AND request_key=?3)")
        .bind(owner.to_string()).bind(conversation.to_string()).bind(&key)
        .fetch_one(&mut *tx).await.map_err(db)?;
    if key_taken {
        return record_skip(tx, window, &run, "intake_key_conflict").await;
    }
    let admission = crate::intake::admit_in_transaction(
        tx,
        owner,
        conversation,
        &MessageInput {
            client_message_id: key.clone(),
            text: row.get("text"),
        },
    )
    .await
    .map_err(|_| RuntimeStoreError::Unavailable)?;
    let receipt = admission.receipt;
    sqlx::query("INSERT INTO message_retries(message_id,retry_of,owner_id,conversation_id,created_at_ms) VALUES(?,?,?,?,?)")
        .bind(receipt.message_id.to_string()).bind(message).bind(owner.to_string())
        .bind(conversation.to_string()).bind(clock).execute(&mut *tx).await.map_err(db)?;
    // A Core continuation is not another owner-authored input for parallel Deep.
    sqlx::query("INSERT INTO message_authors(message_id,author) VALUES(?,'v1_agent')")
        .bind(receipt.message_id.to_string())
        .execute(&mut *tx)
        .await
        .map_err(db)?;
    sqlx::query("INSERT INTO source_admission_fences(message_id,expected_provider_generation,source_run_id,source_native_session_id,source_provider,source_binding_generation)
        VALUES(?,?,?,?,?,?)")
        .bind(receipt.message_id.to_string()).bind(row.get::<i64, _>("provider_generation")).bind(&run)
        .bind(row.get::<&str, _>("native_session_id")).bind(row.get::<&str, _>("provider_kind"))
        .bind(row.get::<i64, _>("binding_generation")).execute(&mut *tx).await.map_err(db)?;
    super::queue::enqueue_trusted_intent(
        tx,
        owner,
        conversation,
        receipt.message_id,
        receipt.event_id,
        &key,
        key.clone(),
    )
    .await
}
