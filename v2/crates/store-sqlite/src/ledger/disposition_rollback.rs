//! DDL-only rollback. The protected operator verifies version, checksum and schema.
pub const ROLLBACK_0124_SHA384: &str = "dead89a5d48e44dc727a00cb8af62d9a26cf5e5fc7760bf5e44cad7b9176cdab612bdbdde0224526a91f542733615acd";
pub const ROLLBACK_0124_CHECK: &str = "SELECT
 (SELECT count(*) FROM ledger_turn_dispositions)
 +(SELECT count(*) FROM ledger_turn_affected_tasks)
 +(SELECT count(*) FROM ledger_turn_disposition_events)
 +(SELECT count(*) FROM ledger_command_receipts WHERE kind='turn.disposition')
 +(SELECT count(*) FROM ledger_events WHERE event='task.turn_disposition')";
/// Execute with the checksum and zero-loss check in ONE BEGIN IMMEDIATE transaction.
pub const ROLLBACK_0124_DDL: &str = "DROP TABLE ledger_turn_affected_tasks;
DROP TABLE ledger_turn_disposition_events;
DROP TABLE ledger_turn_dispositions;
DELETE FROM _sqlx_migrations WHERE version=124;";

#[cfg(test)]
pub(crate) async fn downgrade_turn_dispositions(c: &mut sqlx::SqliteConnection) {
    use sha2::{Digest, Sha384};
    let (checksum, success): (Vec<u8>, bool) =
        sqlx::query_as("SELECT checksum,success FROM _sqlx_migrations WHERE version=124")
            .fetch_one(&mut *c)
            .await
            .unwrap();
    assert!(success);
    let expected = Sha384::digest(include_bytes!(
        "../../migrations/0124_ledger_turn_dispositions.sql"
    ));
    assert_eq!(format!("{expected:x}"), ROLLBACK_0124_SHA384);
    assert_eq!(checksum.as_slice(), expected.as_slice());
    let used: i64 = sqlx::query_scalar(ROLLBACK_0124_CHECK)
        .fetch_one(&mut *c)
        .await
        .unwrap();
    assert_eq!(
        used, 0,
        "turn accountability history requires a forward repair"
    );
    sqlx::raw_sql(ROLLBACK_0124_DDL).execute(c).await.unwrap();
}
