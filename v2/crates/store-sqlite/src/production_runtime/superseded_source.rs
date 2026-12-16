//! ORK-795: a queued source continuation (for example an automatic host
//! result handed back to the run that issued it) whose source binding has
//! moved on can never be dispatched: `source_continuation::validate` refuses
//! it for good, because a later run that did not continue the source run
//! already used the source session (or the provider generation or binding
//! changed). A later run that only continued the same source run (its other
//! results) does not supersede it (ORK-843). Admission used to report that as
//! a refused admission, which ended the whole execution window and released
//! every other input waiting in it: owner follow-ups, timer firings and other
//! results. Only that one input is retired here, with an immutable retirement
//! receipt (reason `source_superseded`), and the window takes its next input.
//! Nothing is replayed, no run is created and the source fence is unchanged.
use super::{
    cut_release::{host_results::HOST_RESULT, release_stop},
    *,
};
use orkestr_v2_contracts::{
    ConversationId, EventId, ExecutionWindowRequest, MessageId, OwnerInputRetirementReceipt,
    OwnerInputRetirementState,
};

pub(crate) const SUPERSEDED_SOURCE_REASON: &str = "source_superseded";
/// The request-key namespace of the receipts below: `source-superseded:<event id>`.
/// Only Core writes it (ORK-844). Callers of the owner retirement route choose
/// their own reason, and have used `source_superseded` for clean-ups, so the
/// reason alone does not prove that Core retired an input; this key does.
pub(crate) const SUPERSEDED_SOURCE_KEY_PREFIX: &str = "source-superseded:";

// Ordinary intake uses actor_kind='owner' even for host results. Keep inputs
// attributed to the owner, including unattributed input from the owner's browser.
const AUTOMATIC_SOURCE: &str =
    "COALESCE(a.author,s.session_kind,'') NOT IN ('owner','v1_owner','browser')";

// A continuous goal input is also system-authored and has a durable fence,
// but its fence lives on its ledger iteration rather than a source session.
const CONTINUOUS_INPUT: &str = "EXISTS(
    SELECT 1 FROM ledger_system_continuations ls JOIN ledger_goal_iterations gi
      ON gi.owner_id=ls.owner_id AND (gi.planning_id=ls.id OR gi.execution_id=ls.id)
    WHERE ls.message_id=m.id AND ls.owner_id=m.owner_id
      AND ls.conversation_id=m.conversation_id AND ls.state='admitted')";

// Deep and fixture runs copy the inbox's unique conversation sequence.
// Fast validates the exact message-accepted event for its message, and each
// Worker uses its Deep parent's source, which the first probe already covers.
const NO_PRIOR_RUN: &str = "
    NOT EXISTS(SELECT 1 FROM production_runs r WHERE r.role='deep'
      AND r.conversation_id=i.conversation_id AND r.scope_sequence=i.sequence
      AND (r.event_id=i.event_id OR r.message_id=i.message_id))
    AND NOT EXISTS(SELECT 1 FROM production_runs r WHERE r.role='fast'
      AND r.owner_id=m.owner_id AND r.event_id=i.event_id)
    AND NOT EXISTS(SELECT 1 FROM fixture_runs r
      WHERE r.conversation_id=i.conversation_id AND r.scope_sequence=i.sequence
      AND (r.event_id=i.event_id OR r.message_id=i.message_id))";

