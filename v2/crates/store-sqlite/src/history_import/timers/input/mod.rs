//! Requires Core's 0029 registration and generic eligibility fences before exposure.
use super::*;
use orkestr_v2_contracts::{MessageInput, Receipt};

#[derive(Clone, Debug)]
pub struct TimerInputRequest {
    pub claim: TimerClaimRequest,
    /// New target-owner supplied work, never a migrated source prompt.
    pub text: String,
}
#[derive(Clone, Debug)]
pub struct TimerInputReceipt {
    pub claim: TimerClaimReceipt,
    pub input: Receipt,
    pub duplicate: bool,
    /// System Stops this occurrence is the first of its generation to fire
    /// across; reported once after commit (`report_system_stop_crossing`).
    pub system_stop_crossing: Option<SystemStopCrossing>,
}
/// Stop boundaries not made by the owner (runtime, release-train or operator
/// Stops) after a timer generation's enable cut and after its previous input
/// (ORK-878). They do not revoke it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SystemStopCrossing {
    /// The Stop sequence the owner's enable captured.
    pub enable_cut: i64,
    pub boundaries: i64,
    /// Event sequence of the latest of those boundaries.
    pub last_boundary_sequence: i64,
}
/// One operator line, after the admission committed. Identifiers only.
pub(crate) fn report_system_stop_crossing(receipt: &TimerInputReceipt) {
    if let Some(stop) = receipt.system_stop_crossing {
        eprintln!(
            "INFO orkestr-v2-store timer_fired_across_system_stop namespace={} generation={} conversation={} claim={} enable_cut={} boundaries={} last_boundary_sequence={}",
            receipt.claim.namespace,
            receipt.claim.generation,
            receipt.claim.conversation_id,
            receipt.claim.claim_id,
            stop.enable_cut,
            stop.boundaries,
            stop.last_boundary_sequence
        );
    }
}
/// Transaction-reported transition status; consumers must not renew grants on replay.
#[derive(Clone, Debug)]
pub struct TimerEnableOutcome {
    pub receipt: TimerReceipt,
    pub duplicate: bool,
}
async fn watermark(
    tx: &mut Transaction<'_, Sqlite>,
    owner: &OwnerId,
    conversation: &ConversationId,
) -> Result<i64> {
    sqlx::query_scalar("SELECT COALESCE(max(e.sequence),0) FROM production_stop_boundaries b JOIN events e ON e.id=b.event_id WHERE b.owner_id=? AND b.conversation_id=?")
        .bind(owner.to_string()).bind(conversation.to_string()).fetch_one(&mut **tx).await.map_err(unavailable)
}
/// SQL predicate: an owner Stop followed the given event sequence.
///
/// ORK-878: only the owner's Stop revokes a timer generation's input
/// authority. A Stop is not the owner's when its cancellation is:
/// - unguarded: a server runtime Stop (shutdown, deadline, budget). Only the
///   public Stop route records `request_revision`, so this cannot be forged;
/// - a Core-recorded `platform/` or `release_train/` cut (`stop_origin`);
/// - a release-train or operator Stop by its request key
///   (`source_context::stop_origin`).
///
/// Every other boundary counts as the owner's Stop, including unknown keys.
pub(crate) fn owner_stopped_after(owner: &str, conversation: &str, sequence: &str) -> String {
    format!("EXISTS(SELECT 1 FROM production_stop_boundaries sb JOIN events se ON se.id=sb.event_id WHERE sb.owner_id={owner} AND sb.conversation_id={conversation} AND se.sequence>{sequence} AND NOT EXISTS(SELECT 1 FROM production_cancellations sc WHERE sc.event_id=sb.event_id AND ({} OR {})))", crate::production_runtime::stop_origin::PLATFORM_CUT_SQL, crate::source_context::NOT_OWNER_STOP_SQL)
}

