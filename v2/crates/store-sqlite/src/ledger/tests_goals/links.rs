use super::*;
use orkestr_v2_contracts::task_center::GoalListQuery;

async fn authored(lab: &Lab, key: &str) -> GoalRef {
    lab.owner(
        key,
        LedgerCommand::GoalSet(GoalSet {
            target: GoalSetTarget::Create {
                conversation_id: lab.c.clone(),
            },
            position: None,
            tell_thread: false,
            fields: GoalFields {
                title: format!("Synthetic goal {key}"),
                objective: "Verify the recorded sample.".into(),
                status: GoalStatus::Active,
                progress: None,
                next_step: None,
            },
        }),
    )
    .await
    .unwrap()
    .goal
    .unwrap()
}

async fn assign(lab: &Lab, key: &str, task: LedgerTaskId, goal: Option<LedgerGoalId>) {
    let revision = lab.detail(task).await.task.revision;
    lab.owner(
        key,
        LedgerCommand::TaskSetGoal(TaskSetGoal {
            task_id: task,
            expected_revision: revision,
            goal_id: goal,
        }),
    )
    .await
    .unwrap();
}

async fn assert_views(lab: &Lab, goal: LedgerGoalId, expected: &[LedgerTaskId]) {
    let snapshot = lab
        .store()
        .ledger_agent_snapshot(&lab.grant, &lab.c)
        .await
        .unwrap();
    let projected = snapshot.goals.iter().find(|row| row.id == goal).unwrap();
    assert_eq!(projected.state.linked_task_ids, expected);
    let current = snapshot.current_work.as_ref().unwrap();
    assert_eq!(current.state, CurrentWorkState::Available);
    for id in expected {
        assert!(current.tasks.iter().any(|task| task.id == *id));
    }
    for task in &current.tasks {
        assert_eq!(task.goal_id == Some(goal), expected.contains(&task.id));
    }
    let local = page(lab).await;
    assert_eq!(
        local
            .goals
            .iter()
            .find(|row| row.id == goal)
            .unwrap()
            .state
            .linked_task_ids,
        expected,
    );
    let global = lab
        .store()
        .task_center_goals_all(
            lab.case.browser(),
            lab.case.owner(),
            &GoalListQuery::default(),
        )
        .await
        .unwrap();
    assert_eq!(
        global
            .rows
            .iter()
            .find(|row| row.goal.id == goal)
            .unwrap()
            .goal
            .state
            .linked_task_ids,
        expected,
    );
}

#[tokio::test]
async fn goal_projection_matches_task_assignments_without_mutating_authored_state() {
    let lab = Lab::new().await;
    enabled(&lab, true).await.unwrap();
    let goal = authored(&lab, "linked").await;
    let first = lab.task("first").await;
    let second = lab.task("second").await;
    let third = lab.task("third").await;
    for (key, task) in [
        ("link-third", third),
        ("link-first", first),
        ("link-second", second),
    ] {
        assign(&lab, key, task, Some(goal.id)).await;
    }
    let stored = sqlx::query_as::<_, (String, i64, String, Option<String>)>(
        "SELECT state,revision,last_actor,last_agent_run_id FROM ledger_goals WHERE id=?",
    )
    .bind(goal.id.to_string())
    .fetch_one(&lab.store().pool)
    .await
    .unwrap();
    assert!(serde_json::from_str::<GoalState>(&stored.0)
        .unwrap()
        .linked_task_ids
        .is_empty());
    let events = lab.count("SELECT count(*) FROM ledger_goal_events").await;
    assert_views(&lab, goal.id, &[first, second, third]).await;
    assert_eq!(
        sqlx::query_as::<_, (String, i64, String, Option<String>)>(
            "SELECT state,revision,last_actor,last_agent_run_id FROM ledger_goals WHERE id=?",
        )
        .bind(goal.id.to_string())
        .fetch_one(&lab.store().pool)
        .await
        .unwrap(),
        stored,
    );
    assert_eq!(
        lab.count("SELECT count(*) FROM ledger_goal_events").await,
        events
    );
    assert!(matches!(
        lab.agent(
            "agent-cannot-unlink-owner",
            LedgerCommand::TaskSetGoal(TaskSetGoal {
                task_id: first,
                expected_revision: lab.detail(first).await.task.revision,
                goal_id: None,
            }),
        )
        .await,
        Err(ResourceError::Unauthorized)
    ));
    lab.owner(
        "pause-linked-task",
        control(second, TaskControlOp::Pause, None),
    )
    .await
    .unwrap();
    let projected = page(&lab).await.goals.remove(0);
    assert_eq!(projected.state.status, GoalStatus::Paused);
    assert_eq!(projected.recorded.unwrap().status, GoalStatus::Active);
    assert_eq!(projected.revision, goal.revision);
    assert_views(&lab, goal.id, &[first, second, third]).await;
    lab.finish().await;
}