impl Store {
    /// Retire the exact live claim for an automatic result when its source
    /// continuation fence no longer holds. `Ok(true)`: retired now, and the
    /// caller may claim the next input. `Ok(false)`: the input has no fence,
    /// its fence still holds, or the claim is no longer exactly this one; the
    /// caller's own refusal stands and nothing changed.
    pub async fn retire_superseded_source_claim(&self, claim: &InboxClaim) -> Result<bool> {
        let c = self.context()?;
        if claim.owner_id != c.owner {
            return Err(RuntimeStoreError::Unauthorized);
        }
        let claim_generation = i64::try_from(claim.claim_generation).map_err(db)?;
        let mut tx = self.begin_writer().await?;
        c.validate(&mut tx).await?;
        crate::runtime::scope(&mut tx, &c.owner, &claim.conversation_id).await?;
        // This claim, still held by the same consumer and claim generation,
        // never admitted, with no run of any kind, and fenced to a source run.
        let claimed: i64 = sqlx::query_scalar(&format!("SELECT count(*) FROM reasoning_inbox i JOIN messages m ON m.id=i.message_id LEFT JOIN source_admission_fences f ON f.message_id=m.id LEFT JOIN message_authors a ON a.message_id=m.id LEFT JOIN message_request_sources s ON s.message_id=m.id WHERE i.conversation_id=? AND i.sequence=? AND i.message_id=? AND i.event_id=? AND i.state='claimed' AND i.claimant_session_id=? AND i.claim_generation=? AND i.admitted_run_id IS NULL AND i.admitted_fixture_run_id IS NULL AND m.owner_id=? AND m.conversation_id=i.conversation_id AND (f.message_id IS NOT NULL OR {CONTINUOUS_INPUT}) AND {AUTOMATIC_SOURCE} AND {NO_PRIOR_RUN}"))
            .bind(claim.conversation_id.to_string()).bind(claim.scope_sequence)
            .bind(claim.message_id.to_string()).bind(claim.event_id.to_string())
            .bind(claim.consumer_session_id.to_string()).bind(claim_generation)
            .bind(c.owner.to_string())
            .fetch_one(&mut *tx).await.map_err(db)?;
        if claimed != 1 {
            return Ok(false);
        }
        // The same check admission makes. Only an actual source mismatch
        // settles the input; a storage failure changes nothing.
        match crate::source_continuation::validate(
            &mut tx,
            &c.owner,
            &claim.conversation_id,
            &claim.message_id,
        )
        .await
        {
            Ok(()) => return Ok(false),
            Err(crate::StoreError::ProviderGenerationMismatch) => {}
            Err(_) => return Err(RuntimeStoreError::Unavailable),
        }
        receipt_in(
            &mut tx,
            &c.owner,
            &claim.conversation_id,
            &claim.message_id,
            &claim.event_id,
            claim.scope_sequence,
        )
        .await?;
        let changed = sqlx::query("UPDATE reasoning_inbox SET state='retired',claimant_session_id=NULL,claim_deadline_ms=NULL WHERE conversation_id=? AND sequence=? AND event_id=? AND state='claimed' AND claimant_session_id=? AND claim_generation=?")
            .bind(claim.conversation_id.to_string()).bind(claim.scope_sequence)
            .bind(claim.event_id.to_string()).bind(claim.consumer_session_id.to_string())
            .bind(claim_generation)
            .execute(&mut *tx).await.map_err(db)?.rows_affected();
        if changed != 1 {
            return Err(RuntimeStoreError::Fenced);
        }
        cancel_continuous_receipt(&mut tx, &c.owner, &claim.message_id).await?;
        self.commit_inbox(tx, &claim.conversation_id)
            .await
            .map_err(db)?;
        Ok(true)
    }
}

/// The immutable `source_superseded` retirement receipt of one input.
async fn receipt_in(
    tx: &mut SqliteConnection,
    owner: &OwnerId,
    conversation: &ConversationId,
    message: &MessageId,
    event: &EventId,
    sequence: i64,
) -> Result<()> {
    let clock = now(&mut *tx).await?;
    let receipt = OwnerInputRetirementReceipt {
        retirement_id: Uuid::new_v4(),
        conversation_id: conversation.clone(),
        message_id: message.clone(),
        event_id: event.clone(),
        scope_sequence: sequence,
        reason: SUPERSEDED_SOURCE_REASON.to_owned(),
        state: OwnerInputRetirementState::Retired,
        retired_at_ms: clock,
        duplicate: false,
    };
    sqlx::query("INSERT INTO owner_input_retirements(id,owner_id,conversation_id,message_id,event_id,scope_sequence,request_key,reason,retired_at_ms,receipt_json) VALUES(?,?,?,?,?,?,?,?,?,?)")
        .bind(receipt.retirement_id.to_string()).bind(owner.to_string())
        .bind(conversation.to_string()).bind(message.to_string())
        .bind(event.to_string()).bind(sequence)
        .bind(format!("{SUPERSEDED_SOURCE_KEY_PREFIX}{}", event.0))
        .bind(SUPERSEDED_SOURCE_REASON).bind(clock)
        .bind(serde_json::to_string(&receipt).map_err(db)?)
        .execute(&mut *tx).await.map_err(db)?;
    Ok(())
}