/// SQL predicate for the Stop cut captured by timers and system continuations.
/// The cut must also be within the conversation's recorded Stop history.
pub(crate) fn stop_revoked(owner: &str, conversation: &str, cut: &str) -> String {
    let stopped = owner_stopped_after(owner, conversation, cut);
    format!("({stopped} OR {cut}>(SELECT COALESCE(max(se.sequence),0) FROM production_stop_boundaries sb JOIN events se ON se.id=sb.event_id WHERE sb.owner_id={owner} AND sb.conversation_id={conversation}))")
}
/// The generation's enable-time Stop cut while no owner Stop followed it.
async fn current_cut(
    tx: &mut Transaction<'_, Sqlite>,
    owner: &OwnerId,
    namespace: Uuid,
    generation: i64,
    conversation: &ConversationId,
) -> Result<Option<i64>> {
    let stored: Option<i64> = sqlx::query_scalar("SELECT stop_sequence FROM dormant_timer_input_guards WHERE owner_id=? AND namespace=? AND generation=? AND conversation_id=?")
        .bind(owner.to_string()).bind(namespace.to_string()).bind(generation).bind(conversation.to_string()).fetch_optional(&mut **tx).await.map_err(unavailable)?;
    let Some(stored) = stored else {
        return Ok(None);
    };
    let (owner, conversation) = (owner.to_string(), conversation.to_string());
    let revoked: i64 = sqlx::query_scalar(&format!("SELECT {}", stop_revoked("?1", "?2", "?3")))
        .bind(&owner)
        .bind(&conversation)
        .bind(stored)
        .fetch_one(&mut **tx)
        .await
        .map_err(unavailable)?;
    Ok((revoked == 0).then_some(stored))
}
/// True while no owner Stop followed this generation's enable.
pub(super) async fn stop_current(
    tx: &mut Transaction<'_, Sqlite>,
    owner: &OwnerId,
    namespace: Uuid,
    generation: i64,
    conversation: &ConversationId,
) -> Result<bool> {
    Ok(current_cut(tx, owner, namespace, generation, conversation)
        .await?
        .is_some())
}
pub(super) async fn guard(
    tx: &mut Transaction<'_, Sqlite>,
    owner: &OwnerId,
    namespace: Uuid,
    generation: i64,
    conversation: &ConversationId,
) -> Result<()> {
    if stop_current(tx, owner, namespace, generation, conversation).await? {
        Ok(())
    } else {
        Err(HistoryError::Conflict)
    }
}
/// Boundaries after the cut and after this generation's previous input. The
/// guard already refused any owner Stop among them, so all are system Stops.
async fn system_stop_crossing(
    tx: &mut Transaction<'_, Sqlite>,
    owner: &OwnerId,
    claim: &TimerClaimReceipt,
    cut: i64,
) -> Result<Option<SystemStopCrossing>> {
    let (boundaries, last): (i64, Option<i64>) = sqlx::query_as("SELECT count(*),max(e.sequence) FROM production_stop_boundaries b JOIN events e ON e.id=b.event_id WHERE b.owner_id=? AND b.conversation_id=? AND e.sequence>max(?,COALESCE((SELECT max(i.scope_sequence) FROM dormant_timer_inputs i WHERE i.owner_id=? AND i.namespace=? AND i.generation=?),0))")
        .bind(owner.to_string()).bind(claim.conversation_id.to_string()).bind(cut)
        .bind(owner.to_string()).bind(claim.namespace.to_string()).bind(claim.generation)
        .fetch_one(&mut **tx).await.map_err(unavailable)?;
    Ok(last.map(|last_boundary_sequence| SystemStopCrossing {
        enable_cut: cut,
        boundaries,
        last_boundary_sequence,
    }))
}
impl Store {
    /// Explicit owner enable captures the current Deep Stop boundary atomically.
    pub async fn enable_timer_input_outcome(
        &self,
        credential: &str,
        owner: &OwnerId,
        request: &TimerEnableRequest,
        now_ms: i64,
    ) -> Result<TimerEnableOutcome> {
        let mut tx = self.history_transaction(credential, owner, true).await?;
        let result = enable_in_transaction(&mut tx, owner, request, now_ms).await?;
        tx.commit().await.map_err(unavailable)?;
        Ok(result)
    }
    /// Compatibility receipt API. Execution controllers need transition status above.
    pub async fn enable_timer_input(
        &self,
        credential: &str,
        owner: &OwnerId,
        request: &TimerEnableRequest,
        now_ms: i64,
    ) -> Result<TimerReceipt> {
        Ok(self
            .enable_timer_input_outcome(credential, owner, request, now_ms)
            .await?
            .receipt)
    }
    /// Sole ordinary writer remains Core intake; cadence/provenance/input commit together.
    pub async fn admit_timer_input(
        &self,
        credential: &str,
        owner: &OwnerId,
        request: &TimerInputRequest,
        now_ms: i64,
    ) -> Result<TimerInputReceipt> {
        let mut tx = self.history_transaction(credential, owner, true).await?;
        let result = admit_in_transaction(&mut tx, owner, request, now_ms).await?;
        self.commit_inbox(tx, &result.claim.conversation_id)
            .await
            .map_err(unavailable)?;
        report_system_stop_crossing(&result);
        Ok(result)
    }
}

