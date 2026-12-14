use super::tests_fixture::*;
use super::*;

mod lifecycle;

async fn turn(lab: &Lab) -> LedgerTurnDisposition {
    let mut tx = lab.store().pool.begin().await.unwrap();
    let value = disposition::load(&mut tx, &lab.case.owner().to_string(), &lab.run.to_string())
        .await
        .unwrap()
        .unwrap();
    tx.commit().await.unwrap();
    value
}
async fn record(lab: &Lab, tasks: Vec<TaskTurnDisposition>) -> TurnDispositionRecord {
    let revision = {
        let mut tx = lab.store().pool.begin().await.unwrap();
        let value = disposition::load(&mut tx, &lab.case.owner().to_string(), &lab.run.to_string())
            .await
            .unwrap();
        tx.commit().await.unwrap();
        value.map_or(1, |value| value.revision)
    };
    TurnDispositionRecord {
        run_id: lab.run,
        input_message_id: lab.input,
        expected_revision: revision,
        summary: "Synthetic work checked".into(),
        no_change: tasks.is_empty(),
        unreconciled_reason: None,
        tasks,
        reconciles: vec![],
    }
}
async fn checkpoint(lab: &Lab, task: LedgerTaskId) -> TaskTurnDisposition {
    lab.agent(
        "checkpoint",
        LedgerCommand::TaskCheckpoint(TaskCheckpoint {
            task_id: task,
            expected_revision: Some(lab.detail(task).await.task.revision),
            checkpoint: "Synthetic report sections verified".into(),
            next_step: Some("Review the synthetic report".into()),
        }),
    )
    .await
    .unwrap();
    TaskTurnDisposition {
        task_id: task,
        expected_revision: lab.detail(task).await.task.revision,
        state: TaskWorkState::WorkingInternally,
        summary: "Three sections exist".into(),
        next_action: Some("Review the synthetic report".into()),
        responsible: ResponsibleParty::Agent {
            conversation_id: lab.c.clone(),
        },
        request_id: None,
        dependency_key: None,
        continuation_id: None,
        goal_next: None,
    }
}

#[tokio::test]
async fn read_only_reply_records_no_change_without_creating_work() {
    let lab = Lab::new().await;
    let command = record(&lab, vec![]).await;
    let receipt = lab
        .agent("no-change", LedgerCommand::TurnDisposition(command.clone()))
        .await
        .unwrap();
    assert_eq!(receipt.turn_disposition.unwrap().status, "recorded");
    assert!(
        lab.agent("no-change", LedgerCommand::TurnDisposition(command))
            .await
            .unwrap()
            .duplicate
    );
    assert_eq!(lab.count("SELECT count(*) FROM ledger_tasks").await, 0);
    lab.case.finish_turn(&lab.c, "read-only").await;
    let value = turn(&lab).await;
    assert_eq!(value.status, "recorded");
    assert_eq!(value.observed_run_state.as_deref(), Some("succeeded"));
    lab.finish().await;
}

#[tokio::test]
async fn missing_disposition_does_not_block_reply_or_complete_task() {
    let lab = Lab::new().await;
    let task = lab.task("report").await;
    lab.case.finish_turn(&lab.c, "missing").await;
    let value = turn(&lab).await;
    assert_eq!(value.status, "unreconciled");
    assert_eq!(value.affected_task_ids, vec![task]);
    assert_eq!(value.reason.as_deref(), Some("turn_disposition_missing"));
    let detail = lab.detail(task).await;
    assert_eq!(detail.task.lifecycle, TaskLifecycle::Active);
    assert_eq!(detail.turn_dispositions[0].status, "unreconciled");
    assert_eq!(
        lab.count("SELECT count(*) FROM ledger_continuations").await,
        0
    );
    assert_eq!(lab.store().ledger_reconcile_turns(20).await.unwrap(), 0);
    lab.finish().await;
}

#[tokio::test]
async fn every_affected_task_is_required_but_unrelated_snapshot_tasks_are_not() {
    let mut lab = Lab::new().await;
    let untouched = lab.task("old").await;
    lab.message(
        "next",
        "Continue the report",
        Some(orkestr_v2_contracts::InputAuthor::Owner),
    )
    .await;
    lab.next_turn("next").await;
    let task = lab.task("report").await;
    let item = checkpoint(&lab, task).await;
    let empty = record(&lab, vec![]).await;
    assert_eq!(
        lab.agent("missing", LedgerCommand::TurnDisposition(empty))
            .await,
        Err(ResourceError::Conflict("ledger_turn_tasks_missing"))
    );
    let command = record(&lab, vec![item]).await;
    lab.agent("record", LedgerCommand::TurnDisposition(command))
        .await
        .unwrap();
    lab.case.finish_turn(&lab.c, "recorded").await;
    assert_eq!(turn(&lab).await.status, "recorded");
    let rows = lab
        .store()
        .task_center_tasks(
            lab.case.browser(),
            lab.case.owner(),
            &orkestr_v2_contracts::task_center::TaskListQuery::default(),
        )
        .await
        .unwrap()
        .rows;
    let row = rows.iter().find(|row| row.task_id == task).unwrap();
    assert_eq!(
        row.state,
        orkestr_v2_contracts::task_center::TaskCenterState::Working
    );
    assert_eq!(row.runtime_state.as_deref(), Some("succeeded"));
    assert_eq!(row.responsible.as_deref(), Some("thread agent"));
    assert!(row.work_disposition.as_ref().unwrap().task.is_some());
    assert_eq!(
        lab.detail(untouched).await.task.lifecycle,
        TaskLifecycle::Active
    );
    lab.finish().await;
}

