//! Release-tool references. Run each check and its inverse in one immediate
//! transaction after verifying the exact forward checksum and schema objects.

/// A scoped credential must never downgrade into adapter authority, even
/// when it was previously revoked.
pub const ROLLBACK_0117_CHECK: &str =
    "SELECT count(*) FROM service_credentials WHERE alerts_purpose IS NOT NULL";
pub const ROLLBACK_0117_DDL: &str = "ALTER TABLE service_credentials DROP COLUMN purpose;
ALTER TABLE service_credentials DROP COLUMN alerts_purpose;
ALTER TABLE service_credentials RENAME COLUMN coordinator_purpose TO purpose;
DELETE FROM _sqlx_migrations WHERE version=117;";

/// Keep both displayed rows and idempotency receipts after the feature is used.
pub const ROLLBACK_0116_CHECK: &str =
    "SELECT (SELECT count(*) FROM operator_alerts)+(SELECT count(*) FROM operator_alert_receipts)";
pub const ROLLBACK_0116_DDL: &str = "DROP TABLE operator_alert_receipts;
DROP TABLE operator_alerts;
DELETE FROM _sqlx_migrations WHERE version=116;";

#[cfg(test)]
pub(crate) async fn downgrade(tx: &mut sqlx::Transaction<'_, sqlx::Sqlite>) {
    crate::test_template::downgrade_restricted_poll(tx).await;
    for (check, ddl) in [
        (ROLLBACK_0117_CHECK, ROLLBACK_0117_DDL),
        (ROLLBACK_0116_CHECK, ROLLBACK_0116_DDL),
    ] {
        let found: i64 = sqlx::query_scalar(check)
            .fetch_one(&mut **tx)
            .await
            .unwrap();
        assert_eq!(
            found, 0,
            "historical fixture must not erase alerts authority or data"
        );
        sqlx::raw_sql(ddl).execute(&mut **tx).await.unwrap();
    }
}
