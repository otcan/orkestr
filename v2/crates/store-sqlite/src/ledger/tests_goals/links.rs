use super::*;
use orkestr_v2_contracts::task_center::{GoalListQuery, GoalThreadFilter, TaskListQuery};
use std::collections::BTreeSet;

fn set_goal(task: LedgerTaskId, revision: i64, goal: Option<LedgerGoalId>) -> LedgerCommand {
    LedgerCommand::TaskSetGoal(TaskSetGoal {
        task_id: task,
        expected_revision: revision,
        goal_id: goal,
    })
}

async fn assert_membership(lab: &Lab, store: &Store) {
    let owner = lab.case.owner();
    let browser = lab.case.browser();
    let goals = store
        .task_center_goals(browser, owner, &lab.c)
        .await
        .unwrap()
        .goals;
    let tasks = store
        .task_center_conversation_tasks(browser, owner, &lab.c, &TaskListQuery::default())
        .await
        .unwrap();
    assert!(!tasks.truncated);
    for goal in &goals {
        let group = tasks
            .groups
            .iter()
            .find(|group| group.goal_id == Some(goal.id))
            .unwrap();
        assert!(group.tasks.iter().all(|task| task.goal_id == Some(goal.id)));
        assert_eq!(
            goal.state
                .linked_task_ids
                .iter()
                .copied()
                .collect::<BTreeSet<_>>(),
            group
                .tasks
                .iter()
                .map(|task| task.task_id)
                .collect::<BTreeSet<_>>()
        );
    }
    let threads = store
        .task_center_threads(
            browser,
            owner,
            &ThreadListQuery {
                goals: Some(GoalThreadFilter::WithGoals),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let thread = threads
        .rows
        .iter()
        .find(|row| row.conversation.id == lab.c)
        .unwrap();
    assert_eq!(thread.goals, goals);
}

#[tokio::test]
async fn task_link_membership_matches_goals_tasks_and_cursor() {
    let lab = Lab::new().await;
    enabled(&lab, true).await.unwrap();
    let paused_goal = LedgerGoalId(Uuid::from_u128(1));
    let active_goal = LedgerGoalId(Uuid::from_u128(2));
    let task = lab.task("paused-task").await;
    let paused_task = lab
        .owner("pause", control(task, TaskControlOp::Pause, None))
        .await
        .unwrap()
        .task
        .unwrap();
    lab.agent(
        "legacy-update",
        update(
            paused_goal,
            json!({
                "title": "Goal with a paused task", "status": "active", "linked_task_ids": [task]
            }),
        ),
    )
    .await
    .unwrap();
    lab.agent(
        "other-goal",
        update(
            active_goal,
            json!({"title": "Active goal", "status": "active"}),
        ),
    )
    .await
    .unwrap();
    assert!(page(&lab).await.goals[0].state.linked_task_ids.is_empty());
    lab.owner(
        "link",
        set_goal(task, paused_task.revision, Some(paused_goal)),
    )
    .await
    .unwrap();
    let old_update = lab
        .agent(
            "legacy-unlink",
            update(paused_goal, json!({"linked_task_ids": []})),
        )
        .await
        .unwrap();
    assert!(!old_update.applied);
    let store = lab.store();
    assert_membership(&lab, store).await;

    let query = GoalListQuery {
        limit: Some(1),
        ..Default::default()
    };
    let first = store
        .task_center_goals_all(lab.case.browser(), lab.case.owner(), &query)
        .await
        .unwrap();
    assert_eq!(first.rows[0].goal.id, active_goal);
    let query = GoalListQuery {
        cursor: first.next_cursor,
        ..query
    };
    assert!(query.cursor.is_some());
    let second = store
        .task_center_goals_all(lab.case.browser(), lab.case.owner(), &query)
        .await
        .unwrap();
    assert!(second.next_cursor.is_none());
    let goal = &second.rows[0].goal;
    assert_eq!(goal.id, paused_goal);
    assert_eq!(goal.state.linked_task_ids, [task]);
    assert_eq!(goal.state.status, GoalStatus::Paused);
    assert_eq!(goal.recorded.as_ref().unwrap().status, GoalStatus::Active);
    assert_eq!(goal, &page(&lab).await.goals[0]);
    lab.finish().await;
}

#[tokio::test]
async fn startup_backfill_preserves_existing_rows_and_does_not_repeat() {
    let lab = Lab::new().await;
    enabled(&lab, true).await.unwrap();
    let imported = lab.task("legacy-task").await;
    let assigned = lab.task("assigned-task").await;
    let legacy = LedgerGoalId(Uuid::new_v4());
    let current = LedgerGoalId(Uuid::new_v4());
    for (key, id) in [("legacy", legacy), ("current", current)] {
        lab.agent(key, update(id, json!({"title": key})))
            .await
            .unwrap();
    }
    lab.owner("existing-link", set_goal(assigned, 1, Some(current)))
        .await
        .unwrap();
    let legacy_ids = [imported, assigned, LedgerTaskId(Uuid::new_v4())];
    sqlx::query(
        "UPDATE ledger_goals SET state=json_set(state,'$.linked_task_ids',json(?)) WHERE id=?",
    )
    .bind(serde_json::to_string(&legacy_ids).unwrap())
    .bind(legacy.to_string())
    .execute(&lab.store().pool)
    .await
    .unwrap();
    let read_links = || async {
        sqlx::query_as::<_, (String, String, String, i64)>(
            "SELECT task_id,goal_id,set_by,set_ms FROM ledger_task_goal_links ORDER BY task_id",
        )
        .fetch_all(&lab.store().pool)
        .await
        .unwrap()
    };
    let before = read_links().await;
    let reopen = || async { Store::open(&lab.case.database()).await.unwrap() };
    let store = reopen().await;
    let after = read_links().await;
    assert_eq!(after.len(), 2);
    assert!(after.contains(&before[0]));
    let row = after
        .iter()
        .find(|row| row.0 == imported.to_string())
        .unwrap();
    assert_eq!(row.1, legacy.to_string());
    assert!(matches!(row.2.as_str(), "agent" | "backfill"));
    assert_membership(&lab, &store).await;
    assert_eq!(page(&lab).await.goals[0].state.linked_task_ids, [imported]);
    store.close().await;

    reopen().await.close().await;
    assert_eq!(read_links().await, after);
    lab.agent(
        "progress",
        update(legacy, json!({"progress": "Checked the sample"})),
    )
    .await
    .unwrap();
    lab.owner("unlink", set_goal(imported, 1, None))
        .await
        .unwrap();
    let store = reopen().await;
    assert_eq!(read_links().await, before);
    assert_membership(&lab, &store).await;
    let stored: String = sqlx::query_scalar("SELECT state FROM ledger_goals WHERE id=?")
        .bind(legacy.to_string())
        .fetch_one(&store.pool)
        .await
        .unwrap();
    let state: GoalState = serde_json::from_str(&stored).unwrap();
    assert_eq!(state.linked_task_ids, legacy_ids);
    store.close().await;
    lab.finish().await;
}

#[tokio::test]
async fn either_goal_command_protects_owner_authored_membership() {
    let lab = Lab::new().await;
    enabled(&lab, true).await.unwrap();
    let id = lab
        .owner(
            "owner-goal",
            owner::owner_set(
                GoalSetTarget::Create {
                    conversation_id: lab.c.clone(),
                },
                "Receive the verified sample",
            ),
        )
        .await
        .unwrap()
        .goal
        .unwrap()
        .id;
    let task = lab.task("sample-task").await;
    for cmd in [
        update(id, json!({"linked_task_ids": [task]})),
        set_goal(task, 1, Some(id)),
    ] {
        assert!(matches!(
            lab.agent("refused-link", cmd).await,
            Err(ResourceError::Conflict("ledger_goal_owner_authored"))
        ));
    }
    let link = lab
        .owner("owner-link", set_goal(task, 1, Some(id)))
        .await
        .unwrap()
        .task
        .unwrap();
    assert!(matches!(
        lab.agent("refused-unlink", set_goal(task, link.revision, None))
            .await,
        Err(ResourceError::Conflict("ledger_goal_owner_authored"))
    ));
    assert_membership(&lab, lab.store()).await;
    assert_eq!(page(&lab).await.goals[0].state.linked_task_ids, [task]);
    lab.finish().await;
}
