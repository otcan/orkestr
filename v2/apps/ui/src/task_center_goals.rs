use crate::{
    ledger_card::NeedsYouCard,
    task_center_client::{self, BrowserTaskCenter},
    task_center_controller::{use_pages, TaskCenterAccess},
    task_center_rows::{conversation_title, thread_route, Field, PageControls},
};
use dioxus::prelude::*;
use orkestr_v2_contracts::{
    ledger::{
        GoalEvidence, GoalOwner, GoalStatus, LedgerGoal, LedgerRequest, NeedsYouRequest,
        RequestState,
    },
    task_center::GoalRow,
};
use orkestr_v2_ui::{ledger, route::Route};

#[component]
pub fn AllGoals() -> Element {
    let goals = use_pages(
        |cursor| async move { task_center_client::goals(&BrowserTaskCenter, cursor).await },
        |row| row.goal.id,
    );
    let displayed = goals.displayed.read();
    rsx! {
        section { class: "ledger-section task-center-results", "aria-label": "Goals",
            if let Some(value) = displayed.as_ref() {
                if value.page.rows.is_empty() {
                    p { class: "ledger-status", "No goals yet" }
                    p { class: "ledger-meta",
                        "Goals are opt-in per thread. See "
                        a { href: Route::LedgerThreads.hash(), "By thread" }
                        "."
                    }
                } else {
                    p { class: "ledger-meta", role: "status",
                        if value.page.total == 1 { "1 goal" } else { "{value.page.total} goals" }
                    }
                    ul { class: "task-center-list",
                        for row in &value.page.rows {
                            GoalItem { key: "{row.goal.id}", row: row.clone() }
                        }
                    }
                }
            } else if (goals.loading)() {
                p { class: "ledger-status", role: "status", "Loading goals…" }
            }
            PageControls {
                has_more: displayed.as_ref().is_some_and(|p| p.page.next_cursor.is_some()),
                truncated: displayed.as_ref().is_some_and(|p| p.page.truncated),
                loading: goals.loading, error: goals.error, more: goals.more, retry: goals.retry,
                label: "Load more",
            }
        }
    }
}

#[component]
fn GoalItem(row: GoalRow) -> Element {
    let access = use_context::<TaskCenterAccess>();
    let title = conversation_title(&row.conversation);
    let unknown_thread = row
        .conversation
        .title
        .as_deref()
        .is_none_or(|name| name.trim().is_empty());
    let state = row.goal.state;
    let decision = row
        .goal
        .pending_decision
        .filter(|request| request.state == RequestState::Open);
    let known_at = state
        .as_of_ms
        .map(|ms| ledger::ago((access.ledger.clock)(), ms));
    rsx! {
        li { class: "task-center-row", "data-goal": "{row.goal.id}",
            div { class: "task-center-row-heading",
                h4 { "{state.title}" }
                GoalChips { status: state.status, decision_needed: decision.is_some() }
            }
            a { class: if unknown_thread { "ledger-open-thread task-center-unknown" } else { "ledger-open-thread" },
                href: thread_route(&row.conversation).hash(), "{title}"
            }
            dl { class: "task-center-fields",
                Field { label: "Progress", value: state.progress }
                Field { label: "Next step", value: state.next_recommendation }
                Field { label: "As of", value: known_at }
            }
            if let Some(request) = decision {
                GoalDecisionCard { key: "{request.id}", request }
            }
        }
    }
}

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
                GoalChips { status: state.status, decision_needed: goal.pending_decision.is_some() }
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
                    GoalDecisionCard { key: "{request.id}", request }
                }
            }
        }
    }
}

#[component]
fn GoalChips(status: GoalStatus, decision_needed: bool) -> Element {
    let (label, slug) = match status {
        GoalStatus::Active => ("Active", "active"),
        GoalStatus::Paused => ("Paused", "paused"),
        GoalStatus::Done => ("Done", "done"),
        GoalStatus::Failed => ("Failed", "failed"),
        GoalStatus::Unknown => ("Unknown", "unknown"),
    };
    rsx! {
        span { class: if status == GoalStatus::Unknown { "task-center-chip task-center-unknown" } else { "task-center-chip" },
            "data-state": slug, "{label}"
        }
        if decision_needed {
            span { class: "task-center-chip", "data-state": "needs_you", "Decision needed" }
        }
    }
}

#[component]
fn GoalDecisionCard(request: LedgerRequest) -> Element {
    rsx! {
        ul { class: "ledger-cards",
            NeedsYouCard {
                key: "{request.id}",
                item: NeedsYouRequest { request, conversation_title: None, task_short_ref: None, task_title: None },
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
