//! Import legacy goal JSON before serving reads or permitting link edits.
//! An older binary can drop the JSON completion marker when it saves a goal.
//! The next startup retries the import while preserving existing rows and
//! explicit unlinks recorded in the append-only task history.
use crate::{conversation_resources::now_ms, Store};
use sqlx::SqlitePool;
use std::collections::BTreeMap;

const PENDING: &str = "json_array_length(g.state,'$.linked_task_ids')>0
                      AND json_extract(g.state,'$.task_links_backfilled') IS NULL";

impl Store {
    /// Return the number of newly inserted links.
    pub(crate) async fn backfill_task_links(pool: &SqlitePool) -> sqlx::Result<usize> {
        let pending: bool = sqlx::query_scalar(&format!(
            "SELECT EXISTS(SELECT 1 FROM ledger_goals g WHERE {PENDING})"
        ))
        .fetch_one(pool)
        .await?;
        if !pending {
            return Ok(0);
        }
        let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
        // Keep existing assignments and explicit task changes. When legacy goals
        // share an unassigned task, prefer the earliest goal in insertion order.
        // Migration 0121 permits owner and agent. The legacy writer was agent-only.
        // Historical owner edits leave ambiguous reconciliation. A title, due
        // date, or status edit records the same event as an unlink. Skip these
        // legacy candidates and leave any canonical assignment in place.
        let migrated: Vec<String> = sqlx::query_scalar(&format!(
            "INSERT INTO ledger_task_goal_links(owner_id,task_id,goal_id,set_by,set_ms)
             SELECT g.owner_id,t.id,g.id,'agent',? FROM ledger_goals g
             CROSS JOIN json_each(g.state,'$.linked_task_ids') j
             JOIN ledger_tasks t ON t.id=j.value AND t.owner_id=g.owner_id
                AND t.conversation_id=g.conversation_id
             WHERE {PENDING} AND NOT EXISTS (
                SELECT 1 FROM ledger_events e
                WHERE e.entity_id=t.id AND e.owner_id=t.owner_id AND e.entity='task'
                    AND e.event IN ('task.goal_set','task.not_a_task','task.owner_edited')
             )
             ORDER BY g.rowid
             ON CONFLICT(task_id) DO NOTHING RETURNING goal_id"
        ))
        .bind(now_ms())
        .fetch_all(&mut *tx)
        .await?;
        let mut counts = BTreeMap::new();
        for goal_id in &migrated {
            *counts.entry(goal_id).or_insert(0_u64) += 1;
        }
        // Marker presence records a completed reconciliation, including skips.
        // The count records only inserts. Keep legacy JSON for older versions.
        sqlx::query(&format!(
            "UPDATE ledger_goals AS g SET state=json_set(state,'$.task_links_backfilled',
               json_object('migrated',coalesce(json_extract(?,'$.\"' || g.id || '\"'),0)))
             WHERE {PENDING}"
        ))
        .bind(serde_json::json!(counts).to_string())
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(migrated.len())
    }
}
