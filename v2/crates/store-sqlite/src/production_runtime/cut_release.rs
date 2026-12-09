//! ORK-902: release the queue holds of the current system cut after a restart.
//!
//! The release train, and an operator, stop a busy Deep run through the
//! guarded Stop route in Hold mode. Its Stop boundary holds every input queued
//! at the cut (`production_held_inputs`, cancellation.rs). Only an owner Stop
//! is meant to keep inputs. A system cut parked them all, and nothing ever
//! released them (live: 460 holds from 2026-11-24 on, every one from a system
//! Stop).
//!
//! After the new process starts, and before it serves, this pass releases
//! exactly the holds of each conversation's current cut, once. The current
//! cut is the conversation's latest Stop boundary, cut by a system Stop
//! (ORK-878: `PLATFORM_CUT_SQL` or `NOT_OWNER_STOP_SQL`) at most
//! [`CURRENT_CUT_WINDOW_MS`] before this process started. A boundary cut by
//! this process, for example during its own drain, is never current. A
//! boundary from an earlier cut is never current, and neither is an earlier
//! cut's hold. An input is released only when all of these hold:
//!
//! - it is still queued, unclaimed and never admitted, and nobody retired it;
//! - no owner Stop's boundary covers its sequence;
//! - it is the owner's (not an automatic result: ORK-783 settles those) or a
//!   timer occurrence (a revoked timer stays held by its own rule);
//! - it will run. Either its window intent is still queued (the drain queues
//!   every intent durably for the next process), or its withdrawn intent is
//!   one Core queued itself (`RESTORABLE_KEYS`), and that intent goes back in
//!   line once under its own key. A task ledger answer whose continuation the
//!   observer already held is queued again for that, once
//!   (`ledger::rebind::queue_for_cut_release`, `continuation.rebound`).
//!
//! An input without such an intent stays visibly held, as before. This
//! covers an owner message that joined the cut turn's window and was released
//! when the window closed, and a WhatsApp or web intent that the dispatcher
//! already withdrew. Releasing it would leave it queued with nothing to run
//! it. Nothing here launches anything: the existing dispatcher admits the
//! released inputs in FIFO order and repeats every source predicate, so each
//! runs once and in order. A Deep turn that answers such an input after a
//! newer owner message was already answered says so ([`update_note`]).
use super::stop_origin::PLATFORM_CUT_SQL;
use super::*;
use crate::source_context::NOT_OWNER_STOP_SQL;
use orkestr_v2_contracts::ConversationId;
use sqlx::sqlite::SqliteRow;

/// How long before this process started the current cut may have been made.
/// The same bound as a Root-recorded release interruption (ORK-792).
pub const CURRENT_CUT_WINDOW_MS: i64 = 2 * 60 * 60 * 1000;

/// One released input, for the operator log.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReleasedHold {
    pub conversation_id: String,
    pub message_id: String,
    pub boundary_event_id: String,
    /// Its withdrawn Core-owned intent went back in line (else it was queued).
    pub restored_intent: bool,
}

/// The Stop on the `production_cancellations` row aliased `sc` was not the
/// owner's.
fn system_stop() -> String {
    format!("({PLATFORM_CUT_SQL} OR {NOT_OWNER_STOP_SQL})")
}

/// Unix ms of an `events` row's `occurred_at`, aliased `{e}`.
fn occurred_ms(e: &str) -> String {
    format!("CAST(ROUND(unixepoch({e}.occurred_at,'subsec')*1000) AS INTEGER)")
}

// Inputs attributed to the owner (as `superseded_source::AUTOMATIC_SOURCE`).
const OWNER_INPUT: &str = "COALESCE(a.author,s.session_kind,'') IN ('owner','v1_owner','browser')";

