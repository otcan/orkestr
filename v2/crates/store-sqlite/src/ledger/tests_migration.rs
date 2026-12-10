//! Durability: a restart keeps state and receipts; responses, events and
//! receipts are immutable; the 0109 down-step round-trips.
use super::tests_fixture::*;
use super::*;
use crate::production_runtime::ledger_fixture::LedgerCase;

#[tokio::test]
async fn a_restart_keeps_state_and_replays_the_original_receipt() {
    let lab = Lab::new().await;
    let task = lab.task("report").await;
    let r = lab.open("ask-1", ask("address", Some(task))).await;
    let answer = env("w1", respond(r.id, 1, text("Main street 1")));
    let first = lab
        .store()
        .ledger_owner_command(lab.case.browser(), lab.case.owner(), &answer)
        .await
        .unwrap();
    lab.store().close().await;
    let reopened = Store::open(&lab.case.database()).await.unwrap();
    let replay = reopened
        .ledger_owner_command(lab.case.browser(), lab.case.owner(), &answer)
        .await
        .unwrap();
    assert!(replay.duplicate);
    assert_eq!(
        LedgerReceipt {
            duplicate: false,
            ..replay
        },
        first
    );
    let detail = reopened
        .ledger_task_detail(lab.case.browser(), lab.case.owner(), &task)
        .await
        .unwrap();
    assert_eq!(detail.requests[0].state, RequestState::Satisfied);
    assert_eq!(detail.responses.len(), 1);
    assert_eq!(detail.continuations.len(), 1);
    assert_eq!(detail.continuations[0].state, ContinuationState::Queued);
    // The agent's earlier command replays too (its turn is still running).
    let created = reopened
        .ledger_agent_command(
            &lab.grant,
            &lab.c,
            &env("create-report", LedgerCommand::TaskCreate(create("report"))),
        )
        .await
        .unwrap();
    assert!(created.duplicate && created.applied);
    reopened.close().await;
    lab.finish().await;
}

#[tokio::test]
async fn responses_events_and_receipts_are_immutable() {
    let lab = Lab::new().await;
    let task = lab.task("report").await;
    let r = lab.open("ask-1", ask("address", Some(task))).await;
    lab.owner("w1", respond(r.id, 1, text("Main street 1")))
        .await
        .unwrap();
    for statement in [
        "UPDATE ledger_responses SET validation='stale'",
        "DELETE FROM ledger_responses",
        "UPDATE ledger_events SET event='task.completed'",
        "DELETE FROM ledger_events",
        "UPDATE ledger_command_receipts SET digest=digest",
    ] {
        assert!(
            sqlx::query(statement)
                .execute(&lab.store().pool)
                .await
                .is_err(),
            "{statement}"
        );
    }
    assert_eq!(lab.count("SELECT count(*) FROM ledger_responses").await, 1);
    lab.finish().await;
}

async fn versions(store: &Store) -> (i64, i64, i64) {
    sqlx::query_as("SELECT count(*), min(version), max(version) FROM _sqlx_migrations")
        .fetch_one(&store.pool)
        .await
        .unwrap()
}

#[tokio::test]
async fn cut_retry_migration_upgrades_the_coordinator_schema() {
    use sha2::{Digest, Sha384};

    let case = LedgerCase::new().await;
    let mut tx = case
        .store()
        .pool
        .begin_with("BEGIN IMMEDIATE")
        .await
        .unwrap();
    downgrade_task_center_fields(&mut tx).await;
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
    tx.commit().await.unwrap();
    assert_eq!(versions(case.store()).await, (112, 1, 112));
    case.store().close().await;

    let reopened = Store::open(&case.database()).await.unwrap();
    let recorded: Vec<(i64, Vec<u8>)> = sqlx::query_as(
        "SELECT version, checksum FROM _sqlx_migrations WHERE version BETWEEN 112 AND 113 ORDER BY version",
    )
    .fetch_all(&reopened.pool)
    .await
    .unwrap();
    let coordinator = include_bytes!("../../migrations/0112_ledger_coordinator.sql");
    let cut_retry = include_bytes!("../../migrations/0113_cut_retry_disposition.sql");
    assert_eq!(
        recorded,
        vec![
            (112, Sha384::digest(coordinator).to_vec()),
            (113, Sha384::digest(cut_retry).to_vec()),
        ]
    );
    let rows: i64 = sqlx::query_scalar("SELECT count(*) FROM cut_timer_retry_dispositions")
        .fetch_one(&reopened.pool)
        .await
        .unwrap();
    assert_eq!(rows, 0);
    reopened.close().await;
    case.finish().await;
}

