//! A web answer whose source turn a system Stop cut (ORK-886 follow-up).
//!
//! A web answer's input is fenced to the Deep run current when the owner
//! answered. Its fence (`source_admission_fences`) is immutable. Before this
//! rule, a system Stop of that run (the release train's drain, a platform
//! deadline or shutdown, an operator Stop) failed the fence for good, and the
//! dispatcher withdrew the intent. The owner's input then stayed queued with
//! nothing left to run it.
//!
//! Two parts, both without new authority, input or launcher:
//!
//! - [`answer_survives_system_stop`] is one more acceptance in Core's
//!   dispatch fence (`source_continuation::validate`). It covers only the
//!   ledger's own owner-authored answer, while its continuation is `queued`.
//!   The source run must have ended by a Stop that ORK-878 does not count as
//!   the owner's (`PLATFORM_CUT_SQL` or `NOT_OWNER_STOP_SQL`, as
//!   `stop_revoked` uses them). The run's session binding must still serve
//!   the same provider and native session, at the provider generation the
//!   fence froze. The next Deep turn on that session takes the same input,
//!   once: the inbox row is consumed by exactly one run. The owner's Stop,
//!   and an unknown guarded key, still end it. A provider or session
//!   handoff (a new provider generation, or a retired, reset or replaced
//!   binding) still ends it.
//! - [`Store::ledger_rebind`] repairs an answer the dispatcher already
//!   withdrew, such as one withdrawn before this rule existed or during a
//!   transient fence failure. The observer has held that continuation
//!   `source_superseded`. While the same input is still queued, unclaimed and
//!   not held, its task is neither paused nor closed, and its source run was
//!   cut by a system Stop, the withdrawn
//!   intent row goes back in line once, under its own key
//!   (`continuation.rebound`). The cause is the recorded Stop key. If that
//!   intent is withdrawn again, or the fence can never hold again (a
//!   handoff), the input is retired visibly with a receipt
//!   (`continuation.input_retired`). The continuation stays held, and the
//!   owner's Resume admits a fresh input as before. So a system-stopped
//!   answer is either run once or retired visibly; it never stays queued
//!   without an intent.
//!
//! Dedupe is per continuation and input, so per source run: a
//! `continuation.rebound` event after the continuation's latest
//! `continuation.queued` (its current input's admission) spends the one
//! rebind. It commits with the restored intent in one transaction. A second
//! pass, a restart or a replay finds it.
use super::*;
use crate::production_runtime::retired_inputs::{retire_if_unstarted, InputRetirement};
use crate::production_runtime::stop_origin::PLATFORM_CUT_SQL;
use crate::production_runtime::{restore_withdrawn_continuation, Restore};
use crate::source_context::NOT_OWNER_STOP_SQL;
use orkestr_v2_contracts::{MessageId, RunId};

/// Retirement reason of an answer that can never run on its source session.
pub(super) const UNRUNNABLE: &str =
    "A system stop cut the turn this task ledger answer was queued for, and it could not be handed to the next turn; the owner's Resume retries it";

/// The Stop on the `production_cancellations` row aliased `sc` was not the
/// owner's (ORK-878: unguarded runtime, platform or release-train cut,
/// release or operator key).
fn system_stop() -> String {
    format!("({PLATFORM_CUT_SQL} OR {NOT_OWNER_STOP_SQL})")
}

/// Core's dispatch fence for one input (`source_continuation::validate`):
/// `message` is the ledger's own owner-authored answer of a `queued`
/// continuation, fenced to `run`. `run` is a canonical Deep run that a system
/// Stop cancelled. Its session binding is live (`ready` or `busy`) on the
/// run's provider and native session, and that provider is still the
/// conversation's. The caller has already checked the provider generation and
/// the fence's copy of the run.
pub(crate) async fn answer_survives_system_stop(
    tx: &mut SqliteConnection,
    owner: &OwnerId,
    conversation: &ConversationId,
    run: &RunId,
    message: &MessageId,
) -> crate::Result<bool> {
    let sql = format!("SELECT EXISTS(SELECT 1 FROM production_runs r JOIN production_cancellations sc ON sc.run_id=r.id JOIN session_bindings b ON b.id=r.session_id AND b.owner_id=r.owner_id AND b.conversation_id=r.conversation_id LEFT JOIN conversation_settings s ON s.owner_id=r.owner_id AND s.conversation_id=r.conversation_id JOIN messages m ON m.id=?4 AND m.owner_id=r.owner_id AND m.conversation_id=r.conversation_id JOIN message_authors a ON a.message_id=m.id AND a.author='owner' JOIN ledger_continuations k ON k.message_id=m.id AND k.owner_id=m.owner_id AND k.conversation_id=m.conversation_id AND k.state='queued' WHERE r.id=?1 AND r.owner_id=?2 AND r.conversation_id=?3 AND r.role='deep' AND r.deep_slot=0 AND r.state='cancelled' AND {} AND b.role='deep' AND b.state IN ('ready','busy') AND b.provider_kind=r.provider_kind AND b.native_session_id=r.native_session_id AND r.provider_kind=COALESCE(s.provider,'codex') AND substr(m.request_key,1,7)='ledger:')", system_stop());
    sqlx::query_scalar(&sql)
        .bind(run.to_string())
        .bind(owner.to_string())
        .bind(conversation.to_string())
        .bind(message.to_string())
        .fetch_one(&mut *tx)
        .await
        .map_err(crate::db)
}

