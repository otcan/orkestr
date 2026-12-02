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
//! A reservation that provably reached no native turn is released into an
//! audited archive instead, and the successor reserves its own. The proof: its
//! session is still `ready` at exactly the reserved generation, and no run and
//! no native request exist at or after that generation. A reservation without
//! that proof stays and keeps fencing, as before: its setup is uncertain.
use super::*;

/// Release the closing incarnation's unused, unconfirmed continuation setups.
/// Returns how many were released. Caller holds the reconciliation writer.
pub(super) async fn release_unconfirmed(
    tx: &mut SqliteConnection,
    window: Uuid,
    reconciliation: &Uuid,
    context: &str,
    incarnation: &str,
    clock: i64,
) -> Result<u64> {
    let released = sqlx::query("INSERT INTO execution_window_released_resume_metadata(id,window_id,reconciliation_id,prior_run_id,terminal_event_id,context_id,incarnation_id,session_id,binding_generation,released_at_ms) SELECT rm.id,?,?,rm.prior_run_id,rm.terminal_event_id,rm.context_id,rm.incarnation_id,rm.session_id,rm.binding_generation,? FROM production_resume_metadata rm WHERE rm.context_id=? AND rm.incarnation_id=? AND rm.state='issued' AND rm.confirmation_digest IS NULL AND EXISTS(SELECT 1 FROM session_bindings b WHERE b.id=rm.session_id AND b.generation=rm.binding_generation AND b.state='ready') AND NOT EXISTS(SELECT 1 FROM production_runs r WHERE r.session_id=rm.session_id AND r.binding_generation>=rm.binding_generation) AND NOT EXISTS(SELECT 1 FROM production_requested_native n WHERE n.session_id=rm.session_id AND n.binding_generation>=rm.binding_generation)")
        .bind(window.to_string()).bind(reconciliation.to_string()).bind(clock)
        .bind(context).bind(incarnation)
        .execute(&mut *tx).await.map_err(db)?.rows_affected();
    if released == 0 {
        return Ok(0);
    }
    let removed = sqlx::query("DELETE FROM production_resume_metadata WHERE state='issued' AND id IN (SELECT id FROM execution_window_released_resume_metadata WHERE reconciliation_id=?)")
        .bind(reconciliation.to_string())
        .execute(&mut *tx).await.map_err(db)?.rows_affected();
    if removed != released {
        return Err(RuntimeStoreError::Fenced);
    }
    Ok(released)
}
