//! ORK-902: release the queue holds of a release cut, once, in order.
//!
//! The release train, and an operator, stop a busy Deep run through the
//! guarded Stop route in Hold mode. Its Stop boundary holds every input queued
//! at the cut (`production_held_inputs`, cancellation.rs). Only an owner Stop
//! is meant to keep inputs. A system cut parked them all, and nothing ever
//! released them (live: 460 holds from 2026-11-24 on, every one from a system
//! Stop).
//!
//! Which cut: Core only lists the candidates, cuts made by a guarded Stop
//! whose key is the release train's (`release-…`) or an operator's forced
//! release (`forced-release…`) ([`Store::cut_release_candidates`]). The server
//! decides which of them is the update's cut: for `release-…` a Root record
//! of that exact run must exist (ORK-792), and either it names the source
//! this process runs or the cut falls in the deploy drain the cut was made
//! under (apps/server `cut_release`). Deadline, budget, shutdown, runtime and
//! operator (`lead-…`) cuts are never candidates: their holds stay, as
//! before.
//!
//! How ([`Store::release_cut_holds`], one accepted cut per call): the cut's
//! held inputs, in queue order.
//!
//! - A retired input never runs and is never released (the adapter retires
//!   one it carries into the cut turn's continuation, ORK-902 PR C). An input
//!   that is not a person's or a timer's (an automatic result: ORK-783
//!   settles those; external content) stays held. Neither blocks the rest.
//! - People: the owner, group participants and local agents (owner decision
//!   2026-11-18), and timer occurrences (a revoked timer stays held by its
//!   own rule). A task ledger system continuation (ORK-896) is released like
//!   a timer occurrence: the timer supervisor admitted it with the same
//!   standing authority, and nothing else would ever run it again (its
//!   ledger continuation stays `queued`).
//! - While the cut turn's resume is still expected (the server says so),
//!   nothing is released until a later Deep turn of the conversation was
//!   admitted: that resume, or a newer message. The inputs stay held and are
//!   reported as parked, so the dispatcher leaves their intents queued.
//! - An input another explicit Stop (the owner's, an operator's) covers ends
//!   the pass: the owner's Stop keeps holding.
//! - An input is released when it is still queued, unclaimed and never
//!   admitted, and it will run: its window intent is still queued, or its
//!   withdrawn intent is one Core queued itself (`RESTORABLE_KEYS`), which
//!   goes back in line once under its own key. A task ledger answer whose
//!   continuation the observer already held is queued again for that, once
//!   (`ledger::rebind::queue_for_cut_release`, `continuation.rebound`). The first input that cannot be
//!   released (a joined-window message without an intent, an adapter intent
//!   the dispatcher withdrew, a refused restore) ends the pass, so a released
//!   input never overtakes an earlier one that stays held.
//!
//! A released hold is deleted in the same savepoint as the intent restore, so
//! each input is released exactly once. Nothing here launches anything: the
//! existing dispatcher admits the released inputs in FIFO order and repeats
//! every source predicate. A Deep turn that answers such an input after a
//! newer message was already answered says so (`cut_release_note`). While
//! an accepted cut still holds such inputs ([`holds_pending`]), the timer
//! supervisor admits no task ledger system continuation of its conversation
//! (`ledger_system.rs`): it would overtake them and count as the resume.
use super::retired_inputs::InputRetirement;
use super::*;
use crate::change_feed::CutReleaseMark;
use crate::ledger::cut_pass::passed_over_at_cut;
use orkestr_v2_contracts::ConversationId;
use std::collections::HashSet;

/// How long the server keeps working on a cut after its record expires or a
/// forced release is accepted. Also bounds notice suppression by a held cut.
pub const CUT_RELEASE_SLACK_MS: i64 = 6 * 60 * 60 * 1000;

/// The Stop on the `production_cancellations` row aliased `{c}` was the
/// release train's or an operator's forced release, through the guarded route
/// (a key alone, without the guard, can be any runtime Stop).
pub(crate) fn release_stop(c: &str) -> String {
    format!("({c}.request_revision IS NOT NULL AND ({c}.request_key GLOB 'release-*' OR {c}.request_key GLOB 'forced-release*'))")
}