#[tokio::test]
async fn the_0109_down_step_refuses_ledger_rows_and_round_trips_when_empty() {
    // With a ledger row the check refuses (nothing is dropped).
    let lab = Lab::new().await;
    let found: i64 = sqlx::query_scalar(ROLLBACK_0109_CHECK)
        .fetch_one(&lab.store().pool)
        .await
        .unwrap();
    assert_eq!(found, 1, "the enrollment");
    lab.finish().await;
    // Empty: the DDL restores schema 108, and a reopen reapplies the migrations.
    let case = LedgerCase::new().await;
    let migrator = sqlx::migrate!("./migrations");
    let known = migrator.iter().count() as i64;
    let latest = migrator.iter().map(|m| m.version).max().unwrap();
    assert_eq!(versions(case.store()).await, (known, 1, latest));
    let mut tx = case
        .store()
        .pool
        .begin_with("BEGIN IMMEDIATE")
        .await
        .unwrap();
    downgrade_task_center_fields(&mut tx).await;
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
    for (check, ddl) in [
        (ROLLBACK_0112_CHECK, ROLLBACK_0112_DDL),
        (ROLLBACK_0111_CHECK, ROLLBACK_0111_DDL),
        (ROLLBACK_0110_CHECK, ROLLBACK_0110_DDL),
        (ROLLBACK_0109_CHECK, ROLLBACK_0109_DDL),
    ] {
        let found: i64 = sqlx::query_scalar(check).fetch_one(&mut *tx).await.unwrap();
        assert_eq!(found, 0);
        sqlx::raw_sql(ddl).execute(&mut *tx).await.unwrap();
    }
    tx.commit().await.unwrap();
    let left: i64 =
        sqlx::query_scalar("SELECT count(*) FROM sqlite_master WHERE name LIKE 'ledger_%'")
            .fetch_one(&case.store().pool)
            .await
            .unwrap();
    assert_eq!(left, 0);
    assert_eq!(versions(case.store()).await, (108, 1, 108));
    case.store().close().await;
    let reopened = Store::open(&case.database()).await.unwrap();
    assert_eq!(versions(&reopened).await, (known, 1, latest));
    let tables: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM sqlite_master WHERE type='table' AND name LIKE 'ledger_%'",
    )
    .fetch_one(&reopened.pool)
    .await
    .unwrap();
    assert_eq!(tables, 22);
    let conversation = case.home().clone();
    assert!(reopened
        .ledger_enroll(case.browser(), case.owner(), &conversation, true)
        .await
        .unwrap());
    reopened.close().await;
    case.finish().await;
}

