use super::*;
use serde_json::json;

#[test]
fn audit_goal_plan_shows_next_without_blockers_and_scopes_gates() {
    use super::continuous::OutcomeFields;
    use crate::work_wait::{action_plan, PlanFields};
    use orkestr_v2_contracts::ledger::{IterationKind, CONTINUOUS_NO_PROGRESS_LINE};

    let goal = |gates| -> LedgerGoal {
        serde_json::from_value(json!({
            "id": "00000000-0000-4000-8000-000000000001",
            "title": "Verify a sample", "status": "active", "owner": "owner",
            "evidence": [], "blockers": [], "linked_task_ids": [], "revision": 1,
            "last_actor": "owner", "next_recommendation": "Validate the reference sample",
            "work_fields": {"gates": gates}
        }))
        .unwrap()
    };
    let no_gate = action_plan(&goal(json!([])), None);
    assert_eq!(
        no_gate.next.as_deref(),
        Some("Validate the reference sample")
    );
    assert_eq!(no_gate.delta, "Unchanged");
    let gated = goal(json!([{
        "blocked_action": "Reuse the damaged sample",
        "owner_policy": "Use samples with passing checksums"
    }]));
    assert_eq!(gated.state.status, GoalStatus::Active);
    let mut goal = gated;
    goal.continuous = Some(serde_json::from_value(json!({
        "task_id": "00000000-0000-4000-8000-000000000002",
        "policy_revision": 1, "max_wakes": 24, "wakes_used": 0, "latest": {
            "evidence_id": "00000000-0000-4000-8000-000000000003",
            "result": "Checks unchanged", "outcome": "negative", "kind": "measurement",
            "recorded_ms": 1000, "no_progress_passes": 2, "outcome_metric": "Checksum matches",
            "priorities": ["Validate the reference sample", "Reuse the damaged sample", "Compare reference runs"],
            "alternate_action": "Compare reference runs"
        }
    })).unwrap());
    let plan = action_plan(&goal, None);
    assert_eq!(plan.alternate.as_deref(), Some("Compare reference runs"));
    let mut dom = VirtualDom::new_with_props(
        |plan| {
            rsx! {
                PlanFields { plan }
                OutcomeFields {
                    status: Some(CONTINUOUS_NO_PROGRESS_LINE.into()), kind: Some(IterationKind::Unknown),
                    no_progress_passes: 2,
                }
            }
        },
        plan,
    );
    let output = format!("{:?}", dom.rebuild_to_vec().edits);
    for label in [
        CONTINUOUS_NO_PROGRESS_LINE,
        "Unknown",
        "Unchanged",
        "Next",
        "Validate the reference sample",
        "Compare reference runs",
        "Action blocked",
        "Reuse the damaged sample · Policy: Use samples with passing checksums",
    ] {
        assert!(output.contains(label), "{label}: {output}");
    }
    assert!(!output.contains("No goal"));

    let policy = goal.continuous.as_mut().unwrap();
    let pass = policy.latest.as_mut().unwrap();
    pass.kind = IterationKind::OutcomeDelta;
    pass.no_progress_passes = 0;
    assert_eq!(action_plan(&goal, None).delta, "Checksum matches");
    goal.continuous.as_mut().unwrap().hold = Some("continuous_execution_result_missing".into());
    assert_eq!(action_plan(&goal, None).delta, "Unknown");
}

#[test]
fn completion_check_label_names_the_source_task_and_distinguishes_the_findings() {
    let mut check: GoalCompletionCheck = serde_json::from_value(json!({
        "finding": "no_matching_successor",
        "task_id": "00000000-0000-4000-8000-000000000001",
        "task_short_ref": "T-7",
        "task_revision": 5,
        "completion_event_sequence": 24,
        "checked_ms": 1_000,
    }))
    .unwrap();
    let label = completion_label(&check, 121_000);
    assert!(label.starts_with("T-7 completed"));
    assert!(label.contains("2 min ago"));
    assert!(label.ends_with("Core found no matching next task."));
    check.finding = GoalCompletionFinding::MultipleMatchingSuccessors;
    assert!(completion_label(&check, 121_000)
        .ends_with("More than one next task matched. Core selected none."));
}

#[test]
fn goal_without_open_work_explains_waits_reviews_and_missing_next_tasks() {
    let mut goal: LedgerGoal = serde_json::from_value(json!({
        "id": "00000000-0000-4000-8000-000000000001",
        "title": "Synthetic goal", "status": "active", "owner": "agent",
        "evidence": [], "blockers": [], "linked_task_ids": [],
        "revision": 1, "last_actor": "agent",
    }))
    .unwrap();
    assert_eq!(no_open_work(&goal), Some("Needs next-task reconciliation"));
    goal.work_fields.next_check = AdvisoryCheck::Date {
        date: "2026-12-14".into(),
        timezone: "Europe/Berlin".into(),
        note: None,
    };
    assert_eq!(no_open_work(&goal), Some("Scheduled review"));
    goal.work_fields.wait = RecordedWait::Conditions {
        conditions: vec![orkestr_v2_contracts::ledger::RecordedCondition {
            condition: "Buyer decision".into(),
            reason: "Confirm the result.".into(),
            actor: orkestr_v2_contracts::ledger::ResponsibleParty::External {
                label: "Buyer".into(),
            },
            evidence_ids: vec![],
        }],
    };
    assert_eq!(no_open_work(&goal), Some("Waiting on a recorded condition"));
    goal.state.status = GoalStatus::Paused;
    assert_eq!(no_open_work(&goal), Some("Paused"));
    goal.state.status = GoalStatus::Unknown;
    assert_eq!(no_open_work(&goal), Some("Goal status unknown"));
}
