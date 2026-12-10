//! Core's source fence for a task-ledger web answer whose source turn a
//! system Stop cut (ORK-886 follow-up). All rules are read-only SQL on
//! durable rows.
//!
//! - [`run_survives_system_stop`]: the run a web answer is fenced to is a
//!   canonical Deep run that a Stop cancelled. ORK-878 does not count that
//!   Stop as the owner's (`PLATFORM_CUT_SQL` or `NOT_OWNER_STOP_SQL`, as
//!   `stop_revoked` uses them). Its session binding is still live (`ready` or
//!   `busy`) on the run's provider and native session, and that provider is
//!   still the conversation's. Admission accepts a ledger answer fenced to
//!   such a run, including an answer given or resumed after the cut and
//!   before any later turn (`intake::attributed`).
//! - [`answer_survives_system_stop`]: dispatch accepts the ledger's own
//!   owner-authored answer of a `queued` continuation fenced to such a run.
//!   The next Deep turn on that session takes it once, because one inbox row
//!   is consumed by one run.
//! - [`released_once_past_answers`]: these answers are transparent to the
//!   release train's one continuation of a cut run (ORK-792,
//!   `source_context::source_binding_released_once`). An answer fenced to the
//!   cut run is never "the" continuation after the cut. A later run that only
//!   took such an answer, or an ordinary input queued before the cut (ORK-902:
//!   a released Stop boundary hold), does not end that continuation. So the train's
//!   resume of the cut turn and the owner's answer both run, once each, in
//!   queue order.
//!
//! The owner's own Stop, an unknown guarded Stop key and a provider or
//! session handoff (a new provider generation, or a retired, reset or
//! replaced binding) keep refusing, as before.
use super::*;
use crate::production_runtime::stop_origin::PLATFORM_CUT_SQL;
use crate::source_context::NOT_OWNER_STOP_SQL;
use orkestr_v2_contracts::{MessageId, RunId};

/// The Stop on the `production_cancellations` row aliased `sc` was not the
/// owner's (ORK-878: unguarded runtime, platform or release-train cut,
/// release or operator key).
pub(crate) fn system_stop() -> String {
    format!("({PLATFORM_CUT_SQL} OR {NOT_OWNER_STOP_SQL})")
}

/// `run` (aliased `r`, its binding `b`, settings `s`) was cut by a system
/// Stop while its session stays live on the same provider and native session.
fn survives(r: &str) -> String {
    format!("EXISTS(SELECT 1 FROM production_cancellations sc WHERE sc.run_id={r}.id AND {}) AND {r}.role='deep' AND {r}.deep_slot=0 AND {r}.state='cancelled' AND b.role='deep' AND b.state IN ('ready','busy') AND b.provider_kind={r}.provider_kind AND b.native_session_id={r}.native_session_id AND {r}.provider_kind=COALESCE(s.provider,'codex')", system_stop())
}

/// The message `id` (an SQL expression) is a task ledger web answer: an
/// owner-authored input whose key `ledger:<continuation>[:r<n>]` names a
/// continuation of the same owner and conversation. It stays one after the
/// ledger retires or replaces it (pause, cancel, completion, a retry), when
/// the continuation no longer points at it.
pub(crate) fn answer(id: &str) -> String {
    format!("EXISTS(SELECT 1 FROM messages lm JOIN message_authors la ON la.message_id=lm.id AND la.author='owner' JOIN ledger_continuations lk ON lk.id=substr(lm.request_key,8,36) AND lk.owner_id=lm.owner_id AND lk.conversation_id=lm.conversation_id WHERE lm.id={id} AND substr(lm.request_key,1,7)='ledger:')")
}

const RUN: &str = "FROM production_runs r JOIN session_bindings b ON b.id=r.session_id AND b.owner_id=r.owner_id AND b.conversation_id=r.conversation_id LEFT JOIN conversation_settings s ON s.owner_id=r.owner_id AND s.conversation_id=r.conversation_id WHERE r.id=?1 AND r.owner_id=?2 AND r.conversation_id=?3";

/// Admission: a ledger answer may be fenced to `run` (see the module notes).
/// The caller states that the input is the ledger's own owner answer and has
/// checked the provider generation.
pub(crate) async fn run_survives_system_stop(
    tx: &mut SqliteConnection,
    owner: &OwnerId,
    conversation: &ConversationId,
    run: &RunId,
) -> crate::Result<bool> {
    let sql = format!("SELECT EXISTS(SELECT 1 {RUN} AND {})", survives("r"));
    sqlx::query_scalar(&sql)
        .bind(run.to_string())
        .bind(owner.to_string())
        .bind(conversation.to_string())
        .fetch_one(&mut *tx)
        .await
        .map_err(crate::db)
}

