use super::*;
use serde_json::json;

#[test]
fn goal_form_validates_byte_caps_and_trims_owner_text() {
    let mut draft = Draft::new(None);
    assert!(draft.clone().write().is_err());
    draft.fields.title = "é".repeat(101);
    draft.fields.objective = "A receipt confirms the outcome.".into();
    assert!(draft.clone().write().is_err());
    draft.fields.title = " A verified outcome ".into();
    let write = draft.write().unwrap();
    assert_eq!(write.title, "A verified outcome");
    assert!(write.progress.is_none());
    assert!(write.next_step.is_none());
}

#[test]
fn goal_form_edits_recorded_fields_instead_of_live_overlays() {
    let goal: LedgerGoal = serde_json::from_value(json!({
        "id": "00000000-0000-4000-8000-000000000001", "title": "Synthetic goal",
        "objective": "Verify two samples", "status": "paused", "owner": "owner",
        "owner_authored": true, "evidence": [], "blockers": [], "linked_task_ids": [],
        "next_recommendation": "An unapproved proposal", "revision": 4, "last_actor": "owner",
        "recorded": { "status": "active", "next_step": "Compare the first sample" }
    }))
    .unwrap();
    let draft = Draft::new(Some(&goal));
    assert_eq!(
        draft.fields.next_step.as_deref(),
        Some("Compare the first sample")
    );
    assert!(!draft.changed());
    let write = draft.write().unwrap();
    assert_eq!(write.status, GoalStatus::Active);
    assert_eq!(write.expected_revision, Some(4));
    assert!(write.next_step.is_none());
}
#[test]
fn goal_form_rebases_only_owner_edits_on_latest_revision() {
    let mut goal: LedgerGoal = serde_json::from_value(json!({
        "id": "00000000-0000-4000-8000-000000000001", "title": "Synthetic goal",
        "objective": "Verify two samples", "status": "active", "owner": "owner",
        "evidence": [], "blockers": [], "linked_task_ids": [], "priority": 2,
        "revision": 4, "last_actor": "owner"
    }))
    .unwrap();
    let mut draft = Draft::new(Some(&goal));
    draft.fields.title = "Updated title".into();
    draft.position = Some(1);
    draft.tell_thread = true;
    goal.revision = 5;
    goal.state.title = "Concurrent title".into();
    goal.state.objective = Some("Verify three samples".into());
    goal.state.progress = Some("Two samples verified".into());
    draft.rebase(&goal);
    assert!(draft.changed());
    assert_eq!(
        draft.fields.progress.as_deref(),
        Some("Two samples verified")
    );
    let write = draft.write().unwrap();
    assert_eq!(write.expected_revision, Some(5));
    assert_eq!(write.title, "Updated title");
    assert_eq!(write.objective, "Verify three samples");
    assert_eq!(write.position, Some(1));
    assert!(write.tell_thread);
    assert!(write.progress.is_none());
}
