//! An interrupted WhatsApp owner input gets one retry on its original Deep
//! binding. Provider results can still follow a live or accepted source, but
//! cannot spend the retry of an interrupted owner input.
use super::*;
use sqlx::SqliteConnection;

const INTENT_SUFFIX: &str = ":owner-retry";

pub(crate) fn intent_key(event: &EventId) -> String {
    format!("source-continuation:{}{INTENT_SUFFIX}", event.0)
}

pub(crate) async fn source_service(
    tx: &mut SqliteConnection,
    owner: &OwnerId,
    conversation: &ConversationId,
    run: &RunId,
) -> Result<Option<String>> {
    sqlx::query_scalar(
        "SELECT s.service_credential_id FROM production_runs r
         JOIN message_request_sources s ON s.message_id=r.message_id AND s.owner_id=r.owner_id
         JOIN message_authors a ON a.message_id=r.message_id AND a.author='owner'
         WHERE r.id=? AND r.owner_id=? AND r.conversation_id=? AND r.role='deep'
           AND s.session_kind='service_browser' AND s.service_credential_id IS NOT NULL",
    )
    .bind(run.to_string())
    .bind(owner.to_string())
    .bind(conversation.to_string())
    .fetch_optional(tx)
    .await
    .map_err(db)
}

pub(crate) async fn replay_matches(
    tx: &mut SqliteConnection,
    message: &MessageId,
    run: &RunId,
    generation: Option<i64>,
    service: &str,
) -> Result<bool> {
    sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM source_admission_fences f
         JOIN message_request_sources s ON s.message_id=f.message_id
         JOIN message_authors a ON a.message_id=f.message_id AND a.author='owner'
         WHERE f.message_id=? AND f.source_run_id=? AND f.expected_provider_generation=?
           AND s.session_kind='service_browser' AND s.service_credential_id=?)",
    )
    .bind(message.to_string())
    .bind(run.to_string())
    .bind(generation)
    .bind(service)
    .fetch_one(tx)
    .await
    .map_err(db)
}

pub(crate) struct Interruption {
    pub release: bool,
    pub lapse: bool,
}

/// The run fixes the original input. The original source fence (if any)
/// makes a second chained retry ineligible. Owner retry fences on this run
/// are permanent reservations even if their window later fails.
pub(crate) async fn eligible(
    tx: &mut SqliteConnection,
    owner: &OwnerId,
    conversation: &ConversationId,
    run: &RunId,
    message: &MessageId,
    service: &str,
    interruption: Interruption,
) -> Result<bool> {
    let system_stop = crate::ledger::fence::system_stop();
    let ledger_answer = crate::ledger::fence::answer("x.message_id");
    let eligibility: Option<String> = sqlx::query_scalar(&format!(
        "SELECT t.terminal_kind FROM production_runs r
         JOIN session_bindings b ON b.id=r.session_id AND b.owner_id=r.owner_id
           AND b.conversation_id=r.conversation_id
         JOIN messages m ON m.id=? AND m.owner_id=r.owner_id AND m.conversation_id=r.conversation_id
         JOIN message_request_sources s ON s.message_id=m.id AND s.owner_id=r.owner_id
           AND s.session_kind='service_browser' AND s.service_credential_id=?
         JOIN message_authors a ON a.message_id=m.id AND a.author='owner'
         JOIN production_terminal_evidence t ON t.run_id=r.id
         JOIN events cut ON cut.id=t.event_id AND cut.owner_id=r.owner_id
           AND cut.conversation_id=r.conversation_id
         LEFT JOIN conversation_settings cs ON cs.owner_id=r.owner_id AND cs.conversation_id=r.conversation_id
         WHERE r.id=? AND r.owner_id=? AND r.conversation_id=?
           AND r.role='deep' AND r.state='cancelled' AND m.sequence>cut.sequence
           AND b.role='deep'
           AND b.native_session_id=r.native_session_id AND b.provider_kind=r.provider_kind
           AND r.provider_kind=COALESCE(cs.provider,'codex')
           AND (SELECT count(*) FROM production_terminal_evidence terminal WHERE terminal.run_id=r.id)=1
           AND NOT EXISTS(SELECT 1 FROM production_acceptances x WHERE x.run_id=r.id)
           AND NOT EXISTS(SELECT 1 FROM production_observations x
                          WHERE x.run_id=r.id AND x.kind='completed_proposal')
           AND NOT EXISTS(SELECT 1 FROM source_admission_fences x WHERE x.message_id=r.message_id)
           AND NOT EXISTS(SELECT 1 FROM production_runs other
                          WHERE other.message_id=r.message_id AND other.role='deep' AND other.id<>r.id)
           AND NOT EXISTS(SELECT 1 FROM production_cancellations sc
                          WHERE sc.run_id=r.id AND NOT {system_stop})
           AND NOT EXISTS(
               SELECT 1 FROM production_stop_boundaries sb
               JOIN events stop ON stop.id=sb.event_id
               JOIN production_cancellations sc ON sc.event_id=sb.event_id
               WHERE sb.owner_id=r.owner_id AND sb.conversation_id=r.conversation_id
                 AND stop.sequence>cut.sequence AND NOT {system_stop})
           AND NOT EXISTS(SELECT 1 FROM source_admission_fences x
                          JOIN message_authors author ON author.message_id=x.message_id AND author.author='owner'
                          WHERE x.source_run_id=r.id AND x.message_id<>m.id
                            AND NOT {ledger_answer})
           AND (
             (? AND t.terminal_kind='failed'
               AND b.state='ready' AND b.generation=r.binding_generation+1
               AND NOT EXISTS(SELECT 1 FROM production_runs other
                              WHERE other.session_id=r.session_id AND other.id<>r.id
                                AND other.binding_generation>=r.binding_generation)
               AND EXISTS(SELECT 1 FROM production_run_lapses l
                          WHERE l.run_id=r.id AND l.owner_id=r.owner_id AND l.conversation_id=r.conversation_id
                            AND l.cause='lease_expired_process_gone' AND l.evidence_event_id=t.event_id
                            AND l.prior_state<>'cancel_requested' AND l.binding_generation=b.generation))
             OR (? AND t.terminal_kind='stopped' AND EXISTS(
               SELECT 1 FROM production_cancellations c WHERE c.run_id=r.id
                 AND (c.request_key GLOB 'release_train/*'
                      OR (c.request_revision IS NOT NULL AND c.request_key GLOB 'release-*'))))
           )"
    ))
    .bind(message.to_string())
    .bind(service)
    .bind(run.to_string())
    .bind(owner.to_string())
    .bind(conversation.to_string())
    .bind(interruption.lapse)
    .bind(interruption.release)
    .fetch_optional(&mut *tx)
    .await
    .map_err(db)?;
    match eligibility.as_deref() {
        Some("failed") => Ok(true),
        Some("stopped") => {
            // Ledger answers and runs of released held inputs leave the cut's
            // one release continuation available on the same binding.
            super::source_binding_released_once(tx, owner, conversation, run, Some(message)).await
        }
        _ => Ok(false),
    }
}

/// Only the admission transaction creates this first intent for a fenced
/// message. Queue retries preserve the first row as evidence.
pub(crate) async fn has_retry_intent(
    tx: &mut SqliteConnection,
    message: &MessageId,
) -> Result<bool> {
    sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM execution_window_queue q WHERE q.message_id=?
         AND q.request_key='source-continuation:' || q.event_id || ?)",
    )
    .bind(message.to_string())
    .bind(INTENT_SUFFIX)
    .fetch_one(tx)
    .await
    .map_err(db)
}
