//! Finite private execution authority; the root manager alone reserves bytes/attempts.
use super::*;
use orkestr_v2_contracts::{
    ConversationId, EventId, ExecutionWindowAdmission, ExecutionWindowLimits,
    ExecutionWindowRequest, ExecutionWindowState, ExecutionWindowStatus, MessageId, RunId,
};
use sqlx::sqlite::SqliteRow;
/// A window opens with 15 minutes (14.5 of work plus a 30-second cleanup margin).
pub const EXECUTION_WINDOW_BASE_LIFETIME_MS: i64 = 900_000;
/// Hard ceiling for an extended window, matching the schema CHECK.
pub const EXECUTION_WINDOW_MAX_LIFETIME_MS: i64 = 14_400_000;
pub const EXECUTION_WINDOW_CLEANUP_MS: i64 = 30_000;
pub(super) mod admission;
mod bootstrap;
mod continuity_fence;
pub(super) mod handoff_context;
mod handoff_cut;
mod native_attach;
mod native_reset;
pub(super) mod provider_handoff;
#[cfg(test)]
pub(super) mod provider_handoff_migration_fixture;
pub use bootstrap::ExecutionWindowBootstrap;
mod conversation_status;
mod credential;
mod fast_metadata;
mod guard;
mod lifecycle;
mod live_map;
pub use live_map::LiveMapConversationSnapshot;
mod cut_retry;
mod queue;
pub(super) use cut_retry::replace_cut_timer_dispatch;
mod queue_snapshot;
pub use conversation_status::{ConversationStatusSnapshot, WindowQueueSnapshot};
pub(super) use queue::enqueue_timer_intent;
pub(crate) use queue::enqueue_trusted_intent;
pub(super) mod operator_policy;
mod policy_successors;
mod provider_choice;
pub use operator_policy::OperatorProviderPolicy;
mod refused_input;
mod restored_continuation;
pub(crate) use restored_continuation::{
    restore_withdrawn_continuation, restore_withdrawn_intent, Restore, RESTORABLE_KEYS,
};
mod switching;
pub use credential::{ExecutionWindowCredential, ExecutionWindowRetirement};
use provider_choice::window_provider;
#[cfg(test)]
mod confirmed_resume_tests;
#[cfg(test)]
mod eligibility_tests;
#[cfg(test)]
mod queue_tests;
#[cfg(test)]
mod tests;

fn state(value: &str) -> Result<ExecutionWindowState> {
    Ok(match value {
        "opening" => ExecutionWindowState::Opening,
        "active" => ExecutionWindowState::Active,
        "retiring" => ExecutionWindowState::Retiring,
        "closed" => ExecutionWindowState::Closed,
        "reconciliation_required" => ExecutionWindowState::ReconciliationRequired,
        _ => return Err(RuntimeStoreError::Unavailable),
    })
}
fn status(row: &SqliteRow) -> Result<ExecutionWindowStatus> {
    Ok(ExecutionWindowStatus {
        window_id: row.get::<String, _>("id").parse().map_err(db)?,
        conversation_id: ConversationId(
            row.get::<String, _>("conversation_id")
                .parse()
                .map_err(db)?,
        ),
        generation: u64::try_from(row.get::<i64, _>("generation")).map_err(db)?,
        state: state(row.get("state"))?,
        input_message_id: MessageId(
            row.get::<String, _>("input_message_id")
                .parse()
                .map_err(db)?,
        ),
        input_event_id: EventId(row.get::<String, _>("input_event_id").parse().map_err(db)?),
        predecessor_window_id: row
            .get::<Option<String>, _>("predecessor_window_id")
            .map(|s| s.parse().map_err(db))
            .transpose()?,
        opened_at_ms: row.get("opened_at_ms"),
        work_deadline_ms: row.get("work_deadline_ms"),
        expires_at_ms: row.get("expires_at_ms"),
        limits: ExecutionWindowLimits::default(),
    })
}
/// `state!='closed'` is what lets the planner read only the unresolved windows
/// (the partial index `execution_window_unresolved`); `state IN (...)` alone
/// walks every window the owner ever opened.
pub(super) const LIVE_WINDOWS: &str = "SELECT count(*) FROM execution_windows WHERE owner_id=? AND state!='closed' AND state IN ('opening','active','retiring') AND expires_at_ms>?";
pub(super) const OTHER_LIVE_WINDOWS: &str = "SELECT count(*) FROM execution_windows WHERE owner_id=? AND conversation_id!=? AND state!='closed' AND state IN ('opening','active','retiring') AND expires_at_ms>?";
pub(super) const UNRESOLVED_WINDOWS: &str = "SELECT * FROM execution_windows w WHERE w.owner_id=? AND w.state!='closed' AND w.state IN ('opening','active','retiring') AND w.generation=(SELECT max(l.generation) FROM execution_windows l WHERE l.owner_id=w.owner_id AND l.conversation_id=w.conversation_id) ORDER BY w.rowid LIMIT 1024";

