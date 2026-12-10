//! Import legacy goal JSON before serving reads or permitting link edits.
use sqlx::{error::ErrorKind, SqlitePool};

const PENDING: &str = "json_array_length(g.state,'$.linked_task_ids')>0
                      AND json_extract(g.state,'$.task_links_backfilled') IS NULL";

pub(crate) async fn run(pool: &SqlitePool) -> sqlx::Result<()> {
    let pending: bool = sqlx::query_scalar(&format!(
        "SELECT EXISTS(SELECT 1 FROM ledger_goals g WHERE {PENDING})"
    ))
    .fetch_one(pool)
    .await?;
    if !pending {
        return Ok(());
    }
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    // Legacy goals could share a task. Keep any existing assignment first,
    // then prefer the earliest goal in insertion order.
    let import = format!(
        "INSERT INTO ledger_task_goal_links(owner_id,task_id,goal_id,set_by,set_ms)
         SELECT g.owner_id,t.id,g.id,?,? FROM ledger_goals g
         CROSS JOIN json_each(g.state,'$.linked_task_ids') j
         JOIN ledger_tasks t ON t.id=j.value AND t.owner_id=g.owner_id
            AND t.conversation_id=g.conversation_id
         WHERE {PENDING} ORDER BY g.rowid
         ON CONFLICT(task_id) DO NOTHING"
    );
    let now = super::now_ms();
    let insert = |set_by| sqlx::query(&import).bind(set_by).bind(now);
    match insert("backfill").execute(&mut *tx).await {
        Err(sqlx::Error::Database(error)) if error.kind() == ErrorKind::CheckViolation => {
            // The original Tasks schema only permits owner and agent. Legacy
            // goal.update was agent-only, so retain that provenance there.
            insert("agent").execute(&mut *tx).await?;
        }
        result => {
            result?;
        }
    }
    // Keep the original JSON for older versions. The marker prevents a later
    // restart from restoring links that the owner has since removed.
    sqlx::query(&format!(
        "UPDATE ledger_goals AS g SET state=json_set(state,'$.task_links_backfilled',1)
         WHERE {PENDING}"
    ))
    .execute(&mut *tx)
    .await?;
    tx.commit().await
}