/// ORK-783: the window dispatcher drops a queued source continuation whose
/// fence no longer holds (`source_in` refuses it, and its queue intent is
/// withdrawn as `input_unavailable`). Nothing else would ever claim that
/// input: it stayed queued for good, with no run and no receipt (about 130
/// such host results on 2026-11-12). Called in that withdrawal transaction,
/// this retires it with the same receipt as a superseded claim, and only an
/// input that is still queued, unclaimed, outside every window and without
/// any run, whose fence really fails.
///
/// A Stop hold can be bypassed for the cut run's own results or for a result
/// whose source was already terminal at a proven platform cut. In either case
/// the current source fence must fail. Owner retirements and timer inputs
/// remain excluded. A guarded release cut keeps its host results for the
/// next dispatch while their provider generation holds (ORK-919).
pub(crate) async fn retire_superseded_queued_in(
    tx: &mut SqliteConnection,
    owner: &OwnerId,
    conversation: &ConversationId,
    event: &str,
) -> Result<bool> {
    retire_queued_in(tx, owner, conversation, event, true).await
}

/// Keep an exact continuous-goal intent if its full source is now eligible.
/// Otherwise retire the fenced inbox input and ledger receipt in the same
/// writer transaction as the caller's withdrawal. Unrelated or already held
/// inputs follow the ordinary withdrawal path.
pub(super) async fn keep_or_retire_continuous_queued_in(
    tx: &mut SqliteConnection,
    owner: &OwnerId,
    conversation: &ConversationId,
    input: &ExecutionWindowRequest,
) -> Result<bool> {
    let sequence: Option<i64> = sqlx::query_scalar(&format!(
        "SELECT i.sequence FROM reasoning_inbox i
         JOIN messages m ON m.id=i.message_id
         LEFT JOIN message_authors a ON a.message_id=m.id
         LEFT JOIN message_request_sources s ON s.message_id=m.id
         WHERE i.conversation_id=? AND i.event_id=? AND i.message_id=? AND m.owner_id=?
           AND m.conversation_id=i.conversation_id AND {CONTINUOUS_INPUT} AND {AUTOMATIC_SOURCE}
           AND i.state='queued' AND i.claimant_session_id IS NULL
           AND i.admitted_run_id IS NULL AND i.admitted_fixture_run_id IS NULL
           AND NOT EXISTS(SELECT 1 FROM ordinary_input_holds h WHERE h.event_id=i.event_id)
           AND NOT EXISTS(SELECT 1 FROM execution_window_inputs w WHERE w.event_id=i.event_id)
           AND {NO_PRIOR_RUN}"
    ))
    .bind(conversation.to_string())
    .bind(input.input_event_id.to_string())
    .bind(input.input_message_id.to_string())
    .bind(owner.to_string())
    .fetch_optional(&mut *tx)
    .await
    .map_err(db)?;
    let Some(sequence) = sequence else {
        return Ok(false);
    };
    // Use this result for both writes. A timed blocker can expire even while
    // the SQLite writer lock is held, so a second eligibility check is unsafe.
    match super::execution_window::admission::source_in(tx, owner, conversation, input).await {
        Ok(()) => return Ok(true),
        Err(RuntimeStoreError::Fenced | RuntimeStoreError::Conflict) => {}
        Err(error) => return Err(error),
    }
    receipt_in(
        tx,
        owner,
        conversation,
        &input.input_message_id,
        &input.input_event_id,
        sequence,
    )
    .await?;
    sqlx::query(
        "UPDATE reasoning_inbox SET state='retired' WHERE conversation_id=? AND sequence=?",
    )
    .bind(conversation.to_string())
    .bind(sequence)
    .execute(&mut *tx)
    .await
    .map_err(db)?;
    cancel_continuous_receipt(tx, owner, &input.input_message_id).await?;
    Ok(false)
}

