use crate::{
    task_center_client::{self, BrowserTaskCenter},
    task_center_controller::{use_pages, TaskCenterAccess},
    task_center_goals::{check_label, GoalsBlock},
    task_center_rows::{conversation_title, thread_route, Field, PageControls},
};
use dioxus::prelude::*;
use orkestr_v2_contracts::{
    ledger::BlockerKnowledge,
    task_center::{ThreadListQuery, ThreadSummary},
};
use orkestr_v2_ui::{
    ledger,
    route::{InputBookmark, Route},
    task_center::{counter_unit, counts, state_label, state_slug, TaskFilters},
};

#[component]
pub fn ByThread() -> Element {
    let threads = use_pages(
        |cursor| async move {
            task_center_client::threads(
                &BrowserTaskCenter,
                ThreadListQuery {
                    cursor,
                    ..Default::default()
                },
            )
            .await
        },
        |row| row.conversation.id.clone(),
    );
    let displayed = threads.displayed.read();
    rsx! {
        section { class: "ledger-section task-center-results", "aria-label": "By thread",
            if let Some(value) = displayed.as_ref() {
                p { class: "ledger-meta", role: "status", "{value.page.total} threads" }
                if value.page.rows.is_empty() {
                    p { class: "ledger-status", "No threads to show." }
                }
                ul { class: "task-center-thread-list",
                    for summary in &value.page.rows {
                        ThreadCard { key: "{summary.conversation.id}", summary: summary.clone() }
                    }
                }
            } else if (threads.loading)() {
                p { class: "ledger-status", role: "status", "Loading threads…" }
            }
            PageControls {
                has_more: displayed.as_ref().is_some_and(|p| p.page.next_cursor.is_some()),
                truncated: displayed.as_ref().is_some_and(|p| p.page.truncated),
                loading: threads.loading, error: threads.error, more: threads.more, retry: threads.retry,
                label: "Load more threads",
            }
        }
    }
}

#[component]
fn ThreadCard(summary: ThreadSummary) -> Element {
    let ledger = use_context::<TaskCenterAccess>().ledger;
    let task_route = Route::LedgerAll(TaskFilters {
        status: None,
        conversation: Some(summary.conversation.id.clone()),
    });
    let count = summary.counters.total;
    let dependencies = summary.dependencies;
    rsx! {
        li { class: "task-center-thread",
            div { class: "task-center-row-heading",
                h3 { a { href: thread_route(&summary.conversation).hash(), "{conversation_title(&summary.conversation)}" } }
                span { class: if summary.enrolled { "task-center-chip task-center-enrolled" } else { "task-center-chip" },
                    if summary.enrolled { "Enrolled" } else { "Not enrolled" }
                }
            }
            if let Some(signal) = summary.signals.rows.first() {
                p { span { class: "task-center-chip", title: "{signal.rationale}", "Needs attention: {signal.reason}" } }
            }
            if let Some(work) = &summary.unassigned_work {
                p { span { class: "task-center-chip", "Unassigned work" } }
                dl { class: "task-center-fields",
                    Field { label: "Thread agent’s next action", value: Some(work.next_action.clone()) }
                }
                a { class: "ledger-open-thread",
                    href: Route::ConversationInput {
                        id: summary.conversation.id.to_string(),
                        anchor: InputBookmark { message: work.source_message_id, sequence: work.source_sequence },
                    }.hash(),
                    "Open original input"
                }
            }
            dl { class: "task-center-thread-counts",
                for (state, count) in counts(&summary.counters) {
                    div { key: "{state_slug(state)}",
                        dt { "{state_label(state)}" }
                        dd { "{count} {counter_unit(state, count)}" }
                    }
                }
            }
            dl { class: "task-center-fields",
                Field { label: "Objective", value: summary.objective }
                Field { label: "Last activity",
                    value: summary.latest_progress.as_ref().map(|progress| ledger::ago((ledger.clock)(), progress.occurred_ms)),
                }
                Field { label: "Verified progress",
                    value: summary.last_verified_progress.map(|progress| progress.summary),
                }
                Field { label: "Next check", value: check_label(summary.next_check) }
                div {
                    dt { "Blockers" }
                    dd {
                        if dependencies.rows.is_empty() && summary.blockers.is_empty() {
                            if dependencies.blockers == BlockerKnowledge::NoBlocker {
                                span { "No blocker recorded" }
                            } else {
                                span { class: "task-center-unknown", "unknown" }
                            }
                        } else if dependencies.rows.is_empty() {
                            ul {
                                for (index, blocker) in summary.blockers.iter().enumerate() {
                                    li { key: "{index}", "{blocker}" }
                                }
                            }
                        } else {
                            ul {
                                for edge in &dependencies.rows {
                                    li {
                                        "{edge.condition}"
                                        if edge.inferred { " (inferred, review)" }
                                    }
                                }
                            }
                            if dependencies.rows_truncated {
                                span { class: "ledger-meta", "Showing {dependencies.rows.len()} of {dependencies.total}" }
                            }
                        }
                    }
                }
            }
            GoalsBlock {
                conversation: summary.conversation.id.clone(),
                goals: summary.goals, enabled: summary.goals_enabled, enrolled: summary.enrolled,
            }
            if let Some(reason) = summary.excluded_reason {
                p { class: "ledger-meta", "{reason}" }
            }
            a { class: "ledger-open-thread", href: task_route.hash(),
                "View tasks ({count})"
            }
        }
    }
}
