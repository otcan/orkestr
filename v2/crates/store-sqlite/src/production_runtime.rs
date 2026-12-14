//! Owner-authenticated local provider authority. No fixture constructor is reused.
use crate::Store;
use orkestr_v2_application::runtime::*;
use orkestr_v2_contracts::OwnerId;
use sqlx::{Row, SqliteConnection};
use uuid::Uuid;
mod execution_window;
pub(crate) use execution_window::enqueue_trusted_intent;
pub(crate) use execution_window::{
    restore_withdrawn_continuation, restore_withdrawn_intent, Restore, RESTORABLE_KEYS,
};
#[cfg(test)]
mod historical_guard_fixture;
pub use execution_window::{
    ClosedExecutionWindowRetirement, ExecutionWindowBootstrap, ExecutionWindowCredential,
    ExecutionWindowRetirement, OperatorProviderPolicy, RetiredExecutionWindowContext,
    StrandedExecutionWindow, StrandedExecutionWindowPlan, EXECUTION_WINDOW_BASE_LIFETIME_MS,
    EXECUTION_WINDOW_CLEANUP_MS, EXECUTION_WINDOW_MAX_LIFETIME_MS,
};
mod acceptance;
mod auto_acceptance;
pub use auto_acceptance::auto_accept_request_key;
#[cfg(all(test, unix))]
mod acceptance_process_tests;
#[cfg(test)]
mod acceptance_tests;
mod accepted_results;
pub(crate) use accepted_results::{accepted_question_sources, accepted_quote};
#[cfg(test)]
mod accepted_results_tests;
mod admission;
mod cancellation;
#[cfg(test)]
mod cancellation_tests;
mod claude_identity;
mod run_updates;
pub(crate) use run_updates::update_quote;
#[cfg(test)]
mod run_updates_tests;
pub use claude_identity::ClaudeProcessInitialization;
mod capability;
pub use capability::{ConsumedProviderDispatch, ExecutionConsumption};
mod desk_login;
mod managed_operation;
pub use desk_login::DeskLoginSetup;
pub use desk_login::{CompletedDeskLogin, DeskLoginOutcome};
pub use desk_login::{
    ConsumedDeskLogin, DeskLoginConsumption, DeskLoginNativeCall, DeskLoginParent,
};
pub use managed_operation::{
    CompletedManagedOperation, ConsumedManagedOperation, ManagedCallerEvidence,
    ManagedOperationConsumption, ManagedOperationOutcome, ManagedOperationParent,
    ManagedOperationRenewal, ManagedOperationRequest, ManagedOperationSetup,
    NativeWorkerAvailability, NativeWorkerCall, NativeWorkerObservation,
};
pub(crate) mod deep_groups;
pub use deep_groups::{DEFAULT_DEEP_BURST_QUIET_MS, MAX_DEEP_BURST_QUIET_MS};
mod continuation_groups;
#[cfg(test)]
mod deep_groups_tests;
mod dispatch;
mod dispatch_authority;
mod failed_fast_setup;
mod fast;
mod fast_continuity;
mod fast_digest;
pub(crate) mod fast_rules;
pub use fast_rules::{FAST_INPUT_BUDGET, FAST_NOTE_RESERVE};
mod fast_slots;
pub(crate) mod parallel_deep;
mod web_rules;
pub use fast_slots::MAX_AUXILIARY_FAST_SLOTS;
pub use parallel_deep::MAX_PARALLEL_DEEP_SLOTS;
mod parallel_deep_turns;
pub use parallel_deep_turns::{PARALLEL_DEEP_DEFAULT_EFFORT, PARALLEL_DEFER};
pub(crate) mod cut_release;
mod cut_release_note;
pub(crate) mod cut_timer_retry;
mod fence;
mod held_inputs;
mod native_attach_note;
pub(crate) mod retired_inputs;
mod stale_inputs;
pub(crate) mod stop_origin;
pub use cut_release::{
    CutCandidate, CutPassRule, CutReleasePass, ReleasedHold, CUT_RELEASE_SLACK_MS,
};
#[cfg(test)]
mod cut_release_tests;
mod superseded_source;
pub use fast::FastAdmissionInput;
mod fast_source;
pub use fast_source::FastSource;
pub(crate) mod inspection;
mod leases;
mod running_renewal;
pub use running_renewal::{
    RenewalRefusalInfo, RenewalStage, RunLeaseTransition, RunRenewalAuthority,
};
mod metadata;
#[cfg(all(target_os = "linux", target_pointer_width = "64"))]
mod workspace;
mod writer;
#[cfg(all(target_os = "linux", target_pointer_width = "64"))]
pub(crate) use workspace::Registry as WorkspaceRegistry;
#[cfg(all(target_os = "linux", target_pointer_width = "64"))]
pub(crate) use workspace::WorkspaceCheck;
#[cfg(all(target_os = "linux", target_pointer_width = "64"))]
pub use workspace::WorkspacePreflight;
#[cfg(all(target_os = "linux", target_pointer_width = "64"))]
pub use workspace::{
    RootWorkspaceCustody, WorkspaceDescriptors, WorkspaceDirectoryIdentity, WorkspaceGrant,
    WorkspaceInstallation, WorkspaceLaunch, WorkspaceLaunchConsumption, WorkspaceLaunchReservation,
    WorkspaceLaunchReservationResult, WorkspaceOperatorAllowlist,
};
mod model_evidence;
#[cfg(test)]
mod model_evidence_tests;
#[cfg(test)]
mod model_migration_tests;
#[cfg(test)]
mod observation_tests;
mod observations;
#[cfg(test)]
mod payload_migration_tests;
#[cfg(test)]
mod payload_tests;
mod payloads;
mod plan_evidence;
pub use metadata::{BoundSessionMetadata, ReadySessionTransition};
#[cfg(all(test, unix))]
mod process_tests;
mod readiness;
mod recovery;
#[cfg(test)]
mod recovery_tests;
mod resume_metadata;
mod retirement;
#[cfg(test)]
mod retirement_tests;
mod status;
mod status_projection;
pub use execution_window::{
    ConversationStatusSnapshot, LiveMapConversationSnapshot, WindowQueueSnapshot,
};
mod stop;
mod stopped_metadata;
mod terminal_restart;
mod terminal_retirement;
mod worker;
mod worker_discovery;
mod worker_tasks;
pub use worker::*;
pub use worker_tasks::WorkerTaskClaim;
mod agent_timers;
pub(crate) use agent_timers::{agent_grant_turn, agent_has_ledger_read};
#[cfg(test)]
pub(crate) mod ledger_fixture;
mod ledger_system;
mod local_files;
mod thread_asks;
mod timer_issuer;
mod timer_schedule;
mod timer_supervisor;
mod timer_window;
pub use ledger_system::LedgerSystemTick;
pub use thread_asks::{ThreadAskCursor, ThreadAskTick};
pub use timer_issuer::TimerSchedulerIssuer;
mod worker_tool;
pub use worker_tool::*;
#[cfg(all(target_os = "linux", target_pointer_width = "64"))]
mod workspace_exec;
#[cfg(all(target_os = "linux", target_pointer_width = "64"))]
pub use workspace_exec::*;
#[cfg(test)]
mod native_attach_stop_tests;
#[cfg(test)]
#[path = "source_receipts/tests.rs"]
mod source_receipt_tests;
#[cfg(test)]
mod stop_tests;
#[cfg(feature = "fixture-test-controls")]
pub(crate) mod test_controls;
#[cfg(test)]
mod tests;

