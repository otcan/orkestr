use super::*;

#[tokio::test]
async fn queued_continuous_input_is_rechecked_when_deep_claims_it() {
    for gate in [
        "disable",
        "task revision",
        "new blocker",
        "paused active sibling",
        "paused planned sibling",
    ] {
        let lab = Lab::new().await;
        let (goal, task) = setup(&lab, 1).await;
        let result = evidence(&lab, goal, task, "finished-first").await;
        lab.agent(
            "result",
            LedgerCommand::ContinuousGoalResult(result.clone()),
        )
        .await
        .unwrap();
        let continuation = lab
            .agent("select", next(&result))
            .await
            .unwrap()
            .system_continuation
            .unwrap()
            .id;
        let supervisor = lab
            .store()
            .authorize_timer_supervisor(lab.case.token())
            .await
            .unwrap();
        assert_eq!(
            supervisor
                .advance_ledger_system(true, &[])
                .await
                .unwrap()
                .admitted,
            1
        );
        supervisor.retire_timer_supervisor().await.unwrap();
        let message: String =
            sqlx::query_scalar("SELECT message_id FROM ledger_system_continuations WHERE id=?")
                .bind(continuation.to_string())
                .fetch_one(&lab.store().pool)
                .await
                .unwrap();
        match gate {
            "disable" => {
                lab.owner("disable", policy(goal, task, 1, 0))
                    .await
                    .unwrap();
            }
            "task revision" => {
                lab.owner(
                    "edit-task",
                    LedgerCommand::TaskOwnerEdit(TaskOwnerEdit {
                        task_id: task,
                        expected_revision: result.expected_task_revision,
                        title: Some("New synthetic comparison".into()),
                        status: None,
                        done_when: None,
                        due_ms: None,
                        goal_id: None,
                    }),
                )
                .await
                .unwrap();
            }
            "paused active sibling" | "paused planned sibling" => {
                let sibling = lab
                    .owner(
                        "sibling",
                        LedgerCommand::TaskOwnerCreate(TaskOwnerCreate {
                            conversation_id: lab.c.clone(),
                            title: "Record the independent review".into(),
                            done_when: "Verify the review receipt.".into(),
                            due_ms: None,
                            goal_id: Some(goal),
                            source_message_ids: Vec::new(),
                            origin: TaskLinkOrigin::Owner,
                            start_now: gate == "paused active sibling",
                        }),
                    )
                    .await
                    .unwrap()
                    .task
                    .unwrap()
                    .id;
                lab.owner(
                    "pause-sibling",
                    control(sibling, TaskControlOp::Pause, None),
                )
                .await
                .unwrap();
                assert_eq!(lab.detail(task).await.task.control, TaskControl::Enabled);
                let page = lab
                    .store()
                    .task_center_goals(lab.case.browser(), lab.case.owner(), &lab.c)
                    .await
                    .unwrap();
                assert_eq!(page.goals[0].state.status, GoalStatus::Paused);
                assert!(page.goals[0].continuous_task_options.is_empty());
            }
            _ => {
                lab.agent(
                    "blocker",
                    LedgerCommand::RequestOpen(ask("fixture-blocker", Some(task))),
                )
                .await
                .unwrap();
            }
        }
        lab.case.finish_turn(&lab.c, "finish-score").await;
        lab.case
            .assert_queued_turn_fenced(&lab.c, message.parse().unwrap())
            .await;
        assert_eq!(
            lab.count("SELECT count(*) FROM ledger_continuations WHERE state='cancelled'")
                .await,
            1
        );
        assert_eq!(
            lab.count("SELECT count(*) FROM production_runs WHERE role='deep'")
                .await,
            1
        );
        let page = lab
            .store()
            .task_center_goals(lab.case.browser(), lab.case.owner(), &lab.c)
            .await
            .unwrap();
        assert!(page.goals[0].continuous.is_some());
        lab.finish().await;
    }
}

