//! Historical fixtures may remove only empty scan-action data.
use crate::Store;

#[path = "credential_migration_fixture.rs"]
mod credentials;

/// One complete statement of a migration, from `start` to its `;`.
fn statement<'a>(sql: &'a str, start: &str) -> &'a str {
    let from = sql.find(start).unwrap();
    &sql[from..from + sql[from..].find(";\n").unwrap() + 1]
}

/// Migrations 111 and 110 down for a historical fixture without chat source
/// markers, ledger waits, dependencies or system continuations.
pub(crate) async fn downgrade_ledger_system(store: &Store) {
    use crate::ledger::{
        ROLLBACK_0110_CHECK, ROLLBACK_0110_DDL, ROLLBACK_0111_CHECK, ROLLBACK_0111_DDL,
    };
    let marked: i64 = sqlx::query_scalar(ROLLBACK_0111_CHECK)
        .fetch_one(&store.pool)
        .await
        .unwrap();
    assert_eq!(
        marked, 0,
        "historical fixture must not erase owner input source"
    );
    sqlx::raw_sql(ROLLBACK_0111_DDL)
        .execute(&store.pool)
        .await
        .unwrap();
    let rows: i64 = sqlx::query_scalar(ROLLBACK_0110_CHECK)
        .fetch_one(&store.pool)
        .await
        .unwrap();
    assert_eq!(rows, 0, "historical fixture must not erase ledger waits");
    sqlx::raw_sql(ROLLBACK_0110_DDL)
        .execute(&store.pool)
        .await
        .unwrap();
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

/// Restore the schema-103 indexes, view and tables. The historical fixture
/// must have neither attributed post effort nor desktop reservations.
/// Migration 107 is undone first.
pub(crate) async fn downgrade_desk_reservations(store: &Store) {
    downgrade_browser_devices(store).await;
    let attributed_posts: i64 = sqlx::query_scalar(
        "SELECT (SELECT count(*) FROM conversation_posts WHERE reasoning_effort IS NOT NULL)
              + (SELECT count(*) FROM production_run_models WHERE reasoning_effort IS NOT NULL)",
    )
    .fetch_one(&store.pool)
    .await
    .unwrap();
    assert_eq!(
        attributed_posts, 0,
        "historical fixture must not erase recorded reasoning effort"
    );
    let reservations: i64 = sqlx::query_scalar("SELECT count(*) FROM desktop_reservations")
        .fetch_one(&store.pool)
        .await
        .unwrap();
    assert_eq!(
        reservations, 0,
        "historical fixture must not erase desk reservations"
    );
    let retirement = include_str!("../../../../migrations/0070_owner_input_retirement.sql");
    let mut tx = store.pool.begin().await.unwrap();
    sqlx::raw_sql(&format!(
        "DROP VIEW ordinary_input_holds;
         {}
         DROP INDEX production_runs_pending_acceptance;
         DROP INDEX execution_window_inputs_window_message;
         DROP INDEX reasoning_inbox_active_sequence;
         ALTER TABLE conversation_posts DROP COLUMN reasoning_effort;
         ALTER TABLE production_run_models DROP COLUMN reasoning_effort;
         DROP TABLE desktop_reservations;
         DELETE FROM _sqlx_migrations WHERE version IN (104,105,106);",
        statement(retirement, "CREATE VIEW ordinary_input_holds AS"),
    ))
    .execute(&mut *tx)
    .await
    .unwrap();
    tx.commit().await.unwrap();
}

/// Migration 103 down (after 104): the same copy-out, recreate and copy-back as 0103,
/// with the schema-102 definitions (0054, 0052 and 0055 as stored after their
/// rebuilds), keeping every row and rowid. Only while no decision names the
/// server, which the older actor CHECKs refuse.
pub(crate) async fn downgrade_server_actor(store: &Store) {
    downgrade_desk_reservations(store).await;
    let server: i64 = sqlx::query_scalar(
        "SELECT (SELECT count(*) FROM execution_window_reconciliations WHERE actor='server')
          +(SELECT count(*) FROM execution_window_open_failures WHERE actor='server')
          +(SELECT count(*) FROM production_run_lapses WHERE actor='server')",
    )
    .fetch_one(&store.pool)
    .await
    .unwrap();
    assert_eq!(
        server, 0,
        "historical fixture must not rewrite a server decision"
    );
    let v103 = include_str!("../../../../migrations/0103_server_reconciliation_actor.sql");
    let v52 = include_str!("../../../../migrations/0052_stranded_window_failures.sql");
    let v54 = include_str!("../../../../migrations/0054_lapsed_runs.sql");
    let v55 = include_str!("../../../../migrations/0055_generalized_settlement.sql");
    let down = v103
        .replace(
            statement(v103, "CREATE TABLE execution_window_reconciliations ("),
            &statement(v54, "CREATE TABLE execution_window_reconciliations_new (").replace(
                "execution_window_reconciliations_new",
                "\"execution_window_reconciliations\"",
            ),
        )
        .replace(
            statement(v103, "CREATE TABLE execution_window_open_failures ("),
            statement(v52, "CREATE TABLE execution_window_open_failures ("),
        )
        .replace(
            statement(v103, "CREATE TABLE production_run_lapses ("),
            &statement(v55, "CREATE TABLE production_run_lapses_new (")
                .replace("production_run_lapses_new", "\"production_run_lapses\""),
        );
    assert_ne!(down, v103);
    let mut tx = store.pool.begin().await.unwrap();
    sqlx::raw_sql(&down).execute(&mut *tx).await.unwrap();
    sqlx::query("DELETE FROM _sqlx_migrations WHERE version=103")
        .execute(&mut *tx)
        .await
        .unwrap();
    tx.commit().await.unwrap();
}

/// Migration 102 down: rebuild `production_payloads` with its 0014 definition
/// (8 KiB bound) and its 0059 index, keeping every row and rowid. Only while
/// every stored text fits the old bound, so no reply is cut. Migrations 104
/// and 103 are undone first.
pub(crate) async fn downgrade_payload_bound(store: &Store) {
    downgrade_server_actor(store).await;
    let long: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM production_payloads WHERE length(CAST(text AS BLOB))>8192",
    )
    .fetch_one(&store.pool)
    .await
    .unwrap();
    assert_eq!(long, 0, "historical fixture must not cut a stored reply");
    let original = include_str!("../../../../migrations/0014_production_payloads.sql");
    let start = original.find("CREATE TABLE production_payloads (").unwrap();
    let end = start + original[start..].find(";\n").unwrap() + 1;
    sqlx::raw_sql(&format!(
        "ALTER TABLE production_payloads RENAME TO production_payloads_32k;
         {}
         INSERT INTO production_payloads(rowid,id,event_id,owner_id,conversation_id,run_id,text)
          SELECT rowid,id,event_id,owner_id,conversation_id,run_id,text FROM production_payloads_32k;
         DROP TABLE production_payloads_32k;
         CREATE INDEX production_payloads_run ON production_payloads(run_id,owner_id);
         DELETE FROM _sqlx_migrations WHERE version=102;",
        &original[start..end]
    ))
    .execute(&store.pool)
    .await
    .unwrap();
}

