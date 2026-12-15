use super::*;

#[tokio::test]
async fn continuous_planning_without_a_decision_stops_visibly_without_asking_the_owner() {
    finish_without_decision(false).await;
}

#[tokio::test]
async fn continuous_planning_preserves_one_existing_concrete_owner_approval() {
    finish_without_decision(true).await;
}

async fn finish_without_decision(open_approval: bool) {
    let lab = Lab::new().await;
    let (goal, task) = setup(&lab, 1).await;
    let result = evidence(&lab, goal, task, "failed").await;
    lab.agent(
        "result",
        LedgerCommand::ContinuousGoalResult(result.clone()),
    )
    .await
    .unwrap();
    lab.case.fail_turn(&lab.c).await;
    let sup = lab
        .store()
        .authorize_timer_supervisor(lab.case.token())
        .await
        .unwrap();
    let tick = sup.advance_ledger_system(false, &[]).await.unwrap();
    assert_eq!((tick.recovered, tick.admitted), (1, 1));
    assert_eq!(
        sup.advance_ledger_system(false, &[])
            .await
            .unwrap()
            .admitted,
        0
    );
    sup.retire_timer_supervisor().await.unwrap();

    let planning: String = sqlx::query_scalar(
        "SELECT m.text FROM ledger_goal_iterations i JOIN ledger_system_continuations s ON s.id=i.planning_id
        JOIN messages m ON m.id=s.message_id",
    ).fetch_one(&lab.store().pool).await.unwrap();
    assert!(planning.contains("Do not repeat the underlying task"));
    lab.case.run_queued_turn(&lab.c, "planning").await;
    let request = if open_approval {
        Some(
            lab.open(
                "approve-source",
                approval("approve-source", Some(task), 'c'),
            )
            .await
            .id,
        )
    } else {
        None
    };
    lab.case
        .finish_turn(&lab.c, "planning-without-decision")
        .await;
    let sup = lab
        .store()
        .authorize_timer_supervisor(lab.case.token())
        .await
        .unwrap();
    assert_eq!(
        sup.advance_ledger_system(false, &[])
            .await
            .unwrap()
            .admitted,
        0
    );
    assert_eq!(
        sup.advance_ledger_system(false, &[])
            .await
            .unwrap()
            .admitted,
        0
    );
    sup.retire_timer_supervisor().await.unwrap();
    assert_eq!(
        lab.count("SELECT count(*) FROM ledger_system_continuations")
            .await,
        1
    );
    let requests = lab.detail(task).await.requests;
    assert_eq!(
        requests
            .iter()
            .map(|request| request.id)
            .collect::<Vec<_>>(),
        request.into_iter().collect::<Vec<_>>()
    );
    let status = super::outcomes::status(&lab).await;
    if let Some(request_id) = request {
        assert_eq!(status.hold.as_deref(), Some("continuous_needs_owner"));
        assert_eq!(
            status.latest.unwrap().decision,
            Some(IterationDecision::OwnerRequest { request_id })
        );
    } else {
        assert_eq!(status.hold.as_deref(), Some("continuous_planning_stuck"));
        assert!(status.status_line.unwrap().contains("no next action"));
        assert!(status.owner_question.is_none());
    }
    lab.finish().await;
}

