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
//! `fence.rs` and `rebind.rs` hand a web answer to the next turn once when a
//! system Stop cut the turn it was queued for.
//!
//! M2 (ORK-896, migration 0110): `wait.rs` records typed waits and
//! dependencies, and `satisfy.rs` schedules a bounded system continuation
//! when one is met; the timer supervisor admits it (`system_admit.rs`).
pub(crate) mod agent_snapshot;
mod answer_notice;
mod bind;
mod binding;
mod binding_pass;
mod binding_text;
mod binding_web;
mod brief;
mod caller;
mod command;
pub(crate) mod disposition;
mod disposition_goal;
mod disposition_record;
mod disposition_rollback;
mod disposition_validate;
mod disposition_wait;
mod thread_work;
pub use disposition_rollback::*;
mod continue_web;
pub(crate) mod continuous;
mod control;
mod coordinator;
pub(crate) mod current_work;
pub(crate) mod cut_pass;
pub mod enrollment;
pub(crate) mod fence;
pub(crate) mod goal_completion;
mod goal_completion_fence;
pub(crate) mod goal_recovery;
mod goal_recovery_evidence;
mod goals;
mod iteration_setup;
mod needs_you_chat;
pub use iteration_setup::{IterationPlan, IterationSetup, IterationSetupView};
mod observe;
pub(crate) mod orientation;
mod query;
pub(crate) mod rebind;
mod request;
mod request_adoption;
mod request_link;
mod request_publish;
mod request_source;
mod request_source_rollback;
mod respond;
mod retire;
mod rollback;
mod rows;
mod satisfy;
mod source;
pub(crate) mod staged_question;
pub(crate) mod system_admit;
mod system_gate;
mod system_inputs;
mod system_limits;
mod task_center;
pub(crate) mod task_intake;
mod task_links;
mod task_owner;
mod task_rollback;
mod task_status;
mod task_wait_label;
mod task_whatsapp;
#[cfg(test)]
mod tests_answer_notice_lifecycle;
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
mod tests_binding_provenance;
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
#[cfg(all(test, unix))]
mod tests_coordinator;
#[cfg(test)]
mod tests_cut_pass;
#[cfg(test)]
mod tests_disposition;
#[cfg(test)]
mod tests_enrolled_turns;
#[cfg(test)]
mod tests_fixture;
#[cfg(test)]
mod tests_goal_completion;
#[cfg(test)]
mod tests_goals;
#[cfg(test)]
mod tests_migration;
#[cfg(test)]
mod tests_plan;
#[cfg(test)]
mod tests_rebind;
#[cfg(test)]
mod tests_rebind_hold;
#[cfg(test)]
mod tests_rebind_release;
#[cfg(test)]
mod tests_rebind_resume;
#[cfg(test)]
mod tests_request_migration;
#[cfg(test)]
mod tests_request_replies;
#[cfg(test)]
mod tests_request_sources;
#[cfg(test)]
mod tests_respond;
#[cfg(test)]
mod tests_stranded_answer;
#[cfg(test)]
mod tests_system;
#[cfg(test)]
mod tests_system_cut;
#[cfg(test)]
mod tests_system_cut_order;
#[cfg(test)]
mod tests_system_rules;
#[cfg(test)]
mod tests_task_center;
#[cfg(test)]
mod tests_task_registration;
#[cfg(test)]
mod tests_tasks;
#[cfg(test)]
mod tests_visibility;
#[cfg(test)]
mod tests_wait;
#[cfg(test)]
mod tests_whatsapp;
#[cfg(test)]
mod tests_whatsapp_pasted;
#[cfg(test)]
mod tests_work;
#[cfg(test)]
mod tests_work_contract;
mod unassigned_work;
mod wait;
mod whatsapp;
mod whatsapp_binding;
mod whatsapp_goals;
pub(crate) mod whatsapp_turn;
mod work;
mod work_contract;
pub(crate) mod work_turn;
pub use thread_work::activity::WhatsappActivity;
pub use whatsapp::WhatsappLedgerFooter;