/// Held answers whose intent the dispatcher withdrew while the input still
/// waits, cut by a system Stop. `spent`: rebound once already for this input.
fn stranded() -> String {
    format!("SELECT k.id,k.owner_id,k.conversation_id,k.message_id,i.event_id,sc.request_key AS cause,
  EXISTS(SELECT 1 FROM ledger_events e WHERE e.entity_id=k.id AND e.entity='continuation' AND e.event='continuation.rebound'
   AND e.sequence>coalesce((SELECT max(l.sequence) FROM ledger_events l WHERE l.entity_id=k.id AND l.entity='continuation' AND l.event='continuation.queued'),0)) AS spent
 FROM ledger_continuations k
 JOIN messages m ON m.id=k.message_id AND m.owner_id=k.owner_id AND m.conversation_id=k.conversation_id
 JOIN reasoning_inbox i ON i.message_id=m.id AND i.conversation_id=m.conversation_id
 JOIN execution_window_queue w ON w.event_id=i.event_id AND w.message_id=m.id AND w.owner_id=m.owner_id
 JOIN source_admission_fences f ON f.message_id=m.id
 JOIN production_runs r ON r.id=f.source_run_id AND r.owner_id=m.owner_id AND r.conversation_id=m.conversation_id
 JOIN production_cancellations sc ON sc.run_id=r.id
 WHERE k.state='held' AND k.hold='source_superseded' AND substr(m.request_key,1,7)='ledger:'
  AND (k.task_id IS NULL OR EXISTS(SELECT 1 FROM ledger_tasks t WHERE t.id=k.task_id AND t.owner_id=k.owner_id
   AND t.control='enabled' AND t.lifecycle IN ('planned','active')))
  AND i.state='queued' AND i.claimant_session_id IS NULL AND i.admitted_run_id IS NULL AND i.admitted_fixture_run_id IS NULL
  AND w.state='withdrawn' AND substr(w.request_key,1,20)='source-continuation:'
  AND NOT EXISTS(SELECT 1 FROM ordinary_input_holds h WHERE h.event_id=i.event_id)
  AND r.state='cancelled' AND {}
 ORDER BY k.updated_ms,k.id LIMIT ?", system_stop())
}

#[derive(sqlx::FromRow)]
struct Stranded {
    id: String,
    owner_id: String,
    conversation_id: String,
    message_id: String,
    event_id: String,
    cause: String,
    spent: bool,
}

impl Store {
    /// One bounded pass over at most `limit` stranded answers (see the
    /// module notes). Returns how many were rebound or retired, so the caller
    /// can wake the window dispatcher. Needs no credential and launches
    /// nothing. It takes the write lock only when a read found work.
    pub async fn ledger_rebind(&self, limit: u32) -> Result<u32> {
        if self.authority.is_some() {
            return Err(ResourceError::Unauthorized);
        }
        let limit = i64::from(limit.clamp(1, LEDGER_PAGE_MAX));
        let sql = stranded();
        let found: Vec<Stranded> = sqlx::query_as(&sql)
            .bind(limit)
            .fetch_all(&self.pool)
            .await
            .map_err(unavailable)?;
        if found.is_empty() {
            return Ok(0);
        }
        let mut tx = self
            .pool
            .begin_with("BEGIN IMMEDIATE")
            .await
            .map_err(unavailable)?;
        let found: Vec<Stranded> = sqlx::query_as(&sql)
            .bind(limit)
            .fetch_all(&mut *tx)
            .await
            .map_err(unavailable)?;
        let now = now_ms();
        let mut moved = 0;
        let mut woken = Vec::new();
        for k in &found {
            if settle(&mut tx, k, now).await? {
                moved += 1;
                woken.push(k.conversation_id.clone());
            }
        }
        tx.commit().await.map_err(unavailable)?;
        for conversation in woken {
            if let Ok(id) = Uuid::parse_str(&conversation) {
                self.changes.wake_inbox(&ConversationId(id));
            }
        }
        Ok(moved)
    }
}

/// Rebind one stranded answer once, else retire it when it can never run.
async fn settle(c: &mut Conn, k: &Stranded, now: i64) -> Result<bool> {
    let owner = OwnerId(Uuid::parse_str(&k.owner_id).map_err(unavailable)?);
    let conversation = ConversationId(Uuid::parse_str(&k.conversation_id).map_err(unavailable)?);
    if !k.spent {
        let mut point = sqlx::Connection::begin(&mut *c)
            .await
            .map_err(unavailable)?;
        // Queued first: Core's fence accepts only a queued continuation's input.
        let queued = sqlx::query("UPDATE ledger_continuations SET state='queued',hold=NULL,updated_ms=? WHERE id=? AND message_id=? AND state='held' AND hold='source_superseded'")
            .bind(now).bind(&k.id).bind(&k.message_id)
            .execute(&mut *point).await.map_err(unavailable)?.rows_affected();
        let restored = if queued == 1 {
            restore_withdrawn_continuation(&mut point, &owner, &conversation, &k.event_id).await
        } else {
            Ok(Restore::Refused)
        };
        match restored {
            Ok(Restore::Queued) => {
                event(&mut point, k, "continuation.rebound", now).await?;
                point.commit().await.map_err(unavailable)?;
                return Ok(true);
            }
            Ok(Restore::Full) => {
                point.rollback().await.map_err(unavailable)?;
                return Ok(false);
            }
            Ok(Restore::Refused) => point.rollback().await.map_err(unavailable)?,
            Err(_) => {
                point.rollback().await.map_err(unavailable)?;
                return Err(ResourceError::Unavailable);
            }
        }
        // Not restorable now. Only a fence that can never hold again is final;
        // anything else (a lost or blocked binding) waits for the next pass.
        if !permanently_fenced(c, &k.message_id).await? {
            return Ok(false);
        }
    }
    let message = MessageId(Uuid::parse_str(&k.message_id).map_err(unavailable)?);
    let key = format!("ledger-rebind:{}", k.message_id);
    match retire_if_unstarted(c, &owner, &conversation, &message, &key, UNRUNNABLE).await {
        Ok(InputRetirement::Retired) => {
            event(c, k, "continuation.input_retired", now).await?;
            Ok(true)
        }
        Ok(InputRetirement::AlreadyRetired | InputRetirement::NotRetirable) => Ok(false),
        Err(_) => Err(ResourceError::Unavailable),
    }
}

/// The input's source can never be current again on its own session: a new
/// provider generation, a retired, replaced or reset binding, or another
/// provider in the conversation's settings.
async fn permanently_fenced(c: &mut Conn, message: &str) -> Result<bool> {
    sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM source_admission_fences f JOIN production_runs r ON r.id=f.source_run_id LEFT JOIN session_bindings b ON b.id=r.session_id AND b.owner_id=r.owner_id AND b.conversation_id=r.conversation_id LEFT JOIN conversation_settings s ON s.owner_id=r.owner_id AND s.conversation_id=r.conversation_id WHERE f.message_id=? AND (f.expected_provider_generation<>COALESCE(s.provider_generation,0) OR b.id IS NULL OR b.state='retired' OR b.provider_kind<>r.provider_kind OR b.native_session_id IS NOT r.native_session_id OR r.provider_kind<>COALESCE(s.provider,'codex') OR r.deep_slot<>0))")
        .bind(message)
        .fetch_one(&mut *c)
        .await
        .map_err(unavailable)
}

/// The system event of one step. `command_id` carries the cause: the Stop
/// key recorded for the source run.
async fn event(c: &mut Conn, k: &Stranded, event: &str, now: i64) -> Result<()> {
    sqlx::query("INSERT INTO ledger_events(owner_id,conversation_id,entity,entity_id,entity_revision,event,actor,channel,command_id,occurred_ms) VALUES(?,?,'continuation',?,0,?,'system','system',?,?)")
        .bind(&k.owner_id).bind(&k.conversation_id).bind(&k.id).bind(event).bind(&k.cause).bind(now)
        .execute(&mut *c).await.map_err(unavailable)?;
    Ok(())
}