fn releasable() -> String {
    let system = system_stop();
    let cut = occurred_ms("cut");
    format!(
        "SELECT h.event_id,h.message_id,h.conversation_id,h.boundary_event_id,b.owner_id,
  (SELECT q.state FROM execution_window_queue q WHERE q.event_id=h.event_id) AS intent
 FROM production_held_inputs h
 JOIN production_stop_boundaries b ON b.event_id=h.boundary_event_id
 JOIN events cut ON cut.id=b.event_id
 JOIN reasoning_inbox i ON i.event_id=h.event_id AND i.conversation_id=h.conversation_id
 JOIN messages m ON m.id=i.message_id AND m.conversation_id=i.conversation_id AND m.owner_id=b.owner_id
 LEFT JOIN message_authors a ON a.message_id=m.id
 LEFT JOIN message_request_sources s ON s.message_id=m.id
 WHERE h.reason='stop_boundary'
  AND EXISTS(SELECT 1 FROM production_cancellations sc WHERE sc.event_id=b.event_id AND {system})
  AND cut.sequence=(SELECT max(e2.sequence) FROM production_stop_boundaries b2 JOIN events e2 ON e2.id=b2.event_id
   WHERE b2.owner_id=b.owner_id AND b2.conversation_id=b.conversation_id)
  AND {cut}<?1 AND {cut}>=?1-{CURRENT_CUT_WINDOW_MS}
  AND i.state='queued' AND i.claimant_session_id IS NULL AND i.admitted_run_id IS NULL AND i.admitted_fixture_run_id IS NULL
  AND NOT EXISTS(SELECT 1 FROM owner_input_retirements x WHERE x.event_id=h.event_id)
  AND ({OWNER_INPUT} OR EXISTS(SELECT 1 FROM dormant_timer_inputs t WHERE t.event_id=h.event_id))
  AND NOT EXISTS(SELECT 1 FROM production_stop_boundaries ob WHERE ob.owner_id=b.owner_id AND ob.conversation_id=b.conversation_id
   AND ob.through_scope_sequence>=i.sequence
   AND NOT EXISTS(SELECT 1 FROM production_cancellations sc WHERE sc.event_id=ob.event_id AND {system}))
  AND EXISTS(SELECT 1 FROM execution_window_queue q WHERE q.event_id=h.event_id AND (q.state='queued'
   OR (q.state='withdrawn' AND (substr(q.request_key,1,length(?3))=?3 OR substr(q.request_key,1,length(?4))=?4))))
 ORDER BY h.conversation_id,i.sequence LIMIT ?2"
    )
}

impl Store {
    /// One bounded pass: release at most `limit` holds of the current system
    /// cut (see the module notes) for this process, started at `started_ms`.
    /// Restart-safe and idempotent. A released hold is gone, and a second
    /// pass finds nothing. Needs no credential and launches nothing. It takes
    /// the write lock only when a read found work.
    pub async fn release_current_cut_holds(
        &self,
        started_ms: i64,
        limit: u32,
    ) -> Result<Vec<ReleasedHold>> {
        if self.authority.is_some() {
            return Err(RuntimeStoreError::Unauthorized);
        }
        let sql = releasable();
        let limit = i64::from(limit.clamp(1, 500));
        let found = sqlx::query(&sql)
            .bind(started_ms)
            .bind(limit)
            .bind(RESTORABLE_KEYS[0])
            .bind(RESTORABLE_KEYS[1])
            .fetch_all(&self.pool)
            .await
            .map_err(db)?;
        if found.is_empty() {
            return Ok(Vec::new());
        }
        let mut tx = self.begin_writer().await?;
        let found = sqlx::query(&sql)
            .bind(started_ms)
            .bind(limit)
            .bind(RESTORABLE_KEYS[0])
            .bind(RESTORABLE_KEYS[1])
            .fetch_all(&mut *tx)
            .await
            .map_err(db)?;
        let mut released = Vec::new();
        for row in &found {
            if let Some(hold) = release_one(&mut tx, row).await? {
                released.push(hold);
            }
        }
        tx.commit().await.map_err(db)?;
        let mut woken: Vec<&str> = released
            .iter()
            .map(|h| h.conversation_id.as_str())
            .collect();
        woken.dedup();
        for conversation in woken {
            if let Ok(id) = Uuid::parse_str(conversation) {
                self.changes.wake_inbox(&ConversationId(id));
            }
        }
        Ok(released)
    }
}