/// Another guarded Stop that is not a release cut: the owner's, an
/// operator's, or any other explicit Stop. It keeps holding what it covers.
fn explicit_stop(c: &str) -> String {
    format!("({c}.request_revision IS NOT NULL AND NOT ({c}.request_key GLOB 'release-*' OR {c}.request_key GLOB 'forced-release*'))")
}

/// Unix ms of an `events` row's `occurred_at`, aliased `{e}`.
pub(crate) fn occurred_ms(e: &str) -> String {
    format!("CAST(ROUND(unixepoch({e}.occurred_at,'subsec')*1000) AS INTEGER)")
}

/// A person's input (`a` message_authors, `s` message_request_sources): the
/// owner (also unattributed from the owner's browser), a group participant
/// or a local agent. Not an automatic result or external content.
pub(crate) const PERSON_INPUT: &str =
    "COALESCE(a.author,s.session_kind,'') IN ('owner','v1_owner','browser','member','v1_agent')";

/// A cut Core may release, for the server to accept or not.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CutCandidate {
    pub boundary_event_id: String,
    pub conversation_id: String,
    pub run_id: String,
    /// `forced-release…` (no Root record exists for it), else `release-…`.
    pub forced: bool,
    /// When the Stop was made (unix ms).
    pub cut_ms: i64,
}

/// One input of a cut, for the operator log.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReleasedHold {
    pub conversation_id: String,
    pub message_id: String,
    pub event_id: String,
    pub boundary_event_id: String,
    /// Its withdrawn Core-owned intent went back in line (else it was queued).
    pub restored_intent: bool,
}

/// What one pass over an accepted cut did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CutReleasePass {
    pub released: Vec<ReleasedHold>,
    /// Kept held for the cut turn's resume (event ids): the dispatcher leaves
    /// their intents queued instead of withdrawing them.
    pub parked: Vec<String>,
    /// Inputs whose intent restore Core refused (or the queue was full) in
    /// this pass (event ids); they end the pass.
    pub refused: Vec<String>,
    /// The first input kept held that ends the in-order release.
    pub blocked: Option<ReleasedHold>,
    /// Inputs passed over once the wait for a blocker is over: they stay held
    /// and never run.
    pub skipped: Vec<ReleasedHold>,
    /// A Deep turn of the conversation was admitted after the cut.
    pub resumed: bool,
    /// The cut's person and timer inputs still held after this pass that a
    /// later pass may release (retired, covered and passed-over ones aside).
    pub remaining: usize,
}

struct Held {
    hold: ReleasedHold,
    owner: String,
    through: i64,
    timer: bool,
    ours: bool,
    retired: bool,
    covered: bool,
    waiting: bool,
    intent: Option<String>,
    restorable: bool,
}

impl Held {
    fn releasable(&self) -> bool {
        self.waiting
            && match self.intent.as_deref() {
                Some("queued") => true,
                Some("withdrawn") => self.restorable,
                _ => false,
            }
    }

    /// A person's or timer input a later pass may still release or pass
    /// over: not retired, and no later explicit Stop covers it.
    fn pending(&self) -> bool {
        self.ours && !self.retired && !self.covered
    }
}

/// Whether the cut `boundary` still holds an input a later pass may release
/// or pass over (what [`CutReleasePass::remaining`] counts). Read only.
pub(super) async fn holds_pending(conn: &mut SqliteConnection, boundary: &str) -> Result<bool> {
    Ok(read_held(conn, boundary).await?.iter().any(Held::pending))
}

fn candidates_sql() -> String {
    let cut = occurred_ms("cut");
    format!(
        "SELECT b.event_id,b.conversation_id,b.run_id,sc.request_key GLOB 'forced-release*' AS forced,{cut} AS cut_ms
 FROM production_stop_boundaries b
 JOIN production_cancellations sc ON sc.event_id=b.event_id AND sc.run_id=b.run_id
 JOIN events cut ON cut.id=b.event_id
 WHERE {} AND {cut}<?1 AND (?2 IS NULL OR {cut}>=?2)
  AND EXISTS(SELECT 1 FROM production_held_inputs h WHERE h.boundary_event_id=b.event_id AND h.conversation_id=b.conversation_id)
 ORDER BY {cut} DESC LIMIT ?3",
        release_stop("sc")
    )
}