/// Dispatch (`source_continuation::validate`, which the admission of its
/// intent also runs): `message` is the ledger's own owner-authored answer of
/// a `queued` continuation, fenced to `run`, which survives its system Stop. The caller has already checked the provider
/// generation and the fence's copy of the run.
pub(crate) async fn answer_survives_system_stop(
    tx: &mut SqliteConnection,
    owner: &OwnerId,
    conversation: &ConversationId,
    run: &RunId,
    message: &MessageId,
) -> crate::Result<bool> {
    // Its continuation is queued and carries it, or is being queued with it:
    // the admission runs this check before `continue_web` records the input.
    let sql = format!("SELECT EXISTS(SELECT 1 {RUN} AND {} AND EXISTS(SELECT 1 FROM messages lm JOIN message_authors la ON la.message_id=lm.id AND la.author='owner' JOIN ledger_continuations k ON k.id=substr(lm.request_key,8,36) AND k.owner_id=lm.owner_id AND k.conversation_id=lm.conversation_id WHERE lm.id=?4 AND lm.owner_id=r.owner_id AND lm.conversation_id=r.conversation_id AND substr(lm.request_key,1,7)='ledger:' AND k.state='queued' AND (k.message_id IS NULL OR k.message_id=lm.id)))", survives("r"));
    sqlx::query_scalar(&sql)
        .bind(run.to_string())
        .bind(owner.to_string())
        .bind(conversation.to_string())
        .bind(message.to_string())
        .fetch_one(&mut *tx)
        .await
        .map_err(crate::db)
}

/// ORK-792's one release continuation of the cut `run`
/// (`source_binding_released_once`), with ledger answers fenced to it left
/// out. `holder` is `""` at admission, else the continuation being
/// dispatched. The run is cancelled and its binding is live on its native
/// session. Either no later run exists (ready one generation ahead), or every
/// later run took as its input a ledger answer fenced to this run, or an
/// ordinary input (no fence) the run's own Stop boundary covers, such as one
/// whose hold a release cut released (ORK-902). The latest of them is
/// running (busy) or was accepted (ready one generation ahead). No other
/// input admitted after the cut is fenced to it, ledger answers aside, and
/// the holder itself came after the cut.
pub(crate) async fn released_once_past_answers(
    tx: &mut SqliteConnection,
    owner: &OwnerId,
    conversation: &ConversationId,
    run: &RunId,
    holder: &str,
) -> crate::Result<bool> {
    let cut = "COALESCE((SELECT max(e.sequence) FROM production_terminal_evidence t JOIN events e ON e.id=t.event_id WHERE t.run_id=r.id),-1)";
    let sql = format!(
        "SELECT EXISTS(SELECT 1 {RUN} AND r.role='deep' AND r.state='cancelled' AND b.role='deep' AND b.provider_kind=r.provider_kind AND b.native_session_id=r.native_session_id AND r.provider_kind=COALESCE(s.provider,'codex')
 AND ((b.state='ready' AND b.generation=r.binding_generation+1
       AND NOT EXISTS(SELECT 1 FROM production_runs o WHERE o.session_id=r.session_id AND o.id!=r.id AND o.binding_generation>=r.binding_generation))
  OR EXISTS(SELECT 1 FROM production_runs l WHERE l.session_id=r.session_id AND l.id!=r.id AND l.binding_generation>r.binding_generation
       AND l.binding_generation=(SELECT max(x.binding_generation) FROM production_runs x WHERE x.session_id=r.session_id)
       AND ((b.state='busy' AND b.generation=l.binding_generation AND l.state IN ('starting','running'))
        OR (b.state='ready' AND b.generation=l.binding_generation+1 AND l.state='succeeded'
            AND EXISTS(SELECT 1 FROM production_acceptances a WHERE a.run_id=l.id AND a.owner_id=l.owner_id AND a.conversation_id=l.conversation_id)))
       AND NOT EXISTS(SELECT 1 FROM production_runs o WHERE o.session_id=r.session_id AND o.id!=r.id AND o.binding_generation>=r.binding_generation
            AND NOT EXISTS(SELECT 1 FROM source_admission_fences ofe WHERE ofe.message_id=o.message_id AND ofe.source_run_id=r.id AND {})
            AND NOT EXISTS(SELECT 1 FROM messages om JOIN production_stop_boundaries ob ON ob.run_id=r.id
                 WHERE om.id=o.message_id AND om.sequence<=ob.through_scope_sequence
                 AND NOT EXISTS(SELECT 1 FROM source_admission_fences omf WHERE omf.message_id=om.id))))
 )
 AND NOT EXISTS(SELECT 1 FROM source_admission_fences f JOIN messages m ON m.id=f.message_id WHERE f.source_run_id=r.id AND f.message_id<>?4 AND m.sequence>{cut} AND NOT {})
 AND (?4='' OR EXISTS(SELECT 1 FROM messages h WHERE h.id=?4 AND h.owner_id=r.owner_id AND h.conversation_id=r.conversation_id AND h.sequence>{cut})))",
        answer("o.message_id"),
        answer("f.message_id"),
    );
    sqlx::query_scalar(&sql)
        .bind(run.to_string())
        .bind(owner.to_string())
        .bind(conversation.to_string())
        .bind(holder)
        .fetch_one(&mut *tx)
        .await
        .map_err(crate::db)
}
