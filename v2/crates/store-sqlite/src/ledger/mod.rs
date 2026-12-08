//! Task Ledger store (ORK-885, docs/v2/task-ledger-architecture.md, migration
//! 0109): durable tasks, requests, responses, continuations and events.
//!
//! Every mutation is one [`LedgerCommand`] applied by [`ledger_apply`] inside
//! one `BEGIN IMMEDIATE` transaction: authority, idempotency, state rules,
//! events, continuation and the stored receipt commit together or not at all.
//! The actor comes from authentication only ([`Caller`]): an owner session, or
//! the conversation's agent grant while its Deep run is running. An agent can
//! never answer for the owner; it may only bind a verified owner-authored
//! message (`message_authors.author = 'owner'`).
//!
//! Replays: a `(owner, scope, command_id)` seen before returns its stored
//! receipt (`duplicate: true`) when the command digest matches and is
//! `ledger_command_conflict` otherwise. Scopes: `owner`, `agent:<conversation>`
//! and `message:<message>` (an owner caller acting on its own message).
//!
//! A continuation row is a correlation record, never a launcher: `carried`
//! (the owner's own message or the running turn carries it), `held`, or for
//! a web answer `queued`: the owner-authored input and its Core-owned window
//! intent commit with the answer (`continue_web.rs`); the existing window
//! dispatcher is the only launcher. `observe.rs` follows the runs.
//!
//! `binding.rs` (ORK-888) binds the owner's own WhatsApp and web replies to
//! the requests they name, once per message, under the same owner rules.
//!
//! M2 (ORK-896, migration 0110): `wait.rs` records typed waits and
//! dependencies, and `satisfy.rs` schedules a bounded system continuation
//! when one is met; the timer supervisor admits it (`system_admit.rs`).
mod bind;
mod binding;
mod binding_pass;
mod binding_text;
mod command;
mod continue_web;
mod control;
mod observe;
mod query;
mod request;
mod respond;
mod retire;
mod rows;
mod satisfy;
pub(crate) mod system_admit;
mod system_inputs;
#[cfg(test)]
mod tests_auth;
#[cfg(test)]
mod tests_bind;
#[cfg(test)]
mod tests_binding;
#[cfg(test)]
mod tests_binding_approval;
#[cfg(test)]
mod tests_binding_edits;
#[cfg(test)]
mod tests_binding_rules;
#[cfg(test)]
mod tests_continue;
#[cfg(test)]
mod tests_continue_control;
#[cfg(test)]
mod tests_continue_recovery;
#[cfg(test)]
mod tests_control;
#[cfg(test)]
mod tests_fixture;
#[cfg(test)]
mod tests_migration;
#[cfg(test)]
mod tests_respond;
#[cfg(test)]
mod tests_system;
#[cfg(test)]
mod tests_tasks;
#[cfg(test)]
mod tests_wait;
mod wait;

pub(crate) use command::ledger_apply;
pub use system_inputs::LedgerSystemInput;

use crate::conversation_resources::{now_ms, unavailable, ResourceError};
use crate::Store;
use orkestr_v2_contracts::ledger::*;
use orkestr_v2_contracts::{ConversationId, OwnerId};
use sqlx::{Sqlite, SqliteConnection, Transaction};
use uuid::Uuid;

pub(crate) type Result<T> = std::result::Result<T, ResourceError>;
type Conn = SqliteConnection;

/// Down-step of migration 0109 for the DDL-only rollback path (the operator's
/// rollback tool owns it; this crate never runs it). Run the check and the DDL
/// in one `BEGIN IMMEDIATE` transaction and refuse unless the check is 0: any
/// ledger row is owner work an older server could neither show nor keep.
pub const ROLLBACK_0109_CHECK: &str = "SELECT (SELECT count(*) FROM ledger_enrollments)+(SELECT count(*) FROM ledger_tasks)+(SELECT count(*) FROM ledger_requests)+(SELECT count(*) FROM ledger_responses)+(SELECT count(*) FROM ledger_task_runs)+(SELECT count(*) FROM ledger_continuations)+(SELECT count(*) FROM ledger_events)+(SELECT count(*) FROM ledger_command_receipts)+(SELECT count(*) FROM ledger_message_links)+(SELECT count(*) FROM ledger_binding_cursors)";
/// The DDL of the 0109 down-step; only after `ROLLBACK_0109_CHECK` returned 0.
/// Indexes and triggers go with their tables; referencing tables drop first.
pub const ROLLBACK_0109_DDL: &str = "DROP TABLE ledger_binding_cursors;
DROP TABLE ledger_message_links;
DROP TABLE ledger_command_receipts;
DROP TABLE ledger_events;
DROP TABLE ledger_continuations;
DROP TABLE ledger_task_runs;
DROP TABLE ledger_responses;
DROP TABLE ledger_requests;
DROP TABLE ledger_tasks;
DROP TABLE ledger_enrollments;
DELETE FROM _sqlx_migrations WHERE version=109;";

