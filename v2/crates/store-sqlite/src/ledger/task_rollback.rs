//! DDL-only down-step for task links. The operator owns execution.
pub const ROLLBACK_0121_SHA384: &str =
    "60e563151ced239df89992b318b92f28d42f6a1641a55bb9fbbfc206547f9795b8a3171ce34d847b13fa60b7f1a0a4c1";

/// A nonzero result blocks the down-step. Count both the new tables and task
/// registration and owner edits stored in the pre-existing Ledger tables.
pub const ROLLBACK_0121_CHECK: &str = "SELECT
 (SELECT count(*) FROM ledger_task_message_links)
 +(SELECT count(*) FROM ledger_task_goal_links)
 +(SELECT count(*) FROM ledger_events WHERE event IN ('task.auto_registered','task.not_a_task','task.owner_edited','task.goal_set','task.message_linked','task.message_unlinked'))
 +(SELECT count(*) FROM ledger_tasks WHERE created_by='owner' OR task_key GLOB 'auto:*'
   OR task_key GLOB 'intake:*' OR task_key GLOB 'owner:*')
 +(SELECT count(*) FROM ledger_command_receipts WHERE kind IN ('task.owner_create','task.owner_edit','task.set_goal','task.link_message','task.unlink_message','task.not_a_task')
   OR (kind='task.create' AND (json_extract(receipt,'$.registration_confirmation') IS NOT NULL
     OR json_extract(receipt,'$.note')='already_registered')))";
/// Use after verifying the SQLx SHA-384, schema and zero-row check in the same writer.
pub const ROLLBACK_0121_DDL: &str = "DROP TABLE ledger_task_message_links;
DROP TABLE ledger_task_goal_links;";

#[cfg(test)]
pub(crate) async fn downgrade_task_links(c: &mut sqlx::SqliteConnection) {
    super::rollback::downgrade_goal_recovery(c).await;
    super::downgrade_turn_dispositions(c).await;
    super::downgrade_request_sources(c).await;
    let (checksum, success): (Vec<u8>, bool) =
        sqlx::query_as("SELECT checksum,success FROM _sqlx_migrations WHERE version=121")
            .fetch_one(&mut *c)
            .await
            .unwrap();
    assert!(success);
    use sha2::{Digest, Sha384};
    let expected = Sha384::digest(include_bytes!(
        "../../migrations/0121_ledger_task_links.sql"
    ));
    assert_eq!(format!("{expected:x}"), ROLLBACK_0121_SHA384);
    assert_eq!(checksum.as_slice(), expected.as_slice());
    let used: i64 = sqlx::query_scalar(ROLLBACK_0121_CHECK)
        .fetch_one(&mut *c)
        .await
        .unwrap();
    assert_eq!(
        used, 0,
        "historical fixture must have no task link, registration or owner-edit data"
    );
    sqlx::raw_sql(ROLLBACK_0121_DDL)
        .execute(&mut *c)
        .await
        .unwrap();
    let removed =
        sqlx::query("DELETE FROM _sqlx_migrations WHERE version=121 AND checksum=? AND success=1")
            .bind(checksum)
            .execute(c)
            .await
            .unwrap();
    assert_eq!(removed.rows_affected(), 1);
}
