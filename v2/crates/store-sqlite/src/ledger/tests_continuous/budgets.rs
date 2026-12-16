use super::{
    audit::pass,
    outcomes::{finish, follow_up, status, submit},
    *,
};
use orkestr_v2_contracts::InputAuthor;

const EXHAUSTED: &str = "continuous_budget_exhausted";

async fn goal(lab: &Lab, id: LedgerGoalId) -> LedgerGoal {
    lab.store()
        .task_center_goals(lab.case.browser(), lab.case.owner(), &lab.c)
        .await
        .unwrap()
        .goals
        .into_iter()
        .find(|goal| goal.id == id)
        .unwrap()
}

async fn allowance(lab: &Lab, id: LedgerGoalId) -> (u8, u32) {
    let current = goal(lab, id).await.continuous.unwrap();
    (current.max_wakes, current.wakes_used)
}

async fn counts(lab: &Lab) -> (i64, i64, i64) {
    (
        lab.count("SELECT count(*) FROM ledger_system_continuations")
            .await,
        lab.count("SELECT count(*) FROM ledger_goal_iterations")
            .await,
        lab.count("SELECT count(*) FROM ledger_requests").await,
    )
}

async fn quiet(lab: &Lab) {
    let before = counts(lab).await;
    let supervisor = lab
        .store()
        .authorize_timer_supervisor(lab.case.token())
        .await
        .unwrap();
    for _ in 0..3 {
        let tick = supervisor.advance_ledger_system(true, &[]).await.unwrap();
        assert_eq!((tick.recovered, tick.admitted, tick.deferred), (0, 0, 0));
        assert_eq!(counts(lab).await, before);
    }
    supervisor.retire_timer_supervisor().await.unwrap();
}

