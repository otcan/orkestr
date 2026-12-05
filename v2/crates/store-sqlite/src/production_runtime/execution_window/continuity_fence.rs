use super::*;

pub(super) enum ContinuityChange {
    ProviderHandoff,
    ClaudeNativeReset,
}

/// Check native bindings after proving the prior windows and runs retired.
pub(super) async fn has_unsafe_bindings(
    tx: &mut SqliteConnection,
    owner: &OwnerId,
    conversation: &ConversationId,
    change: ContinuityChange,
) -> Result<bool> {
    // Never-configured roles have no native session. A lost Fast binding is
    // historical after retirement of the runtime scope and can be retired
    // with the other Fast/Deep rows. A lost Worker can also be historical,
    // but only with its exact settled run. The caller has already checked
    // readiness, delegations and other descendants in every scoped context.
    sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM session_bindings b
         WHERE b.owner_id=? AND b.conversation_id=? AND b.native_session_id IS NOT NULL
           AND b.state!='retired' AND NOT (b.role='fast' AND b.state='lost')
           AND (b.state IN ('busy','blocked','lost')
                OR (? AND b.role IN ('fast','deep') AND b.provider_kind!='claude'))
           AND NOT (b.role='worker' AND b.state='lost' AND EXISTS(
               SELECT 1 FROM production_runs r
               JOIN production_readiness rd ON rd.session_id=r.session_id
                   AND rd.context_id=r.context_id AND rd.incarnation_id=r.incarnation_id
               JOIN production_terminal_evidence t ON t.run_id=r.id
               WHERE r.session_id=b.id AND r.binding_generation=b.generation-1
                 AND r.owner_id=b.owner_id AND r.conversation_id=b.conversation_id
                 AND r.role='worker' AND r.provider_kind=b.provider_kind
                 AND r.native_session_id=b.native_session_id)))",
    )
    .bind(owner.to_string())
    .bind(conversation.to_string())
    .bind(matches!(change, ContinuityChange::ClaudeNativeReset))
    .fetch_one(tx)
    .await
    .map_err(db)
}