fn held_sql() -> String {
    format!(
        "SELECT h.event_id,h.message_id,b.owner_id,b.conversation_id,b.through_scope_sequence AS through,i.sequence,
  EXISTS(SELECT 1 FROM owner_input_retirements x WHERE x.event_id=h.event_id) AS retired,
  EXISTS(SELECT 1 FROM dormant_timer_inputs t WHERE t.event_id=h.event_id) AS timer,
  {PERSON_INPUT} AS person,
  (i.state='queued' AND i.claimant_session_id IS NULL AND i.admitted_run_id IS NULL AND i.admitted_fixture_run_id IS NULL) AS waiting,
  q.state AS intent,
  EXISTS(SELECT 1 FROM ledger_system_continuations ls WHERE ls.message_id=m.id AND ls.owner_id=b.owner_id AND ls.state='admitted')
   AND substr(m.request_key,1,14)='ledger-system:' AND a.message_id IS NULL AS ledger_system,
  (q.state='withdrawn' AND (substr(q.request_key,1,length(?2))=?2 OR substr(q.request_key,1,length(?3))=?3 OR substr(q.request_key,1,length(?4))=?4)) AS restorable,
  EXISTS(SELECT 1 FROM production_stop_boundaries ob JOIN production_cancellations oc ON oc.event_id=ob.event_id
   WHERE ob.owner_id=b.owner_id AND ob.conversation_id=b.conversation_id AND ob.event_id<>b.event_id
    AND ob.through_scope_sequence>b.through_scope_sequence AND ob.through_scope_sequence>=i.sequence AND {}) AS covered
 FROM production_stop_boundaries b
 JOIN production_held_inputs h ON h.boundary_event_id=b.event_id AND h.conversation_id=b.conversation_id
 JOIN reasoning_inbox i ON i.event_id=h.event_id AND i.conversation_id=h.conversation_id
 JOIN messages m ON m.id=i.message_id AND m.conversation_id=i.conversation_id AND m.owner_id=b.owner_id
 LEFT JOIN message_authors a ON a.message_id=m.id
 LEFT JOIN message_request_sources s ON s.message_id=m.id
 LEFT JOIN execution_window_queue q ON q.event_id=h.event_id
 WHERE b.event_id=?1 AND h.reason='stop_boundary'
 ORDER BY i.sequence",
        explicit_stop("oc")
    )
}

/// A canonical Deep turn of the cut's conversation was admitted after the
/// cut: the cut turn's resume or a newer input (never a held one, which
/// cannot run before its release).
const RESUMED: &str = "SELECT EXISTS(SELECT 1 FROM production_stop_boundaries b JOIN production_runs n ON n.owner_id=b.owner_id AND n.conversation_id=b.conversation_id
 WHERE b.event_id=?1 AND n.role='deep' AND n.deep_slot=0 AND n.id<>b.run_id AND n.scope_sequence>b.through_scope_sequence)";

async fn read_held(conn: &mut SqliteConnection, boundary: &str) -> Result<Vec<Held>> {
    let rows = sqlx::query(&held_sql())
        .bind(boundary)
        .bind(RESTORABLE_KEYS[0])
        .bind(RESTORABLE_KEYS[1])
        .bind(RESTORABLE_KEYS[2])
        .fetch_all(&mut *conn)
        .await
        .map_err(db)?;
    Ok(rows
        .iter()
        .map(|row| Held {
            hold: ReleasedHold {
                conversation_id: row.get("conversation_id"),
                message_id: row.get("message_id"),
                event_id: row.get("event_id"),
                boundary_event_id: boundary.to_owned(),
                restored_intent: false,
            },
            owner: row.get("owner_id"),
            through: row.get("through"),
            // A system continuation reads like a scheduled task in the note.
            timer: row.get::<bool, _>("timer") || row.get::<bool, _>("ledger_system"),
            ours: row.get::<bool, _>("person")
                || row.get::<bool, _>("timer")
                || row.get::<bool, _>("ledger_system"),
            retired: row.get("retired"),
            covered: row.get("covered"),
            waiting: row.get("waiting"),
            intent: row.get("intent"),
            restorable: row.get::<Option<bool>, _>("restorable").unwrap_or(false),
        })
        .collect())
}

/// The retirement reason of an input passed over (review of ORK-902).
const PASSED_OVER: &str = "held by a release cut and passed over; not replayed";