#[tokio::test]
async fn earlier_wait_wakes_before_pending_iteration_planning() {
    let lab = Lab::new().await;
    let (goal, task) = setup(&lab, 3).await;
    let result = evidence(&lab, goal, task, "first").await;
    let wait = lab
        .agent(
            "ordinary-wait",
            LedgerCommand::TaskWait(TaskWait {
                task_id: task,
                until_ms: now_ms() + 60_000,
                timezone: "UTC".into(),
                reason: "Recheck the fixture".into(),
            }),
        )
        .await
        .unwrap()
        .system_continuation
        .unwrap();
    lab.agent(
        "result",
        LedgerCommand::ContinuousGoalResult(result.clone()),
    )
    .await
    .unwrap();
    assert_eq!(
        lab.agent("try-action", next(&result)).await,
        Err(ResourceError::Conflict("continuous_wait_or_limits"))
    );
    lab.case.finish_turn(&lab.c, "finish-score").await;
    let supervisor = lab
        .store()
        .authorize_timer_supervisor(lab.case.token())
        .await
        .unwrap();
    let tick = supervisor.advance_ledger_system(false, &[]).await.unwrap();
    assert_eq!((tick.admitted, tick.recovered), (0, 0));
    sqlx::query("UPDATE ledger_system_continuations SET due_ms=1 WHERE id=?")
        .bind(wait.id.to_string())
        .execute(&lab.store().pool)
        .await
        .unwrap();
    let tick = supervisor.advance_ledger_system(false, &[]).await.unwrap();
    assert_eq!((tick.admitted, tick.recovered), (1, 0));
    lab.case.run_queued_turn(&lab.c, "ordinary-check").await;
    lab.case.finish_turn(&lab.c, "check-done").await;
    lab.store().ledger_observe(5).await.unwrap();
    let tick = supervisor.advance_ledger_system(false, &[]).await.unwrap();
    assert_eq!((tick.admitted, tick.recovered), (1, 1));
    let tick = supervisor.advance_ledger_system(false, &[]).await.unwrap();
    assert_eq!((tick.admitted, tick.recovered), (0, 0));
    supervisor.retire_timer_supervisor().await.unwrap();
    lab.finish().await;
}

#[tokio::test]
async fn staged_owner_question_stays_pending_until_the_exact_reply_publishes_it() {
    let lab = Lab::new().await;
    let (goal, task) = setup(&lab, 2).await;
    let result = evidence(&lab, goal, task, "missing-input").await;
    lab.agent(
        "result",
        LedgerCommand::ContinuousGoalResult(result.clone()),
    )
    .await
    .unwrap();
    let question = RequestOpen {
        context: Some("The review requires an explicit sample choice.".into()),
        ..ask("fixture-value", Some(task))
    };
    let draft = lab
        .agent("stage-question", LedgerCommand::RequestStage(question))
        .await
        .unwrap()
        .staged_question
        .unwrap();
    lab.agent(
        "await-owner",
        LedgerCommand::ContinuousGoalDecide(ContinuousGoalDecide {
            goal_id: goal,
            evidence_id: result.evidence_id,
            decision: IterationDecision::OwnerRequest {
                request_id: draft.id,
            },
        }),
    )
    .await
    .unwrap();
    let page = lab
        .store()
        .task_center_goals(lab.case.browser(), lab.case.owner(), &lab.c)
        .await
        .unwrap();
    assert!(
        page.goals[0]
            .continuous
            .as_ref()
            .unwrap()
            .latest
            .as_ref()
            .unwrap()
            .request_unpublished
    );
    assert_eq!(lab.count("SELECT count(*) FROM ledger_requests").await, 0);
    lab.case
        .finish_turn_with_parts(
            &lab.c,
            "publish-question",
            &[&format!(
                "{} {}",
                request_ref(draft.number),
                draft.draft.question
            )],
        )
        .await;
    let page = lab
        .store()
        .task_center_goals(lab.case.browser(), lab.case.owner(), &lab.c)
        .await
        .unwrap();
    assert!(
        !page.goals[0]
            .continuous
            .as_ref()
            .unwrap()
            .latest
            .as_ref()
            .unwrap()
            .request_unpublished
    );
    assert_eq!(lab.count("SELECT count(*) FROM ledger_requests").await, 1);
    assert_eq!(
        page.goals[0].continuous.as_ref().unwrap().hold.as_deref(),
        Some("continuous_needs_owner")
    );
    assert_eq!(
        lab.count("SELECT count(*) FROM ledger_system_continuations")
            .await,
        0
    );
    lab.finish().await;
}
