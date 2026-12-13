use super::{tests_fixture::*, *};

async fn setup(lab: &Lab, cap: u8) -> (LedgerGoalId, LedgerTaskId) {
    lab.store()
        .set_task_center_goals(lab.case.browser(), lab.case.owner(), &lab.c, true)
        .await
        .unwrap();
    let goal = lab
        .owner(
            "continuous-goal",
            LedgerCommand::GoalSet(GoalSet {
                target: GoalSetTarget::Create {
                    conversation_id: lab.c.clone(),
                },
                position: None,
                tell_thread: false,
                fields: GoalFields {
                    title: "Synthetic comparison".into(),
                    objective: "Verify which synthetic dataset is suitable.".into(),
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
        .id;
    let task = lab
        .owner(
            "standing-task",
            LedgerCommand::TaskOwnerCreate(TaskOwnerCreate {
                conversation_id: lab.c.clone(),
                title: "Compare synthetic datasets".into(),
                done_when: "Record the reproducible evaluation.".into(),
                due_ms: None,
                goal_id: Some(goal),
                source_message_ids: Vec::new(),
                origin: TaskLinkOrigin::Owner,
                start_now: true,
            }),
        )
        .await
        .unwrap()
        .task
        .unwrap()
        .id;
    let cmd = policy(goal, task, 0, cap);
    assert_eq!(
        lab.agent("forbidden-opt-in", cmd.clone()).await,
        Err(ResourceError::Unauthorized)
    );
    lab.owner("opt-in", cmd).await.unwrap();
    (goal, task)
}

fn policy(goal: LedgerGoalId, task: LedgerTaskId, revision: i64, cap: u8) -> LedgerCommand {
    LedgerCommand::ContinuousGoalPolicy(ContinuousGoalPolicy {
        goal_id: goal,
        task_id: task,
        expected_goal_revision: 1,
        expected_policy_revision: revision,
        max_wakes: cap,
    })
}

async fn evidence(
    lab: &Lab,
    goal: LedgerGoalId,
    task: LedgerTaskId,
    key: &str,
) -> ContinuousGoalResult {
    let checkpoint = lab
        .agent(
            &format!("{key}-checkpoint"),
            LedgerCommand::TaskCheckpoint(TaskCheckpoint {
                task_id: task,
                expected_revision: None,
                checkpoint: format!("Synthetic result {key}: first dataset failed validation"),
                next_step: Some("Review alternative datasets".into()),
            }),
        )
        .await
        .unwrap();
    let marked = lab
        .agent(
            &format!("{key}-evidence"),
            LedgerCommand::WorkProgressRecord(WorkProgressRecord {
                subject: WorkSubject::Task { id: task },
                expected_revision: checkpoint.task.unwrap().revision,
                progress_kind: ProgressKind::Checkpoint,
                summary: "First synthetic dataset failed validation".into(),
                evidence: EvidenceInput {
                    kind: WorkEvidenceKind::Receipt,
                    source_id: checkpoint.event_sequence.to_string(),
                    source_ms: now_ms(),
                    verification: Verification::Reported,
                    reason: "Exact synthetic checkpoint".into(),
                },
            }),
        )
        .await
        .unwrap();
    let marked = marked.work.unwrap();
    ContinuousGoalResult {
        goal_id: goal,
        expected_goal_revision: 1,
        expected_task_revision: marked.revision,
        expected_policy_revision: 1,
        evidence_id: marked.evidence_id.unwrap(),
        outcome: IterationOutcome::Negative,
    }
}

fn next(result: &ContinuousGoalResult) -> LedgerCommand {
    LedgerCommand::ContinuousGoalDecide(ContinuousGoalDecide {
        goal_id: result.goal_id,
        evidence_id: result.evidence_id,
        decision: IterationDecision::Continue {
            action: "Validate the clean synthetic dataset".into(),
            reason: "Its manifest meets the input requirements".into(),
            alternatives: vec![RejectedAlternative {
                action: "Reuse the first sample".into(),
                reason: "Its checksum failed".into(),
            }],
        },
    })
}

#[tokio::test]
async fn continuous_negative_result_reaches_one_new_run_with_a_distinct_action() {
    let lab = Lab::new().await;
    let (goal, task) = setup(&lab, 2).await;
    let result = evidence(&lab, goal, task, "failed-sample").await;
    let mut invalid = result.clone();
    invalid.evidence_id = Uuid::new_v4();
    assert_eq!(
        lab.agent(
            "unknown-evidence",
            LedgerCommand::ContinuousGoalResult(invalid)
        )
        .await,
        Err(ResourceError::Conflict(
            "continuous_result_requires_checkpoint_evidence"
        )),
    );
    let command = LedgerCommand::ContinuousGoalResult(result.clone());
    let (a, b) = tokio::join!(
        lab.agent("result", command.clone()),
        lab.agent("result", command)
    );
    let (a, b) = (a.unwrap(), b.unwrap());
    assert_ne!(a.duplicate, b.duplicate);
    assert_eq!(
        lab.agent(
            "another-result-command",
            LedgerCommand::ContinuousGoalResult(result.clone())
        )
        .await
        .unwrap()
        .note
        .as_deref(),
        Some("continuous_result_already_recorded")
    );
    assert!(lab.count(ROLLBACK_0127_CHECK).await > 0);
    assert_eq!(
        lab.agent(
            "unverified-completion",
            LedgerCommand::ContinuousGoalDecide(ContinuousGoalDecide {
                goal_id: goal,
                evidence_id: result.evidence_id,
                decision: IterationDecision::Complete {
                    expected_goal_revision: 1
                },
            })
        )
        .await,
        Err(ResourceError::Conflict(
            "ledger_turn_goal_completion_unverified"
        ))
    );
    let planned = lab.agent("select", next(&result)).await.unwrap();
    assert!(planned.applied);
    let continuation = planned.system_continuation.unwrap().id;
    lab.case.finish_turn(&lab.c, "finish-score").await;
    let supervisor = lab
        .store()
        .authorize_timer_supervisor(lab.case.token())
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

    let reopened = crate::Store::open(&lab.case.database()).await.unwrap();
    let supervisor = reopened
        .authorize_timer_supervisor(lab.case.token())
        .await
        .unwrap();
    assert_eq!(
        supervisor
            .advance_ledger_system(false, &[])
            .await
            .unwrap()
            .admitted,
        0
    );
    supervisor.retire_timer_supervisor().await.unwrap();
    reopened.close().await;

    let input_id: String =
        sqlx::query_scalar("SELECT message_id FROM ledger_system_continuations WHERE id=?")
            .bind(continuation.to_string())
            .fetch_one(&lab.store().pool)
            .await
            .unwrap();
    let text: String = sqlx::query_scalar("SELECT text FROM messages WHERE id=?")
        .bind(&input_id)
        .fetch_one(&lab.store().pool)
        .await
        .unwrap();
    assert!(text.contains("Validate the clean synthetic dataset"));
    let queued_page = lab
        .store()
        .task_center_goals(lab.case.browser(), lab.case.owner(), &lab.c)
        .await
        .unwrap();
    let queued = queued_page.goals[0]
        .continuous
        .as_ref()
        .unwrap()
        .latest
        .as_ref()
        .unwrap();
    assert_eq!(queued.continuation_state.as_deref(), Some("queued"));
    assert_eq!(queued.run_id, None);
    assert_eq!(queued.run_state, None);
    lab.case
        .run_queued_turn(&lab.c, "automatic-successor")
        .await;
    let (run, input) = lab.case.running_run(&lab.c).await;
    assert_ne!(run, lab.run);
    assert_eq!(input.to_string(), input_id);
    assert_eq!(
        lab.count("SELECT count(*) FROM ledger_goal_iterations")
            .await,
        1
    );
    let before = lab.count("SELECT count(*) FROM ledger_events").await;
    let snapshot = lab
        .store()
        .ledger_agent_snapshot(&lab.grant, &lab.c)
        .await
        .unwrap();
    let status = snapshot
        .goals
        .iter()
        .find(|row| row.id == goal)
        .unwrap()
        .continuous
        .as_ref()
        .unwrap();
    assert_eq!(status.wakes_used, 1);
    let latest = status.latest.as_ref().unwrap();
    assert_eq!(latest.evidence_id, result.evidence_id);
    assert_eq!(latest.continuation_id, Some(continuation));
    assert_eq!(latest.run_id, Some(run));
    assert_eq!(latest.continuation_state.as_deref(), Some("started"));
    assert_eq!(latest.run_state.as_deref(), Some("starting"));
    let stored_state: String =
        sqlx::query_scalar("SELECT state FROM ledger_continuations WHERE id=?")
            .bind(continuation.to_string())
            .fetch_one(&lab.store().pool)
            .await
            .unwrap();
    assert_eq!(stored_state, "queued");
    assert_eq!(
        before,
        lab.count("SELECT count(*) FROM ledger_events").await
    );
    // The new run can report its own result immediately, even before the
    // asynchronous observer updates the ledger's queue marker.
    let next_result = evidence(&lab, goal, task, "clean-sample").await;
    assert!(
        lab.agent(
            "second-result",
            LedgerCommand::ContinuousGoalResult(next_result.clone())
        )
        .await
        .unwrap()
        .applied
    );
    assert_eq!(
        lab.agent("repeated-selection", next(&next_result)).await,
        Err(ResourceError::Conflict(
            "continuous_action_already_attempted"
        ))
    );
    lab.finish().await;
}

#[tokio::test]
async fn continuous_missing_decision_recovers_one_planning_turn_without_replaying_work() {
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
    assert_eq!(
        lab.agent("over-budget", next(&result)).await,
        Err(ResourceError::Conflict("continuous_budget_exhausted"))
    );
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
    sup.retire_timer_supervisor().await.unwrap();
    assert_eq!(
        lab.count("SELECT count(*) FROM ledger_goal_iterations WHERE recovery_hold IS NOT NULL")
            .await,
        1
    );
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

#[tokio::test]
async fn recovery_waits_for_temporary_limits_and_plans_once_after_they_clear() {
    let lab = Lab::new().await;
    let (goal, task) = setup(&lab, 2).await;
    let result = evidence(&lab, goal, task, "failed").await;
    lab.agent("result", LedgerCommand::ContinuousGoalResult(result))
        .await
        .unwrap();
    let disabled = LedgerSystemLimits {
        per_hour: 0,
        ..LedgerSystemLimits::DEFAULT
    };
    lab.store()
        .set_ledger_system_limits(
            lab.case.browser(),
            lab.case.owner(),
            &lab.c,
            Some(&disabled),
        )
        .await
        .unwrap();
    lab.case.finish_turn(&lab.c, "await-recovery").await;
    let supervisor = lab
        .store()
        .authorize_timer_supervisor(lab.case.token())
        .await
        .unwrap();
    let tick = supervisor.advance_ledger_system(false, &[]).await.unwrap();
    assert_eq!((tick.recovered, tick.admitted), (0, 0));
    assert_eq!(
        lab.count("SELECT count(*) FROM ledger_goal_iterations WHERE recovery_hold IS NOT NULL")
            .await,
        0
    );
    lab.store()
        .set_ledger_system_limits(lab.case.browser(), lab.case.owner(), &lab.c, None)
        .await
        .unwrap();
    let tick = supervisor.advance_ledger_system(false, &[]).await.unwrap();
    assert_eq!((tick.recovered, tick.admitted), (1, 1));
    let tick = supervisor.advance_ledger_system(false, &[]).await.unwrap();
    assert_eq!((tick.recovered, tick.admitted), (0, 0));
    supervisor.retire_timer_supervisor().await.unwrap();
    lab.finish().await;
}

#[tokio::test]
async fn execution_without_an_iteration_result_is_visible_and_never_replayed() {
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
    lab.case.finish_turn(&lab.c, "decision-recorded").await;
    let supervisor = lab
        .store()
        .authorize_timer_supervisor(lab.case.token())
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

    lab.case.run_queued_turn(&lab.c, "missing-result").await;
    lab.case
        .finish_turn(&lab.c, "report-without-iteration")
        .await;
    let page = lab
        .store()
        .task_center_goals(lab.case.browser(), lab.case.owner(), &lab.c)
        .await
        .unwrap();
    let continuous = page.goals[0].continuous.as_ref().unwrap();
    assert_eq!(
        continuous.hold.as_deref(),
        Some("continuous_execution_result_missing")
    );
    assert_eq!(continuous.wakes_used, 1);
    let supervisor = lab
        .store()
        .authorize_timer_supervisor(lab.case.token())
        .await
        .unwrap();
    let tick = supervisor.advance_ledger_system(false, &[]).await.unwrap();
    assert_eq!((tick.recovered, tick.admitted), (0, 0));
    supervisor.retire_timer_supervisor().await.unwrap();
    lab.finish().await;
}

#[tokio::test]
async fn continuous_picker_lists_only_active_owner_standing_tasks() {
    let lab = Lab::new().await;
    let (goal, eligible) = setup(&lab, 2).await;
    let planned = lab
        .owner(
            "planned",
            LedgerCommand::TaskOwnerCreate(TaskOwnerCreate {
                conversation_id: lab.c.clone(),
                title: "Future synthetic work".into(),
                done_when: "Verify future work.".into(),
                due_ms: None,
                goal_id: Some(goal),
                source_message_ids: Vec::new(),
                origin: TaskLinkOrigin::Owner,
                start_now: false,
            }),
        )
        .await
        .unwrap()
        .task
        .unwrap()
        .id;
    let page = lab
        .store()
        .task_center_goals(lab.case.browser(), lab.case.owner(), &lab.c)
        .await
        .unwrap();
    assert!(page.goals[0].state.linked_task_ids.contains(&planned));
    assert_eq!(page.goals[0].continuous_task_options, [eligible]);
    lab.finish().await;
}

mod admission;
