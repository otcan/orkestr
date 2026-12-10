use super::*;

#[tokio::test]
async fn task_center_distinguishes_actionable_cards_from_task_states() {
    let case = LedgerCase::new().await;
    let (store, browser, owner) = (case.store(), case.browser(), case.owner());
    let conversation = case.conversation("Card-and-task-units").await;
    seed_tasks(&case, &conversation, 1, 3).await;
    seed_requests(&case, &conversation, 1, 5).await;
    sqlx::query("UPDATE ledger_tasks SET control='paused',paused_by='owner' WHERE number=2")
        .execute(&store.pool)
        .await
        .unwrap();
    sqlx::query(
        "UPDATE ledger_requests SET task_id=(SELECT id FROM ledger_tasks WHERE number=1)
                 WHERE number IN (1,2)",
    )
    .execute(&store.pool)
    .await
    .unwrap();
    sqlx::query(
        "UPDATE ledger_requests SET task_id=(SELECT id FROM ledger_tasks WHERE number=2)
                 WHERE number=3",
    )
    .execute(&store.pool)
    .await
    .unwrap();
    let completion = serde_json::json!({
        "summary": "Completed by the owner",
        "evidence": [{"kind": "link", "reference": "https://example.invalid/evidence", "validation": "Reviewed"}],
        "reported_by": "owner",
        "completed_ms": 100
    });
    sqlx::query("UPDATE ledger_tasks SET lifecycle='completed',completion=? WHERE number=3")
        .bind(completion.to_string())
        .execute(&store.pool)
        .await
        .unwrap();
    sqlx::query("UPDATE ledger_requests SET task_id=(SELECT id FROM ledger_tasks WHERE number=3) WHERE number=4")
        .execute(&store.pool)
        .await
        .unwrap();
    let counts = store
        .task_center_counters(browser, owner)
        .await
        .unwrap()
        .counters;
    assert!(counts.exact);
    assert_eq!(
        (
            counts.needs_you,
            counts.waiting,
            counts.completed,
            counts.total
        ),
        (5, 1, 1, 3)
    );
    let matching = store
        .task_center_tasks(
            browser,
            owner,
            &TaskListQuery {
                status: Some(TaskCenterState::NeedsYou),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(matching.total, 1);
    assert_eq!(matching.rows[0].request_ids.len(), 2);
    case.finish().await;
}