/// Down-step of migration 0110 (ORK-896), run before the 0109 one: the same
/// rule, one `BEGIN IMMEDIATE` transaction, refused unless the check is 0.
pub const ROLLBACK_0110_CHECK: &str = "SELECT (SELECT count(*) FROM ledger_dependencies)+(SELECT count(*) FROM ledger_system_continuations)";
/// The DDL of the 0110 down-step; only after `ROLLBACK_0110_CHECK` returned 0.
pub const ROLLBACK_0110_DDL: &str = "DROP TABLE ledger_system_continuations;
DROP TABLE ledger_dependencies;
DELETE FROM _sqlx_migrations WHERE version=110;";

/// Task listing filter (`GET /api/v2/ledger/tasks`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LedgerTaskFilter {
    pub conversation: Option<ConversationId>,
    /// Also list completed and cancelled tasks.
    pub include_closed: bool,
    /// 1..=`LEDGER_PAGE_MAX`.
    pub limit: u32,
}

/// The authenticated actor of one command; never built from request fields.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Caller {
    /// A verified owner session. `source_message`: the owner's own message
    /// this command comes from (it carries any continuation).
    Owner {
        owner: OwnerId,
        channel: LedgerChannel,
        source_message: Option<Uuid>,
        binding: Option<MessageBinding>,
    },
    /// The conversation's agent grant with its running Deep run and the
    /// input message that run was admitted for.
    Agent {
        owner: OwnerId,
        conversation: ConversationId,
        run_id: Uuid,
        input: Uuid,
    },
}
impl Caller {
    pub(crate) fn owner(&self) -> &OwnerId {
        match self {
            Self::Owner { owner, .. } | Self::Agent { owner, .. } => owner,
        }
    }
    fn actor(&self) -> LedgerActor {
        match self {
            Self::Owner { .. } => LedgerActor::Owner,
            Self::Agent { .. } => LedgerActor::Agent,
        }
    }
    fn channel(&self) -> LedgerChannel {
        match self {
            Self::Owner { channel, .. } => *channel,
            Self::Agent { .. } => LedgerChannel::Agent,
        }
    }
    fn scope(&self) -> String {
        match self {
            Self::Owner {
                source_message: Some(message),
                ..
            } => format!("message:{message}"),
            Self::Owner { .. } => "owner".into(),
            Self::Agent { conversation, .. } => format!("agent:{conversation}"),
        }
    }
    fn run(&self) -> Option<Uuid> {
        match self {
            Self::Agent { run_id, .. } => Some(*run_id),
            Self::Owner { .. } => None,
        }
    }
    fn is_owner(&self) -> bool {
        matches!(self, Self::Owner { .. })
    }
}

/// Who an appended event names, and for which command.
#[derive(Clone, Copy)]
struct Log<'a> {
    owner: &'a str,
    actor: LedgerActor,
    channel: LedgerChannel,
    command_id: &'a str,
    now: i64,
}
impl Log<'_> {
    async fn append(
        &self,
        c: &mut Conn,
        conversation: &str,
        entity: &str,
        id: &str,
        revision: i64,
        event: &str,
    ) -> Result<()> {
        sqlx::query("INSERT INTO ledger_events(owner_id,conversation_id,entity,entity_id,entity_revision,event,actor,channel,command_id,occurred_ms) VALUES(?,?,?,?,?,?,?,?,?,?)")
            .bind(self.owner).bind(conversation).bind(entity).bind(id).bind(revision).bind(event)
            .bind(self.actor.as_str()).bind(self.channel.as_str()).bind(self.command_id).bind(self.now)
            .execute(c).await.map_err(unavailable)?;
        Ok(())
    }
}

