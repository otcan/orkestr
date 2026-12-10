use crate::{
    ledger_card::NeedsYouCard,
    task_center_client::{self, BrowserTaskCenter},
    task_center_controller::{use_pages, TaskCenterAccess},
    task_center_goal_editor::GoalEditor,
    task_center_rows::{conversation_title, thread_route, Field, PageControls},
};
use dioxus::prelude::*;
use orkestr_v2_contracts::{
    ledger::{
        GoalEvidence, GoalOwner, GoalStatus, LedgerGoal, LedgerRequest, NeedsYouRequest,
        RequestState,
    },
    task_center::GoalRow,
    ConversationId,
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
                        "Agent goal updates are opt-in per thread. See "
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
            ThreadsWithoutGoals {}
        }
    }
}

#[component]
fn ThreadsWithoutGoals() -> Element {
    let threads = use_pages(
        |cursor| async move { task_center_client::threads(&BrowserTaskCenter, cursor, true).await },
        |row| row.conversation.id.clone(),
    );
    let displayed = threads.displayed.read();
    rsx! {
        if let Some(value) = displayed.as_ref().filter(|value| !value.page.rows.is_empty()) {
            section { class: "task-center-goals", "aria-label": "Threads without goals",
                h3 { "Threads without goals" }
                ul { class: "task-center-list",
                    for row in &value.page.rows {
                        li { class: "task-center-row", key: "{row.conversation.id}",
                            a { href: thread_route(&row.conversation).hash(), "{conversation_title(&row.conversation)}" }
                            GoalEditor { conversation: row.conversation.id.clone() }
                        }
                    }
                }
            }
        }
        PageControls {
            has_more: displayed.as_ref().is_some_and(|p| p.page.next_cursor.is_some()),
            truncated: displayed.as_ref().is_some_and(|p| p.page.truncated),
            loading: threads.loading, error: threads.error, more: threads.more, retry: threads.retry,
            label: "Load more threads without goals",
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
    let editor = row.enrolled.then(|| row.goal.clone());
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
                GoalChips { status: state.status, owner_authored: state.owner_authored, decision_needed: decision.is_some() }
            }
            a { class: if unknown_thread { "ledger-open-thread task-center-unknown" } else { "ledger-open-thread" },
                href: thread_route(&row.conversation).hash(), "{title}"
            }
            dl { class: "task-center-fields",
                Field { label: "Done condition", value: state.objective }
                Field { label: "Progress", value: state.progress }
                Field { label: "Next step", value: state.next_recommendation }
                Field { label: "As of", value: known_at }
            }
            if let Some(goal) = editor {
                GoalEditor { conversation: row.conversation.id.clone(), goal }
            }
            if let Some(request) = decision {
                GoalDecisionCard { key: "{request.id}", request }
            }
        }
    }
}

#[component]
pub fn GoalsBlock(
    conversation: ConversationId,
    goals: Vec<LedgerGoal>,
    enabled: bool,
    enrolled: bool,
) -> Element {
    if goals.is_empty() && !enabled && !enrolled {
        return rsx! {};
    }
    rsx! {
        section { class: "task-center-goals", "aria-label": "Goals",
            h4 { "Goals" }
            if goals.is_empty() {
                p { class: "ledger-meta", "No goals recorded." }
                if enrolled {
                    GoalEditor { conversation: conversation.clone() }
                }
            }
            if !enabled {
                p { class: "ledger-meta", "Agent goal updates are off for this thread." }
            }
            for goal in goals {
                GoalPanel { key: "{goal.id}", goal, conversation: conversation.clone(), enrolled }
            }
        }
    }
}

#[component]
fn GoalPanel(goal: LedgerGoal, conversation: ConversationId, enrolled: bool) -> Element {
    let access = use_context::<TaskCenterAccess>();
    let editor = enrolled.then(|| goal.clone());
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
                GoalChips { status: state.status, owner_authored: state.owner_authored, decision_needed: goal.pending_decision.is_some() }
            }
            div { class: "task-center-goal-detail",
                dl { class: "task-center-fields",
                    Field { label: "Done condition", value: state.objective }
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
                if let Some(goal) = editor {
                    GoalEditor { conversation, goal }
                }
                if let Some(request) = goal.pending_decision {
                    GoalDecisionCard { key: "{request.id}", request }
                }
            }
        }
    }
}

#[component]
fn GoalChips(status: GoalStatus, owner_authored: bool, decision_needed: bool) -> Element {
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
        if owner_authored {
            span { class: "task-center-chip", "data-state": "owner-set", "Owner-set" }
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