/// What one pass over a cut may do.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CutPassRule {
    /// The cut turn's resume may still come: nothing is released before a
    /// later Deep turn of the conversation was admitted.
    pub wait_for_resume: bool,
    /// The wait for a blocker is over: an input that cannot be released is
    /// passed over (it stays held and never runs), and the later ones follow.
    pub pass_blockers: bool,
}

/// Which of `rows` this pass releases, in order (see the module notes). An
/// input that must wait, and every later one, is parked: the dispatcher
/// leaves its queued intent alone instead of withdrawing it.
fn plan(
    rows: &[Held],
    rule: CutPassRule,
    resumed: bool,
    skip: &HashSet<String>,
    limit: usize,
) -> (Vec<usize>, CutReleasePass) {
    let mut pass = CutReleasePass {
        resumed,
        ..CutReleasePass::default()
    };
    let mut release = Vec::new();
    for (index, held) in rows.iter().enumerate() {
        if held.retired || !held.ours {
            continue;
        }
        if held.covered {
            // A later explicit Stop holds it, and every later input too.
            pass.blocked.get_or_insert_with(|| held.hold.clone());
            break;
        }
        let event = &held.hold.event_id;
        if (rule.wait_for_resume && !resumed) || pass.blocked.is_some() || release.len() >= limit {
            pass.parked.push(event.clone());
            continue;
        }
        if skip.contains(event) || !held.releasable() {
            if rule.pass_blockers {
                pass.skipped.push(held.hold.clone());
            } else {
                pass.blocked = Some(held.hold.clone());
                pass.parked.push(event.clone());
            }
            continue;
        }
        release.push(index);
    }
    (release, pass)
}

impl Store {
    /// Cuts that may be released (see the module notes): made by a guarded
    /// `release-…` or `forced-release…` Stop before `before_ms` (and at or
    /// after `since_ms`), that still hold an input. Newest first. Read only.
    pub async fn cut_release_candidates(
        &self,
        since_ms: Option<i64>,
        before_ms: i64,
        limit: u32,
    ) -> Result<Vec<CutCandidate>> {
        if self.authority.is_some() {
            return Err(RuntimeStoreError::Unauthorized);
        }
        let rows = sqlx::query(&candidates_sql())
            .bind(before_ms)
            .bind(since_ms)
            .bind(i64::from(limit.clamp(1, 500)))
            .fetch_all(&self.pool)
            .await
            .map_err(db)?;
        Ok(rows
            .iter()
            .map(|row| CutCandidate {
                boundary_event_id: row.get("event_id"),
                conversation_id: row.get("conversation_id"),
                run_id: row.get("run_id"),
                forced: row.get("forced"),
                cut_ms: row.get("cut_ms"),
            })
            .collect())
    }