async fn cancel_continuous_receipt(
    tx: &mut SqliteConnection,
    owner: &OwnerId,
    message: &MessageId,
) -> Result<()> {
    sqlx::query(
        "UPDATE ledger_continuations SET state='cancelled',hold=NULL,updated_ms=?1
         WHERE owner_id=?2 AND message_id=?3 AND state IN ('queued','pending')
           AND EXISTS(SELECT 1 FROM ledger_goal_iterations i WHERE i.owner_id=ledger_continuations.owner_id
             AND ledger_continuations.id IN (i.planning_id,i.execution_id))",
    )
    .bind(crate::conversation_resources::now_ms())
    .bind(owner.to_string())
    .bind(message.to_string())
    .execute(tx)
    .await
    .map_err(db)?;
    Ok(())
}

/// ORK-837: a result a standing provider policy supersedes before its switch
/// (`withdraw_policy_superseded_result_authenticated`). Its fence still
/// holds; the policy no longer lets that provider run, and no session of the
/// target provider issued its call. The same shape checks and the same
/// receipt as above, without the fence-failure check. An owner-authored input
/// keeps its inbox row and can be reviewed after its intent is withdrawn.
pub(crate) async fn settle_policy_superseded_queued_in(
    tx: &mut SqliteConnection,
    owner: &OwnerId,
    conversation: &ConversationId,
    event: &str,
) -> Result<bool> {
    retire_queued_in(tx, owner, conversation, event, false).await
}

