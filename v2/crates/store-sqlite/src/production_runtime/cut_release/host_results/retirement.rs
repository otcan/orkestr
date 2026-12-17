//! Retire deferred results independently of release passes and provider dispatch.
use super::*;

// Give the interrupted chat seven days from its cut to pick up pending results.
const TTL_MS: i64 = 7 * 24 * 60 * 60 * 1000;

pub(super) fn held_results() -> String {
    format!(
        "FROM production_held_inputs h
         JOIN production_stop_boundaries b ON b.event_id=h.boundary_event_id AND b.conversation_id=h.conversation_id
         JOIN production_cancellations sc ON sc.event_id=b.event_id AND sc.run_id=b.run_id
         JOIN production_runs cut ON cut.id=b.run_id
         JOIN events cut_event ON cut_event.id=b.event_id
         JOIN session_bindings binding ON binding.id=cut.session_id
         JOIN reasoning_inbox i ON i.event_id=h.event_id AND i.conversation_id=h.conversation_id
         JOIN messages m ON m.id=i.message_id AND m.owner_id=b.owner_id AND m.conversation_id=i.conversation_id
         {HOST_AUTHOR_JOINS}
         LEFT JOIN conversation_settings settings ON settings.conversation_id=b.conversation_id AND settings.owner_id=b.owner_id
         WHERE h.reason='stop_boundary' AND {} AND {UNADMITTED} AND ({HOST_RESULT})",
        release_stop("sc")
    )
}

/// Eligibility at dispatch and the background retirement pass use the same
/// predicates. An ordinary turn advances its binding generation, so compare
/// native identity and retirement, which mark the end of session continuity.
pub(super) fn reason_sql() -> String {
    format!(
        "CASE
           WHEN EXISTS(SELECT 1 FROM production_runs stopped
             JOIN production_cancellations oc ON oc.run_id=stopped.id
             WHERE stopped.conversation_id=b.conversation_id AND stopped.owner_id=b.owner_id
               AND stopped.role='deep' AND stopped.deep_slot=0
               AND stopped.scope_sequence>b.through_scope_sequence AND {})
             THEN 'held host result stopped by owner or operator'
           WHEN f.expected_provider_generation<>COALESCE(settings.provider_generation,0)
             THEN 'held host result provider generation changed'
           WHEN binding.state='retired' OR binding.native_session_id IS NOT cut.native_session_id
             OR binding.provider_kind<>cut.provider_kind
             OR f.source_native_session_id<>cut.native_session_id OR f.source_provider<>cut.provider_kind
             THEN 'held host result native session changed or retired'
           WHEN {}+{TTL_MS}<=CAST(unixepoch('subsec')*1000 AS INTEGER)
             THEN 'held host result expired'
         END",
        explicit_stop("oc"),
        occurred_ms("cut_event")
    )
}

impl Store {
    /// Settle a bounded batch of deferred results whose original chat can
    /// no longer receive them, even if it never opens another window.
    pub async fn retire_deferred_host_results(&self, limit: u32) -> Result<usize> {
        if self.authority.is_some() {
            return Err(RuntimeStoreError::Unauthorized);
        }
        // A release hold fences admission even if a pre-cut claim remains
        // attached to the inbox row. Retire that claim with the input.
        let sql = format!(
            "SELECT * FROM (
               SELECT i.rowid AS inbox_order,i.event_id,i.sequence,i.state,i.message_id,
                      b.owner_id,b.conversation_id,{} AS retirement_reason
               {} AND i.state IN ('queued','claimed')
             ) WHERE retirement_reason IS NOT NULL ORDER BY inbox_order LIMIT ?",
            reason_sql(),
            held_results(),
        );
        let limit = i64::from(limit.clamp(1, 500));
        if sqlx::query(&sql)
            .bind(1_i64)
            .fetch_optional(&self.pool)
            .await
            .map_err(db)?
            .is_none()
        {
            return Ok(0);
        }
        let mut tx = self.begin_writer().await?;
        let rows = sqlx::query(&sql)
            .bind(limit)
            .fetch_all(&mut *tx)
            .await
            .map_err(db)?;
        for row in &rows {
            retire(
                &mut tx,
                row.get("owner_id"),
                row.get("conversation_id"),
                row,
                row.get("retirement_reason"),
            )
            .await?;
        }
        tx.commit().await.map_err(db)?;
        for row in &rows {
            eprintln!(
                "INFO orkestr-v2-server held_host_result_retired conversation={} message={} reason={:?}",
                row.get::<&str, _>("conversation_id"),
                row.get::<&str, _>("message_id"),
                row.get::<&str, _>("retirement_reason"),
            );
        }
        Ok(rows.len())
    }
}