pub(crate) use binding::on_admission as bind_natural_reply_on_admission;
pub(crate) use caller::Caller;
pub(crate) use command::ledger_apply;
pub(crate) use goals::{enabled as goals_enabled, take_notice as take_goal_notice};
pub use request_source_rollback::*;
pub use rollback::*;
use source::{binding_input, owner_message, relayed_message, OwnerInput};
pub use system_inputs::LedgerSystemInput;
pub(crate) use task_center::RaisedSignalCache;
pub use task_links::{goal_for_task, task_ids_for_goal};
pub use task_rollback::*;
pub(crate) use work_contract::attention::on_owner_input as ledger_attention_on_owner_input;
pub(crate) use {binding_pass::bind_through, binding_text::note_header};

use crate::conversation_resources::{now_ms, unavailable, ResourceError};
use crate::Store;
use orkestr_v2_contracts::ledger::*;
use orkestr_v2_contracts::{ConversationId, OwnerId};
use sqlx::{Sqlite, SqliteConnection, Transaction};
use uuid::Uuid;

pub(crate) type Result<T> = std::result::Result<T, ResourceError>;
type Conn = SqliteConnection;

/// Task listing filter (`GET /api/v2/ledger/tasks`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LedgerTaskFilter {
    pub conversation: Option<ConversationId>,
    /// Also list completed and cancelled tasks.
    pub include_closed: bool,
    /// 1..=`LEDGER_PAGE_MAX`.
    pub limit: u32,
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
        let coordinator = (self.actor == LedgerActor::Coordinator).then_some(true);
        let (actor, channel) = if coordinator.is_some() {
            (LedgerActor::System, LedgerChannel::System)
        } else {
            (self.actor, self.channel)
        };
        sqlx::query("INSERT INTO ledger_events(owner_id,conversation_id,entity,entity_id,entity_revision,event,actor,channel,command_id,occurred_ms,coordinator_actor) VALUES(?,?,?,?,?,?,?,?,?,?,?)")
            .bind(self.owner).bind(conversation).bind(entity).bind(id).bind(revision).bind(event)
            .bind(actor.as_str()).bind(channel.as_str()).bind(self.command_id).bind(self.now).bind(coordinator)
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

pub(crate) async fn enrolled(c: &mut Conn, owner: &str, conversation: &str) -> Result<bool> {
    let participating = enrollment::PARTICIPATING;
    sqlx::query_scalar(&format!(
        "SELECT EXISTS(SELECT 1 FROM ledger_enrollments n
        WHERE owner_id=? AND conversation_id=? AND {participating})"
    ))
    .bind(owner)
    .bind(conversation)
    .fetch_one(c)
    .await
    .map_err(unavailable)
}

/// Next short-ref number of the owner (`T-n` for tasks, `R-n` for requests).
async fn next_number(c: &mut Conn, requests: bool, owner: &str) -> Result<i64> {
    // Staged questions reserve the same owner-visible R-number space as open
    // requests. Reservation is an immutable receipt, not a second request.
    let sql = if requests {
        "SELECT max(coalesce((SELECT max(number) FROM ledger_requests WHERE owner_id=?1),0),
                coalesce((SELECT max(json_extract(receipt,'$.staged_question.number'))
                          FROM ledger_command_receipts WHERE owner_id=?1 AND kind='request.stage'),0))+1"
    } else {
        "SELECT coalesce(max(number),0)+1 FROM ledger_tasks WHERE owner_id=?1"
    };
    sqlx::query_scalar(sql)
        .bind(owner)
        .fetch_one(c)
        .await
        .map_err(unavailable)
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
        self.ledger_session_scope(credential, owner, write, write)
            .await
    }

    async fn ledger_session_scope(
        &self,
        credential: &str,
        owner: &OwnerId,
        write: bool,
        browser_only: bool,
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
            .bind(crate::digest(credential)).bind(owner.to_string()).bind(browser_only)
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
        let value =
            enrollment::enrollment_time(&mut tx, &owner.to_string(), &conversation.to_string())
                .await?
                .is_some();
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
        if self.goal_completion_pilot.as_deref() == Some(conversation) && !receipt.duplicate {
            for completion in std::iter::once(&receipt).chain(&receipt.changes) {
                goal_completion::follow_up(&mut tx, &caller, conversation, completion).await?;
            }
        }
        tx.commit().await.map_err(unavailable)?;
        Ok(receipt)
    }
}

#[cfg(test)]
mod tests_continuous;