/// SHA-256 of the command's canonical JSON (fixed field order, absent
/// optionals skipped), so a replay compares the typed command.
fn command_digest(command: &LedgerCommand) -> Result<String> {
    Ok(crate::digest(
        &serde_json::to_string(command).map_err(unavailable)?,
    ))
}

async fn replay(
    c: &mut Conn,
    owner: &str,
    scope: &str,
    command_id: &str,
    digest: &str,
) -> Result<Option<LedgerReceipt>> {
    let row: Option<(String, String)> = sqlx::query_as("SELECT digest,receipt FROM ledger_command_receipts WHERE owner_id=? AND scope=? AND command_id=?")
        .bind(owner).bind(scope).bind(command_id)
        .fetch_optional(c).await.map_err(unavailable)?;
    let Some((stored, receipt)) = row else {
        return Ok(None);
    };
    if stored != digest {
        return Err(ResourceError::Conflict("ledger_command_conflict"));
    }
    let mut receipt: LedgerReceipt = serde_json::from_str(&receipt).map_err(unavailable)?;
    receipt.duplicate = true;
    Ok(Some(receipt))
}

async fn store_receipt(
    c: &mut Conn,
    owner: &str,
    scope: &str,
    digest: &str,
    receipt: &LedgerReceipt,
    now: i64,
) -> Result<()> {
    sqlx::query("INSERT INTO ledger_command_receipts(owner_id,scope,command_id,kind,digest,receipt,created_ms) VALUES(?,?,?,?,?,?,?)")
        .bind(owner).bind(scope).bind(&receipt.command_id).bind(&receipt.kind).bind(digest)
        .bind(serde_json::to_string(receipt).map_err(unavailable)?).bind(now)
        .execute(c).await.map_err(unavailable)?;
    Ok(())
}

/// The owner's latest ledger event sequence (0 before the first).
async fn event_sequence(c: &mut Conn, owner: &str) -> Result<i64> {
    sqlx::query_scalar("SELECT coalesce(max(sequence),0) FROM ledger_events WHERE owner_id=?")
        .bind(owner)
        .fetch_one(c)
        .await
        .map_err(unavailable)
}

async fn enrolled(c: &mut Conn, owner: &str, conversation: &str) -> Result<bool> {
    let n: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM ledger_enrollments WHERE owner_id=? AND conversation_id=?",
    )
    .bind(owner)
    .bind(conversation)
    .fetch_one(c)
    .await
    .map_err(unavailable)?;
    Ok(n == 1)
}

/// Next short-ref number of the owner (`T-n` for tasks, `R-n` for requests).
async fn next_number(c: &mut Conn, requests: bool, owner: &str) -> Result<i64> {
    let table = if requests {
        "ledger_requests"
    } else {
        "ledger_tasks"
    };
    sqlx::query_scalar(&format!(
        "SELECT coalesce(max(number),0)+1 FROM {table} WHERE owner_id=?"
    ))
    .bind(owner)
    .fetch_one(c)
    .await
    .map_err(unavailable)
}

/// A verified owner-authored message of the conversation.
struct OwnerMessage {
    text: String,
    /// Acceptance time (UTC ms) of its `message_accepted` event.
    accepted_ms: Option<i64>,
    /// Admitted with a machine credential (the WhatsApp adapter).
    machine: bool,
    /// The input a web answer admitted (`continue_web.rs`, key `ledger:`).
    ledger_input: bool,
}
/// `ledger_source_not_owner` unless the message is this owner's, in this
/// conversation, and its verified author is the owner (never a member,
/// relayed agent or connected assistant).
async fn owner_message(
    c: &mut Conn,
    owner: &str,
    conversation: &str,
    message: Uuid,
) -> Result<OwnerMessage> {
    let row: Option<(String, Option<i64>, Option<String>, bool)> = sqlx::query_as("SELECT m.text,(SELECT CAST(ROUND(unixepoch(e.occurred_at,'subsec')*1000) AS INTEGER) FROM events e WHERE e.message_id=m.id AND e.kind='message_accepted'),s.session_kind,substr(m.request_key,1,7)='ledger:' FROM messages m JOIN message_authors a ON a.message_id=m.id AND a.author='owner' LEFT JOIN message_request_sources s ON s.message_id=m.id AND s.owner_id=m.owner_id WHERE m.id=? AND m.owner_id=? AND m.conversation_id=? AND m.actor_kind='owner'")
        .bind(message.to_string()).bind(owner).bind(conversation)
        .fetch_optional(c).await.map_err(unavailable)?;
    let (text, accepted_ms, kind, ledger_input) =
        row.ok_or(ResourceError::Conflict("ledger_source_not_owner"))?;
    Ok(OwnerMessage {
        text,
        accepted_ms,
        machine: kind.as_deref() == Some("machine"),
        ledger_input,
    })
}