#[tokio::test]
async fn continuous_stop_disable_and_explicit_wait_do_not_admit() {
    for case in ["stop", "disable", "goal-edited", "wait"] {
        let lab = Lab::new().await;
        let (goal, task) = setup(&lab, 2).await;
        let result = evidence(&lab, goal, task, "failed").await;
        lab.agent(
            "result",
            LedgerCommand::ContinuousGoalResult(result.clone()),
        )
        .await
        .unwrap();
        if case == "wait" {
            lab.agent(
                "record-wait",
                LedgerCommand::TaskWait(TaskWait {
                    task_id: task,
                    until_ms: now_ms() + 60_000,
                    timezone: "UTC".into(),
                    reason: "Wait for an independent review.".into(),
                }),
            )
            .await
            .unwrap();
            assert_eq!(
                lab.agent("blocked-by-prior-wait", next(&result)).await,
                Err(ResourceError::Conflict("continuous_wait_or_limits"))
            );
            let dependency_key = lab.detail(task).await.dependencies[0]
                .dependency_key
                .clone();
            lab.agent(
                "wait",
                LedgerCommand::ContinuousGoalDecide(ContinuousGoalDecide {
                    goal_id: goal,
                    evidence_id: result.evidence_id,
                    decision: IterationDecision::Wait {
                        actor: "Fixture reviewer".into(),
                        condition: "Review is returned".into(),
                        reason: "The input is incomplete".into(),
                        dependency_key: Some(dependency_key),
                    },
                }),
            )
            .await
            .unwrap();
            lab.case.finish_turn(&lab.c, "finish-wait").await;
        } else {
            lab.agent("select", next(&result)).await.unwrap();
            if case == "stop" {
                lab.case.owner_stop(&lab.c).await;
            } else {
                if case == "disable" {
                    lab.owner("disable", policy(goal, task, 1, 0))
                        .await
                        .unwrap();
                } else {
                    lab.owner(
                        "goal-edited",
                        LedgerCommand::GoalSet(GoalSet {
                            target: GoalSetTarget::Edit {
                                goal_id: goal,
                                expected_revision: 1,
                            },
                            position: None,
                            tell_thread: false,
                            fields: GoalFields {
                                title: "Synthetic comparison".into(),
                                objective: "Verify the revised dataset requirements.".into(),
                                status: GoalStatus::Active,
                                progress: None,
                                next_step: None,
                            },
                        }),
                    )
                    .await
                    .unwrap();
                }
                lab.case.finish_turn(&lab.c, "finish-held").await;
            }
        }
        let sup = lab
            .store()
            .authorize_timer_supervisor(lab.case.token())
            .await
            .unwrap();
        assert_eq!(
            sup.advance_ledger_system(false, &[])
                .await
                .unwrap()
                .admitted,
            0,
            "{case}"
        );
        sup.retire_timer_supervisor().await.unwrap();
        lab.finish().await;
    }
}

#[tokio::test]
async fn queued_goal_withdrawal_rechecks_expired_blocker_and_persistent_revocation() {
    use orkestr_v2_application::runtime::RuntimeStoreError;
    use orkestr_v2_contracts::{ExecutionWindowRequest, QueuedWindowState, QueuedWindowWithdrawal};

    for gate in [
        "expired blocker",
        "active blocker",
        "disabled",
        "revoked grant",
    ] {
        let lab = Lab::new().await;
        let (goal, task) = setup(&lab, 2).await;
        let result = evidence(&lab, goal, task, "failed").await;
        lab.agent(
            "result",
            LedgerCommand::ContinuousGoalResult(result.clone()),
        )
        .await
        .unwrap();
        lab.agent("select", next(&result)).await.unwrap();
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

        let queue = lab
            .store()
            .execution_window_queue_authenticated(lab.case.browser(), Some(&lab.c))
            .await
            .unwrap();
        assert_eq!(queue.len(), 1);
        let row = &queue[0];
        let input = ExecutionWindowRequest {
            request_key: row.request_key.clone(),
            input_message_id: row.input_message_id.clone(),
            input_event_id: row.input_event_id.clone(),
            input_request_key: row.input_request_key.clone(),
            expected_generation: 0,
            window_id: None,
            predecessor_window_id: None,
        };

        match gate {
            "disabled" => {
                lab.owner("disable", policy(goal, task, 1, 0))
                    .await
                    .unwrap();
            }
            "revoked grant" => {
                lab.store()
                    .revoke_agent_timer_grant(lab.case.browser(), lab.case.owner(), &lab.c)
                    .await
                    .unwrap();
            }
            _ => {
                lab.agent(
                    "new-blocker",
                    LedgerCommand::RequestOpen(ask("new-blocker", Some(task))),
                )
                .await
                .unwrap();
            }
        }
        lab.case.finish_turn(&lab.c, "finish-score").await;
        assert!(
            matches!(
                lab.store()
                    .inspect_execution_window_request_authenticated(
                        lab.case.browser(),
                        &lab.c,
                        &input
                    )
                    .await,
                Err(RuntimeStoreError::Fenced)
            ),
            "{gate}"
        );
        if gate == "expired blocker" {
            // Advance this blocker's effective deadline between the dispatch
            // probe and the writer without sleeping or changing its state.
            sqlx::query("UPDATE ledger_requests SET expires_ms=1 WHERE request_key='new-blocker'")
                .execute(&lab.store().pool)
                .await
                .unwrap();
        }
        let settled = lab
            .store()
            .withdraw_queued_execution_window_authenticated(
                lab.case.browser(),
                &lab.c,
                &input.request_key,
                QueuedWindowWithdrawal::InputUnavailable,
            )
            .await
            .unwrap();
        if gate == "expired blocker" {
            assert_eq!(settled, *row);
            assert_eq!(
                lab.count("SELECT count(*) FROM ledger_continuations WHERE state='queued'")
                    .await,
                1
            );
            let admission = lab
                .store()
                .admit_execution_window_authenticated(lab.case.browser(), &lab.c, &input)
                .await
                .unwrap();
            assert!(!admission.duplicate);
            assert!(
                lab.store()
                    .admit_execution_window_authenticated(lab.case.browser(), &lab.c, &input)
                    .await
                    .unwrap()
                    .duplicate
            );
            lab.case
                .run_queued_turn(&lab.c, "automatic-successor")
                .await;
            assert_eq!(
                lab.case.running_run(&lab.c).await.1,
                input.input_message_id.0
            );
            assert_eq!(
                lab.count("SELECT count(*) FROM production_runs WHERE role='deep'")
                    .await,
                2
            );
            lab.case.finish_turn(&lab.c, "finish-successor").await;
            assert_eq!(
                lab.count("SELECT count(*) FROM execution_window_queue WHERE state='dispatched'")
                    .await,
                1
            );
            lab.finish().await;
            continue;
        }
        assert_eq!(settled.state, QueuedWindowState::Withdrawn, "{gate}");
        assert_eq!(
            settled.withdrawal,
            Some(QueuedWindowWithdrawal::InputUnavailable)
        );
        assert_eq!(
            lab.count("SELECT count(*) FROM ledger_continuations WHERE state='cancelled'")
                .await,
            1
        );
        assert_eq!(
            lab.count("SELECT count(*) FROM owner_input_retirements")
                .await,
            1
        );
        assert_eq!(
            lab.count("SELECT count(*) FROM production_runs WHERE role='deep'")
                .await,
            1
        );
        assert_eq!(
            lab.count("SELECT count(*) FROM reasoning_inbox WHERE state='retired'")
                .await,
            1
        );
        lab.finish().await;
    }
}

