//! Read and order the exact inputs held by an accepted cut.
use super::{host_results::HOST_RESULT, *};

pub(super) struct Held {
    pub(super) hold: ReleasedHold,
    pub(super) owner: String,
    pub(super) through: i64,
    pub(super) timer: bool,
    occurrence: bool,
    ours: bool,
    settled: bool,
    covered: bool,
    waiting: bool,
    pub(super) intent: Option<String>,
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

    pub(super) fn cut_retry_candidate(&self) -> bool {
        self.occurrence && self.waiting && self.intent.as_deref() == Some("dispatched")
    }

    /// A person's or timer input a later pass may still release or pass
    /// over: still unsettled, and no later explicit Stop covers it.
    pub(super) fn pending(&self) -> bool {
        self.ours && !self.settled && !self.covered
    }
}

/// Whether the cut `boundary` still holds an input a later pass may release
/// or pass over (what [`CutReleasePass::remaining`] counts). Read only.
pub(in crate::production_runtime) async fn holds_pending(
    conn: &mut SqliteConnection,
    boundary: &str,
) -> Result<bool> {
    Ok(read_held(conn, boundary).await?.iter().any(Held::pending))
}

fn held_sql() -> String {
    format!(
        "SELECT h.event_id,h.message_id,b.owner_id,b.conversation_id,b.through_scope_sequence AS through,i.sequence,
  (EXISTS(SELECT 1 FROM owner_input_retirements x WHERE x.event_id=h.event_id)
   OR EXISTS(SELECT 1 FROM cut_timer_retry_dispositions x WHERE x.event_id=h.event_id)) AS settled,
  EXISTS(SELECT 1 FROM dormant_timer_inputs t WHERE t.event_id=h.event_id) AS timer,
  {PERSON_INPUT} AS person,
  ({HOST_RESULT}) AS host_result,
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
 LEFT JOIN source_admission_fences f ON f.message_id=m.id
 LEFT JOIN message_authors a ON a.message_id=m.id
 LEFT JOIN message_request_sources s ON s.message_id=m.id
 LEFT JOIN execution_window_queue q ON q.event_id=h.event_id
 WHERE b.event_id=?1 AND h.reason='stop_boundary'
 ORDER BY i.sequence",
        explicit_stop("oc")
    )
}

pub(super) async fn read_held(conn: &mut SqliteConnection, boundary: &str) -> Result<Vec<Held>> {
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
                disposition: None,
            },
            owner: row.get("owner_id"),
            through: row.get("through"),
            occurrence: row.get("timer"),
            // A system continuation reads like a scheduled task in the note.
            timer: row.get::<bool, _>("timer") || row.get::<bool, _>("ledger_system"),
            ours: !row.get::<bool, _>("host_result")
                && (row.get::<bool, _>("person")
                    || row.get::<bool, _>("timer")
                    || row.get::<bool, _>("ledger_system")),
            settled: row.get("settled"),
            covered: row.get("covered"),
            waiting: row.get("waiting"),
            intent: row.get("intent"),
            restorable: row.get::<Option<bool>, _>("restorable").unwrap_or(false),
        })
        .collect())
}

/// Which of `rows` this pass releases, in order (see the module notes). An
/// input that must wait, and every later one, is parked: the dispatcher
/// leaves its queued intent alone instead of withdrawing it.
pub(super) fn plan(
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
        if held.settled || !held.ours {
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
        let recover = rule.pass_blockers && held.cut_retry_candidate();
        let backing_off = skip.contains(event);
        if backing_off || (!held.releasable() && !recover) {
            if rule.pass_blockers {
                let mut hold = held.hold.clone();
                hold.disposition = if backing_off {
                    Some("intent restore was still backing off at the cut deadline")
                } else if held.occurrence {
                    Some("timer occurrence has no releasable intent")
                } else {
                    None
                };
                pass.skipped.push(hold);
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
