use super::{
    outcomes::{finish, follow_up, owner_text, status, submit},
    *,
};
use orkestr_v2_contracts::task_center::{TaskCenterState, TaskListQuery};

pub(super) async fn pass(
    lab: &Lab,
    goal: LedgerGoalId,
    task: LedgerTaskId,
    key: &str,
    kind: IterationKind,
    metric: &str,
    priorities: &[&str],
) -> ContinuousGoalResult {
    let update = serde_json::from_value(serde_json::json!({
        "kind":"goal.update","goal_id":goal,"progress":format!("Different prose for {key}"),
    }))
    .unwrap();
    lab.agent(&format!("{key}-prose"), update).await.unwrap();
    let mut result = evidence(lab, goal, task, key).await;
    result.expected_goal_revision = lab
        .store()
        .task_center_goals(lab.case.browser(), lab.case.owner(), &lab.c)
        .await
        .unwrap()
        .goals[0]
        .revision;
    result.iteration = IterationAudit {
        kind,
        outcome_metric: Some(metric.into()),
        priorities: Some(priorities.iter().map(|item| (*item).to_owned()).collect()),
        attempted_action: None,
        action_authority: Vec::new(),
    };
    result
}

#[tokio::test]
async fn audit_second_unchanged_pass_schedules_the_authorized_alternate_without_an_owner_card() {
    let lab = Lab::new().await;
    let (goal, task) = setup(&lab, 24).await;
    let first_action = "Check the sample manifest";
    let second_action = "Validate the clean synthetic dataset";
    let sensitive = "Buy access to the reference run";
    let alternate = "Compare the local reference run";
    let priorities = &[first_action, second_action, sensitive, alternate];
    let mut first = pass(
        &lab,
        goal,
        task,
        "baseline",
        IterationKind::Measurement,
        "O",
        priorities,
    )
    .await;
    first.iteration.attempted_action = Some(first_action.into());
    let first = submit(&lab, "first", first).await;
    lab.agent("continue-first", next(&first)).await.unwrap();
    follow_up(&lab, "after-first").await;

    let mut second = pass(
        &lab,
        goal,
        task,
        "repeat",
        IterationKind::Measurement,
        "O",
        priorities,
    )
    .await;
    second.iteration.action_authority = vec![
        RankedActionAuthority {
            action: sensitive.into(),
            authority: ActionAuthority::Money,
        },
        RankedActionAuthority {
            action: alternate.into(),
            authority: ActionAuthority::InScope,
        },
    ];
    let receipt = lab
        .agent("second", LedgerCommand::ContinuousGoalResult(second))
        .await
        .unwrap();
    assert_eq!(
        receipt.note.as_deref(),
        Some("continuous_alternate_scheduled")
    );
    assert!(receipt.system_continuation.is_some());
    let status = status(&lab).await;
    assert!(status.status_line.unwrap().contains(alternate));
    assert!(
        matches!(status.latest.unwrap().decision, Some(IterationDecision::Continue { action, .. }) if action == alternate)
    );
    assert!(lab.detail(task).await.requests.is_empty());
    assert_eq!(
        lab.count("SELECT count(*) FROM ledger_goal_iterations WHERE execution_id IS NOT NULL")
            .await,
        2
    );
    follow_up(&lab, "authorized-alternate").await;
    lab.finish().await;
}

