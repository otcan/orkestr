//! Continuation setups a reconciled window reserved but never confirmed.
//!
//! After an accepted Deep turn the window's own supervisor reserves the
//! continuation setup (`production_resume_metadata`, `issued`) and confirms it
//! when the next turn starts. A window that reconciliation closes first can
//! never confirm it: the close revokes its credential. Left `issued`, the
//! reservation fenced every successor opening of the conversation for good,
//! because a successor continues only from fully confirmed setups
//! (`retired_row_in`), and nothing else ever settled it.
//!
//! A reservation that provably reached no native turn is removed with the
//! close instead, and the successor reserves its own, exactly as after a close
//! with nothing reserved. The proof: its session is still `ready` at exactly
//! the reserved generation, and no run and no native request exist at or after
//! that generation. A reservation without that proof stays and keeps fencing,
//! as before: its setup is uncertain. Every removed row is reported with its
//! full content once the close commits; it is otherwise reconstructible from
//! the closed window, its terminal run and that run's binding.
use super::*;

/// One removed reservation, every column (all identifiers).
pub(super) struct Released {
    id: String,
    prior_run: String,
    terminal_event: String,
    context: String,
    incarnation: String,
    session: String,
    binding_generation: i64,
}

/// Remove the closing incarnation's unused, unconfirmed continuation setups.
/// Caller holds the reconciliation writer and reports the rows after commit.
pub(super) async fn release_unconfirmed(
    tx: &mut SqliteConnection,
    context: &str,
    incarnation: &str,
) -> Result<Vec<Released>> {
    let rows = sqlx::query("SELECT rm.* FROM production_resume_metadata rm WHERE rm.context_id=? AND rm.incarnation_id=? AND rm.state='issued' AND rm.confirmation_digest IS NULL AND EXISTS(SELECT 1 FROM session_bindings b WHERE b.id=rm.session_id AND b.generation=rm.binding_generation AND b.state='ready') AND NOT EXISTS(SELECT 1 FROM production_runs r WHERE r.session_id=rm.session_id AND r.binding_generation>=rm.binding_generation) AND NOT EXISTS(SELECT 1 FROM production_requested_native n WHERE n.session_id=rm.session_id AND n.binding_generation>=rm.binding_generation) ORDER BY rm.id")
        .bind(context).bind(incarnation)
        .fetch_all(&mut *tx).await.map_err(db)?;
    let mut released = Vec::with_capacity(rows.len());
    for row in rows {
        let r = Released {
            id: row.get("id"),
            prior_run: row.get("prior_run_id"),
            terminal_event: row.get("terminal_event_id"),
            context: row.get("context_id"),
            incarnation: row.get("incarnation_id"),
            session: row.get("session_id"),
            binding_generation: row.get("binding_generation"),
        };
        let removed = sqlx::query("DELETE FROM production_resume_metadata WHERE id=? AND state='issued' AND confirmation_digest IS NULL AND prior_run_id=? AND context_id=? AND incarnation_id=? AND session_id=? AND binding_generation=?")
            .bind(&r.id).bind(&r.prior_run).bind(&r.context).bind(&r.incarnation)
            .bind(&r.session).bind(r.binding_generation)
            .execute(&mut *tx).await.map_err(db)?.rows_affected();
        if removed != 1 {
            return Err(RuntimeStoreError::Fenced);
        }
        released.push(r);
    }
    Ok(released)
}

/// One operator line per removed reservation, after the close committed.
pub(super) fn report(released: &[Released], window: Uuid, reconciliation: Uuid) {
    for r in released {
        eprintln!(
            "WARN orkestr-v2-store resume_reservation_released window={window} reconciliation={reconciliation} reservation={} prior_run={} terminal_event={} context={} incarnation={} session={} binding_generation={} state=issued",
            r.id, r.prior_run, r.terminal_event, r.context, r.incarnation, r.session, r.binding_generation
        );
    }
}
