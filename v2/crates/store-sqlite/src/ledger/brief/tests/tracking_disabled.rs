use super::*;
use orkestr_v2_contracts::task_center::{TaskListQuery, ThreadListQuery};

async fn scoped_matches_directory(lab: &Lab) -> GoalPage {
    let page = lab
        .store()
        .task_center_goals(lab.case.browser(), lab.case.owner(), &lab.c)
        .await
        .unwrap();
    let thread = lab
        .store()
        .task_center_threads(
            lab.case.browser(),
            lab.case.owner(),
            &ThreadListQuery::default(),
        )
        .await
        .unwrap()
        .rows
        .into_iter()
        .find(|row| row.conversation.id == lab.c)
        .unwrap();
    assert!(thread.enrolled);
    assert!(!page.goals_enabled && !thread.goals_enabled);
    assert_eq!(page.goals, thread.goals);
    assert_eq!(page.brief, thread.brief);
    page
}

async fn write_counts(lab: &Lab) -> Vec<(&'static str, i64)> {
    let mut counts = Vec::new();
    for table in [
        "ledger_events",
        "ledger_goal_events",
        "ledger_goal_settings",
        "ledger_enrollments",
        "ledger_tasks",
        "ledger_requests",
        "ledger_continuations",
        "ledger_system_continuations",
        "messages",
        "production_runs",
    ] {
        let count = lab.count(&format!("SELECT count(*) FROM {table}")).await;
        counts.push((table, count));
    }
    counts
}

#[tokio::test]
async fn disabled_goal_tracking_preserves_scoped_work_and_exact_requests_without_writes() {
    let lab = Lab::named("Synthetic-Disabled-Goal-Tracking").await;
    assert!(lab
        .store()
        .set_task_center_goals(lab.case.browser(), lab.case.owner(), &lab.c, true)
        .await
        .unwrap());
    let goal = lab
        .owner(
            "sample-goal",
            LedgerCommand::GoalSet(GoalSet {
                target: GoalSetTarget::Create {
                    conversation_id: lab.c.clone(),
                },
                position: None,
                tell_thread: false,
                fields: GoalFields {
                    title: "Verify the sample report".into(),
                    objective: "Record the checked sample".into(),
                    status: GoalStatus::Active,
                    progress: Some("Initial sample recorded".into()),
                    next_step: Some("Review the report".into()),
                },
            }),
        )
        .await
        .unwrap()
        .goal
        .unwrap();
    let task = lab.task("sample").await;
    lab.agent(
        "sample-checkpoint",
        LedgerCommand::TaskCheckpoint(TaskCheckpoint {
            task_id: task,
            expected_revision: Some(1),
            checkpoint: "First section checked".into(),
            next_step: Some("Check the second section".into()),
        }),
    )
    .await
    .unwrap();
    lab.owner(
        "link-sample-goal",
        LedgerCommand::TaskSetGoal(TaskSetGoal {
            task_id: task,
            expected_revision: lab.detail(task).await.task.revision,
            goal_id: Some(goal.id),
        }),
    )
    .await
    .unwrap();
    assert!(lab
        .store()
        .set_task_center_goals(lab.case.browser(), lab.case.owner(), &lab.c, false)
        .await
        .unwrap());

    let before = write_counts(&lab).await;
    let task_before = lab.detail(task).await;
    let page = scoped_matches_directory(&lab).await;
    assert_eq!(page.total, 1);
    assert_eq!(page.goals[0].id, goal.id);
    assert_eq!(page.goals[0].state.linked_task_ids, vec![task]);
    let view = page.brief.as_ref().unwrap();
    assert_eq!(view.goal.as_deref(), Some("Verify the sample report"));
    assert_eq!(view.result.as_deref(), Some("Initial sample recorded"));
    assert_eq!(view.verified_ms, None);
    assert_eq!(view.next.as_deref(), Some("Check the second section"));
    assert!(view.owner_action.is_none());
    assert_eq!(
        task_before.task.checkpoint.as_deref(),
        Some("First section checked")
    );
    assert_eq!(lab.detail(task).await, task_before);
    assert_eq!(write_counts(&lab).await, before);

    let question = ask("sample-review", Some(task));
    let expected_question = question.question.clone();
    let expected_next = question.after_answer.clone();
    let request = lab.open("sample-question", question).await;
    let before = write_counts(&lab).await;
    let task_before = lab.detail(task).await;
    assert_eq!(task_before.requests.len(), 1);
    assert_eq!(task_before.requests[0].id, request.id);
    assert_eq!(task_before.requests[0].revision, request.revision);
    assert_eq!(task_before.requests[0].state, RequestState::Open);
    for _ in 0..2 {
        let current = scoped_matches_directory(&lab).await;
        assert_eq!(current.goals, page.goals);
        let view = current.brief.unwrap();
        assert_eq!(view.goal.as_deref(), Some("Verify the sample report"));
        assert_eq!(view.result.as_deref(), Some("Initial sample recorded"));
        assert_eq!(view.verified_ms, None);
        assert_eq!(
            view.owner_action.as_deref(),
            Some(expected_question.as_str())
        );
        assert_eq!(view.next.as_deref(), Some(expected_next.as_str()));
        let tasks = lab
            .store()
            .task_center_tasks(
                lab.case.browser(),
                lab.case.owner(),
                &TaskListQuery {
                    conversation: Some(lab.c.clone()),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        let row = tasks.rows.iter().find(|row| row.task_id == task).unwrap();
        assert_eq!(row.conversation.id, lab.c);
        assert_eq!(row.request_ids, vec![request.id]);
        assert_eq!(lab.detail(task).await, task_before);
        assert_eq!(write_counts(&lab).await, before);
    }
    assert_eq!(
        lab.count("SELECT count(*) FROM ledger_goal_settings").await,
        0
    );
    lab.finish().await;
}