#[tokio::test]
async fn later_wait_supersedes_continuous_action_without_a_task_revision_change() {
    let lab = Lab::new().await;
    let (goal, task) = setup(&lab, 2).await;
    let result = evidence(&lab, goal, task, "failed").await;
    lab.agent(
        "result",
        LedgerCommand::ContinuousGoalResult(result.clone()),
    )
    .await
    .unwrap();
    let continuous = lab
        .agent("select", next(&result))
        .await
        .unwrap()
        .system_continuation
        .unwrap();
    let wait = lab
        .agent(
            "wait-first",
            LedgerCommand::TaskWait(TaskWait {
                task_id: task,
                until_ms: now_ms() + 60_000,
                timezone: "UTC".into(),
                reason: "Wait for the independent sample.".into(),
            }),
        )
        .await
        .unwrap()
        .system_continuation
        .unwrap();
    assert_eq!(
        lab.detail(task).await.task.revision,
        result.expected_task_revision
    );
    lab.case.finish_turn(&lab.c, "await-sample").await;
    let supervisor = lab
        .store()
        .authorize_timer_supervisor(lab.case.token())
        .await
        .unwrap();
    let tick = supervisor.advance_ledger_system(false, &[]).await.unwrap();
    assert_eq!((tick.admitted, tick.closed), (0, 1));
    let state: String =
        sqlx::query_scalar("SELECT state FROM ledger_system_continuations WHERE id=?")
            .bind(continuous.id.to_string())
            .fetch_one(&lab.store().pool)
            .await
            .unwrap();
    assert_eq!(state, "cancelled");
    sqlx::query("UPDATE ledger_system_continuations SET due_ms=1 WHERE id=?")
        .bind(wait.id.to_string())
        .execute(&lab.store().pool)
        .await
        .unwrap();
    assert_eq!(
        supervisor
            .advance_ledger_system(false, &[])
            .await
            .unwrap()
            .admitted,
        1
    );
    supervisor.retire_timer_supervisor().await.unwrap();
    lab.finish().await;
}