#[tokio::test]
async fn stale_revision_and_owner_pause_cannot_be_overwritten() {
    let lab = Lab::new().await;
    let task = lab.task("report").await;
    let item = checkpoint(&lab, task).await;
    let command = record(&lab, vec![item]).await;
    lab.agent("record", LedgerCommand::TurnDisposition(command.clone()))
        .await
        .unwrap();
    lab.owner("pause", control(task, TaskControlOp::Pause, None))
        .await
        .unwrap();
    lab.case.finish_turn(&lab.c, "paused").await;
    assert_eq!(turn(&lab).await.status, "unreconciled");
    assert_eq!(lab.detail(task).await.task.control, TaskControl::Paused);
    assert_eq!(
        lab.count("SELECT count(*) FROM ledger_continuations WHERE state IN ('pending','queued')")
            .await,
        0
    );
    lab.finish().await;
}

#[tokio::test]
async fn existing_blocker_supports_waiting_and_completion_is_never_inferred() {
    let lab = Lab::new().await;
    let task = lab.task("report").await;
    let request = lab
        .open("question", ask("required-format", Some(task)))
        .await;
    let item = TaskTurnDisposition {
        task_id: task,
        expected_revision: lab.detail(task).await.task.revision,
        state: TaskWorkState::Waiting,
        summary: "The report format needs the owner".into(),
        next_action: Some("Continue after the format is answered".into()),
        responsible: ResponsibleParty::Owner,
        request_id: Some(request.id),
        dependency_key: None,
        continuation_id: None,
        goal_next: None,
    };
    let command = record(&lab, vec![item.clone()]).await;
    let mut wrong = command.clone();
    wrong.tasks[0].state = TaskWorkState::Completed;
    wrong.tasks[0].goal_next = Some(GoalAfterTask::Unreconciled {
        reason: "The next goal step needs reconciliation".into(),
    });
    assert_eq!(
        lab.agent("fake-done", LedgerCommand::TurnDisposition(wrong))
            .await,
        Err(ResourceError::Conflict("ledger_turn_completion_unverified"))
    );
    lab.agent("waiting", LedgerCommand::TurnDisposition(command))
        .await
        .unwrap();
    lab.case.finish_turn(&lab.c, "waiting").await;
    assert_eq!(turn(&lab).await.status, "recorded");
    assert_eq!(lab.count("SELECT count(*) FROM ledger_requests").await, 1);
    assert_eq!(lab.detail(task).await.task.lifecycle, TaskLifecycle::Active);
    lab.finish().await;
}

#[tokio::test]
async fn failed_and_blocked_runs_are_recovered_once_without_scheduling() {
    let lab = Lab::new().await;
    let task = lab.task("report").await;
    sqlx::query("UPDATE production_runs SET state='failed' WHERE id=?")
        .bind(lab.run.to_string())
        .execute(&lab.store().pool)
        .await
        .unwrap();
    assert_eq!(lab.store().ledger_reconcile_turns(20).await.unwrap(), 1);
    assert_eq!(lab.store().ledger_reconcile_turns(20).await.unwrap(), 0);
    assert_eq!(turn(&lab).await.status, "unreconciled");
    assert_eq!(lab.detail(task).await.task.lifecycle, TaskLifecycle::Active);
    sqlx::query("UPDATE production_runs SET state='blocked' WHERE id=?")
        .bind(lab.run.to_string())
        .execute(&lab.store().pool)
        .await
        .unwrap();
    assert_eq!(lab.store().ledger_reconcile_turns(20).await.unwrap(), 1);
    assert_eq!(lab.store().ledger_reconcile_turns(20).await.unwrap(), 0);
    assert_eq!(
        turn(&lab).await.observed_run_state.as_deref(),
        Some("blocked")
    );
    assert_eq!(
        lab.count("SELECT count(*) FROM ledger_continuations").await,
        0
    );
    lab.finish().await;
}

#[tokio::test]
async fn scope_forgery_and_owner_disposition_are_refused() {
    let lab = Lab::new().await;
    let command = record(&lab, vec![]).await;
    assert_eq!(
        lab.owner("owner", LedgerCommand::TurnDisposition(command.clone()))
            .await,
        Err(ResourceError::Unauthorized)
    );
    let mut forged = command;
    forged.run_id = Uuid::new_v4();
    assert_eq!(
        lab.agent("forged", LedgerCommand::TurnDisposition(forged))
            .await,
        Err(ResourceError::Conflict("ledger_turn_not_current"))
    );
    lab.finish().await;
}
