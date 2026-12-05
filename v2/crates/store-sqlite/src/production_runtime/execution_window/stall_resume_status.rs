//! Owner-scoped status of the recovery decision and its exact successor.
use super::*;
use orkestr_v2_contracts::{
    ExecutionStallResume, StallRecoveryReason as Reason, StallRecoveryState as State,
};

impl Store {
    /// Resolve a queued input through its trusted, immutable recovery link.
    pub async fn stall_resume_source_authenticated(
        &self,
        credential: &str,
        conversation: &ConversationId,
        message: &MessageId,
    ) -> Result<Option<RunId>> {
        let mut tx = self.pool.begin().await.map_err(db)?;
        let owner = browser_owner(self, &mut tx, credential).await?;
        crate::runtime::scope(&mut tx, &owner, conversation).await?;
        let source = sqlx::query_scalar(
            "SELECT f.source_run_id FROM source_admission_fences f
            JOIN message_retries link ON link.message_id=f.message_id
            JOIN messages m ON m.id=f.message_id AND m.request_key=?2||f.source_run_id
            WHERE f.message_id=?1 AND link.owner_id=?3 AND link.conversation_id=?4",
        )
        .bind(message.to_string())
        .bind(KEY)
        .bind(owner.to_string())
        .bind(conversation.to_string())
        .fetch_optional(&mut *tx)
        .await
        .map_err(db)?;
        source
            .map(|run: String| run.parse().map(RunId).map_err(db))
            .transpose()
    }

    /// Keep the trusted dispatcher polling while a marked window still needs
    /// custody release or lease expiry, even if its ordinary queue is empty.
    pub async fn pending_deep_stall_authenticated(&self, credential: &str) -> Result<bool> {
        let mut tx = self.pool.begin().await.map_err(db)?;
        let owner = browser_owner(self, &mut tx, credential).await?;
        sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM execution_windows w
            JOIN execution_window_inputs i ON i.window_id=w.id
            JOIN production_runs r ON r.id=json_extract(i.receipt_json,'$.manager_stall_run')
            WHERE w.owner_id=? AND w.state!='closed'
              AND r.state NOT IN ('succeeded','awaiting_acceptance'))
              OR EXISTS(SELECT 1 FROM execution_window_queue q
                JOIN execution_windows w ON w.id=q.window_id
                JOIN reasoning_inbox i ON i.event_id=q.event_id
                JOIN message_retries link ON link.message_id=q.message_id
                JOIN source_admission_fences f ON f.message_id=link.message_id
                WHERE q.owner_id=? AND q.state='dispatched' AND q.input_request_key=?||f.source_run_id
                  AND w.state!='closed' AND (i.state IN ('queued','claimed') OR w.state='reconciliation_required'))",
        )
        .bind(owner.to_string())
        .bind(owner.to_string())
        .bind(KEY)
        .fetch_one(&mut *tx)
        .await
        .map_err(db)
    }

    /// The original exact-run watch follows its immutable retry link. A
    /// current-status read can also describe the successor as the current run.
    pub async fn deep_stall_resume_authenticated(
        &self,
        credential: &str,
        conversation: &ConversationId,
        run: &RunId,
        current: bool,
    ) -> Result<Option<(ExecutionStallResume, bool)>> {
        let mut tx = self.pool.begin().await.map_err(db)?;
        let owner = browser_owner(self, &mut tx, credential).await?;
        let source = if current {
            let message: Option<String> = sqlx::query_scalar(
                "SELECT m.id FROM production_runs r
                JOIN messages m ON m.id=r.message_id
                WHERE r.id=?1 AND r.owner_id=?2 AND r.conversation_id=?3
                  AND r.role='deep' AND r.deep_slot=0 AND substr(m.request_key,1,length(?4))=?4",
            )
            .bind(run.to_string())
            .bind(owner.to_string())
            .bind(conversation.to_string())
            .bind(KEY)
            .fetch_optional(&mut *tx)
            .await
            .map_err(db)?;
            if let Some(message) = message {
                source_run(&mut tx, &MessageId(Uuid::parse_str(&message).map_err(db)?)).await?
            } else {
                None
            }
        } else {
            None
        };
        let source = source.unwrap_or_else(|| run.to_string());
        let row = sqlx::query("SELECT successor.id AS successor_run, successor.state AS successor_state,
                 EXISTS(SELECT 1 FROM production_acceptances a WHERE a.run_id=successor.id) AS accepted,
                 (old.state!='closed' OR (q.state='dispatched' AND w.state!='closed'
                    AND (ni.state IN ('queued','claimed') OR w.state='reconciliation_required'
                      OR successor.state IN ('starting','running','blocked','cancel_requested','awaiting_acceptance')))) AS maintenance_pending,
                 stop.request_key AS stop_key, json_extract(i.receipt_json,'$.manager_stall_skip') AS skipped,
                 json_extract(i.receipt_json,'$.manager_stall_release')=r.id AS released,
                 json_extract(i.receipt_json,'$.manager_stall_owner_stop')=r.id AS owner_stop,
                 (q.state='queued' OR (q.state='dispatched' AND w.state!='closed'
                    AND ni.state IN ('queued','claimed')
                    AND NOT EXISTS(SELECT 1 FROM ordinary_input_holds h WHERE h.event_id=q.event_id))
                  OR (q.state IS NULL AND old.state!='closed'
                    AND r.state IN ('starting','running','blocked','cancelled','failed')
                    AND stop.run_id IS NULL)) AS pending
            FROM production_runs r
            JOIN execution_window_inputs i ON i.event_id=r.event_id
                AND json_extract(i.receipt_json,'$.manager_stall_run')=r.id
            JOIN execution_windows old ON old.id=i.window_id
            LEFT JOIN production_cancellations stop ON stop.run_id=r.id
            LEFT JOIN messages retry ON retry.owner_id=r.owner_id AND retry.conversation_id=r.conversation_id
                AND retry.request_key=?1||r.id AND EXISTS(SELECT 1 FROM message_retries link
                    WHERE link.message_id=retry.id AND link.retry_of=r.message_id)
            LEFT JOIN execution_window_queue q ON q.message_id=retry.id AND q.input_request_key=retry.request_key
            LEFT JOIN reasoning_inbox ni ON ni.event_id=q.event_id
            LEFT JOIN execution_windows w ON w.id=q.window_id
            LEFT JOIN production_runs successor ON successor.id=ni.admitted_run_id AND successor.deep_slot=0
            WHERE r.id=?2 AND r.owner_id=?3 AND r.conversation_id=?4 AND r.role='deep' AND r.deep_slot=0
              AND r.state NOT IN ('succeeded','awaiting_acceptance')")
            .bind(KEY).bind(&source).bind(owner.to_string()).bind(conversation.to_string())
            .fetch_optional(&mut *tx).await.map_err(db)?;
        let Some(row) = row else { return Ok(None) };
        let pending = row.get::<Option<bool>, _>("pending").unwrap_or(false);
        let policy_refusal = if self.external_release_publication {
            Some(Reason::ReleasePublicationUnserialized)
        } else if pending && !profile_eligible(&mut tx, &source).await? {
            Some(Reason::NativeProfileUnverified)
        } else {
            None
        };
        let maintenance = row
            .get::<Option<bool>, _>("maintenance_pending")
            .unwrap_or(false);
        Ok(Some((project(&row, current, policy_refusal)?, maintenance)))
    }
}

