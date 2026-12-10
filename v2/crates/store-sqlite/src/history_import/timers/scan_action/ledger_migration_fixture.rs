//! Empty-only down-steps for historical Task Ledger and browser-device fixtures.
use crate::Store;

/// Remove the later ledger additions from a historical fixture in reverse order.
pub(crate) async fn downgrade_ledger_system(store: &Store) {
    use crate::ledger::{
        ROLLBACK_0110_CHECK, ROLLBACK_0110_DDL, ROLLBACK_0111_CHECK, ROLLBACK_0111_DDL,
        ROLLBACK_0112_CHECK, ROLLBACK_0112_DDL, ROLLBACK_0114_CHECK, ROLLBACK_0114_DDL,
        ROLLBACK_0115_CHECK, ROLLBACK_0115_DDL,
    };
    let mut tx = store.pool.begin_with("BEGIN IMMEDIATE").await.unwrap();
    crate::ledger::downgrade_task_center_fields(&mut tx).await;
    let used: i64 = sqlx::query_scalar(ROLLBACK_0115_CHECK)
        .fetch_one(&mut *tx)
        .await
        .unwrap();
    assert_eq!(used, 0, "historical fixture must not erase goal records");
    sqlx::raw_sql(ROLLBACK_0115_DDL)
        .execute(&mut *tx)
        .await
        .unwrap();
    let used: i64 = sqlx::query_scalar(ROLLBACK_0114_CHECK)
        .fetch_one(&mut *tx)
        .await
        .unwrap();
    assert_eq!(
        used, 0,
        "historical fixture must not erase enrollment policy"
    );
    sqlx::raw_sql(ROLLBACK_0114_DDL)
        .execute(&mut *tx)
        .await
        .unwrap();
    crate::test_template::downgrade_cut_retry(&mut tx).await;
    let coordinator: i64 = sqlx::query_scalar(ROLLBACK_0112_CHECK)
        .fetch_one(&mut *tx)
        .await
        .unwrap();
    assert_eq!(
        coordinator, 0,
        "historical fixture must not erase coordinator records"
    );
    sqlx::raw_sql(ROLLBACK_0112_DDL)
        .execute(&mut *tx)
        .await
        .unwrap();
    let marked: i64 = sqlx::query_scalar(ROLLBACK_0111_CHECK)
        .fetch_one(&mut *tx)
        .await
        .unwrap();
    assert_eq!(
        marked, 0,
        "historical fixture must not erase owner input source"
    );
    sqlx::raw_sql(ROLLBACK_0111_DDL)
        .execute(&mut *tx)
        .await
        .unwrap();
    let rows: i64 = sqlx::query_scalar(ROLLBACK_0110_CHECK)
        .fetch_one(&mut *tx)
        .await
        .unwrap();
    assert_eq!(rows, 0, "historical fixture must not erase ledger waits");
    sqlx::raw_sql(ROLLBACK_0110_DDL)
        .execute(&mut *tx)
        .await
        .unwrap();
    tx.commit().await.unwrap();
}

/// Migration 109 down: drop the task ledger, only while the historical
/// fixture has no ledger rows. Migration 110 is undone first.
pub(crate) async fn downgrade_task_ledger(store: &Store) {
    use crate::ledger::{ROLLBACK_0109_CHECK, ROLLBACK_0109_DDL};
    downgrade_ledger_system(store).await;
    let rows: i64 = sqlx::query_scalar(ROLLBACK_0109_CHECK)
        .fetch_one(&store.pool)
        .await
        .unwrap();
    assert_eq!(rows, 0, "historical fixture must not erase ledger rows");
    sqlx::raw_sql(ROLLBACK_0109_DDL)
        .execute(&store.pool)
        .await
        .unwrap();
}

/// Migration 107 down: drop the remembered browser devices, only while the
/// historical fixture has none (auth_sessions itself is unchanged by 107).
/// Migrations 110, 109 and then 108 are undone first.
pub(crate) async fn downgrade_browser_devices(store: &Store) {
    use crate::browser_devices::{ROLLBACK_0107_CHECK, ROLLBACK_0107_DDL};
    use crate::push_subscriptions::{ROLLBACK_0108_CHECK, ROLLBACK_0108_DDL};
    downgrade_task_ledger(store).await;
    // Then migration 0108 (push subscriptions).
    let subscriptions: i64 = sqlx::query_scalar(ROLLBACK_0108_CHECK)
        .fetch_one(&store.pool)
        .await
        .unwrap();
    assert_eq!(
        subscriptions, 0,
        "historical fixture must not erase push subscriptions"
    );
    sqlx::raw_sql(ROLLBACK_0108_DDL)
        .execute(&store.pool)
        .await
        .unwrap();
    let devices: i64 = sqlx::query_scalar(ROLLBACK_0107_CHECK)
        .fetch_one(&store.pool)
        .await
        .unwrap();
    assert_eq!(
        devices, 0,
        "historical fixture must not erase browser devices"
    );
    sqlx::raw_sql(ROLLBACK_0107_DDL)
        .execute(&store.pool)
        .await
        .unwrap();
}
