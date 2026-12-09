//! A web answer whose source turn a system Stop cut (ORK-886 follow-up).
//!
//! A web answer's input is fenced to the Deep run current when the owner
//! answered. Its fence (`source_admission_fences`) is immutable. Before this
//! rule, a system Stop of that run (the release train's drain, a platform
//! deadline or shutdown, an operator Stop) failed the fence for good, and the
//! dispatcher withdrew the intent. The owner's input then stayed queued with
//! nothing left to run it.
//!
//! `fence.rs` makes Core accept such an answer at admission and dispatch
//! while the cut turn's session stays live, without taking the release
//! train's one resume of that turn. This module repairs an answer the
//! dispatcher had already withdrawn ([`Store::ledger_rebind`]), for example
//! one withdrawn before this rule existed. The observer has held that
//! continuation `source_superseded`. The input may still be queued,
//! unclaimed and not held, its task neither paused nor closed, and its source
//! run cut by a system Stop. Then the withdrawn intent row goes back in line
//! once, under its own key (`continuation.rebound`; the cause is the recorded
//! Stop key). If that intent is withdrawn again, or the fence can never hold
//! again (a handoff), the input is retired visibly with a receipt
//! (`continuation.input_retired`). The continuation stays held, and the
//! owner's Resume admits a fresh input as before. So a system-stopped answer
//! is either run once or retired visibly; it never stays queued without an
//! intent. Nothing here adds authority, an input or a launcher.
//!
//! Dedupe is per continuation and input, so per source run: a
//! `continuation.rebound` event after the continuation's latest
//! `continuation.queued` (its current input's admission) spends the one
//! rebind. It commits with the restored intent in one transaction. A second
//! pass, a restart or a replay finds it.
use super::fence::system_stop;
use super::*;
use crate::production_runtime::retired_inputs::{retire_if_unstarted, InputRetirement};
use crate::production_runtime::{restore_withdrawn_continuation, Restore};
use orkestr_v2_contracts::MessageId;

/// Retirement reason of an answer that can never run on its source session.
pub(super) const UNRUNNABLE: &str =
    "A system stop cut the turn this task ledger answer was queued for, and it could not be handed to the next turn; the owner's Resume retries it";

/// Held answers whose intent the dispatcher withdrew while the input still
/// waits, cut by a system Stop. `spent`: rebound once already for this input.
/// `permanent`: its fence can never hold again (a new provider generation, a
/// retired, reset or replaced binding, another provider). Only rows that are
/// spent, permanently fenced or on a live binding outside a restricted chat
/// are read, so an answer that must wait (a lost or blocked binding, a
/// restricted chat) costs no write lock per pass.
fn stranded() -> String {
    format!("SELECT * FROM (SELECT k.id,k.owner_id,k.conversation_id,k.message_id,k.updated_ms,i.event_id,sc.request_key AS cause,
  EXISTS(SELECT 1 FROM ledger_events e WHERE e.entity_id=k.id AND e.entity='continuation' AND e.event='continuation.rebound'
   AND e.sequence>coalesce((SELECT max(l.sequence) FROM ledger_events l WHERE l.entity_id=k.id AND l.entity='continuation' AND l.event='continuation.queued'),0)) AS spent,
  (f.expected_provider_generation<>COALESCE(s.provider_generation,0) OR b.id IS NULL OR b.state='retired' OR b.provider_kind<>r.provider_kind
   OR b.native_session_id IS NOT r.native_session_id OR r.provider_kind<>COALESCE(s.provider,'codex') OR r.deep_slot<>0) AS permanent,
  coalesce(b.state IN ('ready','busy'),0)
   AND NOT EXISTS(SELECT 1 FROM restricted_threads rt WHERE rt.conversation_id=k.conversation_id AND rt.enabled=1) AS live
 FROM ledger_continuations k
 JOIN messages m ON m.id=k.message_id AND m.owner_id=k.owner_id AND m.conversation_id=k.conversation_id
 JOIN reasoning_inbox i ON i.message_id=m.id AND i.conversation_id=m.conversation_id
 JOIN execution_window_queue w ON w.event_id=i.event_id AND w.message_id=m.id AND w.owner_id=m.owner_id
 JOIN source_admission_fences f ON f.message_id=m.id
 JOIN production_runs r ON r.id=f.source_run_id AND r.owner_id=m.owner_id AND r.conversation_id=m.conversation_id
 JOIN production_cancellations sc ON sc.run_id=r.id
 LEFT JOIN session_bindings b ON b.id=r.session_id AND b.owner_id=r.owner_id AND b.conversation_id=r.conversation_id
 LEFT JOIN conversation_settings s ON s.owner_id=r.owner_id AND s.conversation_id=r.conversation_id
 WHERE k.state='held' AND k.hold='source_superseded' AND substr(m.request_key,1,7)='ledger:'
  AND (k.task_id IS NULL OR EXISTS(SELECT 1 FROM ledger_tasks t WHERE t.id=k.task_id AND t.owner_id=k.owner_id
   AND t.control='enabled' AND t.lifecycle IN ('planned','active')))
  AND i.state='queued' AND i.claimant_session_id IS NULL AND i.admitted_run_id IS NULL AND i.admitted_fixture_run_id IS NULL
  AND w.state='withdrawn' AND substr(w.request_key,1,20)='source-continuation:'
  AND NOT EXISTS(SELECT 1 FROM ordinary_input_holds h WHERE h.event_id=i.event_id)
  AND r.state='cancelled' AND {}) x
 WHERE x.spent OR x.permanent OR x.live
 ORDER BY x.updated_ms,x.id LIMIT ?", system_stop())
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
    permanent: bool,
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
                let log = system_log(&k.owner_id, &k.cause, now);
                log.append(
                    &mut point,
                    &k.conversation_id,
                    "continuation",
                    &k.id,
                    0,
                    "continuation.rebound",
                )
                .await?;
                super::answer_notice::close_answer_notice(
                    &mut point,
                    &log,
                    &k.conversation_id,
                    &k.id,
                )
                .await?;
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
        // anything else waits for the next pass.
        if !k.permanent {
            return Ok(false);
        }
    }
    let message = MessageId(Uuid::parse_str(&k.message_id).map_err(unavailable)?);
    let key = format!("ledger-rebind:{}", k.message_id);
    match retire_if_unstarted(c, &owner, &conversation, &message, &key, UNRUNNABLE).await {
        Ok(InputRetirement::Retired) => {
            system_log(&k.owner_id, &k.cause, now)
                .append(
                    c,
                    &k.conversation_id,
                    "continuation",
                    &k.id,
                    0,
                    "continuation.input_retired",
                )
                .await?;
            Ok(true)
        }
        Ok(InputRetirement::AlreadyRetired | InputRetirement::NotRetirable) => Ok(false),
        Err(_) => Err(ResourceError::Unavailable),
    }
}