pub(crate) async fn downgrade_empty(store: &Store) {
    downgrade_payload_bound(store).await;
    // Migration 101 down: only with no recorded instruction update.
    let updates: i64 = sqlx::query_scalar("SELECT count(*) FROM agent_timer_instruction_updates")
        .fetch_one(&store.pool)
        .await
        .unwrap();
    assert_eq!(
        updates, 0,
        "historical fixture must not erase timer instruction updates"
    );
    sqlx::raw_sql(
        "DROP TABLE agent_timer_instruction_updates;
         DELETE FROM _sqlx_migrations WHERE version=101;",
    )
    .execute(&store.pool)
    .await
    .unwrap();
    // Migration 100 down: only the owner's desk sharing switch; a historical
    // fixture never sets it, so dropping it loses no owner decision.
    let sharing: i64 = sqlx::query_scalar("SELECT count(*) FROM desktop_sharing")
        .fetch_one(&store.pool)
        .await
        .unwrap();
    assert_eq!(sharing, 0, "historical fixture must not erase desk sharing");
    sqlx::raw_sql(
        "DROP TABLE desktop_sharing;
         DELETE FROM _sqlx_migrations WHERE version=100;",
    )
    .execute(&store.pool)
    .await
    .unwrap();
    // Migration 99 down: only empty vault tables, so no credential is lost.
    let vault: i64 = sqlx::query_scalar(
        "SELECT (SELECT count(*) FROM vault_items)+(SELECT count(*) FROM vault_import_sources)+(SELECT count(*) FROM vault_audit)",
    )
    .fetch_one(&store.pool)
    .await
    .unwrap();
    assert_eq!(vault, 0, "historical fixture must not erase vault items");
    sqlx::raw_sql(
        "DROP TABLE vault_audit; DROP TABLE vault_import_sources;
         DROP TABLE vault_thread_grants; DROP TABLE vault_items;
         DELETE FROM _sqlx_migrations WHERE version=99;",
    )
    .execute(&store.pool)
    .await
    .unwrap();
    // Migration 98 down: only empty local folder tables (no grant, tab or
    // request is lost).
    let local: i64 = sqlx::query_scalar(
        "SELECT (SELECT count(*) FROM local_file_grants)+(SELECT count(*) FROM local_file_connections)+(SELECT count(*) FROM local_file_requests)",
    )
    .fetch_one(&store.pool)
    .await
    .unwrap();
    assert_eq!(
        local, 0,
        "historical fixture must not erase local file requests"
    );
    sqlx::raw_sql(
        "DROP TABLE local_file_requests;
         DROP TABLE local_file_connections;
         DROP TABLE local_file_grants;
         DELETE FROM _sqlx_migrations WHERE version=98;",
    )
    .execute(&store.pool)
    .await
    .unwrap();
    // Migration 97 down: only an empty link table, so no message is lost.
    let retries: i64 = sqlx::query_scalar("SELECT count(*) FROM message_retries")
        .fetch_one(&store.pool)
        .await
        .unwrap();
    assert_eq!(retries, 0, "historical fixture must not erase retry links");
    sqlx::raw_sql(
        "DROP TABLE message_retries;
         DELETE FROM _sqlx_migrations WHERE version=97;",
    )
    .execute(&store.pool)
    .await
    .unwrap();
    // Migration 96 down: only an empty audit table, so no owner change is lost.
    let revisions: i64 = sqlx::query_scalar("SELECT count(*) FROM message_revisions")
        .fetch_one(&store.pool)
        .await
        .unwrap();
    assert_eq!(revisions, 0, "historical fixture must not erase revisions");
    sqlx::raw_sql(
        "DROP TABLE message_revisions;
         DELETE FROM _sqlx_migrations WHERE version=96;",
    )
    .execute(&store.pool)
    .await
    .unwrap();
    // Migration 95 down: remove the derived lookup indexes and their ledger
    // entry together. Every older fixture must remain an exact schema prefix.
    sqlx::raw_sql(
        "DROP INDEX production_runs_context_lookup;
         DROP INDEX production_runs_session_generation;
         DELETE FROM _sqlx_migrations WHERE version=95;",
    )
    .execute(&store.pool)
    .await
    .unwrap();
    // Migration 94 down: the enable floor is a derived bound, safe to drop.
    sqlx::raw_sql(
        "ALTER TABLE dormant_timers DROP COLUMN enable_floor_ms;
         DELETE FROM _sqlx_migrations WHERE version=94;",
    )
    .execute(&store.pool)
    .await
    .unwrap();
    credentials::downgrade_empty(store).await;
    let mut tx = store.pool.begin().await.unwrap();
    // Migration 85 down: only with no per-conversation agent timer limit.
    let limits: i64 = sqlx::query_scalar("SELECT count(*) FROM agent_timer_limits")
        .fetch_one(&mut *tx)
        .await
        .unwrap();
    assert_eq!(limits, 0, "historical fixture must not erase timer limits");
    sqlx::raw_sql("DROP TABLE agent_timer_limits; DELETE FROM _sqlx_migrations WHERE version=85;")
        .execute(&mut *tx)
        .await
        .unwrap();
    // Migration 84 down: only with no withdrawn slot proposal; the 0055
    // terminal evidence view comes back unchanged.
    let withdrawn: i64 =
        sqlx::query_scalar("SELECT count(*) FROM production_parallel_deep_withdrawals")
            .fetch_one(&mut *tx)
            .await
            .unwrap();
    assert_eq!(
        withdrawn, 0,
        "historical fixture must not erase withdrawals"
    );
    let settlement = include_str!("../../../../migrations/0055_generalized_settlement.sql");
    let start = settlement
        .find("CREATE VIEW production_terminal_evidence AS")
        .unwrap();
    let end = start + settlement[start..].find(";\n").unwrap() + 1;
    sqlx::raw_sql(&format!(
        "DROP TABLE production_parallel_deep_withdrawals; DROP VIEW production_terminal_evidence; {}",
        &settlement[start..end]
    ))
    .execute(&mut *tx)
    .await
    .unwrap();
    sqlx::query("DELETE FROM _sqlx_migrations WHERE version=84")
        .execute(&mut *tx)
        .await
        .unwrap();
    // Migration 83 down: only with no parallel Deep run, deferral or note.
    let runs: i64 = sqlx::query_scalar(
        "SELECT (SELECT count(*) FROM production_runs WHERE deep_slot>0)+(SELECT count(*) FROM production_parallel_deep_deferrals)+(SELECT count(*) FROM production_parallel_deep_notes)",
    )
    .fetch_one(&mut *tx)
    .await
    .unwrap();
    assert_eq!(
        runs, 0,
        "historical fixture must not erase parallel Deep runs"
    );
    sqlx::raw_sql("DROP TABLE production_parallel_deep_notes; DROP TABLE production_parallel_deep_deferrals; DROP INDEX production_parallel_deep_claim; DROP INDEX production_deep_claim; ALTER TABLE production_runs DROP COLUMN deep_slot; CREATE UNIQUE INDEX production_deep_claim ON production_runs(conversation_id,scope_sequence) WHERE role='deep';")
        .execute(&mut *tx)
        .await
        .unwrap();
    sqlx::query("DELETE FROM _sqlx_migrations WHERE version=83")
        .execute(&mut *tx)
        .await
        .unwrap();
    // Migration 82 down: only with no live parallel Deep slot and the switch
    // off everywhere, restore the 80 canonical index and drop the columns.
    let slots: i64 = sqlx::query_scalar(
        "SELECT (SELECT count(*) FROM session_bindings WHERE deep_slot>0 AND state!='retired')+(SELECT count(*) FROM conversation_settings WHERE parallel_deep!=0)",
    )
    .fetch_one(&mut *tx)
    .await
    .unwrap();
    assert_eq!(
        slots, 0,
        "historical fixture must not erase parallel Deep slots or the switch"
    );
    sqlx::raw_sql("DROP TABLE production_parallel_deep_slots; ALTER TABLE conversation_settings DROP COLUMN parallel_deep; DROP INDEX canonical_role; ALTER TABLE session_bindings DROP COLUMN deep_slot; CREATE UNIQUE INDEX canonical_role ON session_bindings(owner_id, conversation_id, role, fast_slot)\n WHERE role IN ('fast','deep') AND state <> 'retired';")
        .execute(&mut *tx)
        .await
        .unwrap();
    sqlx::query("DELETE FROM _sqlx_migrations WHERE version=82")
        .execute(&mut *tx)
        .await
        .unwrap();
    // Migration 81 down: the Deep grouping switch is a preference only.
    sqlx::raw_sql("ALTER TABLE conversation_settings DROP COLUMN deep_grouping;")
        .execute(&mut *tx)
        .await
        .unwrap();
    sqlx::query("DELETE FROM _sqlx_migrations WHERE version=81")
        .execute(&mut *tx)
        .await
        .unwrap();
    // Migration 80 down: only with no live auxiliary Fast slot, restore the
    // single canonical Fast/Deep index and drop the slot column.
    let slots: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM session_bindings WHERE fast_slot>0 AND state!='retired'",
    )
    .fetch_one(&mut *tx)
    .await
    .unwrap();
    assert_eq!(
        slots, 0,
        "historical fixture must not erase live Fast slots"
    );
    sqlx::raw_sql("ALTER TABLE conversation_fast_settings DROP COLUMN parallel_replies; DROP INDEX canonical_role; ALTER TABLE session_bindings DROP COLUMN fast_slot; CREATE UNIQUE INDEX canonical_role ON session_bindings(owner_id, conversation_id, role)\n WHERE role IN ('fast','deep') AND state <> 'retired';")
        .execute(&mut *tx)
        .await
        .unwrap();
    sqlx::query("DELETE FROM _sqlx_migrations WHERE version=80")
        .execute(&mut *tx)
        .await
        .unwrap();
    // Migration 79 down: only empty agent-timer tables.
    for table in ["agent_timer_audit", "agent_timers", "agent_timer_grants"] {
        let count: i64 = sqlx::query_scalar(&format!("SELECT count(*) FROM {table}"))
            .fetch_one(&mut *tx)
            .await
            .unwrap();
        assert_eq!(count, 0, "historical fixture must not erase agent timers");
        sqlx::query(&format!("DROP TABLE {table}"))
            .execute(&mut *tx)
            .await
            .unwrap();
    }
    sqlx::query("DELETE FROM _sqlx_migrations WHERE version=79")
        .execute(&mut *tx)
        .await
        .unwrap();
    for table in [
        "message_authors",
        "thread_ask_audit",
        "thread_asks",
        "thread_ask_grants",
    ] {
        let count: i64 = sqlx::query_scalar(&format!("SELECT count(*) FROM {table}"))
            .fetch_one(&mut *tx)
            .await
            .unwrap();
        assert_eq!(count, 0, "historical fixture must not erase thread asks");
        sqlx::query(&format!("DROP TABLE {table}"))
            .execute(&mut *tx)
            .await
            .unwrap();
    }
    sqlx::query("DELETE FROM _sqlx_migrations WHERE version=78")
        .execute(&mut *tx)
        .await
        .unwrap();
    for table in ["production_fast_digests", "production_fast_continuity"] {
        let count: i64 = sqlx::query_scalar(&format!("SELECT count(*) FROM {table}"))
            .fetch_one(&mut *tx)
            .await
            .unwrap();
        assert_eq!(
            count, 0,
            "historical fixture must not erase Fast continuity"
        );
        sqlx::query(&format!("DROP TABLE {table}"))
            .execute(&mut *tx)
            .await
            .unwrap();
    }
    sqlx::query("DELETE FROM _sqlx_migrations WHERE version=77")
        .execute(&mut *tx)
        .await
        .unwrap();
    let fast_settings: i64 = sqlx::query_scalar("SELECT count(*) FROM conversation_fast_settings")
        .fetch_one(&mut *tx)
        .await
        .unwrap();
    assert_eq!(
        fast_settings, 0,
        "historical fixtures must not erase Fast preferences"
    );
    sqlx::query("DROP TABLE conversation_fast_settings")
        .execute(&mut *tx)
        .await
        .unwrap();
    sqlx::query("DELETE FROM _sqlx_migrations WHERE version=76")
        .execute(&mut *tx)
        .await
        .unwrap();
    let tables = [
        "tracker_discovery_receipts",
        "tracker_automation_decisions",
        "tracker_automation_settings",
        "tracker_local_sources",
        "tracker_check_cancellations",
        "tracker_manual_checks",
        "tracker_action_digests",
        "tracker_scan_receipts",
        "tracker_scan_attempts",
        "tracker_scan_authorities",
        "tracker_source_selections",
    ];
    for table in tables {
        let count: i64 = sqlx::query_scalar(&format!("SELECT count(*) FROM {table}"))
            .fetch_one(&mut *tx)
            .await
            .unwrap();
        assert_eq!(
            count, 0,
            "historical fixtures must not erase scan decisions: {table}"
        );
    }
    for trigger in [
        "instruction_refuses_tracker_scan",
        "ordinary_input_refuses_tracker_scan",
    ] {
        sqlx::query(&format!("DROP TRIGGER {trigger}"))
            .execute(&mut *tx)
            .await
            .unwrap();
    }
    for table in tables {
        sqlx::query(&format!("DROP TABLE {table}"))
            .execute(&mut *tx)
            .await
            .unwrap();
    }
    sqlx::query("DROP INDEX tracker_timer_guard_scope")
        .execute(&mut *tx)
        .await
        .unwrap();
    sqlx::query("DROP INDEX tracker_canonical_claim_scope")
        .execute(&mut *tx)
        .await
        .unwrap();
    sqlx::query("DELETE FROM _sqlx_migrations WHERE version=75")
        .execute(&mut *tx)
        .await
        .unwrap();
    tx.commit().await.unwrap();
}
