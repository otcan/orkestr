use crate::{
    ledger_card::NeedsYouCard, task_center_controller::TaskCenterAccess, task_center_rows::Field,
};
use dioxus::prelude::*;
use orkestr_v2_contracts::ledger::{
    GoalEvidence, GoalOwner, GoalStatus, LedgerGoal, NeedsYouRequest, RequestState,
};
use orkestr_v2_ui::ledger;

#[component]
pub fn GoalsBlock(goals: Vec<LedgerGoal>, enabled: bool) -> Element {
    if goals.is_empty() && !enabled {
        return rsx! {};
    }
    rsx! {
        section { class: "task-center-goals", "aria-label": "Goals",
            h4 { "Goals" }
            if goals.is_empty() {
                p { class: "ledger-meta", "No goals recorded." }
            }
            if !enabled {
                p { class: "ledger-meta", "Goal updates are off for this thread." }
            }
            for goal in goals {
                GoalPanel { key: "{goal.id}", goal }
            }
        }
    }
}

#[component]
fn GoalPanel(goal: LedgerGoal) -> Element {
    let access = use_context::<TaskCenterAccess>();
    let state = goal.state;
    let (status, slug) = match state.status {
        GoalStatus::Active => ("Active", "active"),
        GoalStatus::Paused => ("Paused", "paused"),
        GoalStatus::Done => ("Done", "done"),
        GoalStatus::Failed => ("Failed", "failed"),
        GoalStatus::Unknown => ("Unknown", "unknown"),
    };
    let owner = match state.owner {
        GoalOwner::Owner => Some("Owner".into()),
        GoalOwner::Agent => Some("Agent".into()),
        GoalOwner::Coordinator => Some("Coordinator".into()),
        GoalOwner::Unknown => None,
    };
    let latest_decision = goal.latest_decision.as_ref().and_then(|request| {
        let status = match request.state {
            RequestState::Satisfied => "Approved",
            RequestState::Declined => "Declined",
            RequestState::Cancelled => "Cancelled",
            _ => return None,
        };
        Some(format!("{status} ({})", request.short_ref))
    });
    let known_at = state
        .as_of_ms
        .map(|ms| ledger::ago((access.ledger.clock)(), ms));
    rsx! {
        details { class: "task-center-goal", "data-goal": "{goal.id}",
            summary {
                span { "{state.title}" }
                span { class: if state.status == GoalStatus::Unknown { "task-center-chip task-center-unknown" } else { "task-center-chip" },
                    "data-state": slug, "{status}"
                }
                if goal.pending_decision.is_some() {
                    span { class: "task-center-chip", "data-state": "needs_you", "Decision needed" }
                }
            }
            div { class: "task-center-goal-detail",
                dl { class: "task-center-fields",
                    Field { label: "Approved objective", value: state.objective }
                    Field { label: "Owner", value: owner }
                    Field { label: "As of", value: known_at }
                    if state.progress.is_some() {
                        Field { label: "Progress", value: state.progress }
                    }
                    if !state.blockers.is_empty() {
                        div {
                            dt { "Blockers" }
                            dd { ul {
                                for (index, blocker) in state.blockers.into_iter().enumerate() {
                                    li { key: "{index}", "{blocker}" }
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
                if let Some(request) = goal.pending_decision {
                    ul { class: "ledger-cards",
                        NeedsYouCard {
                            key: "{request.id}",
                            item: NeedsYouRequest { request, conversation_title: None, task_short_ref: None, task_title: None },
                        }
                    }
                }
            }
        }
    }
}

fn evidence_label(item: &GoalEvidence) -> String {
    match item {
        GoalEvidence::Message { id } => format!("Message {id}"),
        GoalEvidence::Run { id } => format!("Run {id}"),
        GoalEvidence::PullRequest { reference } => reference.clone(),
    }
}