/// System events record the Stop key as their cause.
fn system_log<'a>(owner: &'a str, cause: &'a str, now: i64) -> Log<'a> {
    Log {
        owner,
        actor: LedgerActor::System,
        channel: LedgerChannel::System,
        command_id: cause,
        now,
    }
}

/// ORK-902: the current cut's hold release (`production_runtime::cut_release`)
/// restores a ledger answer's withdrawn intent. Core's fence accepts only the
/// answer of a queued continuation. An answer the observer already held as
/// `source_superseded` is queued again here, in the release's savepoint:
/// only once per input (not after a `continuation.rebound` for it), and only
/// while its task is neither paused nor closed. A refused restore rolls it
/// back. Returns the continuation for [`rebound_by_cut_release`].
pub(crate) async fn queue_for_cut_release(
    c: &mut SqliteConnection,
    message: &str,
    now: i64,
) -> sqlx::Result<Option<(String, String, String)>> {
    sqlx::query_as("UPDATE ledger_continuations SET state='queued',hold=NULL,updated_ms=?1 WHERE message_id=?2 AND state='held' AND hold='source_superseded'
  AND (task_id IS NULL OR EXISTS(SELECT 1 FROM ledger_tasks t WHERE t.id=ledger_continuations.task_id AND t.owner_id=ledger_continuations.owner_id
   AND t.control='enabled' AND t.lifecycle IN ('planned','active')))
  AND NOT EXISTS(SELECT 1 FROM ledger_events e WHERE e.entity_id=ledger_continuations.id AND e.entity='continuation' AND e.event='continuation.rebound'
   AND e.sequence>coalesce((SELECT max(l.sequence) FROM ledger_events l WHERE l.entity_id=ledger_continuations.id AND l.entity='continuation' AND l.event='continuation.queued'),0))
  RETURNING id,owner_id,conversation_id")
        .bind(now)
        .bind(message)
        .fetch_optional(&mut *c)
        .await
}

/// The `continuation.rebound` event of an answer the cut release requeued.
/// The cause is the cut's Stop key and the released boundary.
pub(crate) async fn rebound_by_cut_release(
    c: &mut SqliteConnection,
    (id, owner, conversation): &(String, String, String),
    cause: &str,
    now: i64,
) -> Result<()> {
    let log = system_log(owner, cause, now);
    log.append(
        c,
        conversation,
        "continuation",
        id,
        0,
        "continuation.rebound",
    )
    .await?;
    super::answer_notice::close_answer_notice(c, &log, conversation, id).await
}
