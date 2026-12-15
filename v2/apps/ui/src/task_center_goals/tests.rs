use super::*;
use serde_json::json;

#[test]
fn audit_task_center_renders_review_status_and_unlinked_blocker() {
    use super::continuous::OutcomeFields;
    use crate::work_wait::TaskBlockerFields;
    use orkestr_v2_contracts::ledger::{IterationKind, NamedBlocker, CONTINUOUS_NO_PROGRESS_LINE};
    let mut dom = VirtualDom::new(|| {
        rsx! {
            OutcomeFields {
                status: Some(CONTINUOUS_NO_PROGRESS_LINE.into()), kind: Some(IterationKind::Unknown),
                no_progress_passes: 2,
            }
            OutcomeFields { status: Some("Outcome changed".into()), kind: Some(IterationKind::OutcomeDelta), no_progress_passes: 0 }
            OutcomeFields { status: Some("Action changed".into()), kind: Some(IterationKind::ActionChanged), no_progress_passes: 0 }
            TaskBlockerFields { linked: false, blockers: vec![NamedBlocker {
                text: "adapter missing".into(), since_ms: 1_797_033_600_000, owner: "agent".into(),
            }] }
        }
    });
    let output = format!("{:?}", dom.rebuild_to_vec().edits);
    for label in [
        CONTINUOUS_NO_PROGRESS_LINE,
        "Unknown",
        "Outcome changed",
        "Action changed",
        "Passes without progress",
        "No goal",
        "Blocked since 2026-12-12 by agent",
    ] {
        assert!(output.contains(label), "{label}: {output}");
    }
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