/// A source message the caller may act on: a verified owner message of the
/// conversation and, for an agent, an input of its running Deep turn (the
/// message it was admitted for, grouped into it, or steered into it), so an
/// agent can never cite an old owner message to borrow the owner's authority
/// (`ledger_source_not_current`). Nor can it cite the input a web answer
/// admitted (`ledger:` key): that is the owner's answer to one request, never
/// a control instruction or an answer to another (`ledger_source_is_answer`).
async fn relayed_message(
    c: &mut Conn,
    caller: &Caller,
    conversation: &str,
    message: Uuid,
) -> Result<OwnerMessage> {
    let found = owner_message(c, &caller.owner().to_string(), conversation, message).await?;
    let Caller::Agent { run_id, input, .. } = caller else {
        return Ok(found);
    };
    if found.ledger_input {
        return Err(ResourceError::Conflict("ledger_source_is_answer"));
    }
    if *input == message {
        return Ok(found);
    }
    let current: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM reasoning_inbox WHERE conversation_id=?1 AND message_id=?2 AND admitted_run_id=?3 AND state='consumed') OR EXISTS(SELECT 1 FROM production_steering WHERE conversation_id=?1 AND message_id=?2 AND run_id=?3 AND state IN ('delivery_unknown','acknowledged'))")
        .bind(conversation).bind(message.to_string()).bind(run_id.to_string())
        .fetch_one(c).await.map_err(unavailable)?;
    if current {
        Ok(found)
    } else {
        Err(ResourceError::Conflict("ledger_source_not_current"))
    }
}