#[tokio::test]
async fn audit_second_unchanged_pass_requires_exact_spending_approval() {
    let lab = Lab::new().await;
    let (goal, task) = setup(&lab, 24).await;
    let first_action = "Check the sample manifest";
    let second_action = "Validate the clean synthetic dataset";
    let alternate = "Buy access to the reference run";
    let priorities = &[first_action, second_action, alternate];
    let mut first = pass(
        &lab,
        goal,
        task,
        "baseline",
        IterationKind::Measurement,
        "O",
        priorities,
    )
    .await;
    first.iteration.attempted_action = Some(first_action.into());
    let first = submit(&lab, "first", first).await;
    let first_status = status(&lab).await;
    assert_eq!(
        first_status.status_line.as_deref(),
        Some("Measurement only")
    );
    assert_eq!(first_status.latest.unwrap().no_progress_passes, 1);
    lab.agent("continue-first", next(&first)).await.unwrap();
    follow_up(&lab, "after-first").await;

    let mut second = pass(
        &lab,
        goal,
        task,
        "repeat",
        IterationKind::Measurement,
        "O",
        priorities,
    )
    .await;
    second
        .iteration
        .action_authority
        .push(RankedActionAuthority {
            action: alternate.into(),
            authority: ActionAuthority::Money,
        });
    assert_ne!(first.evidence_id, second.evidence_id);
    submit(&lab, "second", second).await;
    let held = status(&lab).await;
    assert_eq!(held.hold.as_deref(), Some(CONTINUOUS_NO_PROGRESS));
    assert_eq!(
        held.status_line.as_deref(),
        Some(CONTINUOUS_NO_PROGRESS_LINE)
    );
    assert_eq!(held.latest.as_ref().unwrap().no_progress_passes, 2);
    let requests = lab.detail(task).await.requests;
    assert_eq!(requests.len(), 1);
    let request = &requests[0];
    assert_eq!(request.state, RequestState::Open);
    assert_eq!(
        request.question,
        format!("Same priorities twice, outcome unchanged. Do you approve spending for this next action? {alternate}")
    );
    assert!(!request.question.to_lowercase().contains("blocker"));
    assert_eq!(
        held.latest
            .as_ref()
            .and_then(|pass| pass.alternate_action.as_deref()),
        Some(alternate)
    );
    assert!(request.blocking);
    assert_eq!(request.kind, RequestKind::Approval);
    let action = request.action.as_ref().unwrap();
    assert_eq!(
        (action.summary.as_str(), action.digest.clone()),
        (alternate, crate::digest(alternate))
    );
    let rows = lab
        .store()
        .task_center_tasks(
            lab.case.browser(),
            lab.case.owner(),
            &TaskListQuery {
                status: Some(TaskCenterState::NeedsYou),
                ..TaskListQuery::default()
            },
        )
        .await
        .unwrap()
        .rows;
    let task_row = rows.iter().find(|row| row.task_id == task).unwrap();
    assert_eq!(task_row.request_ids, [request.id]);
    assert_eq!(
        lab.owner(
            "generic-continue",
            respond(request.id, request.revision, text("continue"))
        )
        .await,
        Err(ResourceError::Conflict(
            "continuous_exact_approval_required"
        ))
    );
    let wrong = lab
        .owner(
            "wrong-digest",
            respond(
                request.id,
                request.revision,
                ResponseValue::Approval {
                    action_digest: "c".repeat(64),
                    decision: ApprovalDecision::Approve,
                    note: None,
                },
            ),
        )
        .await
        .unwrap();
    assert_eq!(
        wrong.response.unwrap().validation,
        ResponseValidation::Stale
    );
    assert!(wrong.continuation.is_none());
    finish(&lab, "held").await;

    owner_text(&lab, "continue", true).await;
    lab.case.run_queued_turn(&lab.c, "blocked-third").await;
    let mut third = pass(
        &lab,
        goal,
        task,
        "third",
        IterationKind::OutcomeDelta,
        "P",
        priorities,
    )
    .await;
    assert_eq!(
        lab.agent(
            "blocked-third",
            LedgerCommand::ContinuousGoalResult(third.clone())
        )
        .await,
        Err(ResourceError::Conflict("continuous_no_progress_held"))
    );
    third.iteration = IterationAudit::default();
    submit(&lab, "unknown-third", third).await;
    let unknown = status(&lab).await;
    assert_eq!(unknown.latest.unwrap().kind, IterationKind::Unknown);
    assert_eq!(unknown.hold.as_deref(), Some(CONTINUOUS_NO_PROGRESS));
    assert_eq!(
        unknown.status_line.as_deref(),
        Some(CONTINUOUS_NO_PROGRESS_LINE)
    );
    assert_eq!(lab.detail(task).await.requests.len(), 1);
    finish(&lab, "unknown").await;

    owner_text(
        &lab,
        &format!(
            "{}@{} approve: {}",
            request.short_ref, request.revision, action.digest
        ),
        true,
    )
    .await;
    // The production binder consumes explicit web approvals independently
    // of run observation. Exercise it before using the approved action.
    lab.store().ledger_bind_owner_messages(50).await.unwrap();
    assert_eq!(
        lab.detail(task).await.requests[0].state,
        RequestState::Satisfied
    );
    lab.case.run_queued_turn(&lab.c, "owner-approval").await;
    lab.store().ledger_observe(5).await.unwrap();
    let mut delta = pass(
        &lab,
        goal,
        task,
        "changed",
        IterationKind::OutcomeDelta,
        "P",
        priorities,
    )
    .await;
    let mark = outcome_mark(&lab, task, "changed").await;
    delta.evidence_id = mark.evidence_id.unwrap();
    delta.expected_task_revision = mark.revision;
    let delta = submit(&lab, "outcome-delta", delta).await;
    let changed = status(&lab).await;
    assert_eq!(changed.status_line.as_deref(), Some("Outcome changed"));
    assert_eq!(changed.latest.unwrap().no_progress_passes, 0);
    assert_eq!(
        lab.detail(task).await.requests[0].state,
        RequestState::Satisfied
    );
    let mut replay = next(&delta);
    if let LedgerCommand::ContinuousGoalDecide(command) = &mut replay {
        if let IterationDecision::Continue { action, .. } = &mut command.decision {
            *action = alternate.into();
        }
    }
    assert_eq!(
        lab.agent("replay-approved-action", replay).await,
        Err(ResourceError::Conflict(
            "continuous_exact_approval_required"
        ))
    );
    lab.agent("continue-delta", next(&delta)).await.unwrap();
    follow_up(&lab, "after-delta").await;

    let mut action = pass(
        &lab,
        goal,
        task,
        "reprioritized",
        IterationKind::ActionChanged,
        "P",
        &["A", "C", "D"],
    )
    .await;
    action.evidence_id = Uuid::nil();
    submit(&lab, "action-delta", action).await;
    let changed = status(&lab).await;
    assert_eq!(changed.status_line.as_deref(), Some("No verified change"));
    assert_eq!(changed.latest.unwrap().no_progress_passes, 1);
    lab.finish().await;
}

