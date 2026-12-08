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
    assert_eq!(detail.continuations[0].state, ContinuationState::Pending);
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
async fn the_0109_down_step_refuses_ledger_rows_and_round_trips_when_empty() {
    // With a ledger row the check refuses (nothing is dropped).
    let lab = Lab::new().await;
    let found: i64 = sqlx::query_scalar(ROLLBACK_0109_CHECK)
        .fetch_one(&lab.store().pool)
        .await
        .unwrap();
    assert_eq!(found, 1, "the enrollment");
    lab.finish().await;
    // Empty: the DDL drops exactly 0109, and a reopen applies it again.
    let case = LedgerCase::new().await;
    let migrator = sqlx::migrate!("./migrations");
    let known = migrator.iter().count() as i64;
    let below = migrator
        .iter()
        .map(|m| m.version)
        .filter(|v| *v < 109)
        .max()
        .unwrap();
    assert_eq!(versions(case.store()).await, (known, 1, 109));
    let mut tx = case
        .store()
        .pool
        .begin_with("BEGIN IMMEDIATE")
        .await
        .unwrap();
    let found: i64 = sqlx::query_scalar(ROLLBACK_0109_CHECK)
        .fetch_one(&mut *tx)
        .await
        .unwrap();
    assert_eq!(found, 0);
    sqlx::raw_sql(ROLLBACK_0109_DDL)
        .execute(&mut *tx)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    let left: i64 =
        sqlx::query_scalar("SELECT count(*) FROM sqlite_master WHERE name LIKE 'ledger_%'")
            .fetch_one(&case.store().pool)
            .await
            .unwrap();
    assert_eq!(left, 0);
    assert_eq!(versions(case.store()).await, (known - 1, 1, below));
    case.store().close().await;
    let reopened = Store::open(&case.database()).await.unwrap();
    assert_eq!(versions(&reopened).await, (known, 1, 109));
    let tables: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM sqlite_master WHERE type='table' AND name LIKE 'ledger_%'",
    )
    .fetch_one(&reopened.pool)
    .await
    .unwrap();
    assert_eq!(tables, 10);
    let conversation = case.home().clone();
    assert!(reopened
        .ledger_enroll(case.browser(), case.owner(), &conversation, true)
        .await
        .unwrap());
    reopened.close().await;
    case.finish().await;
}