#[tokio::test]
async fn legacy_goal_lists_never_restore_reassigned_or_unlinked_owner_tasks() {
    let lab = Lab::new().await;
    enabled(&lab, true).await.unwrap();
    let task = lab.task("historical-link").await;
    let old = LedgerGoalId(Uuid::new_v4());
    lab.agent(
        "legacy-goal-report",
        update(
            old,
            json!({
                "title":"Synthetic historical goal", "status":"active", "linked_task_ids":[task],
            }),
        ),
    )
    .await
    .unwrap();
    let new = authored(&lab, "new-owner-goal").await;
    assign(&lab, "owner-selects-old", task, Some(old)).await;
    assert_views(&lab, old, &[task]).await;
    assign(&lab, "owner-reassigns", task, Some(new.id)).await;
    assert_views(&lab, old, &[]).await;
    assert_views(&lab, new.id, &[task]).await;
    assign(&lab, "owner-unlinks", task, None).await;
    lab.owner(
        "pause-unlinked-task",
        control(task, TaskControlOp::Pause, None),
    )
    .await
    .unwrap();
    assert_views(&lab, old, &[]).await;
    assert_views(&lab, new.id, &[]).await;
    let old_view = page(&lab)
        .await
        .goals
        .into_iter()
        .find(|goal| goal.id == old)
        .unwrap();
    assert_eq!(old_view.state.status, GoalStatus::Active);
    assert!(old_view.recorded.is_none());
    let stored: String = sqlx::query_scalar("SELECT state FROM ledger_goals WHERE id=?")
        .bind(old.to_string())
        .fetch_one(&lab.store().pool)
        .await
        .unwrap();
    assert_eq!(
        serde_json::from_str::<GoalState>(&stored)
            .unwrap()
            .linked_task_ids,
        [task]
    );
    assert_eq!(lab.detail(task).await.task.control, TaskControl::Paused);
    lab.finish().await;
}

#[tokio::test]
async fn reported_goal_lists_warn_without_assigning_tasks_even_when_unchanged() {
    let lab = Lab::new().await;
    enabled(&lab, true).await.unwrap();
    let first = lab.task("reported-first").await;
    let second = lab.task("reported-second").await;
    let id = LedgerGoalId(Uuid::new_v4());
    let reported = update(
        id,
        json!({
            "title":"Synthetic reported membership", "linked_task_ids":[second, first],
        }),
    );
    let created = lab
        .agent("reported-members", reported.clone())
        .await
        .unwrap();
    assert!(created.applied);
    assert!(created.note.unwrap().contains("task.set_goal"));
    assert_eq!(
        lab.count("SELECT count(*) FROM ledger_task_goal_links")
            .await,
        0
    );
    let unchanged = lab
        .agent("same-report-new-command", reported.clone())
        .await
        .unwrap();
    assert!(!unchanged.applied);
    assert!(unchanged.note.unwrap().contains("expected_revision"));
    assert_views(&lab, id, &[]).await;
    assign(&lab, "canonical-first", first, Some(id)).await;
    assign(&lab, "canonical-second", second, Some(id)).await;
    let matched = lab
        .agent("same-members-different-order", reported)
        .await
        .unwrap();
    assert!(!matched.applied);
    assert_eq!(matched.note.as_deref(), Some("unchanged"));
    assert_views(&lab, id, &[first, second]).await;
    lab.finish().await;
}