async fn browser_owner(
    store: &Store,
    tx: &mut SqliteConnection,
    credential: &str,
) -> Result<OwnerId> {
    if store.authority.is_some() || credential.is_empty() || credential.len() > 1024 {
        return Err(RuntimeStoreError::Unauthorized);
    }
    let owner: String = sqlx::query_scalar("SELECT owner_id FROM auth_sessions WHERE token_hash=? AND expires_at>unixepoch() AND NOT EXISTS(SELECT 1 FROM execution_windows w WHERE w.credential_hash=auth_sessions.token_hash)")
        .bind(crate::digest(credential)).fetch_optional(tx).await.map_err(db)?
        .ok_or(RuntimeStoreError::Unauthorized)?;
    Ok(OwnerId(owner.parse().map_err(db)?))
}
/// A window whose open failed is transparent to its successor: the lineage
/// continues from the retired window it restored. `None`: no retired lineage
/// (no predecessor, or only failed first openings).
pub(super) async fn effective_predecessor(
    tx: &mut SqliteConnection,
    predecessor: Option<String>,
) -> Result<Option<String>> {
    let Some(predecessor) = predecessor else {
        return Ok(None);
    };
    let reset: i64 = sqlx::query_scalar("SELECT count(*) FROM execution_windows w WHERE w.id=? AND (EXISTS(SELECT 1 FROM conversation_native_resets r WHERE r.owner_id=w.owner_id AND r.conversation_id=w.conversation_id AND r.window_generation>=w.generation) OR EXISTS(SELECT 1 FROM conversation_provider_handoffs h WHERE h.owner_id=w.owner_id AND h.conversation_id=w.conversation_id AND h.window_generation>=w.generation))")
        .bind(&predecessor).fetch_one(&mut *tx).await.map_err(db)?;
    if reset != 0 {
        return Ok(None);
    }
    let failed: Option<Option<String>> = sqlx::query_scalar(
        "SELECT restored_window_id FROM execution_window_open_failures WHERE window_id=?",
    )
    .bind(&predecessor)
    .fetch_optional(&mut *tx)
    .await
    .map_err(db)?;
    Ok(failed.unwrap_or(Some(predecessor)))
}
async fn window_in(
    tx: &mut SqliteConnection,
    c: &Context,
    window: Uuid,
    generation: u64,
) -> Result<SqliteRow> {
    if window.is_nil() || generation == 0 || generation >= 9_007_199_254_740_992 {
        return Err(RuntimeStoreError::InvalidInput);
    }
    sqlx::query("SELECT * FROM execution_windows WHERE id=? AND generation=? AND owner_id=?")
        .bind(window.to_string())
        .bind(generation as i64)
        .bind(c.owner.to_string())
        .fetch_optional(tx)
        .await
        .map_err(db)?
        .ok_or(RuntimeStoreError::NotFound)
}

#[cfg(test)]
mod live_window_plan_tests;
#[cfg(test)]
mod terminal_tests;

#[cfg(test)]
mod join_release_tests;

#[cfg(test)]
mod bootstrap_tests;
#[cfg(test)]
mod password_rotation_tests;

mod retired_context;
pub use retired_context::RetiredExecutionWindowContext;

mod stranded;
pub use stranded::{StrandedExecutionWindow, StrandedExecutionWindowPlan};
mod closed_retirement;
pub use closed_retirement::ClosedExecutionWindowRetirement;

#[cfg(test)]
mod retired_process_tests;

#[cfg(test)]
mod retired_revalidation_tests;

#[cfg(test)]
mod role_tests;
