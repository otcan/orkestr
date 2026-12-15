use super::*;

#[component]
pub(super) fn GoalPanel(
    goal: LedgerGoal,
    conversation: ConversationId,
    enrolled: bool,
    total: usize,
) -> Element {
    let access = use_context::<TaskCenterAccess>();
    let now = (access.ledger.clock)();
    let completion = goal
        .completion_check
        .as_ref()
        .map(|check| completion_label(check, now));
    let editor = enrolled.then(|| goal.clone());
    let continuous_goal = goal.clone();
    let waits = crate::work_wait::goal_wait(&goal).to_vec();
    let state = goal.state;
    let review = GoalReview {
        goal_id: goal.id,
        current_objective: state.objective.clone(),
    };
    let responsible = responsible_label(&goal.work_fields.responsible, None);
    let reported_owner = if responsible.is_none() {
        match state.owner {
            GoalOwner::Owner => Some("Owner".to_owned()),
            GoalOwner::Agent => Some("Agent".to_owned()),
            GoalOwner::Coordinator => Some("Coordinator".to_owned()),
            GoalOwner::Unknown => None,
        }
    } else {
        None
    };
    let next_check = check_label(goal.work_fields.next_check);
    let verified = goal.last_verified_progress.map(|mark| mark.summary);
    let latest_decision = goal.latest_decision.as_ref().and_then(|request| {
        let status = match request.state {
            RequestState::Satisfied => "Approved",
            RequestState::Declined => "Declined",
            RequestState::Cancelled => "Cancelled",
            _ => return None,
        };
        Some(format!("{status} ({})", request.short_ref))
    });
    let known_at = state.as_of_ms.map(|ms| ledger::ago(now, ms));
    rsx! {
        details { class: "task-center-goal", "data-goal": "{goal.id}",
            summary {
                GoalPriority { priority: state.priority.unwrap_or(1) as usize }
                span { "{state.title}" }
                GoalChips { status: state.status, owner_authored: state.owner_authored,
                    decision: goal.pending_decision.clone() }
            }
            div { class: "task-center-goal-detail",
                super::continuous::ContinuousWork { goal: continuous_goal, conversation: conversation.clone(), enabled: false }
                dl { class: "task-center-fields",
                    Field { label: "Approved objective", value: state.objective }
                    Field { label: "Responsible party", value: responsible }
                    if reported_owner.is_some() {
                        Field { label: "Reported owner", value: reported_owner }
                    }
                    crate::work_wait::WaitFields { waits, current: conversation.clone() }
                    Field { label: "Next check", value: next_check }
                    Field { label: "Verified progress", value: verified }
                    if completion.is_some() {
                        Field { label: "Last completion check", value: completion }
                    }
                    Field { label: "As of", value: known_at }
                    if state.progress.is_some() {
                        Field { label: "Reported progress", value: state.progress }
                    }
                    if !state.blockers.is_empty() {
                        div {
                            dt { "Notes from the thread" }
                            dd { ul {
                                for (index, blocker) in state.blockers.into_iter().enumerate() {
                                    li { key: "{index}", {crate::work_wait::goal_blocker_line(&blocker)} }
                                }
                            } }
                        }
                    }
                    if goal.pending_decision.is_none() {
                        Field { label: "Proposed next move", value: state.next_recommendation }
                        if latest_decision.is_some() { Field { label: "Latest decision", value: latest_decision } }
                    }
                    if !state.evidence.is_empty() {
                        div {
                            dt { "Evidence" }
                            dd { ul {
                                for item in &state.evidence { li { "{evidence_label(item)}" } }
                            } }
                        }
                    }
                    if !state.linked_task_ids.is_empty() {
                        div {
                            dt { "Linked tasks" }
                            dd { ul {
                                for id in state.linked_task_ids { li { key: "{id}", "{id}" } }
                            } }
                        }
                    }
                }
                if let Some(goal) = editor {
                    GoalEditor { conversation, goal, total }
                }
                if let Some(request) = goal.pending_decision {
                    GoalDecisionCard { key: "{request.id}", request, review }
                }
            }
        }
    }
}
