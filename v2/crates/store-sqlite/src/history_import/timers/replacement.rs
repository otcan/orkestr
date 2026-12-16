//! Retire only unstarted occurrences when a timer is edited. The ordinary
//! claim fence makes a previously selected input ineligible at admission.
//! Already admitted runs keep their original instructions and provenance.
use super::*;

pub(super) async fn retire_queued_in(
    tx: &mut Transaction<'_, Sqlite>,
    owner: &OwnerId,
    namespace: Uuid,
    generation: i64,
    timer_revision: i64,
    now_ms: i64,
) -> Result<u64> {
    let claims: Vec<(String, bool)> = sqlx::query_as(
        "SELECT i.claim_id, NOT EXISTS(SELECT 1 FROM ordinary_input_holds h WHERE h.event_id=i.event_id)
         FROM dormant_timer_inputs i
         JOIN dormant_timer_claims c ON c.claim_id=i.claim_id
         JOIN reasoning_inbox r ON r.event_id=i.event_id AND r.message_id=i.message_id
         WHERE i.owner_id=? AND i.namespace=? AND i.generation=? AND c.cancelled=0
          AND r.state IN ('queued','claimed') AND r.admitted_run_id IS NULL
          AND r.admitted_fixture_run_id IS NULL
          AND NOT EXISTS(SELECT 1 FROM production_runs p WHERE p.event_id=i.event_id OR p.message_id=i.message_id)
          AND NOT EXISTS(SELECT 1 FROM fixture_runs p WHERE p.event_id=i.event_id OR p.message_id=i.message_id)
          AND NOT EXISTS(SELECT 1 FROM timer_outcomes o WHERE o.claim_id=i.claim_id)",
    )
    .bind(owner.to_string())
    .bind(namespace.to_string())
    .bind(generation)
    .fetch_all(&mut **tx)
    .await
    .map_err(unavailable)?;
    for (claim, _) in &claims {
        sqlx::query("INSERT INTO timer_input_supersessions(claim_id,timer_revision,created_ms) VALUES(?,?,?)")
            .bind(claim).bind(timer_revision).bind(now_ms)
            .execute(&mut **tx).await.map_err(unavailable)?;
        sqlx::query("UPDATE dormant_timer_claims SET cancelled=1 WHERE claim_id=? AND cancelled=0")
            .bind(claim)
            .execute(&mut **tx)
            .await
            .map_err(unavailable)?;
    }
    // Temporary platform holds may later be released. Retire their old text
    // too, while leaving the hold intact and creating no replacement for it.
    Ok(claims.iter().filter(|(_, runnable)| *runnable).count() as u64)
}

/// Reuse normal timer admission for a replacement. This changes no authority,
/// creates no input itself, and leaves the calendar to compute its next slot.
pub(super) async fn replacement_due_in(
    tx: &mut Transaction<'_, Sqlite>,
    owner: &OwnerId,
    namespace: Uuid,
    generation: i64,
    now_ms: i64,
) -> Result<i64> {
    let current = row(tx, owner, namespace).await?;
    let schedule = schedule::decode(current.get("schedule_json"))?;
    let conversation: String = current.get("conversation_id");
    let fired = policy_pause::last_fired(tx, owner, namespace).await?;
    let mut due = policy_pause::adjust_next(
        tx,
        owner,
        namespace,
        &schedule,
        &conversation,
        fired,
        now_ms,
    )
    .await?;
    loop {
        let taken: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM dormant_timer_claims WHERE owner_id=? AND namespace=? AND generation=? AND due_ms=?)")
            .bind(owner.to_string()).bind(namespace.to_string()).bind(generation).bind(due)
            .fetch_one(&mut **tx).await.map_err(unavailable)?;
        if !taken {
            return Ok(due);
        }
        due = due.checked_add(1).ok_or(HistoryError::Conflict)?;
    }
}
