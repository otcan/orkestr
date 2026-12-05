//! Settlement of the single opening attempt created by browser intake.
use super::*;

/// Evidence obtained by the authenticated controller from its scoped broker.
pub enum BrokerOpenDisposition {
    Unknown,
    NeverAdmitted,
    /// The exact retired receipt reported a failed open with no run or terminal event.
    RetiredFailedOpen {
        owner_id: OwnerId,
        conversation_id: ConversationId,
        window_id: Uuid,
        generation: u64,
        attempts: u32,
        reserved_bytes: u64,
    },
}

impl BrokerOpenDisposition {
    pub(super) fn allows_retry(
        &self,
        owner: &OwnerId,
        plan: &super::StrandedExecutionWindowPlan,
    ) -> bool {
        match self {
            Self::Unknown => false,
            Self::NeverAdmitted => true,
            Self::RetiredFailedOpen {
                owner_id,
                conversation_id,
                window_id,
                generation,
                attempts,
                reserved_bytes,
            } => {
                owner_id == owner
                    && conversation_id == &plan.conversation_id
                    && window_id == &plan.window_id
                    && *generation == plan.generation
                    && *attempts == 0
                    && *reserved_bytes == 0
            }
        }
    }
}

pub(super) async fn source_blocked(
    tx: &mut SqliteConnection,
    conversation: &ConversationId,
    event: &str,
) -> Result<bool> {
    sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM restricted_threads WHERE conversation_id=?1 AND enabled=1)
           OR EXISTS(SELECT 1 FROM production_runs WHERE event_id=?2)
           OR EXISTS(SELECT 1 FROM fixture_runs WHERE event_id=?2)",
    )
    .bind(conversation.to_string())
    .bind(event)
    .fetch_one(tx)
    .await
    .map_err(db)
}

/// A released automatic opener keeps its inbox receipt. It can retry once
/// if the broker proves no admission or a runless retirement without any
/// reserved budget. Other releases settle the
/// intent so a later exact request cannot run an ambiguous attempt.
pub(super) async fn settle(
    tx: &mut SqliteConnection,
    conversation: &ConversationId,
    window: Uuid,
    retry_allowed: bool,
) -> Result<()> {
    let Some(row) = sqlx::query(
        "SELECT q.*,i.state AS inbox_state,i.claimant_session_id
         FROM execution_window_queue q
         JOIN execution_windows w ON w.id=q.window_id AND w.input_event_id=q.event_id
         JOIN reasoning_inbox i ON i.event_id=q.event_id
         WHERE w.id=? AND q.state='dispatched' AND q.semantic_digest GLOB ?
           AND NOT EXISTS(SELECT 1 FROM execution_window_inputs wi WHERE wi.event_id=q.event_id)",
    )
    .bind(window.to_string())
    .bind(super::queue::OWNER_POST_PATTERN)
    .fetch_optional(&mut *tx)
    .await
    .map_err(db)?
    else {
        return Ok(());
    };
    let event = row.get::<&str, _>("event_id");
    let key = row.get::<&str, _>("request_key");
    let retry = retry_allowed
        && key == format!("owner-post:{event}")
        && row.get::<&str, _>("inbox_state") == "queued"
        && row
            .get::<Option<String>, _>("claimant_session_id")
            .is_none()
        && !source_blocked(tx, conversation, event).await?
        && !sqlx::query_scalar::<_, bool>(
            "SELECT EXISTS(SELECT 1 FROM ordinary_input_holds WHERE event_id=?)",
        )
        .bind(event)
        .fetch_one(&mut *tx)
        .await
        .map_err(db)?;
    if retry {
        let request = ExecutionWindowRequest {
            request_key: format!("{key}:retry1"),
            input_message_id: MessageId(row.get::<&str, _>("message_id").parse().map_err(db)?),
            input_event_id: EventId(event.parse().map_err(db)?),
            input_request_key: row.get("input_request_key"),
            expected_generation: 0,
            window_id: None,
            predecessor_window_id: None,
        };
        let digest = crate::digest(&serde_json::to_string(&request).map_err(db)?);
        sqlx::query("UPDATE execution_window_queue SET request_key=?,semantic_digest=?,state='queued',window_id=NULL WHERE event_id=?")
            .bind(request.request_key).bind(format!("{}{digest}",super::queue::OWNER_POST_DIGEST))
            .bind(event).execute(tx).await.map_err(db)?;
    } else {
        sqlx::query("UPDATE execution_window_queue SET state='withdrawn',window_id=NULL,withdrawal='admission_refused' WHERE event_id=?")
            .bind(event).execute(tx).await.map_err(db)?;
    }
    Ok(())
}
