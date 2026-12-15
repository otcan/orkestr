use super::*;

async fn owner_edit_goal(lab: &Lab, key: &str, task: LedgerTaskId, goal_id: Option<LedgerGoalId>) {
    let receipt = lab
        .owner(
            key,
            LedgerCommand::TaskOwnerEdit(TaskOwnerEdit {
                task_id: task,
                expected_revision: lab.detail(task).await.task.revision,
                goal_id: Some(goal_id),
                title: None,
                status: None,
                done_when: None,
                due_ms: None,
            }),
        )
        .await
        .unwrap();
    assert!(receipt.applied);
}

async fn restart_store(lab: &Lab) {
    Store::open(&lab.case.database())
        .await
        .unwrap()
        .close()
        .await;
}

#[tokio::test]
async fn pre_cutover_owner_edit_unlink_survives_backfill() {
    let lab = Lab::new().await;
    enabled(&lab, true).await.unwrap();
    let goal = authored(&lab, "legacy-owner-edit").await;
    let task = lab.task("legacy-owner-edit-task").await;
    write_legacy_list(&lab, goal.id, &[task]).await;

    owner_edit_goal(&lab, "owner-links", task, Some(goal.id)).await;
    owner_edit_goal(&lab, "owner-unlinks", task, None).await;
    let events: Vec<String> = sqlx::query_scalar(
        "SELECT event FROM ledger_events WHERE entity_id=?
         AND event IN ('task.owner_edited','task.goal_set','task.not_a_task') ORDER BY sequence",
    )
    .bind(task.to_string())
    .fetch_all(&lab.store().pool)
    .await
    .unwrap();
    assert_eq!(events, ["task.owner_edited", "task.owner_edited"]);
    assert!(page(&lab).await.goals[0].state.linked_task_ids.is_empty());

    let reopened = Store::open(&lab.case.database()).await.unwrap();
    let goal_after_restart: Option<String> =
        sqlx::query_scalar("SELECT goal_id FROM ledger_task_goal_links WHERE task_id=?")
            .bind(task.to_string())
            .fetch_optional(&reopened.pool)
            .await
            .unwrap();
    assert_eq!(
        goal_after_restart, None,
        "backfill restored the owner unlink"
    );
    reopened.close().await;
    lab.finish().await;
}

#[tokio::test]
async fn owner_unlink_survives_older_goal_save() {
    let lab = Lab::new().await;
    enabled(&lab, true).await.unwrap();
    let goal = authored(&lab, "legacy-goal-save").await;
    let task = lab.task("legacy-goal-save-task").await;
    write_legacy_list(&lab, goal.id, &[task]).await;
    restart_store(&lab).await;
    assert_eq!(page(&lab).await.goals[0].state.linked_task_ids, [task]);

    owner_edit_goal(&lab, "owner-unlinks", task, None).await;
    let stored: String = sqlx::query_scalar("SELECT state FROM ledger_goals WHERE id=?")
        .bind(goal.id.to_string())
        .fetch_one(&lab.store().pool)
        .await
        .unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(&stored).unwrap()["task_links_backfilled"]["migrated"],
        1
    );
    // Older saves serialized the typed GoalState directly, dropping unknown keys.
    let legacy: GoalState = serde_json::from_str(&stored).unwrap();
    assert_eq!(legacy.linked_task_ids, [task]);
    let legacy = serde_json::to_value(legacy).unwrap();
    assert!(legacy.get("task_links_backfilled").is_none());
    sqlx::query("UPDATE ledger_goals SET state=? WHERE id=?")
        .bind(legacy.to_string())
        .bind(goal.id.to_string())
        .execute(&lab.store().pool)
        .await
        .unwrap();

    restart_store(&lab).await;
    assert!(page(&lab).await.goals[0].state.linked_task_ids.is_empty());
    assert_eq!(
        lab.count("SELECT count(*) FROM ledger_task_goal_links")
            .await,
        0
    );
    let migrated: i64 = sqlx::query_scalar(
        "SELECT json_extract(state,'$.task_links_backfilled.migrated') FROM ledger_goals WHERE id=?",
    )
    .bind(goal.id.to_string())
    .fetch_one(&lab.store().pool)
    .await
    .unwrap();
    assert_eq!(migrated, 0);
    lab.finish().await;
}