pub type ProductionSupervisorStore = Store;
mod automatic_reply;
pub use automatic_reply::{
    AutomaticReplyConsumption, AutomaticReplyDelivery, AutomaticReplyProducer,
    AutomaticReplyReservation, AutomaticReplyReservationResult,
};
#[derive(Clone)]
pub(crate) struct Context {
    owner: OwnerId,
    provider: ProviderKind,
    namespace: String,
    key: String,
    id: String,
    incarnation: String,
    generation: i64,
    token_hash: String,
    window_bootstrap_only: bool,
}
pub(super) fn db(error: impl std::any::Any) -> RuntimeStoreError {
    crate::store_diagnostics::unavailable(&error, concat!(module_path!(), "::db"));
    RuntimeStoreError::Unavailable
}
pub(super) fn valid(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 128
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_.:".contains(&b))
}
fn provider_name(provider: ProviderKind) -> Result<&'static str> {
    match provider {
        ProviderKind::Codex => Ok("codex"),
        ProviderKind::Claude => Ok("claude"),
        _ => Err(RuntimeStoreError::InvalidInput),
    }
}
async fn now(conn: &mut SqliteConnection) -> Result<i64> {
    sqlx::query_scalar("SELECT CAST((julianday('now')-2440587.5)*86400000 AS INTEGER)")
        .fetch_one(conn)
        .await
        .map_err(db)
}
impl Store {
    /// Trusted composition only; machine token is never stored in plaintext.
    pub async fn authorize_supervisor(
        &self,
        token: &str,
        config: ProductionSupervisorConfig,
    ) -> Result<ProductionSupervisorStore> {
        if token.len() != 64 || !token.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(RuntimeStoreError::Unauthorized);
        }
        let provider = provider_name(config.provider)?;
        if !valid(&config.namespace) || !valid(&config.supervisor_key) {
            return Err(RuntimeStoreError::InvalidInput);
        }
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await.map_err(db)?;
        let token_hash = crate::digest(token);
        let window_token: i64 =
            sqlx::query_scalar("SELECT count(*) FROM execution_windows WHERE credential_hash=?")
                .bind(&token_hash)
                .fetch_one(&mut *tx)
                .await
                .map_err(db)?;
        if window_token != 0 {
            return Err(RuntimeStoreError::Fenced);
        }
        let owner: String = sqlx::query_scalar(
            "SELECT owner_id FROM auth_sessions WHERE token_hash=? AND expires_at>unixepoch()",
        )
        .bind(&token_hash)
        .fetch_optional(&mut *tx)
        .await
        .map_err(db)?
        .ok_or(RuntimeStoreError::Unauthorized)?;
        let clock = now(&mut tx).await?;
        let existing=sqlx::query("SELECT * FROM production_supervisors WHERE owner_id=? AND provider_kind=? AND namespace=? AND supervisor_key=?")
            .bind(&owner).bind(provider).bind(&config.namespace).bind(&config.supervisor_key).fetch_optional(&mut *tx).await.map_err(db)?;
        let (id, generation) = match (existing, config.takeover) {
            (None, ProductionTakeover::First) => (Uuid::new_v4().to_string(), 1),
            (Some(row), ProductionTakeover::ExpiredPredecessor { incarnation_id }) => {
                if row.get::<String, _>("incarnation_id") != incarnation_id {
                    return Err(RuntimeStoreError::Conflict);
                }
                if row.get::<i64, _>("lease_deadline_ms") > clock {
                    return Err(RuntimeStoreError::Busy);
                }
                let id: String = row.get("context_id");
                sqlx::query("UPDATE session_bindings SET state='lost' WHERE id IN (SELECT session_id FROM production_readiness WHERE context_id=?)").bind(&id).execute(&mut *tx).await.map_err(db)?;
                sqlx::query("UPDATE production_runs SET state='blocked',dispatch_state=CASE WHEN dispatch_state='delivery_unknown' THEN 'delivery_unknown' ELSE 'quarantined' END,candidate_hash=NULL,reservation_hash=NULL,reserve_key=NULL WHERE context_id=? AND state IN ('starting','running')")
                    .bind(&id).execute(&mut *tx).await.map_err(db)?;
                (
                    id,
                    row.get::<i64, _>("generation")
                        .checked_add(1)
                        .ok_or(RuntimeStoreError::Unavailable)?,
                )
            }
            _ => return Err(RuntimeStoreError::Conflict),
        };
        let incarnation = Uuid::new_v4().to_string();
        sqlx::query("INSERT INTO production_supervisors(context_id,owner_id,provider_kind,namespace,supervisor_key,incarnation_id,generation,lease_deadline_ms) VALUES(?,?,?,?,?,?,?,?) ON CONFLICT(context_id) DO UPDATE SET incarnation_id=excluded.incarnation_id,generation=excluded.generation,lease_deadline_ms=excluded.lease_deadline_ms")
            .bind(&id).bind(&owner).bind(provider).bind(&config.namespace).bind(&config.supervisor_key).bind(&incarnation).bind(generation).bind(clock+60_000)
            .execute(&mut *tx).await.map_err(db)?;
        tx.commit().await.map_err(db)?;
        Ok(Store {
            #[cfg(feature = "fixture-test-controls")]
            production_checkpoint: None,
            deep_burst_quiet_ms: self.deep_burst_quiet_ms,
            agent_timer_daily: self.agent_timer_daily,
            goal_completion_pilot: self.goal_completion_pilot.clone(),
            coordinator_config: None,
            changes: self.changes.clone(),
            pool: self.pool.clone(),
            #[cfg(all(target_os = "linux", target_pointer_width = "64"))]
            workspace_handles: self.workspace_handles.clone(),
            #[cfg(all(target_os = "linux", target_pointer_width = "64"))]
            workspace_check: None,
            authority: Some(Context {
                owner: OwnerId(Uuid::parse_str(&owner).map_err(db)?),
                provider: config.provider,
                namespace: config.namespace,
                key: config.supervisor_key,
                id,
                incarnation,
                generation,
                token_hash,
                window_bootstrap_only: false,
            }),
        })
    }
    pub fn supervisor_incarnation(&self) -> Option<&str> {
        self.authority.as_ref().map(|c| c.incarnation.as_str())
    }
    pub async fn reattach_supervisor(&self, store: &Store) -> Result<ProductionSupervisorStore> {
        let result = Store {
            #[cfg(feature = "fixture-test-controls")]
            production_checkpoint: None,
            deep_burst_quiet_ms: self.deep_burst_quiet_ms,
            agent_timer_daily: self.agent_timer_daily,
            goal_completion_pilot: store.goal_completion_pilot.clone(),
            coordinator_config: None,
            changes: store.changes.clone(),
            pool: store.pool.clone(),
            #[cfg(all(target_os = "linux", target_pointer_width = "64"))]
            workspace_handles: store.workspace_handles.clone(),
            #[cfg(all(target_os = "linux", target_pointer_width = "64"))]
            workspace_check: None,
            authority: Some(self.context()?.clone()),
        };
        let mut tx = result.pool.begin().await.map_err(db)?;
        result.context()?.validate(&mut tx).await?;
        tx.commit().await.map_err(db)?;
        Ok(result)
    }
    fn context(&self) -> Result<&Context> {
        self.authority
            .as_ref()
            .ok_or(RuntimeStoreError::Unavailable)
    }
}
impl Context {
    async fn authenticate(&self, conn: &mut SqliteConnection) -> Result<()> {
        let present:i64=sqlx::query_scalar("SELECT count(*) FROM auth_sessions WHERE token_hash=? AND owner_id=? AND expires_at>unixepoch()")
            .bind(&self.token_hash).bind(self.owner.to_string()).fetch_one(&mut *conn).await.map_err(db)?;
        if present != 1 {
            return Err(RuntimeStoreError::Unauthorized);
        }
        self.window_scope(conn).await?;
        Ok(())
    }
    async fn validate(&self, conn: &mut SqliteConnection) -> Result<()> {
        self.authenticate(conn).await?;
        let row=sqlx::query("SELECT * FROM production_supervisors WHERE context_id=? AND owner_id=? AND provider_kind=? AND namespace=? AND supervisor_key=?")
            .bind(&self.id).bind(self.owner.to_string()).bind(provider_name(self.provider)?).bind(&self.namespace).bind(&self.key)
            .fetch_optional(&mut *conn).await.map_err(db)?.ok_or(RuntimeStoreError::Unauthorized)?;
        if row.get::<String, _>("incarnation_id") != self.incarnation
            || row.get::<i64, _>("generation") != self.generation
        {
            return Err(RuntimeStoreError::Fenced);
        }
        if row.get::<i64, _>("lease_deadline_ms") <= now(conn).await? {
            return Err(RuntimeStoreError::Expired);
        }
        Ok(())
    }
}

#[cfg(test)]
mod stop_progress_tests;

#[cfg(test)]
mod claude_identity_tests;

mod steering;
pub use steering::*;

mod fence_reason;
mod metadata_diagnostics;
pub use metadata_diagnostics::MetadataFenceDiagnostics;
