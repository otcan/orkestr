use super::*;

#[tokio::test]
async fn action_hold_leaves_other_useful_work_eligible_at_close_out() {
    let mut lab = Lab::new().await;
    let goal = make_goal(&lab, "synthetic-goal").await;
    let finished = lab.task("finished").await;
    let approval_task = lab.task("approval").await;
    let gated_task = lab.task("gated").await;
    let runnable = lab.task("runnable").await;
    for task in [finished, approval_task, gated_task, runnable] {
        link(&lab, task, goal).await;
    }
    let gated_action = "Import the damaged sample";
    for (task, action) in [
        (gated_task, gated_action),
        (runnable, "Validate the clean synthetic sample"),
    ] {
        lab.agent(
            &format!("checkpoint-{task}"),
            LedgerCommand::TaskCheckpoint(TaskCheckpoint {
                task_id: task,
                expected_revision: Some(lab.detail(task).await.task.revision),
                checkpoint: "Checked the synthetic report".into(),
                next_step: Some(action.into()),
            }),
        )
        .await
        .unwrap();
    }
    let gate = serde_json::from_value(serde_json::json!({
        "kind": "work.fields.update", "subject": {"kind": "goal", "id": goal},
        "expected_revision": 1,
        "gates": [{"blocked_action": gated_action, "failed_action": "The synthetic checksum failed"}]
    }))
    .unwrap();
    lab.agent("gate", gate).await.unwrap();
    let goal_revision = lab
        .store()
        .task_center_goals(lab.case.browser(), lab.case.owner(), &lab.c)
        .await
        .unwrap()
        .goals[0]
        .revision;
    lab.message(
        "close-out",
        "Close out the synthetic sample review",
        Some(orkestr_v2_contracts::InputAuthor::Owner),
    )
    .await;
    lab.next_turn("close-out").await;
    let request = lab
        .open("approval", approval("approval", Some(approval_task), 'a'))
        .await;
    lab.agent("complete", complete(finished)).await.unwrap();
    let approval_revision = lab.detail(approval_task).await.task.revision;
    let done = TaskTurnDisposition {
        task_id: finished,
        expected_revision: lab.detail(finished).await.task.revision,
        state: TaskWorkState::Completed,
        summary: "The synthetic review is complete".into(),
        next_action: None,
        responsible: ResponsibleParty::Agent {
            conversation_id: lab.c.clone(),
        },
        request_id: None,
        dependency_key: None,
        continuation_id: None,
        goal_next: Some(GoalAfterTask::Waiting {
            goal_id: goal,
            expected_goal_revision: goal_revision,
            task_id: approval_task,
            expected_task_revision: approval_revision,
            request_id: Some(request.id),
            dependency_key: None,
        }),
    };
    let wait = TaskTurnDisposition {
        task_id: approval_task,
        expected_revision: approval_revision,
        state: TaskWorkState::Waiting,
        summary: "Waiting for approval to send the sample".into(),
        next_action: Some("Review the approval decision".into()),
        responsible: ResponsibleParty::Owner,
        request_id: Some(request.id),
        dependency_key: None,
        continuation_id: None,
        goal_next: None,
    };
    let mut command = record(&lab, vec![done, wait]).await;
    assert_eq!(
        lab.agent(
            "wait-for-goal",
            LedgerCommand::TurnDisposition(command.clone())
        )
        .await,
        Err(ResourceError::Conflict("ledger_turn_goal_work_remaining"))
    );
    for (task, error) in [
        (approval_task, Some("ledger_turn_successor_blocked")),
        (gated_task, Some("ledger_turn_successor_blocked")),
        (runnable, None),
    ] {
        command.tasks[0].goal_next = Some(GoalAfterTask::RemainingTask {
            goal_id: goal,
            expected_goal_revision: goal_revision,
            task_id: task,
            expected_task_revision: lab.detail(task).await.task.revision,
        });
        let result = lab
            .agent(
                &format!("remaining-{task}"),
                LedgerCommand::TurnDisposition(command.clone()),
            )
            .await;
        if let Some(error) = error {
            assert_eq!(result, Err(ResourceError::Conflict(error)));
        } else {
            assert_eq!(result.unwrap().turn_disposition.unwrap().status, "recorded");
        }
    }
    lab.case.finish_turn(&lab.c, "closed-out").await;
    let receipt = turn(&lab).await;
    assert_eq!(receipt.status, "recorded");
    assert_eq!(receipt.record.unwrap().tasks, command.tasks);
    assert_eq!(
        lab.detail(approval_task).await.requests[0].state,
        RequestState::Open
    );
    lab.finish().await;
}
