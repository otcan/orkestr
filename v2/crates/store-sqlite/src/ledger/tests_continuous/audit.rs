use super::{
    outcomes::{finish, follow_up, owner_text, status, submit},
    *,
};
use orkestr_v2_contracts::task_center::{TaskCenterState, TaskListQuery};

async fn pass(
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
    };
    result
}

#[tokio::test]
async fn audit_measurements_hold_until_owner_continue_then_reset_on_deltas() {
    let lab = Lab::new().await;
    let (goal, task) = setup(&lab, 24).await;
    let priorities = &["A", "B", "C"];
    let first = pass(
        &lab,
        goal,
        task,
        "baseline",
        IterationKind::Measurement,
        "O",
        priorities,
    )
    .await;
    let first = submit(&lab, "first", first).await;
    let first_status = status(&lab).await;
    assert_eq!(
        first_status.status_line.as_deref(),
        Some("Measurement only")
    );
    assert_eq!(first_status.latest.unwrap().no_progress_passes, 1);
    lab.agent("continue-first", next(&first)).await.unwrap();
    follow_up(&lab, "after-first").await;

    let second = pass(
        &lab,
        goal,
        task,
        "repeat",
        IterationKind::Measurement,
        "O",
        priorities,
    )
    .await;
    assert_ne!(first.evidence_id, second.evidence_id);
    submit(&lab, "second", second).await;
    let held = status(&lab).await;
    assert_eq!(held.hold.as_deref(), Some(CONTINUOUS_NO_PROGRESS));
    assert_eq!(
        held.status_line.as_deref(),
        Some(CONTINUOUS_NO_PROGRESS_LINE)
    );
    assert_eq!(held.latest.unwrap().no_progress_passes, 2);
    let requests = lab.detail(task).await.requests;
    assert_eq!(requests.len(), 1);
    let request = &requests[0];
    assert_eq!(request.state, RequestState::Open);
    assert!(request.blocking);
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
            "not-continue",
            respond(request.id, request.revision, text("Maybe later"))
        )
        .await,
        Err(ResourceError::Conflict("continuous_continue_required"))
    );
    finish(&lab, "held").await;

    lab.case.running_turn(&lab.c, "blocked-third").await;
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

    owner_text(&lab, "continue", true).await;
    lab.case.run_queued_turn(&lab.c, "owner-continue").await;
    let delta = pass(
        &lab,
        goal,
        task,
        "changed",
        IterationKind::OutcomeDelta,
        "P",
        priorities,
    )
    .await;
    let delta = submit(&lab, "outcome-delta", delta).await;
    let changed = status(&lab).await;
    assert_eq!(changed.status_line.as_deref(), Some("Outcome changed"));
    assert_eq!(changed.latest.unwrap().no_progress_passes, 0);
    assert_eq!(
        lab.detail(task).await.requests[0].state,
        RequestState::Satisfied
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
    assert_eq!(changed.status_line.as_deref(), Some("Action changed"));
    assert_eq!(changed.latest.unwrap().no_progress_passes, 0);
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
        let result = pass(&lab, goal, task, &key, kind, "O", &["A", "B", "C"]).await;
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
async fn audit_named_blockers_require_date_and_owner_and_project_unlinked_task() {
    use serde_json::json;
    let lab = Lab::new().await;
    let (goal, _) = setup(&lab, 24).await;
    let task = lab.task("unlinked").await;
    let since_ms = "2026-12-12T00:00:00Z"
        .parse::<jiff::Timestamp>()
        .unwrap()
        .as_millisecond();
    for blockers in [
        json!([{"text":"adapter missing"}]),
        json!([{"text":"adapter missing","since_ms":since_ms}]),
        json!([{"text":"adapter missing","owner":"agent"}]),
        json!(["adapter missing"]),
    ] {
        assert!(serde_json::from_value::<LedgerCommand>(
            json!({"kind":"goal.update","goal_id":goal,"blockers":blockers})
        )
        .is_err());
        assert!(
            serde_json::from_value::<LedgerCommand>(json!({"kind":"work.fields.update",
            "subject":{"kind":"task","id":task},"expected_revision":1,"blockers":blockers}))
            .is_err()
        );
    }
    let blocker = NamedBlocker {
        text: "adapter missing".into(),
        since_ms,
        owner: "agent".into(),
    };
    let update =
        serde_json::from_value(json!({"kind":"goal.update","goal_id":goal,"blockers":[blocker]}))
            .unwrap();
    lab.agent("block-goal", update).await.unwrap();
    let page = lab
        .store()
        .task_center_goals(lab.case.browser(), lab.case.owner(), &lab.c)
        .await
        .unwrap();
    assert_eq!(
        page.goals[0].state.blockers,
        [GoalBlocker::Named(blocker.clone())]
    );
    assert_eq!(page.goals[0].kind, IterationKind::Unknown);
    let update = serde_json::from_value(
        json!({"kind":"work.fields.update","subject":{"kind":"task","id":task},
        "expected_revision":lab.detail(task).await.task.revision,"blockers":[blocker]}),
    )
    .unwrap();
    lab.agent("block-unlinked", update).await.unwrap();
    finish(&lab, "blocker-applied").await;
    let tasks = lab
        .store()
        .task_center_tasks(
            lab.case.browser(),
            lab.case.owner(),
            &TaskListQuery::default(),
        )
        .await
        .unwrap();
    let row = tasks.rows.iter().find(|row| row.task_id == task).unwrap();
    assert_eq!(row.goal_id, None);
    assert_eq!(row.work_fields.blockers, [blocker]);
    assert_eq!(row.state, TaskCenterState::Waiting);
    lab.finish().await;
}
