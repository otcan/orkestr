//! Lifecycle of Core-owned browser post intents. The queue key and original
//! request digest remain the logical receipt. Only the broker sees an attempt
//! key, chosen in the transaction that admits and dispatches the queue row.
use super::*;

const FIRST: &str = "owner-post:first:";
const RECOVERED: &str = "owner-post:recovered:";
const RETRY: &str = "owner-post:retry1:";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OwnerPostAttempt {
    First,
    Recovered,
    Retry,
}

pub(super) fn attempt(digest: &str) -> Option<OwnerPostAttempt> {
    if digest.starts_with(FIRST) {
        Some(OwnerPostAttempt::First)
    } else if digest.starts_with(RECOVERED) {
        Some(OwnerPostAttempt::Recovered)
    } else if digest.starts_with(RETRY) {
        Some(OwnerPostAttempt::Retry)
    } else {
        None
    }
}

pub(super) fn first_digest(digest: &str) -> String {
    format!("{FIRST}{digest}")
}

pub(super) fn recovered_digest(digest: &str) -> String {
    format!("{RECOVERED}{digest}")
}

pub(super) fn original_digest(digest: &str) -> &str {
    digest
        .strip_prefix(FIRST)
        .or_else(|| digest.strip_prefix(RECOVERED))
        .or_else(|| digest.strip_prefix(RETRY))
        .unwrap_or(digest)
}

pub(super) async fn broker_key(
    tx: &mut SqliteConnection,
    input: &ExecutionWindowRequest,
) -> Result<String> {
    let row = sqlx::query(
        "SELECT request_key,semantic_digest,state FROM execution_window_queue WHERE event_id=?",
    )
    .bind(input.input_event_id.to_string())
    .fetch_optional(&mut *tx)
    .await
    .map_err(db)?;
    let Some((row, attempt)) = row
        .as_ref()
        .and_then(|row| attempt(row.get("semantic_digest")).map(|attempt| (row, attempt)))
    else {
        // Explicit callers may choose this prefix for their logical receipt.
        // Keep their broker keys disjoint from Core-minted attempt keys.
        return Ok(if input.request_key.starts_with("owner-post:") {
            format!("owner-post:caller:{}", crate::digest(&input.request_key))
        } else {
            input.request_key.clone()
        });
    };
    if row.get::<&str, _>("request_key") != input.request_key
        || row.get::<&str, _>("state") != "queued"
        || (attempt == OwnerPostAttempt::Retry && input.window_id.is_some())
    {
        return Err(RuntimeStoreError::Fenced);
    }
    if !eligible(tx, &input.input_event_id.to_string(), None).await? {
        return Err(RuntimeStoreError::Fenced);
    }
    let event = &input.input_event_id;
    Ok(match attempt {
        OwnerPostAttempt::First => format!("owner-post:{event}"),
        OwnerPostAttempt::Recovered => format!("owner-post:recovered:{event}"),
        OwnerPostAttempt::Retry => format!("owner-post:{event}:retry1"),
    })
}

/// Only terminal retirement may take back a still-claimed join here. The
/// claimant must be the retired window's bound Deep and have no run.
pub(super) async fn releasable_retired_claim(
    tx: &mut SqliteConnection,
    window: Uuid,
    event: &str,
) -> Result<bool> {
    let window = window.to_string();
    let digest: Option<String> = sqlx::query_scalar(
        "SELECT q.semantic_digest FROM execution_window_queue q
         JOIN execution_window_inputs wi ON wi.event_id=q.event_id AND wi.window_id=q.window_id
         JOIN execution_windows w ON w.id=wi.window_id AND w.input_event_id!=wi.event_id
         JOIN reasoning_inbox i ON i.event_id=wi.event_id AND i.state='claimed'
         WHERE q.window_id=? AND q.event_id=? AND q.state='dispatched'",
    )
    .bind(&window)
    .bind(event)
    .fetch_optional(&mut *tx)
    .await
    .map_err(db)?;
    if digest.as_deref().and_then(attempt).is_none() {
        return Ok(false);
    }
    eligible(tx, event, Some(&window)).await
}

/// Release of the first attempt grants one successor opening. A second release
/// leaves an explicit withdrawn receipt so an owner can retire and repost.
/// Returns whether this is a managed intent (the generic join release must
/// leave it alone, including when a hold or earlier run prevents retry).
pub(super) async fn release(tx: &mut SqliteConnection, window: Uuid, event: &str) -> Result<bool> {
    let window = window.to_string();
    let digest: Option<String> = sqlx::query_scalar("SELECT semantic_digest FROM execution_window_queue WHERE event_id=? AND window_id=? AND state='dispatched'")
        .bind(event).bind(&window).fetch_optional(&mut *tx).await.map_err(db)?;
    let Some((digest, attempt)) = digest
        .as_deref()
        .and_then(|digest| attempt(digest).map(|attempt| (digest, attempt)))
    else {
        return Ok(false);
    };
    if eligible(tx, event, Some(&window)).await? {
        // A window can end between claiming and admitting the run. Its
        // retirement or audited release commits with this reset.
        sqlx::query("UPDATE reasoning_inbox SET state='queued',claimant_session_id=NULL,claim_deadline_ms=NULL WHERE event_id=? AND state='claimed'")
            .bind(event).execute(&mut *tx).await.map_err(db)?;
        let (state, withdrawal) = match attempt {
            OwnerPostAttempt::First | OwnerPostAttempt::Recovered => ("queued", None),
            OwnerPostAttempt::Retry => ("withdrawn", Some("admission_refused")),
        };
        sqlx::query("UPDATE execution_window_queue SET state=?,window_id=NULL,withdrawal=?,semantic_digest=? WHERE event_id=? AND window_id=?")
            .bind(state).bind(withdrawal).bind(format!("{RETRY}{}", original_digest(digest)))
            .bind(event).bind(&window).execute(tx).await.map_err(db)?;
    }
    Ok(true)
}