async fn retire_queued_in(
    tx: &mut SqliteConnection,
    owner: &OwnerId,
    conversation: &ConversationId,
    event: &str,
    require_fence_failure: bool,
) -> Result<bool> {
    // Abandonment and lapse evidence can point at an earlier proposal or
    // observation. Compare the decision time as well as the evidence sequence.
    let row = sqlx::query(&format!(
        "SELECT i.sequence,i.message_id,i.event_id,{AUTOMATIC_SOURCE} AS automatic,
                p.event_id IS NOT NULL AND b.run_id!=f.source_run_id AS cross_run_hold,
                c.request_key AS cut_key
         FROM reasoning_inbox i
         JOIN messages m ON m.id=i.message_id
         JOIN source_admission_fences f ON f.message_id=m.id
         LEFT JOIN message_authors a ON a.message_id=m.id
         LEFT JOIN message_request_sources s ON s.message_id=m.id
         LEFT JOIN production_held_inputs p ON p.event_id=i.event_id
         LEFT JOIN production_stop_boundaries b ON b.event_id=p.boundary_event_id
         LEFT JOIN production_cancellations c ON c.run_id=b.run_id AND c.event_id=b.event_id
         WHERE i.conversation_id=?1 AND i.event_id=?2 AND i.state='queued'
           AND i.claimant_session_id IS NULL
           AND m.owner_id=?3 AND m.conversation_id=i.conversation_id
           AND ((NOT ?4 AND NOT ({AUTOMATIC_SOURCE})) OR (
             {AUTOMATIC_SOURCE}
             AND i.admitted_run_id IS NULL AND i.admitted_fixture_run_id IS NULL
             AND (p.event_id IS NULL OR (p.conversation_id=i.conversation_id
               AND b.owner_id=m.owner_id AND b.conversation_id=i.conversation_id
               AND (b.run_id=f.source_run_id OR (?4 AND EXISTS(
                 SELECT 1 FROM production_terminal_evidence t
                 JOIN events e ON e.id=t.event_id
                 JOIN events cut ON cut.id=b.event_id
                 LEFT JOIN production_run_abandonments ab ON ab.run_id=t.run_id
                 LEFT JOIN production_run_lapses l ON l.run_id=t.run_id
                 LEFT JOIN production_parallel_deep_withdrawals w ON w.run_id=t.run_id
                 WHERE t.run_id=f.source_run_id
                   AND e.owner_id=b.owner_id AND e.conversation_id=b.conversation_id
                   AND e.sequence<=b.through_scope_sequence
                   AND e.sequence<cut.sequence
                   AND (t.terminal_kind IN ('accepted','stopped')
                     OR COALESCE(ab.abandoned_at_ms,l.failed_at_ms,w.withdrawn_at_ms)
                        < ROUND(unixepoch(cut.occurred_at,'subsec')*1000))
               )))))
             AND NOT EXISTS(SELECT 1 FROM owner_input_retirements x WHERE x.event_id=i.event_id)
             AND NOT EXISTS(SELECT 1 FROM dormant_timer_inputs d WHERE d.event_id=i.event_id)
             AND NOT EXISTS(SELECT 1 FROM execution_window_inputs wi WHERE wi.event_id=i.event_id)
             AND NOT (?4 AND p.event_id IS NOT NULL AND COALESCE({},0) AND ({HOST_RESULT})
               AND f.expected_provider_generation=COALESCE((SELECT provider_generation FROM conversation_settings WHERE conversation_id=i.conversation_id),0))
             AND {NO_PRIOR_RUN}
           ))",
        release_stop("c")
    ))
    .bind(conversation.to_string())
    .bind(event)
    .bind(owner.to_string())
    .bind(require_fence_failure)
    .fetch_optional(&mut *tx)
    .await
    .map_err(db)?;
    let Some(row) = row else {
        return Ok(false);
    };
    if !row.get::<bool, _>("automatic") {
        return Ok(true);
    }
    if row.get::<bool, _>("cross_run_hold")
        && !row
            .get::<Option<&str>, _>("cut_key")
            .is_some_and(super::stop_origin::platform_cut)
    {
        return Ok(false);
    }
    let message = MessageId(Uuid::parse_str(row.get("message_id")).map_err(db)?);
    let event = EventId(Uuid::parse_str(row.get("event_id")).map_err(db)?);
    let sequence: i64 = row.get("sequence");
    if require_fence_failure {
        match crate::source_continuation::validate(&mut *tx, owner, conversation, &message).await {
            Ok(()) => return Ok(false),
            Err(crate::StoreError::ProviderGenerationMismatch) => {}
            Err(_) => return Err(RuntimeStoreError::Unavailable),
        }
    }
    receipt_in(tx, owner, conversation, &message, &event, sequence).await?;
    let changed = sqlx::query("UPDATE reasoning_inbox SET state='retired' WHERE conversation_id=? AND sequence=? AND event_id=? AND state='queued' AND claimant_session_id IS NULL")
        .bind(conversation.to_string()).bind(sequence).bind(event.to_string())
        .execute(&mut *tx).await.map_err(db)?.rows_affected();
    if changed != 1 {
        return Err(RuntimeStoreError::Fenced);
    }
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn the_migrated_schema_seeks_each_run_history_by_its_index() {
        let f = super::super::tests::setup().await;
        let plan: Vec<(i64, i64, i64, String)> = sqlx::query_as(&format!(
            "EXPLAIN QUERY PLAN SELECT 1 FROM reasoning_inbox i
             JOIN messages m ON m.id=i.message_id
             WHERE i.conversation_id=? AND i.event_id=? AND {NO_PRIOR_RUN}"
        ))
        .bind(f.conversation.to_string())
        .bind(Uuid::new_v4().to_string())
        .fetch_all(&f.store.pool)
        .await
        .unwrap();
        let details: Vec<_> = plan
            .iter()
            .map(|(_, _, _, detail)| detail.as_str())
            .collect();
        let searches: Vec<_> = details
            .iter()
            .filter(|detail| detail.starts_with("SEARCH r "))
            .collect();
        assert_eq!(searches.len(), 3, "{details:?}");
        for expected in [
            "production_deep_claim (conversation_id=? AND scope_sequence=?)",
            "production_fast_source (owner_id=? AND event_id=?)",
            "(conversation_id=? AND scope_sequence=?)",
        ] {
            assert!(
                searches.iter().any(|detail| detail.contains(expected)),
                "{details:?}"
            );
        }
        assert!(
            searches
                .iter()
                .any(|detail| detail.contains("fixture_runs")),
            "{details:?}"
        );
    }
}
