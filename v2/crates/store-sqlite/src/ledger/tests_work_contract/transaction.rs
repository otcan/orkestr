use super::*;

#[tokio::test]
async fn work_contract_wait_receipt_rolls_back_with_an_invalid_disposition() {
    let lab = Lab::new().await;
    let task = lab.task("scheduled-sample").await;
    let work = read(&lab).await;
    let changes = vec![match wait(task, now_ms() + 60_000) {
        LedgerCommand::TaskWait(wait) => WorkChange::Wait(wait),
        _ => unreachable!(),
    }];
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
    assert!(lab
        .agent(
            "invalid-wait",
            batch(&work, changes.clone(), Some(no_change))
        )
        .await
        .is_err());
    assert_eq!(
        lab.count("SELECT count(*) FROM ledger_system_continuations")
            .await,
        0
    );
    let stored = lab
        .agent("scheduled-wait", batch(&work, changes, None))
        .await
        .unwrap();
    assert!(stored.changes[0].system_continuation.is_some());
    assert_eq!(
        lab.count("SELECT count(*) FROM ledger_system_continuations")
            .await,
        1
    );
}

#[tokio::test]
async fn work_contract_generic_owner_attribution_cannot_supply_a_mandate() {
    let mut lab = Lab::new().await;
    lab.case.finish_turn(&lab.c, "initial").await;
    lab.case
        .message(
            &lab.c,
            "generic",
            "Prepare a sample report.",
            Some(InputAuthor::Owner),
            false,
        )
        .await;
    lab.case.run_queued_turn(&lab.c, "generic").await;
    (lab.run, lab.input) = lab.case.running_run(&lab.c).await;
    let goal = LedgerGoalId(Uuid::new_v4());
    let goal_change = task_goal(&lab, goal).await;
    let changes = vec![
        brief("This should roll back."),
        goal_change,
        follow_on(create("forged"), goal, lab.input),
    ];
    assert_eq!(
        lab.agent("forged", batch(&read(&lab).await, changes, None))
            .await,
        Err(source::NOT_OWNER)
    );
    assert!(read(&lab).await.brief.is_none());
    assert_eq!(lab.count("SELECT count(*) FROM ledger_tasks").await, 0);
    assert_eq!(lab.count("SELECT count(*) FROM ledger_goals").await, 0);
}

#[tokio::test]
async fn work_contract_result_and_next_disposition_commit_atomically() {
    let lab = Lab::new().await;
    let task = lab.task("checkpoint-and-next").await;
    let work = read(&lab).await;
    let revision = work.tasks[0].revision;
    let changes = vec![WorkChange::Checkpoint(TaskCheckpoint {
        task_id: task,
        expected_revision: Some(revision),
        checkpoint: "The sample section is ready.".into(),
        next_step: Some("Check the sample references.".into()),
    })];
    let mut next = TurnDispositionRecord {
        run_id: lab.run,
        input_message_id: lab.input,
        expected_revision: work.work_revision.unwrap().run_disposition,
        summary: "One section is ready and the references remain.".into(),
        no_change: false,
        unreconciled_reason: None,
        tasks: vec![TaskTurnDisposition {
            task_id: task,
            expected_revision: revision,
            state: TaskWorkState::WorkingInternally,
            summary: "One section is ready.".into(),
            next_action: Some("Check the sample references.".into()),
            responsible: ResponsibleParty::Agent {
                conversation_id: lab.c.clone(),
            },
            request_id: None,
            dependency_key: None,
            continuation_id: None,
            goal_next: None,
        }],
        reconciles: vec![],
    };
    assert_eq!(
        lab.agent(
            "bad-next",
            batch(&work, changes.clone(), Some(next.clone()))
        )
        .await,
        Err(ResourceError::Conflict("ledger_revision_conflict"))
    );
    assert!(lab.detail(task).await.task.checkpoint.is_none());
    assert_eq!(read(&lab).await.work_revision, work.work_revision);
    next.tasks[0].expected_revision += 1;
    let stored = lab
        .agent("good-next", batch(&work, changes, Some(next)))
        .await
        .unwrap();
    assert_eq!(stored.turn_disposition.unwrap().status, "recorded");
    assert_eq!(
        lab.detail(task).await.task.checkpoint.as_deref(),
        Some("The sample section is ready.")
    );
    assert_eq!(
        lab.count("SELECT count(*) FROM ledger_system_continuations")
            .await,
        0
    );
}

#[tokio::test]
async fn work_contract_attention_metadata_follows_only_the_exact_request_revision() {
    let lab = Lab::new().await;
    let task = lab.task("attention").await;
    let mut question = ask("sample-question", Some(task));
    let opened = lab
        .agent("question", LedgerCommand::RequestOpen(question.clone()))
        .await
        .unwrap()
        .request
        .unwrap();
    let change = WorkChange::Attention(WorkAttentionUpdate {
        request_id: opened.id,
        expected_request_revision: opened.revision,
        affected_action: Some("Choose the sample cutoff.".into()),
        resurface_when: Some("The sample deadline changes.".into()),
        presentation: None,
    });
    lab.agent(
        "attention",
        batch(&read(&lab).await, vec![change.clone()], None),
    )
    .await
    .unwrap();
    let readback = read(&lab).await;
    assert_eq!(
        readback.requests[0]
            .attention
            .as_ref()
            .unwrap()
            .affected_action
            .as_deref(),
        Some("Choose the sample cutoff.")
    );
    assert!(readback.requests[0].blocking);
    assert_eq!(readback.requests[0].state, RequestState::Open);
    question.question = "Which revised sample cutoff should we use?".into();
    lab.agent("revise-question", LedgerCommand::RequestOpen(question))
        .await
        .unwrap();
    assert!(read(&lab).await.requests[0].attention.is_none());
    assert_eq!(
        lab.agent(
            "stale-attention",
            batch(&read(&lab).await, vec![change], None)
        )
        .await,
        Err(ResourceError::Conflict("ledger_revision_conflict"))
    );
}

#[tokio::test]
async fn work_contract_stop_cuts_the_old_run_off_from_commits() {
    let lab = Lab::new().await;
    let stale = read(&lab).await;
    lab.case.owner_stop(&lab.c).await;
    assert!(matches!(
        lab.agent(
            "after-stop",
            batch(&stale, vec![brief("Superseded.")], None)
        )
        .await,
        Err(ResourceError::Conflict("ledger_no_running_turn"))
    ));
    assert_eq!(
        lab.count("SELECT count(*) FROM ledger_work_briefs").await,
        0
    );
}

#[tokio::test]
async fn work_contract_unavailable_context_is_not_an_empty_work_revision() {
    let lab = Lab::new().await;
    sqlx::query("DROP TABLE ledger_work_briefs")
        .execute(&lab.store().pool)
        .await
        .unwrap();
    assert!(matches!(
        lab.store()
            .ledger_agent_work(&lab.grant, &lab.c, None)
            .await,
        Err(ResourceError::Unavailable)
    ));
    let snapshot = lab
        .store()
        .ledger_agent_snapshot(&lab.grant, &lab.c)
        .await
        .unwrap();
    let work = snapshot.current_work.unwrap();
    assert_eq!(work.state, CurrentWorkState::Unavailable);
    assert_eq!(work.work_revision, None);
}
