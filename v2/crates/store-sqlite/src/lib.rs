//! Authoritative v2 SQLite adapter. FULL synchronous WAL commits precede receipts.
use open_error::{OpenError, OpenResult};
use orkestr_v2_application::{Result, StoreError};
use orkestr_v2_contracts::*;
use sha2::{Digest, Sha256};
use sqlx::{
    sqlite::{SqliteConnectOptions, SqliteJournalMode, SqliteSynchronous},
    Row, SqlitePool,
};
use std::{path::Path, time::Duration};
use uuid::Uuid;
pub mod tracker;
pub use tracker::{ScanRecord, ScannedMessage, TrackerCaller, TrackerConfig};
pub mod archived_history;
pub use archived_history::{
    archived_checksum_next, archived_message_canonical, archived_message_digest,
};
pub mod conversation_resources;
pub use conversation_resources::codex_default::{
    codex_default_model, codex_default_valid, configure_codex_default_model, CODEX_DEFAULT_MODEL,
};
pub use conversation_resources::{
    DesktopCaller, DesktopFence, PreparedAcquire, ResourceError, V1LeaseGrant,
};
mod change_feed;
pub use change_feed::ChangeFeed;
pub use runtime::InboxPoll;
mod conversation_export;
pub mod conversation_posts;
mod coordinator_attachment;
pub use conversation_posts::{PostListing, PostReceipt};
mod conversations;
mod restricted;
pub use restricted::{
    PendingApproval, RestrictedApprovalStatus, RestrictedContextRow, RestrictedRunnerThread,
    SESSION_GRANT_TTL_MS,
};
mod sidebar;
mod sidebar_visibility;
pub use sidebar::{EventTime, SidebarConversation, SidebarConversations};
mod whatsapp_chats;
pub use whatsapp_chats::WhatsAppChatIdentity;
pub mod fixture_runtime;
pub use conversation_export::{
    ConversationExport, ConversationExportError, ConversationExportLimits,
    ConversationExportReceipt,
};
pub mod history_import;
pub use history_import::{history_source_digest, HistoryError};
mod intake;
pub mod ledger;
mod message_retries;
mod message_revisions;
mod open_error;
pub mod operator_alerts;
pub use message_revisions::MessageRevisionError;
pub mod browser_devices;
pub mod model_rejection_rollback;
pub mod owner_password;
mod paths;
mod pool;
mod preflight;
mod production_runtime;
pub mod push_subscriptions;
#[cfg(test)]
mod query_plan_tests;
pub mod steering_rollback;
pub use production_runtime::MetadataFenceDiagnostics;
pub use production_runtime::{
    CutCandidate, CutPassRule, CutReleasePass, ReleasedHold, CUT_RELEASE_SLACK_MS,
};
mod replay;
mod runtime;
pub mod service_credentials;
mod snapshot_page;
pub use production_runtime::DeskLoginSetup;
pub use production_runtime::{CompletedDeskLogin, DeskLoginOutcome};
pub use production_runtime::{
    CompletedManagedOperation, ConsumedManagedOperation, ManagedCallerEvidence,
    ManagedOperationConsumption, ManagedOperationOutcome, ManagedOperationParent,
    ManagedOperationRenewal, ManagedOperationRequest, ManagedOperationSetup,
    NativeWorkerAvailability, NativeWorkerCall, NativeWorkerObservation,
};
mod fast_run_receipt;
mod source_context;
pub use source_context::ReleasedContinuation;
mod source_continuation;
mod source_intake;
mod source_receipts;
#[cfg(test)]
mod sqlite_security_tests;
pub mod store_diagnostics;
#[cfg(test)]
mod test_template;
pub use production_runtime::{
    auto_accept_request_key, AutomaticReplyConsumption, AutomaticReplyDelivery,
    AutomaticReplyProducer, AutomaticReplyReservation, AutomaticReplyReservationResult,
    BoundSessionMetadata, ClaudeProcessInitialization, ClosedExecutionWindowRetirement,
    CompletedToolDelivery, ConsumedOfflinePython, ConsumedProviderDispatch, ExecutionConsumption,
    ExecutionWindowBootstrap, ExecutionWindowCredential, ExecutionWindowRetirement,
    FastAdmissionInput, FastSource, LedgerSystemTick, OfflinePythonAdmission,
    OfflinePythonConsumption, OfflinePythonDelegation, OfflinePythonNativeCall,
    OfflinePythonNativeRequestId, OfflinePythonOutcome, OfflinePythonOutput, OfflinePythonParent,
    OfflinePythonReceipt, OfflinePythonResultConsumption, OfflinePythonResultPreparation,
    OfflinePythonResultReservation, OfflinePythonState, OperatorProviderPolicy,
    ProductionSupervisorStore, ReadySessionTransition, RenewalRefusalInfo, RenewalStage,
    RetiredExecutionWindowContext, RunLeaseTransition, RunRenewalAuthority,
    StrandedExecutionWindow, StrandedExecutionWindowPlan, ThreadAskCursor, ThreadAskTick,
    TimerSchedulerIssuer, WorkerAdmissionInput, WorkerDelegation, WorkerDelegationReceipt,
    WorkerDelegationResult, WorkerDelegationState, WorkerTaskClaim, DEFAULT_DEEP_BURST_QUIET_MS,
    EXECUTION_WINDOW_BASE_LIFETIME_MS, EXECUTION_WINDOW_CLEANUP_MS,
    EXECUTION_WINDOW_MAX_LIFETIME_MS, FAST_INPUT_BUDGET, FAST_NOTE_RESERVE,
    MAX_AUXILIARY_FAST_SLOTS, MAX_DEEP_BURST_QUIET_MS, MAX_PARALLEL_DEEP_SLOTS,
    PARALLEL_DEEP_DEFAULT_EFFORT, PARALLEL_DEFER,
};
pub use production_runtime::{
    ConsumedDeskLogin, DeskLoginConsumption, DeskLoginNativeCall, DeskLoginParent,
};

