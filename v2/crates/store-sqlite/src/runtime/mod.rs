//! Durable binding/claim foundation. Remaining operations fail closed.
use super::Store;
use orkestr_v2_application::runtime::*;
use orkestr_v2_contracts::{ConversationId, OwnerId, RunId, SessionId};
use sqlx::{sqlite::SqliteRow, Row, SqliteConnection};
use std::time::Duration;
use uuid::Uuid;
mod bindings;
mod claims;
pub(crate) mod envelope;
pub(crate) mod ledger;

/// The canonical claim's result, including when a time-gated head can next
/// become claimable without a store write.
pub enum InboxPoll {
    Claimed(InboxClaim),
    Empty,
    Leased(Duration),
    Settling(Duration),
}

impl Store {
    pub async fn poll_inbox(
        &self,
        owner: &OwnerId,
        conversation: &ConversationId,
        consumer: &SessionId,
        duration: Duration,
    ) -> Result<InboxPoll> {
        claims::next(self, owner, conversation, consumer, duration).await
    }
}

const ACTIVE_INBOX: &str = "SELECT EXISTS(SELECT 1 FROM reasoning_inbox WHERE conversation_id=? AND state IN ('queued','claimed'))";

/// Cheap covering-index probe for an empty queue. A positive result still
/// needs the caller's full hold, claim and window membership checks.
pub(crate) async fn has_active_inbox(
    conn: &mut SqliteConnection,
    conversation: &ConversationId,
) -> Result<bool> {
    sqlx::query_scalar(ACTIVE_INBOX)
        .bind(conversation.to_string())
        .fetch_one(conn)
        .await
        .map_err(db)
}

fn db(error: impl std::any::Any) -> RuntimeStoreError {
    crate::store_diagnostics::unavailable(&error, concat!(module_path!(), "::db"));
    RuntimeStoreError::Unavailable
}
fn id(value: String) -> Result<Uuid> {
    Uuid::parse_str(&value).map_err(db)
}
fn key(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 128
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_.:".contains(&b))
}
pub(crate) async fn scope(
    conn: &mut SqliteConnection,
    owner: &OwnerId,
    conversation: &ConversationId,
) -> Result<()> {
    let found: i64 =
        sqlx::query_scalar("SELECT count(*) FROM conversations WHERE id=? AND owner_id=?")
            .bind(conversation.to_string())
            .bind(owner.to_string())
            .fetch_one(conn)
            .await
            .map_err(db)?;
    if found == 1 {
        Ok(())
    } else {
        Err(RuntimeStoreError::NotFound)
    }
}
pub(crate) fn binding(row: &SqliteRow) -> Result<Binding> {
    Ok(Binding {
        owner_id: OwnerId(id(row.get("owner_id"))?),
        conversation_id: ConversationId(id(row.get("conversation_id"))?),
        session_id: SessionId(id(row.get("id"))?),
        role: match row.get::<&str, _>("role") {
            "fast" => Role::Fast,
            "deep" => Role::Deep,
            "worker" => Role::Worker,
            _ => return Err(RuntimeStoreError::Unavailable),
        },
        provider_kind: match row.get::<&str, _>("provider_kind") {
            "unconfigured" => ProviderKind::Unconfigured,
            "codex" => ProviderKind::Codex,
            "claude" => ProviderKind::Claude,
            "explicit_fixture" => ProviderKind::ExplicitFixture,
            _ => return Err(RuntimeStoreError::Unavailable),
        },
        native_session_id: row.get("native_session_id"),
        parent_session_id: row
            .get::<Option<String>, _>("parent_session_id")
            .map(id)
            .transpose()?
            .map(SessionId),
        generation: u64::try_from(row.get::<i64, _>("generation")).map_err(db)?,
        state: match row.get::<&str, _>("state") {
            "starting" => SessionState::Starting,
            "ready" => SessionState::Ready,
            "busy" => SessionState::Busy,
            "blocked" => SessionState::Blocked,
            "lost" => SessionState::Lost,
            "retired" => SessionState::Retired,
            _ => return Err(RuntimeStoreError::Unavailable),
        },
    })
}
#[orkestr_v2_application::runtime::async_trait]
impl RuntimeStore for Store {
    async fn ensure_role_bindings(
        &self,
        owner: &OwnerId,
        conversation: &ConversationId,
    ) -> Result<RoleBindings> {
        bindings::ensure(self, owner, conversation).await
    }
    async fn create_worker_binding(
        &self,
        owner: &OwnerId,
        conversation: &ConversationId,
        parent: Option<&SessionId>,
        request_key: &str,
    ) -> Result<Binding> {
        bindings::worker(self, owner, conversation, parent, request_key).await
    }
    async fn claim_next(
        &self,
        owner: &OwnerId,
        conversation: &ConversationId,
        consumer: &SessionId,
        lease_duration: Duration,
    ) -> Result<Option<InboxClaim>> {
        match self
            .poll_inbox(owner, conversation, consumer, lease_duration)
            .await?
        {
            InboxPoll::Claimed(claim) => Ok(Some(claim)),
            InboxPoll::Empty | InboxPoll::Settling(_) => Ok(None),
            InboxPoll::Leased(_) => Err(RuntimeStoreError::Busy),
        }
    }
    async fn admit_run(
        &self,
        claim: &InboxClaim,
        binding: &SessionId,
        generation: u64,
        key: &str,
    ) -> Result<RunAdmissionResult> {
        self.production_admit(claim, binding, generation, key).await
    }
    async fn claim_provider_dispatch(
        &self,
        candidate: &RunAdmissionResult,
        key: &str,
    ) -> Result<DispatchClaimResult> {
        self.production_reserve(candidate, key).await
    }
    async fn consume_provider_dispatch(
        &self,
        claim: &DispatchClaim,
    ) -> Result<DispatchConsumption> {
        self.production_consume(claim).await
    }
    async fn bind_native_session(
        &self,
        _: &RunAdmission,
        _: &str,
        _: &str,
    ) -> Result<RunAdmission> {
        Err(RuntimeStoreError::Unavailable)
    }
    async fn renew_lease(
        &self,
        admission: &RunAdmission,
        expected_generation: u64,
    ) -> Result<RunAdmission> {
        self.production_renew(admission, expected_generation).await
    }
    async fn append_provider_event(
        &self,
        owner: &OwnerId,
        provider: &ProviderAdmission,
        input: &ProviderEventInput,
    ) -> Result<ProviderEventReceipt> {
        self.production_observe(owner, provider, input).await
    }
    async fn request_cancel(
        &self,
        owner: &OwnerId,
        run: &RunId,
        key: &str,
    ) -> Result<CancelReceipt> {
        self.production_cancel(owner, run, key).await
    }
    async fn acknowledge_inbox(&self, _: &InboxClaim, _: &RunAdmission) -> Result<()> {
        Err(RuntimeStoreError::Unavailable)
    }
    async fn recover_runtime(
        &self,
        owner: &OwnerId,
        instance: &str,
        now_ms: i64,
        after: Option<&str>,
        limit: u32,
    ) -> Result<RecoveryPage> {
        self.production_recover(owner, instance, now_ms, after, limit)
            .await
    }
}

#[cfg(test)]
mod tests;