#[tokio::test]
async fn exact_allowance_and_history_survive_policy_task_and_priority_changes() {
    let lab = Lab::new().await;
    let (id, task) = setup(&lab, 13).await;
    assert_eq!(allowance(&lab, id).await, (13, 0));
    let mut omitted = serde_json::to_value(policy(id, task, 1, 1)).unwrap();
    omitted.as_object_mut().unwrap().remove("max_wakes");
    assert!(serde_json::from_value::<LedgerCommand>(omitted).is_err());
    assert!(
        lab.owner("reduce-allowance", policy(id, task, 1, 1))
            .await
            .unwrap()
            .applied
    );
    assert_eq!(status(&lab).await.policy_revision, 2);

    let mut first = evidence(&lab, id, task, "first").await;
    first.expected_policy_revision = 2;
    let first = submit(&lab, "first-result", first).await;
    lab.agent("first-next", next(&first)).await.unwrap();
    // The final admitted wake has already spent its allowance when the
    // provider claims it. It must remain runnable without a second charge.
    follow_up(&lab, "last-authorized-wake").await;
    assert_eq!(allowance(&lab, id).await, (1, 1));
    let reopened = Store::open(&lab.case.database()).await.unwrap();
    let persisted = reopened
        .task_center_goals(lab.case.browser(), lab.case.owner(), &lab.c)
        .await
        .unwrap()
        .goals
        .remove(0)
        .continuous
        .unwrap();
    assert_eq!((persisted.max_wakes, persisted.wakes_used), (1, 1));
    reopened.close().await;

    let mut last = evidence(&lab, id, task, "last").await;
    last.expected_policy_revision = 2;
    let last = submit(&lab, "last-result", last).await;
    assert_eq!(status(&lab).await.hold.as_deref(), Some(EXHAUSTED));
    let stopped = lab
        .agent(
            "settle-last",
            LedgerCommand::ContinuousGoalDecide(ContinuousGoalDecide {
                goal_id: id,
                evidence_id: last.evidence_id,
                decision: IterationDecision::Stop {
                    reason: "The authorized comparison is finished.".into(),
                },
            }),
        )
        .await
        .unwrap();
    assert!(stopped.applied);
    assert_eq!(
        status(&lab).await.hold.as_deref(),
        Some("continuous_stopped")
    );
    assert_eq!(
        lab.agent("agent-extension", policy(id, task, 2, 2)).await,
        Err(ResourceError::Unauthorized)
    );
    finish(&lab, "last-finished").await;
    quiet(&lab).await;
    assert!(
        !lab.owner("same-cap", policy(id, task, 2, 1))
            .await
            .unwrap()
            .applied
    );
    lab.owner("disable", policy(id, task, 2, 0)).await.unwrap();
    assert_eq!(allowance(&lab, id).await, (0, 1));
    lab.owner("reenable", policy(id, task, 3, 1)).await.unwrap();
    assert_eq!(allowance(&lab, id).await, (1, 1));

    let fields = GoalFields {
        title: "Synthetic comparison".into(),
        objective: "Verify which synthetic dataset is suitable.".into(),
        status: GoalStatus::Active,
        progress: None,
        next_step: None,
    };
    lab.owner(
        "other-goal",
        LedgerCommand::GoalSet(GoalSet {
            target: GoalSetTarget::Create {
                conversation_id: lab.c.clone(),
            },
            position: None,
            tell_thread: false,
            fields: GoalFields {
                title: "Separate synthetic review".into(),
                ..fields.clone()
            },
        }),
    )
    .await
    .unwrap();
    let before = goal(&lab, id).await;
    let moved = lab
        .owner(
            "reorder-goal",
            LedgerCommand::GoalSet(GoalSet {
                target: GoalSetTarget::Edit {
                    goal_id: id,
                    expected_revision: before.revision,
                },
                position: Some(2),
                tell_thread: false,
                fields,
            }),
        )
        .await
        .unwrap()
        .goal
        .unwrap();
    assert_eq!(goal(&lab, id).await.state.priority, Some(2));
    let replacement = lab
        .owner(
            "replacement-task",
            LedgerCommand::TaskOwnerCreate(TaskOwnerCreate {
                conversation_id: lab.c.clone(),
                title: "Compare the next synthetic sample".into(),
                done_when: "Record the next reproducible evaluation.".into(),
                due_ms: None,
                goal_id: Some(id),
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
    let update = |revision, cap| {
        LedgerCommand::ContinuousGoalPolicy(ContinuousGoalPolicy {
            goal_id: id,
            task_id: replacement,
            expected_goal_revision: moved.revision,
            expected_policy_revision: revision,
            max_wakes: cap,
        })
    };
    lab.owner("replace-standing-task", update(4, 1))
        .await
        .unwrap();
    let retained = goal(&lab, id).await.continuous.unwrap();
    assert_eq!((retained.max_wakes, retained.wakes_used), (1, 1));
    assert_eq!(retained.hold.as_deref(), Some(EXHAUSTED));
    quiet(&lab).await;

    // Only this exact owner edit adds one unit. Old result history remains
    // charged even though the current task and both revisions have changed.
    lab.owner("extend-to-two", update(5, 2)).await.unwrap();
    assert_eq!(allowance(&lab, id).await, (2, 1));
    lab.message(
        "owner-next",
        "Compare the next sample.",
        Some(InputAuthor::Owner),
    )
    .await;
    lab.case.run_queued_turn(&lab.c, "new-task-turn").await;
    let mut next_result = evidence(&lab, id, replacement, "replacement").await;
    next_result.expected_goal_revision = moved.revision;
    next_result.expected_policy_revision = 6;
    let next_result = submit(&lab, "replacement-result", next_result).await;
    lab.agent("replacement-next", next(&next_result))
        .await
        .unwrap();
    follow_up(&lab, "extended-wake").await;
    let current = goal(&lab, id).await.continuous.unwrap();
    assert_eq!((current.max_wakes, current.wakes_used), (2, 2));
    assert_eq!(current.hold.as_deref(), Some(EXHAUSTED));
    assert_eq!(
        lab.count("SELECT count(*) FROM ledger_system_continuations WHERE state='admitted'")
            .await,
        2
    );
    lab.finish().await;
}

#[tokio::test]
async fn exhausted_result_keeps_evidence_without_automatic_alternate_or_owner_request() {
    let lab = Lab::new().await;
    let (id, task) = setup(&lab, 1).await;
    let actions = &[
        "Inspect the manifest",
        "Validate the clean synthetic dataset",
        "Compare the local reference",
    ];
    let mut first = pass(
        &lab,
        id,
        task,
        "first",
        IterationKind::Measurement,
        "Unchanged",
        actions,
    )
    .await;
    first.iteration.attempted_action = Some(actions[0].into());
    let first = submit(&lab, "first-result", first).await;
    lab.agent("first-next", next(&first)).await.unwrap();
    follow_up(&lab, "last-wake").await;
    let mut last = pass(
        &lab,
        id,
        task,
        "last",
        IterationKind::Measurement,
        "Unchanged",
        actions,
    )
    .await;
    last.iteration.action_authority = vec![RankedActionAuthority {
        action: actions[2].into(),
        authority: ActionAuthority::InScope,
    }];
    let receipt = lab
        .agent("last-result", LedgerCommand::ContinuousGoalResult(last))
        .await
        .unwrap();
    assert!(receipt.applied);
    assert!(receipt.work.unwrap().evidence_id.is_some());
    assert_eq!(receipt.note.as_deref(), Some(EXHAUSTED));
    assert!(receipt.system_continuation.is_none());
    assert!(receipt.request.is_none());
    let current = status(&lab).await;
    assert_eq!(current.wakes_used, 1);
    assert_eq!(current.hold.as_deref(), Some(EXHAUSTED));
    assert_eq!(current.latest.unwrap().no_progress_passes, 2);
    assert!(current.owner_question.is_none());
    assert!(lab.detail(task).await.requests.is_empty());
    finish(&lab, "finished-last").await;
    quiet(&lab).await;
    lab.finish().await;
}

#[tokio::test]
async fn exhausted_missing_result_is_recorded_without_recovery_wake() {
    let lab = Lab::new().await;
    let (id, task) = setup(&lab, 1).await;
    let first = evidence(&lab, id, task, "first").await;
    let first = submit(&lab, "first-result", first).await;
    lab.agent("first-next", next(&first)).await.unwrap();
    follow_up(&lab, "last-wake").await;
    finish(&lab, "result-missing").await;
    let supervisor = lab
        .store()
        .authorize_timer_supervisor(lab.case.token())
        .await
        .unwrap();
    let tick = supervisor.advance_ledger_system(true, &[]).await.unwrap();
    assert_eq!((tick.recovered, tick.admitted), (0, 0));
    supervisor.retire_timer_supervisor().await.unwrap();
    assert_eq!(
        lab.count("SELECT count(*) FROM ledger_goal_iterations")
            .await,
        2
    );
    assert_eq!(status(&lab).await.wakes_used, 1);
    assert_eq!(status(&lab).await.hold.as_deref(), Some(EXHAUSTED));
    assert!(lab.detail(task).await.requests.is_empty());
    quiet(&lab).await;
    lab.finish().await;
}

#[tokio::test]
async fn planning_consumes_the_same_allowance_as_execution() {
    let lab = Lab::new().await;
    let (id, task) = setup(&lab, 1).await;
    let first = evidence(&lab, id, task, "first").await;
    let first = submit(&lab, "first-result", first).await;
    // No decision: Core may spend the single unit on a planning turn.
    follow_up(&lab, "planning").await;
    assert_eq!(status(&lab).await.wakes_used, 1);
    let dependencies = lab.count("SELECT count(*) FROM ledger_dependencies").await;
    assert_eq!(
        lab.agent("attempt-execution", next(&first)).await,
        Err(ResourceError::Conflict(EXHAUSTED))
    );
    assert_eq!(
        lab.count("SELECT count(*) FROM ledger_dependencies").await,
        dependencies
    );
    lab.agent(
        "finish-planning",
        LedgerCommand::ContinuousGoalDecide(ContinuousGoalDecide {
            goal_id: id,
            evidence_id: first.evidence_id,
            decision: IterationDecision::Stop {
                reason: "Planning used the remaining allowance.".into(),
            },
        }),
    )
    .await
    .unwrap();
    finish(&lab, "planning-ended").await;
    assert_eq!(
        status(&lab).await.hold.as_deref(),
        Some("continuous_stopped")
    );
    assert_eq!(status(&lab).await.wakes_used, 1);
    quiet(&lab).await;
    lab.finish().await;
}