impl Store {
    /// Verified owner session in a transaction (no conversation needed).
    /// Writes need the owner's own interactive browser session: never a
    /// machine token or an adapter's service session. Reads take any.
    async fn ledger_owner_scope(
        &self,
        credential: &str,
        owner: &OwnerId,
        write: bool,
    ) -> Result<Transaction<'_, Sqlite>> {
        if self.authority.is_some() || credential.is_empty() || credential.len() > 1024 {
            return Err(ResourceError::Unauthorized);
        }
        let mut tx = self
            .pool
            .begin_with(if write { "BEGIN IMMEDIATE" } else { "BEGIN" })
            .await
            .map_err(unavailable)?;
        let sessions: i64 = sqlx::query_scalar("SELECT count(*) FROM auth_sessions WHERE token_hash=? AND owner_id=? AND expires_at>unixepoch() AND (NOT ? OR (kind='browser' AND service_credential_id IS NULL))")
            .bind(crate::digest(credential)).bind(owner.to_string()).bind(write)
            .fetch_one(&mut *tx).await.map_err(unavailable)?;
        if sessions != 1 {
            return Err(ResourceError::Unauthorized);
        }
        Ok(tx)
    }

    /// The agent grant's caller: its owner and running Deep run. For writes
    /// the grant is checked in a read transaction first, so an invalid grant
    /// never takes the write lock, and again inside the IMMEDIATE one.
    async fn ledger_agent_scope(
        &self,
        grant: &str,
        conversation: &ConversationId,
        write: bool,
    ) -> Result<(Transaction<'_, Sqlite>, Caller)> {
        const REFUSALS: (&str, &str) =
            ("ledger_conversation_unavailable", "ledger_no_running_turn");
        if self.authority.is_some() {
            return Err(ResourceError::Unauthorized);
        }
        if conversation.0.is_nil() {
            return Err(ResourceError::Invalid);
        }
        if write {
            let mut read = self.pool.begin().await.map_err(unavailable)?;
            crate::production_runtime::agent_grant_turn(&mut read, grant, conversation, REFUSALS)
                .await?;
            read.commit().await.map_err(unavailable)?;
        }
        let mut tx = self
            .pool
            .begin_with(if write { "BEGIN IMMEDIATE" } else { "BEGIN" })
            .await
            .map_err(unavailable)?;
        let (owner, run, input) =
            crate::production_runtime::agent_grant_turn(&mut tx, grant, conversation, REFUSALS)
                .await?;
        Ok((
            tx,
            Caller::Agent {
                owner,
                conversation: conversation.clone(),
                run_id: Uuid::parse_str(&run).map_err(unavailable)?,
                input: Uuid::parse_str(&input).map_err(unavailable)?,
            },
        ))
    }

    /// Enroll (or unenroll) a conversation in the ledger pilot (owner
    /// browser session). Returns whether this call changed the enrollment.
    /// Existing ledger rows stay; only agent commands need the enrollment.
    pub async fn ledger_enroll(
        &self,
        credential: &str,
        owner: &OwnerId,
        conversation: &ConversationId,
        enrolled: bool,
    ) -> Result<bool> {
        if conversation.0.is_nil() {
            return Err(ResourceError::Invalid);
        }
        let mut tx = self.ledger_owner_scope(credential, owner, true).await?;
        crate::conversation_resources::owned(&mut tx, owner, conversation).await?;
        let changed = if enrolled {
            sqlx::query("INSERT OR IGNORE INTO ledger_enrollments(owner_id,conversation_id,enrolled_ms) VALUES(?,?,?)")
                .bind(owner.to_string()).bind(conversation.to_string()).bind(now_ms())
                .execute(&mut *tx).await
        } else {
            sqlx::query("DELETE FROM ledger_enrollments WHERE owner_id=? AND conversation_id=?")
                .bind(owner.to_string())
                .bind(conversation.to_string())
                .execute(&mut *tx)
                .await
        }
        .map_err(unavailable)?
        .rows_affected();
        tx.commit().await.map_err(unavailable)?;
        Ok(changed == 1)
    }

    /// Whether the conversation is enrolled (owner session, read-only).
    pub async fn ledger_enrollment(
        &self,
        credential: &str,
        owner: &OwnerId,
        conversation: &ConversationId,
    ) -> Result<bool> {
        let mut tx = self
            .owner_scope(credential, owner, conversation, false)
            .await?;
        let value = enrolled(&mut tx, &owner.to_string(), &conversation.to_string()).await?;
        tx.commit().await.map_err(unavailable)?;
        Ok(value)
    }

    /// One owner command from the web (owner browser session). An answer or
    /// resume that leaves a continuation pending admits the owner's input and
    /// its window intent in the same transaction, before the receipt is
    /// stored, so a replay returns the final continuation state.
    pub async fn ledger_owner_command(
        &self,
        credential: &str,
        owner: &OwnerId,
        envelope: &LedgerCommandEnvelope,
    ) -> Result<LedgerReceipt> {
        if !envelope.is_valid() {
            return Err(ResourceError::Invalid);
        }
        let mut tx = self.ledger_owner_scope(credential, owner, true).await?;
        let caller = Caller::Owner {
            owner: owner.clone(),
            channel: LedgerChannel::Web,
            source_message: None,
            binding: None,
        };
        let (receipt, woken) = match command::apply_unstored(&mut tx, &caller, envelope).await? {
            command::Applied::Replay(receipt) => (receipt, Vec::new()),
            command::Applied::Fresh(mut fresh) => {
                let woken = continue_web::continue_web(
                    &mut tx,
                    credential,
                    owner,
                    &envelope.command,
                    &mut fresh,
                )
                .await?;
                (fresh.store(&mut tx).await?, woken)
            }
        };
        tx.commit().await.map_err(unavailable)?;
        for conversation in &woken {
            self.changes.wake_inbox(conversation);
        }
        Ok(receipt)
    }

    /// One agent command of the grant's conversation (running Deep turn).
    pub async fn ledger_agent_command(
        &self,
        grant: &str,
        conversation: &ConversationId,
        envelope: &LedgerCommandEnvelope,
    ) -> Result<LedgerReceipt> {
        if !envelope.is_valid() {
            return Err(ResourceError::Invalid);
        }
        let (mut tx, caller) = self.ledger_agent_scope(grant, conversation, true).await?;
        let receipt = ledger_apply(&mut tx, &caller, envelope).await?;
        tx.commit().await.map_err(unavailable)?;
        Ok(receipt)
    }
}
