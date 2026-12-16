use super::*;

const HOLD: &str = "ledger_system_continuations_off";

async fn disable_continuations(lab: &Lab) {
    let limits = LedgerSystemLimits {
        max_hops: 0,
        ..LedgerSystemLimits::DEFAULT
    };
    lab.store()
        .set_ledger_system_limits(lab.case.browser(), lab.case.owner(), &lab.c, Some(&limits))
        .await
        .unwrap();
}

fn checkpoint(task: LedgerTaskId, revision: i64) -> WorkChange {
    WorkChange::Checkpoint(TaskCheckpoint {
        task_id: task,
        expected_revision: Some(revision),
        checkpoint: "The sample section is ready.".into(),
        next_step: Some("Check the sample references.".into()),
    })
}

fn timed_wait(task: LedgerTaskId, until_ms: i64) -> WorkChange {
    match wait(task, until_ms) {
        LedgerCommand::TaskWait(wait) => WorkChange::Wait(wait),
        _ => unreachable!(),
    }
}

async fn work_counts(lab: &Lab) -> Vec<i64> {
    let mut counts = Vec::new();
    for query in [
        "SELECT count(*) FROM ledger_tasks",
        "SELECT count(*) FROM ledger_requests",
        "SELECT count(*) FROM ledger_responses",
        "SELECT count(*) FROM ledger_dependencies",
        "SELECT count(*) FROM ledger_continuations",
        "SELECT count(*) FROM ledger_system_continuations",
        "SELECT count(*) FROM agent_timers",
        "SELECT count(*) FROM messages",
        "SELECT count(*) FROM outbox",
        "SELECT count(*) FROM production_runs",
    ] {
        counts.push(lab.count(query).await);
    }
    counts
}

#[tokio::test]
async fn work_contract_preserves_result_with_a_durable_held_wait_and_replays_it() {
    let lab = Lab::new().await;
    let task = lab.task("held-result").await;
    disable_continuations(&lab).await;
    let work = read(&lab).await;
    let revision = work.tasks[0].revision;
    let counts = work_counts(&lab).await;
    let command = batch(
        &work,
        vec![
            checkpoint(task, revision),
            timed_wait(task, now_ms() + 60_000),
        ],
        None,
    );
    let receipt = lab.agent("held-result", command.clone()).await.unwrap();
    assert!(receipt.applied && !receipt.duplicate);
    assert_eq!(receipt.note.as_deref(), Some(HOLD));
    assert_eq!(receipt.changes.len(), 2);
    assert!(receipt.changes[0].applied);
    let held = &receipt.changes[1];
    assert_eq!(held.kind, "task.wait");
    assert!(!held.applied);
    assert_eq!(held.note.as_deref(), Some(HOLD));
    assert_eq!(held.task.as_ref().unwrap().id, task);
    assert_eq!(held.task.as_ref().unwrap().revision, revision + 1);
    assert!(held.system_continuation.is_none());
    assert!(held.continuation.is_none());
    assert!(held.request.is_none());
    let recorded = lab.detail(task).await.task;
    assert_eq!(recorded.revision, revision + 1);
    assert_eq!(
        recorded.checkpoint.as_deref(),
        Some("The sample section is ready.")
    );
    assert_eq!(
        recorded.next_step.as_deref(),
        Some("Check the sample references.")
    );
    assert!(recorded.next_check_ms.is_none());
    assert_eq!(work_counts(&lab).await, counts);

    let stored: String = sqlx::query_scalar(
        "SELECT receipt FROM ledger_command_receipts WHERE owner_id=? AND scope=? AND command_id=?",
    )
    .bind(lab.case.owner().to_string())
    .bind(format!("agent:{}", lab.c))
    .bind("held-result")
    .fetch_one(&lab.store().pool)
    .await
    .unwrap();
    assert_eq!(
        serde_json::from_str::<LedgerReceipt>(&stored).unwrap(),
        receipt
    );
    let receipts = lab
        .count("SELECT count(*) FROM ledger_command_receipts")
        .await;

    // A retry preserves the recorded refusal even if policy now permits waits.
    lab.store()
        .set_ledger_system_limits(lab.case.browser(), lab.case.owner(), &lab.c, None)
        .await
        .unwrap();
    let replay = lab.agent("held-result", command).await.unwrap();
    assert!(replay.duplicate);
    assert_eq!(
        LedgerReceipt {
            duplicate: false,
            ..replay
        },
        receipt
    );
    assert_eq!(lab.detail(task).await.task.revision, revision + 1);
    assert_eq!(work_counts(&lab).await, counts);
    assert_eq!(
        lab.count("SELECT count(*) FROM ledger_command_receipts")
            .await,
        receipts
    );
    lab.finish().await;
}

