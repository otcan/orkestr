use super::*;
use serde_json::json;

async fn apply(case: &LedgerCase, conversations: Vec<ConversationId>) -> EnrollmentBatch {
    let mut rules = rollout_rules();
    for conversation in &conversations {
        rules.classifications.insert(conversation.0, work(1));
    }
    let plan = EnrollmentPlanRequest::default();
    let plan_token = read_plan(case, &plan, &rules).await.plan_token.unwrap();
    let request = EnrollmentApplyRequest {
        plan,
        plan_token,
        conversations,
    };
    case.store()
        .apply_task_center_enrollment(case.browser(), case.owner(), &request, &rules, true)
        .await
        .unwrap()
}

#[tokio::test]
async fn undo_skips_changed_chats_restores_the_rest_and_replays_results() {
    let case = LedgerCase::new().await;
    let changed = case.conversation("Changed").await;
    let unchanged = case.conversation("Unchanged").await;
    let goals = case.conversation("Goals").await;
    let (store, browser, owner) = (case.store(), case.browser(), case.owner());
    let applied = apply(
        &case,
        vec![changed.clone(), unchanged.clone(), goals.clone()],
    )
    .await;
    let newer_policy = update(&case, &changed, None, Some(FooterMode::Off)).await;

    // Exercise the post-0115 cascade on this branch as well as after #802 lands.
    sqlx::query(
        "CREATE TABLE IF NOT EXISTS ledger_goal_settings (
            owner_id TEXT NOT NULL, conversation_id TEXT NOT NULL,
            PRIMARY KEY(owner_id,conversation_id),
            FOREIGN KEY(owner_id,conversation_id)
                REFERENCES ledger_enrollments(owner_id,conversation_id) ON DELETE CASCADE
        )",
    )
    .execute(&store.pool)
    .await
    .unwrap();
    sqlx::query("INSERT INTO ledger_goal_settings(owner_id,conversation_id) VALUES(?,?)")
        .bind(owner.to_string())
        .bind(goals.to_string())
        .execute(&store.pool)
        .await
        .unwrap();

    let undo = store
        .undo_task_center_enrollment(browser, owner, applied.batch_id)
        .await
        .unwrap();
    assert_eq!(
        json!(&undo),
        json!({
            "batch_id": applied.batch_id,
            "conversations": applied.conversations,
            "undone": true,
            "results": [
                {"conversation": changed, "status": "skipped", "reason": "enrollment_batch_changed"},
                {"conversation": unchanged, "status": "restored"},
                {"conversation": goals, "status": "skipped", "reason": "enrollment_batch_changed"},
            ],
        })
    );
    assert_eq!(
        store
            .task_center_enrollment_policy(browser, owner, &changed)
            .await
            .unwrap(),
        newer_policy
    );
    assert!(!store
        .ledger_enrollment(browser, owner, &unchanged)
        .await
        .unwrap());
    assert!(store
        .ledger_enrollment(browser, owner, &goals)
        .await
        .unwrap());
    let goal_settings: i64 = sqlx::query_scalar("SELECT count(*) FROM ledger_goal_settings")
        .fetch_one(&store.pool)
        .await
        .unwrap();
    assert_eq!(goal_settings, 1);
    assert_eq!(
        store
            .undo_task_center_enrollment(browser, owner, applied.batch_id)
            .await
            .unwrap(),
        undo
    );
    case.finish().await;
}

#[tokio::test]
async fn undo_replays_legacy_receipts_without_outcomes() {
    let case = LedgerCase::new().await;
    let conversation = case.conversation("Legacy").await;
    let applied = apply(&case, vec![conversation.clone()]).await;
    let (store, browser, owner) = (case.store(), case.browser(), case.owner());
    let undo = store
        .undo_task_center_enrollment(browser, owner, applied.batch_id)
        .await
        .unwrap();
    sqlx::query(
        "UPDATE ledger_enrollment_batches
         SET snapshots=json_remove(snapshots, '$[0].undo')
         WHERE owner_id=? AND batch_id=?",
    )
    .bind(owner.to_string())
    .bind(applied.batch_id.to_string())
    .execute(&store.pool)
    .await
    .unwrap();
    let newer_policy = update(&case, &conversation, None, Some(FooterMode::Off)).await;
    assert_eq!(
        store
            .undo_task_center_enrollment(browser, owner, applied.batch_id)
            .await
            .unwrap(),
        undo
    );
    assert_eq!(
        store
            .task_center_enrollment_policy(browser, owner, &conversation)
            .await
            .unwrap(),
        newer_policy
    );
    case.finish().await;
}