pub use production_runtime::inspection::{
    ProductionAttemptInspection, ProductionDispatchState, ProductionScopeInspection,
};
#[cfg(feature = "fixture-test-controls")]
pub use production_runtime::test_controls::ProductionCheckpoint;

#[cfg(all(target_os = "linux", target_pointer_width = "64"))]
pub use production_runtime::{
    CompletedWorkspaceExecDelivery, ConsumedWorkspaceExec, RootWorkspaceCustody,
    WorkspaceDescriptors, WorkspaceDirectoryIdentity, WorkspaceExecAdmission,
    WorkspaceExecConsumption, WorkspaceExecDelegation, WorkspaceExecNativeCall,
    WorkspaceExecNativeRequestId, WorkspaceExecOutcome, WorkspaceExecOutput, WorkspaceExecParent,
    WorkspaceExecProfile, WorkspaceExecReceipt, WorkspaceExecResultConsumption,
    WorkspaceExecResultPreparation, WorkspaceExecResultReservation, WorkspaceExecState,
    WorkspaceGrant, WorkspaceInstallation, WorkspaceLaunch, WorkspaceLaunchConsumption,
    WorkspaceLaunchReservation, WorkspaceLaunchReservationResult, WorkspaceOperatorAllowlist,
    WorkspacePreflight,
};
#[derive(Clone)]
pub struct Store {
    pool: SqlitePool,
    coordinator_config: Option<std::sync::Arc<coordinator_attachment::CoordinatorConfig>>,
    authority: Option<production_runtime::Context>,
    #[cfg(all(target_os = "linux", target_pointer_width = "64"))]
    workspace_handles: std::sync::Arc<production_runtime::WorkspaceRegistry>,
    #[cfg(all(target_os = "linux", target_pointer_width = "64"))]
    workspace_check: Option<std::sync::Arc<production_runtime::WorkspaceCheck>>,
    #[cfg(feature = "fixture-test-controls")]
    production_checkpoint:
        Option<std::sync::Arc<production_runtime::test_controls::ArmedCheckpoint>>,
    /// Deep burst quiet window in ms (0 = off): a fresh verified owner chat
    /// input waits this long for the rest of its split message before its
    /// Deep turn is claimed (see `deep_groups`). Copied into every handle.
    deep_burst_quiet_ms: i64,
    /// Server defaults of the agent timers' rolling 24-hour create cap.
    agent_timer_daily: orkestr_v2_contracts::AgentTimerDailyCaps,
    /// One explicitly configured conversation for the completion pilot.
    goal_completion_pilot: Option<std::sync::Arc<orkestr_v2_contracts::ConversationId>>,
    /// Commit revision for the browser live channel (hooks on every pooled
    /// connection; shared by every handle of the same pool).
    changes: ChangeFeed,
}
fn db(error: impl std::any::Any) -> StoreError {
    crate::store_diagnostics::unavailable(&error, concat!(module_path!(), "::db"));
    StoreError::Unavailable
}
/// SQLite options under which migrations run: its temporary storage stays in
/// memory. A rebuild migration (0102) drops a table inside the migration's
/// transaction, and SQLite spills that statement's journal to a temporary
/// file; on a host without a writable temporary directory (the read-only
/// qualification namespace) that failed the whole startup with
/// SQLITE_IOERR_GETTEMPPATH. Ordinary connections keep SQLite's default.
pub(crate) fn migration_options(options: SqliteConnectOptions) -> SqliteConnectOptions {
    options.pragma("temp_store", "memory")
}
/// Apply pending migrations on one dedicated connection, closed afterwards.
async fn migrate_without_temp_files(options: SqliteConnectOptions) -> OpenResult<()> {
    use sqlx::Connection;
    let mut connection = sqlx::SqliteConnection::connect_with(&migration_options(options))
        .await
        .map_err(OpenError::db)?;
    let migrated = sqlx::migrate!("./migrations").run(&mut connection).await;
    let closed = connection.close().await;
    migrated.map_err(OpenError::db)?;
    closed.map_err(OpenError::db)
}
fn digest(s: &str) -> String {
    format!("{:x}", Sha256::digest(s.as_bytes()))
}
fn parse(s: String) -> Result<Uuid> {
    Uuid::parse_str(&s).map_err(db)
}
impl Store {
    /// Open or initialize Core, allowing up to four attempts for contention
    /// or pool acquisition timeouts. The 15-second window governs new attempts;
    /// an in-progress migration keeps its ordinary SQLite timeouts.
    pub async fn open(path: &Path) -> Result<Self> {
        Self::open_with_attempt_hook(path, || {}).await
    }