#[tokio::test]
async fn backfill_skips_ambiguous_owner_edit_and_preserves_canonical_link() {
    let lab = Lab::new().await;
    let legacy = authored(&lab, "ambiguous-legacy-list").await;
    let canonical = authored(&lab, "canonical-assignment").await;
    let skipped_task = lab.task("legacy-only-task").await;
    let assigned_task = lab.task("canonical-task").await;
    write_legacy_list(&lab, legacy.id, &[skipped_task, assigned_task]).await;
    sqlx::query(
        "INSERT INTO ledger_task_goal_links(owner_id,task_id,goal_id,set_by,set_ms)
         VALUES(?,?,?,'owner',17)",
    )
    .bind(lab.case.owner().to_string())
    .bind(assigned_task.to_string())
    .bind(canonical.id.to_string())
    .execute(&lab.store().pool)
    .await
    .unwrap();
    let receipt = lab
        .owner(
            "rename-legacy-only-task",
            LedgerCommand::TaskOwnerEdit(TaskOwnerEdit {
                task_id: skipped_task,
                expected_revision: lab.detail(skipped_task).await.task.revision,
                title: Some("Renamed synthetic task".into()),
                goal_id: None,
                status: None,
                done_when: None,
                due_ms: None,
            }),
        )
        .await
        .unwrap();
    assert!(receipt.applied);
    let event: String = sqlx::query_scalar(
        "SELECT event FROM ledger_events WHERE entity_id=? ORDER BY sequence DESC LIMIT 1",
    )
    .bind(skipped_task.to_string())
    .fetch_one(&lab.store().pool)
    .await
    .unwrap();
    assert_eq!(event, "task.owner_edited");

    let read_links = || async {
        sqlx::query_as::<_, (String, String, String, String, i64)>(
            "SELECT owner_id,task_id,goal_id,set_by,set_ms FROM ledger_task_goal_links ORDER BY task_id",
        )
        .fetch_all(&lab.store().pool)
        .await
        .unwrap()
    };
    let before = read_links().await;
    assert_eq!(before.len(), 1);
    assert_eq!(before[0].1, assigned_task.to_string());
    assert_eq!(
        Store::backfill_task_links(&lab.store().pool).await.unwrap(),
        0
    );
    assert_eq!(read_links().await, before);
    let migrated: i64 = sqlx::query_scalar(
        "SELECT json_extract(state,'$.task_links_backfilled.migrated') FROM ledger_goals WHERE id=?",
    )
    .bind(legacy.id.to_string())
    .fetch_one(&lab.store().pool)
    .await
    .unwrap();
    assert_eq!(migrated, 0);
    restart_store(&lab).await;
    assert_eq!(read_links().await, before);
    lab.finish().await;
}

#[tokio::test]
async fn cross_conversation_linked_task_ids_are_ignored() {
    let lab = Lab::new().await;
    enabled(&lab, true).await.unwrap();
    let other = lab.case.conversation("Other-task-conversation").await;
    let foreign_task = lab
        .owner(
            "other-task",
            LedgerCommand::TaskOwnerCreate(TaskOwnerCreate {
                conversation_id: other,
                title: "Synthetic task in another conversation".into(),
                done_when: "Record the result".into(),
                due_ms: None,
                goal_id: None,
                source_message_ids: vec![],
                origin: TaskLinkOrigin::Owner,
                start_now: false,
            }),
        )
        .await
        .unwrap()
        .task
        .unwrap()
        .id;
    let goal = LedgerGoalId(Uuid::new_v4());
    lab.agent(
        "create-goal",
        update(goal, json!({"title": "Check the sample"})),
    )
    .await
    .unwrap();
    let receipt = lab
        .agent(
            "report-foreign-task",
            update(goal, json!({"linked_task_ids": [foreign_task]})),
        )
        .await
        .unwrap();
    assert!(!receipt.applied);
    assert!(receipt.note.unwrap().contains("task.set_goal"));

    write_legacy_list(&lab, goal, &[foreign_task]).await;
    restart_store(&lab).await;
    assert!(page(&lab).await.goals[0].state.linked_task_ids.is_empty());
    assert_eq!(
        lab.count("SELECT count(*) FROM ledger_task_goal_links")
            .await,
        0
    );
    lab.finish().await;
}

#[tokio::test]
async fn stale_agent_echo_preserves_new_goal_membership() {
    let lab = Lab::new().await;
    enabled(&lab, true).await.unwrap();
    let goal = LedgerGoalId(Uuid::new_v4());
    lab.agent(
        "create-goal",
        update(goal, json!({"title": "Check the sample"})),
    )
    .await
    .unwrap();
    let old_task = lab.task("old-task").await;
    let new_task = lab.task("new-task").await;
    assign(&lab, "link-old", old_task, Some(goal)).await;
    let snapshot = lab
        .store()
        .ledger_agent_snapshot(&lab.grant, &lab.c)
        .await
        .unwrap();
    let stale = &snapshot.goals[0].state.linked_task_ids;
    assert_eq!(stale, &[old_task]);
    assign(&lab, "unlink-old", old_task, None).await;
    assign(&lab, "link-new", new_task, Some(goal)).await;

    let receipt = lab
        .agent(
            "echo-stale-membership",
            update(
                goal,
                json!({
                    "linked_task_ids": stale,
                    "progress": "Checked the sample",
                }),
            ),
        )
        .await
        .unwrap();
    assert!(receipt.applied);
    assert!(receipt.note.unwrap().contains("task.set_goal"));
    assert_eq!(
        page(&lab).await.goals[0].state.progress.as_deref(),
        Some("Checked the sample")
    );
    assert_views(&lab, goal, &[new_task]).await;
    lab.finish().await;
}
