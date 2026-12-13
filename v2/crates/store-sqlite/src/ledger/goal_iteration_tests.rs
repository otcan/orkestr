use super::{tests_fixture::*, *};

#[tokio::test]
async fn failed_result_can_admit_one_new_step_without_a_successor_task() {
    let lab = Lab::new().await;
    lab.store()
        .set_task_center_goals(lab.case.browser(), lab.case.owner(), &lab.c, true)
        .await
        .unwrap();
    let goal = lab.owner("goal", LedgerCommand::GoalSet(GoalSet {
        target: GoalSetTarget::Create { conversation_id: lab.c.clone() },
        fields: GoalFields {
            title: "Complete a sample review".into(),
            objective: "Verify the sample result.".into(),
            status: GoalStatus::Active,
            progress: None,
            next_step: None,
        },
        position: None,
        tell_thread: false,
    })).await.unwrap().goal.unwrap();
    let task = lab.task("review").await;
    let task_revision = lab.detail(task).await.task.revision;
    lab.owner("link", LedgerCommand::TaskSetGoal(TaskSetGoal {
        task_id: task,
        expected_revision: task_revision,
        goal_id: Some(goal.id),
    })).await.unwrap();
    let task_revision = lab.detail(task).await.task.revision;
    let configure = GoalIterationConfigure {
        goal_id: goal.id,
        task_id: task,
        expected_goal_revision: goal.revision,
        expected_task_revision: task_revision,
        max_dispatches: 1,
    };
    assert!(matches!(
        lab.agent("agent-opt-in", LedgerCommand::GoalIterationConfigure(configure.clone())).await,
        Err(ResourceError::Unauthorized)
    ));
    let result = GoalIterationResult {
        task_id: task,
        expected_goal_revision: goal.revision,
        expected_task_revision: task_revision,
        source: GoalEvent {
            goal_id: goal.id,
            run_id: lab.run,
            event_kind: GoalEventKind::Failed,
            tool_ref: None,
            reason_code: "input_unavailable".into(),
        },
        summary: "The primary sample could not be opened.".into(),
    };
    assert!(matches!(
        lab.agent("off", LedgerCommand::GoalIterationResult(result.clone())).await,
        Err(ResourceError::Conflict("ledger_goal_iteration_unavailable"))
    ));
    lab.owner("opt-in", LedgerCommand::GoalIterationConfigure(configure)).await.unwrap();
    lab.case.fail_turn(&lab.c).await;
    lab.case.running_turn(&lab.c, "review-failure").await;
    let receipt = lab.agent("result", LedgerCommand::GoalIterationResult(result.clone())).await.unwrap();
    assert!(receipt.system_continuation.is_some());
    let iteration_id = Uuid::parse_str(receipt.note.as_deref().unwrap()).unwrap();
    let duplicate = lab.agent("result-again", LedgerCommand::GoalIterationResult(result)).await.unwrap();
    assert!(!duplicate.applied);
    let decide = GoalIterationDecide {
        goal_id: goal.id,
        iteration_id,
        expected_goal_revision: goal.revision,
        expected_task_revision: task_revision,
        choices: vec![
            GoalIterationChoice {
                key: "primary".into(),
                action: "Use the primary sample.".into(),
                rejection: Some("Input is unavailable.".into()),
            },
            GoalIterationChoice {
                key: "fallback".into(),
                action: "Verify the available local sample.".into(),
                rejection: None,
            },
        ],
        decision: GoalIterationDecision::Continue { choice: "fallback".into() },
    };
    let mut stale = decide.clone();
    stale.expected_task_revision += 1;
    assert!(matches!(
        lab.agent("stale", LedgerCommand::GoalIterationDecide(stale)).await,
        Err(ResourceError::Conflict("ledger_revision_conflict"))
    ));
    let scheduled = lab.agent("choose", LedgerCommand::GoalIterationDecide(decide.clone())).await.unwrap();
    assert!(scheduled.system_continuation.is_some());
    assert!(!lab.agent("choose-again", LedgerCommand::GoalIterationDecide(decide)).await.unwrap().applied);
    assert_eq!(lab.count("SELECT count(*) FROM ledger_tasks").await, 1);
    assert_eq!(lab.count("SELECT count(*) FROM ledger_requests").await, 0);
    assert_eq!(lab.count("SELECT count(*) FROM ledger_system_continuations WHERE state='scheduled'").await, 1);
    lab.case.finish_turn(&lab.c, "decision-recorded").await;
    sqlx::query("UPDATE ledger_system_continuations SET due_ms=1 WHERE state='scheduled'")
        .execute(&lab.store().pool).await.unwrap();
    let supervisor = lab.store().authorize_timer_supervisor(lab.case.token()).await.unwrap();
    assert_eq!(supervisor.advance_ledger_system(true, &[]).await.unwrap().admitted, 1);
    assert_eq!(supervisor.advance_ledger_system(true, &[]).await.unwrap().admitted, 0);
    assert_eq!(lab.count("SELECT dispatches FROM ledger_goal_iteration_settings").await, 1);
    assert_eq!(lab.count("SELECT count(*) FROM ledger_continuations WHERE state='queued'").await, 1);
}