    async fn open_with_attempt_hook(path: &Path, mut on_attempt: impl FnMut()) -> Result<Self> {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(15);
        let mut delays = [2, 4, 8].into_iter();
        let mut created = false;
        loop {
            on_attempt();
            let result = async {
                paths::validate(path)?;
                if !created {
                    created = preflight::prepare(path).await?;
                }
                // Retry initialization of the file we created, including when
                // the previous attempt stopped before its first migration.
                Self::connect_validated(path, created, true).await
            }
            .await;
            let Err(OpenError::Transient) = result else {
                return result.map_err(OpenError::into_store_error);
            };
            let Some(delay) = delays.next() else {
                return Err(StoreError::Unavailable);
            };
            let next_attempt = tokio::time::Instant::now() + Duration::from_secs(delay);
            if next_attempt >= deadline {
                return Err(StoreError::Unavailable);
            }
            tokio::time::sleep_until(next_attempt).await;
        }
    }
    /// After `open` failed: `Some((recorded, known))` when the database records
    /// more schema migrations than this version knows, so it was written by a
    /// newer Orkestr. Reads only an expendable copy of the database.
    pub async fn newer_schema(path: &Path) -> Option<(usize, usize)> {
        preflight::newer_schema(path).await
    }
    /// Open an existing exact-current Core without running any migration.
    /// The caller controls the stopped namespace and excludes other writers.
    pub async fn open_current(path: &Path) -> Result<Self> {
        paths::validate(path)?;
        preflight::current(path)
            .await
            .map_err(OpenError::into_store_error)?;
        Self::connect_validated(path, false, false)
            .await
            .map_err(OpenError::into_store_error)
    }
    async fn connect_validated(path: &Path, created: bool, migrate: bool) -> OpenResult<Self> {
        let options = SqliteConnectOptions::new()
            .filename(path)
            .create_if_missing(false)
            .foreign_keys(true)
            .synchronous(SqliteSynchronous::Full)
            .busy_timeout(Duration::from_secs(5));
        let options = if created {
            options.journal_mode(SqliteJournalMode::Wal)
        } else {
            options
        };
        let changes = ChangeFeed::default();
        let pool = pool::options(&changes)
            .connect_with(options.clone())
            .await
            .map_err(OpenError::db)?;
        if migrate {
            let initialized = async {
                migrate_without_temp_files(options).await?;
                Self::backfill_task_links(&pool)
                    .await
                    .map_err(OpenError::db)
            }
            .await;
            if let Err(error) = initialized {
                pool.close().await;
                return Err(error);
            }
        }
        Ok(Self {
            pool,
            coordinator_config: None,
            authority: None,
            #[cfg(all(target_os = "linux", target_pointer_width = "64"))]
            workspace_handles: Default::default(),
            #[cfg(all(target_os = "linux", target_pointer_width = "64"))]
            workspace_check: None,
            #[cfg(feature = "fixture-test-controls")]
            production_checkpoint: None,
            deep_burst_quiet_ms: 0,
            agent_timer_daily: Default::default(),
            goal_completion_pilot: None,
            changes,
        })
    }