// Shared transaction-local implementation; callers own authentication and commit.
pub(super) async fn enable_in_transaction(
    tx: &mut Transaction<'_, Sqlite>,
    owner: &OwnerId,
    request: &TimerEnableRequest,
    now_ms: i64,
) -> Result<TimerEnableOutcome> {
    let replay: i64 = sqlx::query_scalar("SELECT count(*) FROM dormant_timer_controls WHERE owner_id=? AND namespace=? AND request_key=?").bind(owner.to_string()).bind(request.namespace.to_string()).bind(&request.request_key).fetch_one(&mut **tx).await.map_err(unavailable)?;
    let result = control::enable_in_transaction(tx, owner, request, now_ms).await?;
    let boundary = watermark(tx, owner, &request.conversation_id).await?;
    // A replay never refreshes authority across Stop. Existing inert enables
    // cannot be silently promoted into ordinary-input authority either.
    let old: Option<String> = sqlx::query_scalar("SELECT request_key FROM dormant_timer_input_guards WHERE owner_id=? AND namespace=? AND generation=?")
            .bind(owner.to_string()).bind(request.namespace.to_string()).bind(result.generation).fetch_optional(&mut **tx).await.map_err(unavailable)?;
    if let Some(key) = old {
        if key != request.request_key {
            return Err(HistoryError::Conflict);
        }
        guard(
            tx,
            owner,
            request.namespace,
            result.generation,
            &request.conversation_id,
        )
        .await?;
    } else {
        if replay != 0 {
            return Err(HistoryError::Conflict);
        }
        // A newly enabled generation must not already have occurrences.
        let claims: i64 = sqlx::query_scalar("SELECT count(*) FROM dormant_timer_claims WHERE owner_id=? AND namespace=? AND generation=?")
                .bind(owner.to_string()).bind(request.namespace.to_string()).bind(result.generation).fetch_one(&mut **tx).await.map_err(unavailable)?;
        if claims != 0 {
            return Err(HistoryError::Conflict);
        }
        sqlx::query("INSERT INTO dormant_timer_input_guards(owner_id,namespace,generation,conversation_id,stop_sequence,request_key) VALUES(?,?,?,?,?,?)")
                .bind(owner.to_string()).bind(request.namespace.to_string()).bind(result.generation).bind(request.conversation_id.to_string()).bind(boundary).bind(&request.request_key).execute(&mut **tx).await.map_err(unavailable)?;
    }
    Ok(TimerEnableOutcome {
        receipt: result,
        duplicate: replay != 0,
    })
}
pub(super) async fn admit_in_transaction(
    tx: &mut Transaction<'_, Sqlite>,
    owner: &OwnerId,
    request: &TimerInputRequest,
    now_ms: i64,
) -> Result<TimerInputReceipt> {
    admit_with(tx, owner, request, now_ms, false).await
}
/// Same admission for a trigger-event occurrence (see `claim::event_in_transaction`).
pub(super) async fn admit_event_in_transaction(
    tx: &mut Transaction<'_, Sqlite>,
    owner: &OwnerId,
    request: &TimerInputRequest,
    now_ms: i64,
) -> Result<TimerInputReceipt> {
    admit_with(tx, owner, request, now_ms, true).await
}
async fn admit_with(
    tx: &mut Transaction<'_, Sqlite>,
    owner: &OwnerId,
    request: &TimerInputRequest,
    now_ms: i64,
    event: bool,
) -> Result<TimerInputReceipt> {
    let claim = if event {
        claim::event_in_transaction(tx, owner, &request.claim, now_ms).await?
    } else {
        claim::in_transaction(tx, owner, &request.claim, now_ms).await?
    };
    let cut = current_cut(
        tx,
        owner,
        claim.namespace,
        claim.generation,
        &claim.conversation_id,
    )
    .await?
    .ok_or(HistoryError::Conflict)?;
    let digest = hash(&request.text);
    let old = sqlx::query("SELECT * FROM dormant_timer_inputs WHERE claim_id=?")
        .bind(claim.claim_id.to_string())
        .fetch_optional(&mut **tx)
        .await
        .map_err(unavailable)?;
    if let Some(ref row) = old {
        if row.get::<String, _>("input_digest") != digest {
            return Err(HistoryError::Conflict);
        }
    }
    // Only the occurrence's first admission reports; a replay never does.
    let system_stop_crossing = if old.is_some() {
        None
    } else {
        system_stop_crossing(tx, owner, &claim, cut).await?
    };
    let input = MessageInput {
        client_message_id: format!("timer:{}", claim.claim_id),
        text: request.text.clone(),
    };
    let admission = crate::intake::admit_in_transaction(tx, owner, &claim.conversation_id, &input)
        .await
        .map_err(|_| HistoryError::Conflict)?;
    if admission.duplicate != old.is_some() {
        return Err(HistoryError::Conflict);
    }
    let receipt = &admission.receipt;
    if let Some(row) = old {
        if row.get::<String, _>("event_id") != receipt.event_id.to_string()
            || row.get::<String, _>("message_id") != receipt.message_id.to_string()
            || row.get::<i64, _>("scope_sequence") != receipt.sequence
        {
            return Err(HistoryError::Conflict);
        }
    } else {
        sqlx::query("INSERT INTO dormant_timer_inputs(claim_id,owner_id,namespace,generation,input_digest,message_id,event_id,scope_sequence) VALUES(?,?,?,?,?,?,?,?)")
                .bind(claim.claim_id.to_string()).bind(owner.to_string()).bind(claim.namespace.to_string()).bind(claim.generation).bind(digest).bind(receipt.message_id.to_string()).bind(receipt.event_id.to_string()).bind(receipt.sequence).execute(&mut **tx).await.map_err(unavailable)?;
    }
    Ok(TimerInputReceipt {
        claim,
        input: admission.receipt,
        duplicate: admission.duplicate,
        system_stop_crossing,
    })
}