    /// One bounded pass over the holds of the accepted cut `boundary` (its
    /// Stop boundary event), under `rule`. `skip`: inputs whose restore is
    /// backing off; each is a blocker like any input that cannot be released.
    /// Restart-safe and idempotent; it takes the write lock only when a read
    /// found work.
    pub async fn release_cut_holds(
        &self,
        boundary: &str,
        rule: CutPassRule,
        skip: &HashSet<String>,
        limit: u32,
    ) -> Result<CutReleasePass> {
        if self.authority.is_some() {
            return Err(RuntimeStoreError::Unauthorized);
        }
        let limit = limit.clamp(1, 500) as usize;
        let mut conn = self.pool.acquire().await.map_err(db)?;
        let resumed = self.cut_resumed(&mut conn, boundary).await?;
        let rows = read_held(&mut conn, boundary).await?;
        drop(conn);
        let (release, pass) = plan(&rows, rule, resumed, skip, limit);
        if release.is_empty() && pass.skipped.is_empty() {
            return Ok(with_remaining(pass, &rows, 0));
        }
        let mut tx = self.begin_writer().await?;
        let resumed = self.cut_resumed(&mut tx, boundary).await?;
        let rows = read_held(&mut tx, boundary).await?;
        let (release, mut pass) = plan(&rows, rule, resumed, skip, limit);
        let mut released = Vec::new();
        for (at, index) in release.iter().enumerate() {
            let held = &rows[*index];
            if let Some(hold) = release_one(&mut tx, held).await? {
                released.push((hold, held));
                continue;
            }
            // A refused restore keeps its hold. It and the later inputs stay
            // parked (or, once blockers are passed over, it alone stays).
            pass.refused.push(held.hold.event_id.clone());
            if rule.pass_blockers {
                pass.skipped.push(held.hold.clone());
                continue;
            }
            pass.blocked = Some(held.hold.clone());
            let later = release[at..].iter().map(|i| rows[*i].hold.event_id.clone());
            pass.parked.splice(0..0, later);
            break;
        }
        // A passed-over input is retired, so that it can never run later
        // (after a restart that accepts the cut again) and stays visible. The
        // owner of a task ledger input is asked once (`ledger::cut_pass`).
        if let Some(first) = rows.first() {
            let owner = OwnerId(first.owner.parse().map_err(db)?);
            for hold in &pass.skipped {
                let conversation = ConversationId(hold.conversation_id.parse().map_err(db)?);
                let message = orkestr_v2_contracts::MessageId(hold.message_id.parse().map_err(db)?);
                let retired = super::retired_inputs::retire_if_unstarted(
                    &mut tx,
                    &owner,
                    &conversation,
                    &message,
                    &format!("cut-pass:{boundary}:{}", hold.message_id),
                    PASSED_OVER,
                )
                .await?;
                if retired == InputRetirement::Retired {
                    passed_over_at_cut(&mut tx, &first.owner, &hold.message_id).await;
                }
            }
        }
        tx.commit().await.map_err(db)?;
        for (hold, held) in &released {
            self.changes.mark_cut_released(
                &hold.event_id,
                CutReleaseMark {
                    through: held.through,
                    timer: held.timer,
                },
            );
        }
        if let Some((hold, _)) = released.first() {
            if let Ok(id) = Uuid::parse_str(&hold.conversation_id) {
                self.changes.wake_inbox(&ConversationId(id));
            }
        }
        let count = released.len();
        pass.released = released.into_iter().map(|(hold, _)| hold).collect();
        Ok(with_remaining(pass, &rows, count))
    }

    async fn cut_resumed(&self, conn: &mut SqliteConnection, boundary: &str) -> Result<bool> {
        sqlx::query_scalar(RESUMED)
            .bind(boundary)
            .fetch_one(&mut *conn)
            .await
            .map_err(db)
    }
}

fn with_remaining(mut pass: CutReleasePass, rows: &[Held], released: usize) -> CutReleasePass {
    let held = rows.iter().filter(|h| h.pending()).count();
    pass.remaining = held.saturating_sub(released + pass.skipped.len());
    pass
}

/// Release one hold in a savepoint: delete exactly that hold row, then put a
/// withdrawn Core-owned intent back in line. If the intent cannot be
/// restored (refused, or the queue is full), nothing changes: None.
async fn release_one(tx: &mut SqliteConnection, held: &Held) -> Result<Option<ReleasedHold>> {
    let event = &held.hold.event_id;
    let boundary = &held.hold.boundary_event_id;
    let owner = OwnerId(held.owner.parse().map_err(db)?);
    let conversation = ConversationId(held.hold.conversation_id.parse().map_err(db)?);
    let mut point = sqlx::Connection::begin(&mut *tx).await.map_err(db)?;
    let deleted = sqlx::query("DELETE FROM production_held_inputs WHERE event_id=? AND boundary_event_id=? AND reason='stop_boundary'")
        .bind(event).bind(boundary)
        .execute(&mut *point).await.map_err(db)?.rows_affected();
    if deleted != 1 {
        point.rollback().await.map_err(db)?;
        return Ok(None);
    }
    let restored = held.intent.as_deref() == Some("withdrawn");
    if restored {
        // A ledger answer's continuation must be queued for Core's fence.
        let clock = now(&mut point).await?;
        let ledger =
            crate::ledger::rebind::queue_for_cut_release(&mut point, &held.hold.message_id, clock)
                .await
                .map_err(db)?;
        match restore_withdrawn_intent(&mut point, &owner, &conversation, event).await? {
            Restore::Queued => {
                if let Some(continuation) = &ledger {
                    let key: String = sqlx::query_scalar(
                        "SELECT request_key FROM production_cancellations WHERE event_id=?",
                    )
                    .bind(boundary)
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
                    .map_err(|_| RuntimeStoreError::Unavailable)?;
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
        restored_intent: restored,
        ..held.hold.clone()
    }))
}