    /// Pin goal completion to one conversation in the trusted server bootstrap.
    /// A plain Store remains off. Scheduling and admission verify the
    /// conversation's owner opt-in and existing runtime authority separately.
    pub fn with_goal_completion_pilot(
        mut self,
        conversation: orkestr_v2_contracts::ConversationId,
    ) -> Self {
        self.goal_completion_pilot =
            (!conversation.0.is_nil()).then(|| std::sync::Arc::new(conversation));
        self
    }
    /// Set the Deep burst quiet window (ms, clamped to
    /// `0..=MAX_DEEP_BURST_QUIET_MS`; 0 turns burst waiting off). The server
    /// sets it once at startup; a plain `open` leaves it off.
    pub fn with_deep_burst_quiet_ms(mut self, ms: i64) -> Self {
        self.deep_burst_quiet_ms = ms.clamp(0, MAX_DEEP_BURST_QUIET_MS);
        self
    }
    pub fn deep_burst_quiet_ms(&self) -> i64 {
        self.deep_burst_quiet_ms
    }
    /// Set the server defaults of the agent timers' daily create cap (a plain
    /// `open` keeps 24 for other chats and 200 for owner-only ones).
    pub fn with_agent_timer_daily_caps(
        mut self,
        caps: orkestr_v2_contracts::AgentTimerDailyCaps,
    ) -> Self {
        self.agent_timer_daily = caps;
        self
    }
    pub async fn close(&self) {
        // SQLx 0.8.6 can finish its permit wait before a checked-out
        // connection closes, or leave a late return in the idle queue. Its
        // actual connection count must reach zero before a stopped-namespace
        // reopen can inspect the database and sidecars safely.
        loop {
            self.pool.close().await;
            if self.pool.size() == 0 {
                return;
            }
            // The pool is closed to new work. Wait without spinning while
            // existing borrowers finish, then drain any late idle return.
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
    }
    /// Commit notifications for the browser live channel.
    pub fn changes(&self) -> &ChangeFeed {
        &self.changes
    }
    /// Whether the single local owner exists (first-run setup is complete).
    pub async fn owner_configured(&self) -> Result<bool> {
        let owners: i64 = sqlx::query_scalar("SELECT count(*) FROM owners")
            .fetch_one(&self.pool)
            .await
            .map_err(db)?;
        Ok(owners != 0)
    }
    pub async fn setup(&self, username: &str, password_hash: &str) -> Result<ConversationId> {
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await.map_err(db)?;
        let exists: i64 = sqlx::query_scalar("SELECT count(*) FROM owners")
            .fetch_one(&mut *tx)
            .await
            .map_err(db)?;
        if exists != 0 {
            return Err(StoreError::AlreadySetup);
        }
        let owner = Uuid::new_v4().to_string();
        let conversation = ConversationId(Uuid::new_v4());
        sqlx::query("INSERT INTO owners(id,username,password_hash) VALUES (?,?,?)")
            .bind(&owner)
            .bind(username)
            .bind(password_hash)
            .execute(&mut *tx)
            .await
            .map_err(db)?;
        sqlx::query("INSERT INTO conversations(id,owner_id) VALUES (?,?)")
            .bind(conversation.to_string())
            .bind(owner)
            .execute(&mut *tx)
            .await
            .map_err(db)?;
        tx.commit().await.map_err(db)?;
        Ok(conversation)
    }
    pub async fn credentials(&self, username: &str) -> Result<Option<(OwnerId, String)>> {
        sqlx::query("SELECT id,password_hash FROM owners WHERE username=?")
            .bind(username)
            .fetch_optional(&self.pool)
            .await
            .map_err(db)?
            .map(|r| Ok((OwnerId(parse(r.get(0))?), r.get(1))))
            .transpose()
    }
    pub async fn global(&self, owner: &OwnerId) -> Result<ConversationId> {
        let id = sqlx::query_scalar(
            "SELECT id FROM conversations WHERE owner_id=? AND project_id IS NULL AND standalone=0",
        )
        .bind(owner.to_string())
        .fetch_one(&self.pool)
        .await
        .map_err(db)?;
        Ok(ConversationId(parse(id)?))
    }
    pub async fn save_session(&self, token: &str, owner: &OwnerId) -> Result<()> {
        let mut tx = self.pool.begin().await.map_err(db)?;
        sqlx::query("DELETE FROM auth_sessions WHERE expires_at <= unixepoch()")
            .execute(&mut *tx)
            .await
            .map_err(db)?;
        let kind = if token.starts_with("browser:") {
            "browser"
        } else {
            "machine"
        };
        sqlx::query("INSERT INTO auth_sessions(token_hash,owner_id,expires_at,kind) VALUES (?,?,unixepoch()+43200,?)")
            .bind(digest(token)).bind(owner.to_string()).bind(kind).execute(&mut *tx).await.map_err(db)?;
        tx.commit().await.map_err(db)?;
        Ok(())
    }
    /// Revoke one exact hashed session; browser and machine tokens use distinct inputs.
    /// Signing out of a remembered device also revokes that device.
    pub async fn revoke_session(&self, token: &str) -> Result<()> {
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await.map_err(db)?;
        let device: Option<String> =
            sqlx::query_scalar("SELECT device_id FROM browser_device_sessions WHERE token_hash=?")
                .bind(digest(token))
                .fetch_optional(&mut *tx)
                .await
                .map_err(db)?
                .flatten();
        if let Some(device) = &device {
            sqlx::query("DELETE FROM push_subscriptions WHERE device_id=?")
                .bind(device)
                .execute(&mut *tx)
                .await
                .map_err(db)?;
            sqlx::query("UPDATE browser_devices SET revoked_at=unixepoch() WHERE id=? AND revoked_at IS NULL")
                .bind(device)
                .execute(&mut *tx)
                .await
                .map_err(db)?;
            sqlx::query("DELETE FROM auth_sessions WHERE token_hash IN (SELECT token_hash FROM browser_device_sessions WHERE device_id=?)")
                .bind(device)
                .execute(&mut *tx)
                .await
                .map_err(db)?;
        }
        sqlx::query("DELETE FROM auth_sessions WHERE token_hash=?")
            .bind(digest(token))
            .execute(&mut *tx)
            .await
            .map_err(db)?;
        tx.commit().await.map_err(db)?;
        Ok(())
    }
    pub async fn authenticate(&self, token: &str) -> Result<Option<OwnerId>> {
        let id: Option<String> = sqlx::query_scalar(
            "SELECT owner_id FROM auth_sessions WHERE token_hash=? AND expires_at>unixepoch()",
        )
        .bind(digest(token))
        .fetch_optional(&self.pool)
        .await
        .map_err(db)?;
        id.map(|s| parse(s).map(OwnerId)).transpose()
    }
}

pub use production_runtime::{
    ConversationStatusSnapshot, LiveMapConversationSnapshot, WindowQueueSnapshot,
};

pub use production_runtime::{
    CodexSteeringAuthority, ConsumedSteering, SteeringConsumption, SteeringReservation,
};

pub mod attachment_integrity;

pub mod attachment_store;

pub mod memory;

/// Owner credential vault (ORK-784).
pub mod vault;