async fn eligible(tx: &mut SqliteConnection, event: &str, releasing: Option<&str>) -> Result<bool> {
    sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM reasoning_inbox i
         WHERE i.event_id=?1
           AND ((i.state='queued' AND i.claimant_session_id IS NULL)
                OR (i.state='claimed' AND EXISTS(
                     SELECT 1 FROM execution_windows w
                     JOIN production_readiness r ON r.context_id=w.context_id
                     JOIN session_bindings b ON b.id=r.session_id AND b.role='deep'
                     WHERE w.id=?2 AND w.state IN ('retiring','reconciliation_required')
                       AND b.id=i.claimant_session_id AND w.conversation_id=i.conversation_id)))
           AND i.admitted_run_id IS NULL AND i.admitted_fixture_run_id IS NULL
           AND NOT EXISTS(SELECT 1 FROM ordinary_input_holds h WHERE h.event_id=i.event_id)
           AND NOT EXISTS(SELECT 1 FROM production_runs r WHERE r.event_id=i.event_id OR r.message_id=i.message_id)
           AND NOT EXISTS(SELECT 1 FROM fixture_runs r WHERE r.event_id=i.event_id OR r.message_id=i.message_id)
           AND NOT EXISTS(SELECT 1 FROM restricted_threads rt WHERE rt.conversation_id=i.conversation_id AND rt.enabled=1))",
    )
    .bind(event).bind(releasing).fetch_one(tx).await.map_err(db)
}

pub(super) async fn is_retry(tx: &mut SqliteConnection, window: Uuid, event: &str) -> Result<bool> {
    let digest: Option<String> = sqlx::query_scalar("SELECT semantic_digest FROM execution_window_queue WHERE event_id=? AND window_id=? AND state='dispatched'")
        .bind(event).bind(window.to_string()).fetch_optional(tx).await.map_err(db)?;
    Ok(digest.as_deref().and_then(attempt) == Some(OwnerPostAttempt::Retry))
}

impl Store {
    /// Read-only preflight avoids taking the controller's admission lock on
    /// an ordinary exact refusal. The enqueue writer repeats the proof.
    pub async fn can_queue_stale_owner_post_authenticated(
        &self,
        credential: &str,
        conversation: &ConversationId,
        input: &ExecutionWindowRequest,
    ) -> Result<bool> {
        if !input.is_valid() {
            return Err(RuntimeStoreError::InvalidInput);
        }
        let mut tx = self.pool.begin().await.map_err(db)?;
        let owner = browser_owner(self, &mut tx, credential).await?;
        crate::runtime::scope(&mut tx, &owner, conversation).await?;
        let eligible = can_recover(&mut tx, &owner, credential, conversation, input).await?;
        tx.commit().await.map_err(db)?;
        Ok(eligible)
    }
}

pub(super) async fn can_recover(
    tx: &mut SqliteConnection,
    owner: &OwnerId,
    credential: &str,
    conversation: &ConversationId,
    input: &ExecutionWindowRequest,
) -> Result<bool> {
    let target = input.window_id.or(input.predecessor_window_id);
    if (input.expected_generation == 0) != target.is_none() {
        return Ok(false);
    }
    let verified: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM message_request_sources s
             JOIN reasoning_inbox i ON i.message_id=s.message_id
             LEFT JOIN message_authors a ON a.message_id=s.message_id
             WHERE s.session_kind='browser' AND s.owner_id=?1 AND i.conversation_id=?2
               AND i.message_id=?3 AND i.event_id=?4
               AND (a.author IS NULL OR a.author='owner')
               AND NOT EXISTS(SELECT 1 FROM source_admission_fences f WHERE f.message_id=i.message_id)
               AND EXISTS(SELECT 1 FROM auth_sessions k WHERE k.token_hash=?5 AND k.kind='browser')
               AND (?6=0 OR EXISTS(SELECT 1 FROM execution_windows w WHERE w.owner_id=?1
                   AND w.conversation_id=?2 AND w.generation=?6 AND w.id=?7)))",
        )
        .bind(owner.to_string())
        .bind(conversation.to_string())
        .bind(input.input_message_id.to_string())
        .bind(input.input_event_id.to_string())
        .bind(crate::digest(credential))
        .bind(input.expected_generation as i64)
        .bind(target.map(|id| id.to_string()))
        .fetch_one(&mut *tx)
        .await
        .map_err(db)?;
    let event = input.input_event_id.to_string();
    if !verified || !eligible(tx, &event, None).await? {
        return Ok(false);
    }
    // Older turn reconciliations could release a joined input before applying
    // the platform Stop hold. Respect their archived cancellation provenance.
    let cut: Option<String> = sqlx::query_scalar(
        "SELECT c.request_key FROM execution_window_released_inputs i
         JOIN execution_window_reconciliations r ON r.id=i.reconciliation_id AND r.outcome='stopped'
         JOIN production_cancellations c ON c.run_id=r.prior_run_id
         WHERE i.event_id=?",
    )
    .bind(event)
    .fetch_optional(tx)
    .await
    .map_err(db)?;
    Ok(!cut
        .as_deref()
        .is_some_and(super::super::stop_origin::platform_cut))
}