/// Release one hold in a savepoint: delete exactly that hold row, then put a
/// withdrawn Core-owned intent back in line. If the intent cannot be
/// restored, the hold stays.
async fn release_one(tx: &mut SqliteConnection, row: &SqliteRow) -> Result<Option<ReleasedHold>> {
    let event: String = row.get("event_id");
    let boundary: String = row.get("boundary_event_id");
    let conversation: String = row.get("conversation_id");
    let owner = OwnerId(row.get::<String, _>("owner_id").parse().map_err(db)?);
    let conversation_id = ConversationId(conversation.parse().map_err(db)?);
    let mut point = sqlx::Connection::begin(&mut *tx).await.map_err(db)?;
    let deleted = sqlx::query("DELETE FROM production_held_inputs WHERE event_id=? AND boundary_event_id=? AND reason='stop_boundary'")
        .bind(&event).bind(&boundary)
        .execute(&mut *point).await.map_err(db)?.rows_affected();
    if deleted != 1 {
        point.rollback().await.map_err(db)?;
        return Ok(None);
    }
    let restored = row.get::<Option<String>, _>("intent").as_deref() == Some("withdrawn");
    if restored {
        // A ledger answer's continuation must be queued for Core's fence.
        let message: String = row.get("message_id");
        let clock = now(&mut point).await?;
        let ledger = crate::ledger::rebind::queue_for_cut_release(&mut point, &message, clock)
            .await
            .map_err(db)?;
        match restore_withdrawn_intent(&mut point, &owner, &conversation_id, &event).await? {
            Restore::Queued => {
                if let Some(continuation) = &ledger {
                    let key: String = sqlx::query_scalar(
                        "SELECT request_key FROM production_cancellations WHERE event_id=?",
                    )
                    .bind(&boundary)
                    .fetch_one(&mut *point)
                    .await
                    .map_err(db)?;
                    let cause = format!("{key};released-hold={boundary}");
                    crate::ledger::rebind::rebound_by_cut_release(
                        &mut point,
                        continuation,
                        &cause,
                        clock,
                    )
                    .await
                    .map_err(db)?;
                }
            }
            Restore::Refused | Restore::Full => {
                point.rollback().await.map_err(db)?;
                return Ok(None);
            }
        }
    }
    point.commit().await.map_err(db)?;
    Ok(Some(ReleasedHold {
        conversation_id: conversation,
        message_id: row.get("message_id"),
        boundary_event_id: boundary,
        restored_intent: restored,
    }))
}

/// Prefixed to a Deep turn that answers input released from a system cut
/// after a newer owner message was already answered.
pub(crate) const UPDATE_NOTE: &str = "[Held during an update: the owner sent the message(s) below before an Orkestr update stopped the previous turn, and they waited until the update finished. A newer message from the owner has been answered since. Answer what is still open; where the newer message already covered or replaced an item, say so in one line.]";

/// The turn text with [`UPDATE_NOTE`]: after the adapter's leading chat
/// rules line when it has one (that line stays first), else first.
pub(crate) fn with_update_note(text: &str) -> String {
    match super::fast_rules::leading_line(text) {
        Some(line) => format!(
            "{line}\n\n{UPDATE_NOTE}\n\n{}",
            text[line.len()..].trim_start_matches('\n')
        ),
        None => format!("{UPDATE_NOTE}\n\n{text}"),
    }
}

/// Whether the Deep run `run` (a `production_runs` row) answers input that a
/// system cut held and that was released since: a system Stop's boundary
/// covers its head input, which is no longer held, while an owner message
/// that arrived after that cut was answered by an earlier Deep run. Read
/// from durable rows only, so a replayed dispatch renders the same text.
/// Never an error: a failed read leaves the note out.
pub(crate) async fn update_note(tx: &mut SqliteConnection, run: &SqliteRow) -> Result<bool> {
    if run.get::<&str, _>("role") != "deep" {
        return Ok(false);
    }
    let system = system_stop();
    let sql = format!(
        "SELECT EXISTS(SELECT 1 FROM production_stop_boundaries b
  JOIN reasoning_inbox head ON head.conversation_id=b.conversation_id AND head.sequence=?2
  WHERE b.conversation_id=?1 AND b.through_scope_sequence>=?2
   AND EXISTS(SELECT 1 FROM production_cancellations sc WHERE sc.event_id=b.event_id AND {system})
   AND NOT EXISTS(SELECT 1 FROM production_held_inputs h WHERE h.event_id=head.event_id)
   AND EXISTS(SELECT 1 FROM production_runs n JOIN reasoning_inbox ni ON ni.conversation_id=n.conversation_id AND ni.admitted_run_id=n.id
     JOIN message_authors na ON na.message_id=ni.message_id AND na.author='owner'
     WHERE n.conversation_id=?1 AND n.role='deep' AND n.id<>?3 AND ni.sequence>b.through_scope_sequence
      AND n.rowid<(SELECT r.rowid FROM production_runs r WHERE r.id=?3)))"
    );
    // Context only: a failed read (for example a database from before
    // message authors existed) never blocks the dispatch; it leaves the note
    // out.
    Ok(sqlx::query_scalar(&sql)
        .bind(run.get::<String, _>("conversation_id"))
        .bind(run.get::<i64, _>("scope_sequence"))
        .bind(run.get::<String, _>("id"))
        .fetch_one(&mut *tx)
        .await
        .unwrap_or(false))
}
