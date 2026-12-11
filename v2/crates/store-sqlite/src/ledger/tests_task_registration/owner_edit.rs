use super::*;

#[tokio::test]
async fn task_registration_waiting_round_trip_preserves_pause_and_dependency() {
    let lab = Lab::new().await;
    let timed = lab.task("timed").await;
    let dependent = lab.task("dependent").await;
    let until_ms = now_ms() + 60_000;
    let paused = lab
        .owner(
            "timed-pause",
            LedgerCommand::TaskControl(TaskControlCommand {
                task_id: timed,
                expected_revision: None,
                operation: TaskControlOp::Pause,
                until_ms: Some(until_ms),
                reason: None,
                source_message_id: None,
            }),
        )
        .await
        .unwrap()
        .task
        .unwrap();
    assert!(
        !lab.owner(
            "same-waiting-status",
            LedgerCommand::TaskOwnerEdit(edit(&paused, Some(OwnerTaskStatus::Waiting))),
        )
        .await
        .unwrap()
        .applied
    );
    lab.agent("dependency", record(dependent, "some-fact", None))
        .await
        .unwrap();
    lab.case.finish_turn(&lab.c, "turn-1").await;
    let current = lab.detail(dependent).await.task;
    let page = lab
        .store()
        .task_center_tasks(
            lab.case.browser(),
            lab.case.owner(),
            &TaskListQuery::default(),
        )
        .await
        .unwrap();
    assert_eq!(
        page.rows
            .iter()
            .find(|row| row.task_id == dependent)
            .unwrap()
            .owner_status,
        OwnerTaskStatus::Waiting
    );
    for (task, until, control) in [
        (paused, Some(until_ms), TaskControl::Paused),
        (rows::ref_of_task(&current), None, TaskControl::Enabled),
    ] {
        let mut command = edit(&task, Some(OwnerTaskStatus::Waiting));
        command.title = Some("Updated title".into());
        let inbox = lab.store().changes.subscribe_inbox(&lab.c);
        assert!(
            lab.owner(
                &format!("retitle-{}", task.id),
                LedgerCommand::TaskOwnerEdit(command),
            )
            .await
            .unwrap()
            .applied
        );
        assert!(!inbox.has_changed().unwrap());
        let saved = lab.detail(task.id).await.task;
        assert_eq!(saved.title, "Updated title");
        assert_eq!(saved.control, control);
        assert_eq!(saved.paused_until_ms, until);
    }
    lab.finish().await;
}

#[tokio::test]
async fn task_registration_only_real_resume_admits_a_pending_continuation() {
    let lab = Lab::new().await;
    let task = lab.task("continue").await;
    let continuation = Uuid::new_v4().to_string();
    sqlx::query("INSERT INTO ledger_continuations(id,owner_id,conversation_id,task_id,purpose,dedupe_key,state,created_ms,updated_ms)
                 VALUES(?,?,?,?,'continue_task_step','fixture','pending',0,0)")
        .bind(&continuation).bind(lab.case.owner().to_string()).bind(lab.c.to_string()).bind(task.to_string())
        .execute(&lab.store().pool).await.unwrap();
    let initial = rows::ref_of_task(&lab.detail(task).await.task);
    let mut command = edit(&initial, Some(OwnerTaskStatus::Active));
    command.title = Some("Updated title".into());
    let retitled = lab
        .owner("retitle", LedgerCommand::TaskOwnerEdit(command))
        .await
        .unwrap();
    assert!(retitled.applied);
    assert!(retitled.continuation.is_none());
    assert_eq!(
        lab.count("SELECT count(*) FROM ledger_continuations WHERE state='pending'")
            .await,
        1
    );
    let paused = lab
        .owner("pause", control(task, TaskControlOp::Pause, None))
        .await
        .unwrap()
        .task
        .unwrap();
    let resumed = lab
        .owner(
            "resume-edit",
            LedgerCommand::TaskOwnerEdit(edit(&paused, Some(OwnerTaskStatus::Active))),
        )
        .await
        .unwrap();
    let admitted = resumed.continuation.unwrap();
    assert_eq!(admitted.id.to_string(), continuation);
    assert_eq!(admitted.state, ContinuationState::Queued);
    assert_eq!(resumed.task.unwrap().control, TaskControl::Enabled);
    lab.finish().await;
}

#[tokio::test]
async fn task_registration_concurrent_goal_updates_enforce_expected_revision() {
    let lab = Lab::new().await;
    let id = lab.task("assign").await;
    let revision = lab.detail(id).await.task.revision;
    let first = goal(&lab, &lab.c, "First choice").await;
    let second = goal(&lab, &lab.c, "Second choice").await;
    let assignment = |command_id, goal| {
        lab.owner(
            command_id,
            LedgerCommand::TaskSetGoal(TaskSetGoal {
                task_id: id,
                expected_revision: revision,
                goal_id: Some(goal),
            }),
        )
    };
    let results = tokio::join!(assignment("first", first), assignment("second", second));
    let assigned = match results {
        (Ok(receipt), Err(ResourceError::Conflict("ledger_revision_conflict"))) => (receipt, first),
        (Err(ResourceError::Conflict("ledger_revision_conflict")), Ok(receipt)) => {
            (receipt, second)
        }
        result => panic!("expected exactly one revision conflict, got {result:?}"),
    };
    assert_eq!(assigned.0.task.unwrap().revision, revision + 1);
    let mut conn = lab.store().pool.acquire().await.unwrap();
    assert_eq!(
        super::super::task_links::goal_for_task(
            &mut conn,
            &lab.case.owner().to_string(),
            &id.to_string()
        )
        .await
        .unwrap(),
        Some(assigned.1)
    );
    drop(conn);
    lab.finish().await;
}