#[tokio::test]
async fn the_0110_down_step_refuses_wait_rows_and_leaves_0109_intact() {
    let lab = Lab::new().await;
    let task = lab.task("report").await;
    lab.agent("wait-1", wait(task, lab_now() + 3_600_000))
        .await
        .unwrap();
    let found: i64 = sqlx::query_scalar(ROLLBACK_0110_CHECK)
        .fetch_one(&lab.store().pool)
        .await
        .unwrap();
    assert_eq!(found, 2, "the wait and its scheduled continuation");
    lab.finish().await;
    let case = LedgerCase::new().await;
    let mut tx = case
        .store()
        .pool
        .begin_with("BEGIN IMMEDIATE")
        .await
        .unwrap();
    let found: i64 = sqlx::query_scalar(ROLLBACK_0110_CHECK)
        .fetch_one(&mut *tx)
        .await
        .unwrap();
    assert_eq!(found, 0);
    downgrade_task_center_fields(&mut tx).await;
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
    for (check, ddl) in [
        (ROLLBACK_0112_CHECK, ROLLBACK_0112_DDL),
        (ROLLBACK_0111_CHECK, ROLLBACK_0111_DDL),
    ] {
        let marked: i64 = sqlx::query_scalar(check).fetch_one(&mut *tx).await.unwrap();
        assert_eq!(marked, 0);
        sqlx::raw_sql(ddl).execute(&mut *tx).await.unwrap();
    }
    sqlx::raw_sql(ROLLBACK_0110_DDL)
        .execute(&mut *tx)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    let versions_after_rollback: (bool, bool) = sqlx::query_as(
        "SELECT EXISTS(SELECT 1 FROM _sqlx_migrations WHERE version=109), EXISTS(SELECT 1 FROM _sqlx_migrations WHERE version=110)",
    ).fetch_one(&case.store().pool).await.unwrap();
    assert_eq!(versions_after_rollback, (true, false));
    let tables: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM sqlite_master WHERE type='table' AND name LIKE 'ledger_%'",
    )
    .fetch_one(&case.store().pool)
    .await
    .unwrap();
    assert_eq!(tables, 10);
    case.store().close().await;
    let reopened = Store::open(&case.database()).await.unwrap();
    let reapplied: bool =
        sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM _sqlx_migrations WHERE version=110)")
            .fetch_one(&reopened.pool)
            .await
            .unwrap();
    assert!(reapplied);
    reopened.close().await;
    case.finish().await;
}

#[tokio::test]
async fn the_0112_down_step_preserves_scoped_credentials() {
    let case = LedgerCase::new().await;
    let token = format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple());
    assert!(case
        .store()
        .create_scoped_service_credential(
            case.browser(),
            "synthetic-hash",
            "synthetic coordinator",
            &token,
            Some(case.home()),
        )
        .await
        .unwrap()
        .is_some());
    let marked: i64 = sqlx::query_scalar(ROLLBACK_0112_CHECK)
        .fetch_one(&case.store().pool)
        .await
        .unwrap();
    assert_eq!(
        marked, 1,
        "the scoped credential requires a migration-aware release"
    );
    case.finish().await;
}

#[tokio::test]
async fn task_center_fields_inverse_preserves_legacy_rows_and_refuses_used_state() {
    let lab = Lab::new().await;
    let id = lab.task("legacy").await;
    let before = lab.detail(id).await.task;
    let mut tx = lab
        .store()
        .pool
        .begin_with("BEGIN IMMEDIATE")
        .await
        .unwrap();
    downgrade_task_center_fields(&mut tx).await;
    tx.commit().await.unwrap();

    let migrated = Store::open(&lab.case.database()).await.unwrap();
    let subject = WorkSubject::Task { id };
    let detail = migrated
        .task_center_work(lab.case.browser(), lab.case.owner(), subject)
        .await
        .unwrap();
    assert_eq!(detail.fields, WorkFields::default());
    assert_eq!(detail.dependencies.blockers, BlockerKnowledge::Unknown);
    assert_eq!(
        migrated
            .ledger_task_detail(lab.case.browser(), lab.case.owner(), &id)
            .await
            .unwrap()
            .task,
        before
    );
    migrated.close().await;

    let command = LedgerCommand::WorkFieldsUpdate(WorkFieldsUpdate {
        subject,
        expected_revision: 1,
        responsible: None,
        next_check: None,
        goal: None,
        wait: Some(RecordedWait::Unknown),
    });
    // Even a no-op receipt is durable and must survive an inverse attempt.
    assert!(!lab.owner("new-noop", command).await.unwrap().applied);
    let mut tx = lab
        .store()
        .pool
        .begin_with("BEGIN IMMEDIATE")
        .await
        .unwrap();
    let rows: i64 = sqlx::query_scalar(ROLLBACK_0116_CHECK)
        .fetch_one(&mut *tx)
        .await
        .unwrap();
    assert_eq!(rows, 1);
    tx.rollback().await.unwrap();
    lab.finish().await;
}
