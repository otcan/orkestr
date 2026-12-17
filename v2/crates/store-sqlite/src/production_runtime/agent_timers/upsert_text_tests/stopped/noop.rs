use super::*;

#[tokio::test]
async fn schedule_only_edits_and_no_op_receipts_survive_stop() {
    let f = setup().await;
    let c = f.conversation.clone();
    let g = grant(&f, &c).await;
    let namespace = armed_watcher(&f, &c, &g).await;
    let turn = owner_turn(&f, &c, "schedule-only").await;
    let original_due = next_due(&f, namespace).await;
    let generation_before = generation(&f, namespace).await;
    let due = original_due + 60_000;
    let edit = upsert("schedule-only", "Watcher", due, "Check.");
    let moved = f.store.upsert_agent_timer(&g, &c, &edit).await.unwrap();
    assert!(moved.changed);
    assert_eq!(moved.timer.namespace, namespace);
    assert_eq!(moved.timer.next_due_ms, Some(due));
    assert_eq!(generation(&f, namespace).await, generation_before);
    assert_eq!(updates(&f, namespace).await, 0);

    let same_schedule = upsert("schedule-same", "Watcher", due, "Check.");
    let no_edit = f
        .store
        .upsert_agent_timer(&g, &c, &same_schedule)
        .await
        .unwrap();
    let resume = control("already-resumed", AgentTimerOperation::Resume, None);
    let no_control = f
        .store
        .control_agent_timer(&g, &c, namespace, &resume)
        .await
        .unwrap();
    assert!(!no_edit.changed);
    assert_eq!(no_edit, no_control);

    terminal_stop(&f, namespace).await;
    assert_eq!(
        f.store.agent_timers(&g, &c).await.unwrap().timers[0].state,
        "stopped"
    );
    assert_eq!(
        f.store.upsert_agent_timer(&g, &c, &same_schedule).await,
        Ok(no_edit)
    );
    assert_eq!(
        f.store
            .control_agent_timer(&g, &c, namespace, &resume)
            .await,
        Ok(no_control)
    );
    let stored: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM ledger_command_receipts
         WHERE owner_id=? AND scope=? AND kind='agent-timer.mutation'",
    )
    .bind(f.owner.to_string())
    .bind(format!("agent-timer:{c}"))
    .fetch_one(&f.store.pool)
    .await
    .unwrap();
    assert_eq!(stored, 4, "create, edit and two no-ops, each recorded once");
    finish(&f, &c, &turn, "Done.", "schedule-only").await;
}
