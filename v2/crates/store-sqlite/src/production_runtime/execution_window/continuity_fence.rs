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
    // with the other Fast/Deep rows. Keep the Deep and Worker loss fences:
    // an absent delegation alone does not establish Worker setup cleanup.
    sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM session_bindings
         WHERE owner_id=? AND conversation_id=? AND native_session_id IS NOT NULL
           AND state!='retired' AND NOT (role='fast' AND state='lost')
           AND (state IN ('busy','blocked','lost')
                OR (? AND role IN ('fast','deep') AND provider_kind!='claude')))",
    )
    .bind(owner.to_string())
    .bind(conversation.to_string())
    .bind(matches!(change, ContinuityChange::ClaudeNativeReset))
    .fetch_one(tx)
    .await
    .map_err(db)
}
