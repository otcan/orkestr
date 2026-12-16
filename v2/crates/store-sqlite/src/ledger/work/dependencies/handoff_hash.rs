//! Handoff decisions and the canonical receiver task invalidate read projections.
use super::*;

pub(super) async fn update(c: &mut Conn, owner: &str, hash: &mut sha2::Sha256) -> Result<()> {
    use sha2::Digest;
    let mut after = String::new();
    loop {
        let rows: Vec<(String, String)> = sqlx::query_as(
            "SELECT a.id,json_array(h.revision,h.decision,h.reason,h.receiver_task_id,
              t.revision,t.lifecycle,t.control,s.revision,s.lifecycle,s.control,
              g.generation,g.grant_hash IS NOT NULL,
              (SELECT max(e.sequence) FROM production_stop_boundaries b JOIN events e ON e.id=b.event_id
                WHERE b.owner_id=a.owner_id AND b.conversation_id=a.source_conversation_id),
              (SELECT max(e.sequence) FROM production_stop_boundaries b JOIN events e ON e.id=b.event_id
                WHERE b.owner_id=a.owner_id AND b.conversation_id=a.target_conversation_id))
             FROM thread_ask_handoffs h JOIN thread_asks a ON a.id=h.ask_id AND a.owner_id=h.owner_id
             JOIN ledger_tasks s ON s.id=h.source_task_id AND s.owner_id=h.owner_id
             LEFT JOIN ledger_tasks t ON t.id=h.receiver_task_id AND t.owner_id=h.owner_id
             LEFT JOIN thread_ask_grants g ON g.owner_id=a.owner_id AND g.conversation_id=a.source_conversation_id
             WHERE h.owner_id=? AND a.id>? ORDER BY a.id LIMIT 512",
        ).bind(owner).bind(&after).fetch_all(&mut *c).await.map_err(unavailable)?;
        let done = rows.len() < 512;
        for (id, value) in rows {
            hash.update(id.as_bytes());
            hash.update([0]);
            hash.update(value.as_bytes());
            hash.update([0]);
            after = id;
        }
        if done {
            return Ok(());
        }
    }
}