#[tokio::test]
async fn audit_same_metric_and_priority_claims_do_not_count_as_progress() {
    let lab = Lab::new().await;
    let (goal, task) = setup(&lab, 24).await;
    for (index, kind) in [
        IterationKind::OutcomeDelta,
        IterationKind::OutcomeDelta,
        IterationKind::ActionChanged,
    ]
    .into_iter()
    .enumerate()
    {
        let key = format!("claim-{index}");
        let mut result = pass(&lab, goal, task, &key, kind, "O", &["A", "B", "C"]).await;
        if index == 0 {
            let mark = outcome_mark(&lab, task, &key).await;
            result.evidence_id = mark.evidence_id.unwrap();
            result.expected_task_revision = mark.revision;
        }
        let result = submit(&lab, &key, result).await;
        assert_eq!(
            status(&lab).await.latest.unwrap().no_progress_passes,
            index as u8
        );
        if index < 2 {
            lab.agent(&format!("{key}-next"), next(&result))
                .await
                .unwrap();
            follow_up(&lab, &key).await;
        }
    }
    assert_eq!(
        status(&lab).await.hold.as_deref(),
        Some(CONTINUOUS_NO_PROGRESS)
    );
    lab.finish().await;
}

#[tokio::test]
async fn audit_action_gates_require_a_reason_and_leave_other_actions_available() {
    use serde_json::json;
    let lab = Lab::new().await;
    let (goal, task) = setup(&lab, 24).await;
    let gated_action = "Import the damaged sample";
    let update = |gates, revision| {
        serde_json::from_value::<LedgerCommand>(json!({
            "kind":"work.fields.update", "subject":{"kind":"goal","id":goal},
            "expected_revision":revision,"gates":gates
        }))
    };
    for gates in [
        json!([{"blocked_action":gated_action}]),
        json!([{"failed_action":"Checksum verification failed"}]),
        json!([{"blocked_action":"whole goal","owner_policy":"Require verified checksums"}]),
    ] {
        if let Ok(command) = update(gates, 1) {
            assert_eq!(
                lab.agent("invalid-gate", command).await,
                Err(ResourceError::Invalid)
            );
        }
    }
    let note = serde_json::from_value(json!({
        "kind":"goal.update","goal_id":goal,"blockers":[{"text":"Optional sample note"}],
        "next_step":"Validate the clean synthetic dataset"
    }))
    .unwrap();
    assert!(lab.agent("optional-note", note).await.unwrap().applied);
    let revision = lab
        .store()
        .task_center_goals(lab.case.browser(), lab.case.owner(), &lab.c)
        .await
        .unwrap()
        .goals[0]
        .revision;
    let gate =
        json!({"blocked_action":gated_action,"failed_action":"Checksum verification failed"});
    lab.agent("specific-gate", update(json!([gate]), revision).unwrap())
        .await
        .unwrap();
    let page = lab
        .store()
        .task_center_goals(lab.case.browser(), lab.case.owner(), &lab.c)
        .await
        .unwrap();
    let projected = &page.goals[0];
    assert_eq!(projected.state.status, GoalStatus::Active);
    assert_eq!(projected.work_fields.gates[0].blocked_action, gated_action);
    assert_eq!(projected.state.blockers[0].text(), "Optional sample note");
    let mut result = evidence(&lab, goal, task, "eligible-with-gate").await;
    result.expected_goal_revision = projected.revision;
    let result = submit(&lab, "eligible-with-gate", result).await;
    let LedgerCommand::ContinuousGoalDecide(mut rejected) = next(&result) else {
        unreachable!()
    };
    let IterationDecision::Continue { action, .. } = &mut rejected.decision else {
        unreachable!()
    };
    *action = gated_action.into();
    assert_eq!(
        lab.agent(
            "gated-action",
            LedgerCommand::ContinuousGoalDecide(rejected)
        )
        .await,
        Err(ResourceError::Conflict("continuous_action_gated"))
    );
    assert!(
        lab.agent("alternate-action", next(&result))
            .await
            .unwrap()
            .applied
    );
    follow_up(&lab, "eligible-alternate").await;
    lab.finish().await;
}