fn project(
    row: &sqlx::sqlite::SqliteRow,
    current: bool,
    policy_refusal: Option<Reason>,
) -> Result<ExecutionStallResume> {
    let owner_stop = row.get::<Option<bool>, _>("owner_stop").unwrap_or(false);
    let release = row.get::<Option<bool>, _>("released").unwrap_or(false)
        || row
            .get::<Option<&str>, _>("stop_key")
            .is_some_and(super::super::super::stop_origin::platform_cut);
    let successor = row
        .get::<Option<String>, _>("successor_run")
        .map(|run| run.parse().map(RunId).map_err(db))
        .transpose()?;
    // A veto can stop new work. A final accepted before it stays canonical.
    let (state, reason, successor) = if row.get::<bool, _>("accepted") {
        (State::Completed, None, successor)
    } else if owner_stop {
        (State::Blocked, Some(Reason::OwnerStopped), None)
    } else if release {
        (State::Blocked, Some(Reason::PlatformRelease), None)
    } else if let Some(reason) = row.get::<Option<String>, _>("skipped") {
        let reason = serde_json::from_value(serde_json::Value::String(reason))
            .unwrap_or(Reason::AdmissionUnavailable);
        (State::Blocked, Some(reason), None)
    } else if let Some(reason) = policy_refusal {
        (State::Blocked, Some(reason), None)
    } else if successor.is_some() {
        let (state, reason) = match row.get::<&str, _>("successor_state") {
            "succeeded" => (State::Completed, None),
            "failed" | "cancelled" | "blocked" | "cancel_requested" => {
                (State::Blocked, Some(Reason::SuccessorFailed))
            }
            _ => (State::Running, None),
        };
        (state, reason, successor)
    } else if row.get::<Option<bool>, _>("pending").unwrap_or(false) {
        (State::Queued, None, None)
    } else {
        (State::Blocked, Some(Reason::AdmissionUnavailable), None)
    };
    Ok(ExecutionStallResume {
        pending: state == State::Queued,
        run_id: if current { None } else { successor },
        state: Some(state),
        reason,
    })
}
