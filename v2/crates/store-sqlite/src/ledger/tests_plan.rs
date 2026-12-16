use super::tests_fixture::*;
use super::*;
use crate::production_runtime::ledger_fixture::LedgerCase;
use orkestr_v2_contracts::InputAuthor;
use sha2::{Digest, Sha384};

#[tokio::test]
async fn run_plan_appears_after_link_and_never_uses_an_older_or_foreign_plan() {
    let lab = Lab::new().await;
    lab.case
        .observe_plan(
            &lab.c,
            1,
            &[LedgerAgentPlanItem {
                text: "Draft summary".into(),
                status: LedgerAgentPlanStatus::Pending,
            }],
        )
        .await;
    assert_eq!(lab.count("SELECT count(*) FROM ledger_task_runs").await, 0);
    let task = lab.task("planned").await;
    let detail = serde_json::to_value(lab.detail(task).await).unwrap();
    assert_eq!(
        detail["agent_plan"]["items"],
        serde_json::json!([{"text": "Draft summary", "status": "pending"}])
    );
    assert_eq!(detail["agent_plan"]["provider"], "codex");
    assert!(detail["agent_plan"]["updated_ms"].as_i64().unwrap() > 0);
    assert_eq!(lab.count(ROLLBACK_0128_CHECK).await, 1);

    let foreign = OwnerId(Uuid::new_v4());
    let mut conn = lab.store().pool.acquire().await.unwrap();
    // The setup endpoint is a singleton. Exercise owner isolation independently.
    sqlx::raw_sql("PRAGMA ignore_check_constraints=ON")
        .execute(&mut *conn)
        .await
        .unwrap();
    sqlx::query("INSERT INTO owners(id,username,password_hash,singleton) VALUES(?,'synthetic-other-owner','synthetic-hash',2)")
        .bind(foreign.to_string()).execute(&mut *conn).await.unwrap();
    sqlx::raw_sql("PRAGMA ignore_check_constraints=OFF")
        .execute(&mut *conn)
        .await
        .unwrap();
    drop(conn);
    lab.store()
        .save_session("browser:foreign", &foreign)
        .await
        .unwrap();
    assert_eq!(
        lab.store()
            .ledger_task_detail("browser:foreign", &foreign, &task)
            .await,
        Err(ResourceError::NotFound)
    );
    assert_eq!(
        lab.store()
            .ledger_task_detail("browser:foreign", lab.case.owner(), &task)
            .await,
        Err(ResourceError::Unauthorized)
    );

    lab.case
        .message(
            &lab.c,
            "turn-2",
            "Synthetic input",
            Some(InputAuthor::Owner),
            true,
        )
        .await;
    lab.case.next_turn(&lab.c, "turn-2").await;
    let (run, _) = lab.case.running_run(&lab.c).await;
    // With equal link clocks, the last inserted link is the latest run.
    sqlx::query(
        "INSERT INTO ledger_task_runs(task_id,owner_id,run_id,linked_ms)
                  SELECT task_id,owner_id,?,linked_ms FROM ledger_task_runs WHERE task_id=?",
    )
    .bind(run.to_string())
    .bind(task.to_string())
    .execute(&lab.store().pool)
    .await
    .unwrap();
    let detail = serde_json::to_value(lab.detail(task).await).unwrap();
    assert!(detail.get("agent_plan").is_none());
    lab.case.observe_plan(&lab.c, 1, &[]).await;
    assert!(lab.detail(task).await.agent_plan.unwrap().items.is_empty());
    lab.finish().await;
}

#[tokio::test]
async fn newest_linked_run_of_another_conversation_cannot_supply_a_plan() {
    let lab = Lab::new().await;
    let task = lab.task("scoped-plan").await;
    lab.case.observe_plan(&lab.c, 1, &[]).await;
    assert!(lab.detail(task).await.agent_plan.is_some());

    let other = lab.case.conversation("other-conversation").await;
    lab.case.running_turn(&other, "other-run").await;
    let (other_run, _) = lab.case.running_run(&other).await;
    lab.case.observe_plan(&other, 1, &[]).await;
    sqlx::query(
        "INSERT INTO ledger_task_runs(task_id,owner_id,run_id,linked_ms)
         SELECT task_id,owner_id,?,linked_ms+1 FROM ledger_task_runs WHERE task_id=?",
    )
    .bind(other_run.to_string())
    .bind(task.to_string())
    .execute(&lab.store().pool)
    .await
    .unwrap();
    let detail = lab.detail(task).await;
    assert_eq!(detail.runs.last().unwrap().run_id, other_run);
    assert!(detail.agent_plan.is_none());
    lab.finish().await;
}

#[tokio::test]
async fn populated_plan_migration_round_trips_with_the_sqlx_checksum() {
    let _real = crate::test_template::real_migrations();
    let case = LedgerCase::new().await;
    let conversation = case.home().clone();
    case.running_turn(&conversation, "rollback-plan").await;
    case.observe_plan(&conversation, 1, &[]).await;
    let mut tx = case
        .store()
        .pool
        .begin_with("BEGIN IMMEDIATE")
        .await
        .unwrap();
    super::rollback::downgrade_agent_timer_receipts(&mut tx).await;
    crate::model_rejection_rollback::downgrade(&mut tx).await;
    super::rollback::downgrade_whatsapp_goals(&mut tx).await;
    let used: i64 = sqlx::query_scalar(ROLLBACK_0128_CHECK)
        .fetch_one(&mut *tx)
        .await
        .unwrap();
    assert_eq!(used, 1);
    let forward = include_bytes!("../../migrations/0128_ledger_run_plans.sql");
    let checksum: Vec<u8> =
        sqlx::query_scalar("SELECT checksum FROM _sqlx_migrations WHERE version=128")
            .fetch_one(&mut *tx)
            .await
            .unwrap();
    assert_eq!(checksum, Sha384::digest(forward).to_vec());
    sqlx::raw_sql(ROLLBACK_0128_DDL)
        .execute(&mut *tx)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    let exists: (bool, bool) = sqlx::query_as(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE name='ledger_run_plans'),
                EXISTS(SELECT 1 FROM _sqlx_migrations WHERE version=128)",
    )
    .fetch_one(&case.store().pool)
    .await
    .unwrap();
    assert_eq!(exists, (false, false));
    case.store().close().await;
    let reopened = Store::open(&case.database()).await.unwrap();
    let checksum: Vec<u8> =
        sqlx::query_scalar("SELECT checksum FROM _sqlx_migrations WHERE version=128")
            .fetch_one(&reopened.pool)
            .await
            .unwrap();
    assert_eq!(checksum, Sha384::digest(forward).to_vec());
    let restored_tip: (i64, Vec<u8>) = sqlx::query_as(
        "SELECT version,checksum FROM _sqlx_migrations WHERE success=1 ORDER BY version DESC LIMIT 1",
    )
    .fetch_one(&reopened.pool)
    .await
    .unwrap();
    assert_eq!(restored_tip.0, 137);
    assert_eq!(
        restored_tip.1,
        Sha384::digest(include_bytes!(
            "../../migrations/0137_agent_timer_terminal_cuts.sql"
        ))
        .to_vec()
    );
    let used: i64 = sqlx::query_scalar(ROLLBACK_0128_CHECK)
        .fetch_one(&reopened.pool)
        .await
        .unwrap();
    assert_eq!(used, 0);
    reopened.close().await;
    case.finish().await;
}