#[tokio::test]
async fn work_contract_wait_only_keeps_the_hold_without_claiming_work_applied() {
    let lab = Lab::new().await;
    let task = lab.task("held-only").await;
    disable_continuations(&lab).await;
    let work = read(&lab).await;
    let revision = work.tasks[0].revision;
    let counts = work_counts(&lab).await;
    let receipt = lab
        .agent(
            "held-only",
            batch(&work, vec![timed_wait(task, now_ms() + 60_000)], None),
        )
        .await
        .unwrap();
    assert!(!receipt.applied);
    assert_eq!(receipt.note.as_deref(), Some(HOLD));
    assert_eq!(receipt.changes[0].note.as_deref(), Some(HOLD));
    assert_eq!(receipt.changes[0].task.as_ref().unwrap().id, task);
    assert_eq!(receipt.changes[0].task.as_ref().unwrap().revision, revision);
    assert_eq!(lab.detail(task).await.task.revision, revision);
    assert_eq!(read(&lab).await.work_revision, work.work_revision);
    assert_eq!(work_counts(&lab).await, counts);
    lab.finish().await;
}

#[tokio::test]
async fn work_contract_held_wait_does_not_absorb_validation_scope_or_stop_errors() {
    let lab = Lab::new().await;
    let task = lab.task("held-validation").await;
    disable_continuations(&lab).await;
    let other = lab.case.conversation("other-work-scope").await;
    let grant = lab.case.grant(&other).await;
    lab.case.running_turn(&other, "other-turn").await;
    lab.store()
        .ledger_enroll(lab.case.browser(), lab.case.owner(), &other, true)
        .await
        .unwrap();
    let other_task = lab
        .store()
        .ledger_agent_command(
            &grant,
            &other,
            &env(
                "other-task",
                LedgerCommand::TaskCreate(create("other-task")),
            ),
        )
        .await
        .unwrap()
        .task
        .unwrap()
        .id;
    let work = read(&lab).await;
    let revision = work.tasks[0].revision;
    let counts = work_counts(&lab).await;
    let receipts = lab
        .count("SELECT count(*) FROM ledger_command_receipts")
        .await;
    let until = now_ms() + 60_000;
    let malformed = WorkChange::Wait(TaskWait {
        task_id: task,
        until_ms: until,
        timezone: String::new(),
        reason: "Check the sample references.".into(),
    });
    for (id, expected, wait, error) in [
        (
            "malformed-wait",
            revision,
            malformed,
            ResourceError::Invalid,
        ),
        (
            "expired-wait",
            revision,
            timed_wait(task, 1),
            ResourceError::Conflict("ledger_wait_out_of_range"),
        ),
        (
            "other-scope-wait",
            revision,
            timed_wait(other_task, until),
            ResourceError::NotFound,
        ),
        (
            "stale-result",
            revision + 1,
            timed_wait(task, until),
            ResourceError::Conflict("ledger_revision_conflict"),
        ),
    ] {
        assert_eq!(
            lab.agent(
                id,
                batch(&work, vec![checkpoint(task, expected), wait], None)
            )
            .await,
            Err(error),
            "{id}"
        );
        assert!(lab.detail(task).await.task.checkpoint.is_none());
        assert_eq!(read(&lab).await.work_revision, work.work_revision);
        assert_eq!(work_counts(&lab).await, counts);
    }

    let no_change = TurnDispositionRecord {
        run_id: lab.run,
        input_message_id: lab.input,
        expected_revision: work.work_revision.unwrap().run_disposition,
        summary: "Informational turn".into(),
        no_change: true,
        unreconciled_reason: None,
        tasks: vec![],
        reconciles: vec![],
    };
    let changes = vec![checkpoint(task, revision), timed_wait(task, until)];
    assert_eq!(
        lab.agent(
            "invalid-next",
            batch(&work, changes.clone(), Some(no_change))
        )
        .await,
        Err(ResourceError::Conflict("ledger_turn_tasks_missing"))
    );
    assert!(lab.detail(task).await.task.checkpoint.is_none());
    assert_eq!(read(&lab).await.work_revision, work.work_revision);
    assert_eq!(work_counts(&lab).await, counts);
    assert_eq!(
        lab.count("SELECT count(*) FROM ledger_command_receipts")
            .await,
        receipts
    );

    lab.case.owner_stop(&lab.c).await;
    let stopped_counts = work_counts(&lab).await;
    assert_eq!(
        lab.agent("stopped-wait", batch(&work, changes, None)).await,
        Err(ResourceError::Conflict("ledger_no_running_turn"))
    );
    assert!(lab.detail(task).await.task.checkpoint.is_none());
    assert_eq!(work_counts(&lab).await, stopped_counts);
    lab.finish().await;
}
