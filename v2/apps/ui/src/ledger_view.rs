//! Task Center navigation and the existing owner request list.
use crate::{
    ledger_card::NeedsYouCard,
    ledger_controller::{LedgerFeedback, LedgerState},
    operator_alerts_view::Alerts,
    task_center_controller::{use_task_center, TaskCenterTotals},
    task_center_goals::AllGoals,
    task_center_rows::{AllTasks, TaskFiltersView},
    task_center_threads::ByThread,
};
use dioxus::prelude::*;
use orkestr_v2_contracts::{ledger::RequestState, task_center::TaskCenterState, SidebarEntry};
use orkestr_v2_ui::{
    ledger,
    route::{Route, Tab},
    session_scope::SessionScope,
    task_center::{counter_unit, counts, state_label, state_slug, TaskFilters},
};

#[component]
pub fn Ledger(
    route: Route,
    sidebar: Signal<Vec<SidebarEntry>>,
    csrf: String,
    session_scope: Signal<SessionScope>,
    onroute: EventHandler<Route>,
    onexpired: EventHandler<()>,
) -> Element {
    let ledger = use_context::<LedgerState>();
    let totals = use_task_center();
    rsx! {
        section { class: "ledger-page task-center", "aria-label": "Task Center",
            if !matches!(route, Route::LedgerOverview | Route::LedgerGoals) {
                CountersBar { route: route.clone(), totals }
            }
            nav { class: "task-center-views", "aria-label": "Task Center views",
                a { href: Route::LedgerOverview.hash(), "aria-current": if route == Route::LedgerOverview { "page" }, "Overview" }
                a { href: Route::LedgerGoals.hash(), "aria-current": if route == Route::LedgerGoals { "page" }, "Goals" }
                a { href: Route::Ledger.hash(), "aria-current": if route == Route::Ledger { "page" }, "Needs you" }
                a { href: Route::LedgerAlerts.hash(), "aria-current": if route == Route::LedgerAlerts { "page" }, "Alerts" }
                a { href: Route::LedgerThreads.hash(), "aria-current": if route == Route::LedgerThreads { "page" }, "By thread" }
                a { href: Route::LedgerAll(TaskFilters::default()).hash(),
                    "aria-current": if matches!(route, Route::LedgerAll(_)) { "page" }, "All tasks" }
                a { href: Route::LedgerCoverage.hash(), "aria-current": if route == Route::LedgerCoverage { "page" }, "Coverage" }
            }
            LedgerFeedback { thread: None }
            if let Route::LedgerAll(filters) = &route {
                TaskFiltersView { filters: filters.clone(), sidebar, onroute }
            }
            match &route {
                Route::LedgerAll(filters) => rsx! { AllTasks { key: "{filters.query()}", filters: filters.clone() } },
                Route::LedgerOverview => rsx! { crate::thread_overview::ThreadOverview {} },
                Route::LedgerThreads => rsx! { ByThread {} },
                Route::LedgerAlerts => rsx! { Alerts { now_ms: (ledger.clock)() } },
                Route::LedgerGoals => rsx! {
                    GoalDecisionQueue {}
                    AllGoals {}
                },
                Route::LedgerCoverage => rsx! {
                    crate::enrollment_view::Coverage {
                        key: "coverage-{session_scope.read().generation()}", csrf, session_scope, onexpired,
                    }
                },
                _ => rsx! { NeedsYou {} },
            }
        }
    }
}

#[component]
fn GoalDecisionQueue() -> Element {
    let ledger = use_context::<LedgerState>();
    let requests = ledger.requests;
    let snapshot = requests.snapshot.read();
    let now = (ledger.clock)();
    let decisions: Vec<_> = snapshot
        .as_ref()
        .into_iter()
        .flat_map(ledger::NeedsYou::threads)
        .flat_map(|(_, items)| items)
        .filter(|item| {
            item.request.blocking
                && item.request.state == RequestState::Open
                && item.request.expires_ms.is_none_or(|expires| expires > now)
        })
        .take(3)
        .collect();
    rsx! {
        section { class: "ledger-section task-center-owner-decisions", "aria-label": "Owner decisions",
            div { class: "task-center-row-heading",
                h3 { "Needs you" }
                a { href: Route::Ledger.hash(), "All requests" }
            }
            if !requests.read_error.read().is_empty() {
                p { class: "ledger-status", "Current decisions are unavailable." }
            } else if let Some(list) = snapshot.as_ref() {
                if decisions.is_empty() {
                    p { class: "ledger-status",
                        if list.omitted() > 0 { "No pending decisions in this preview." }
                        else { "No blocking decisions." }
                    }
                } else {
                    ul { class: "ledger-cards",
                        for item in decisions {
                            NeedsYouCard { key: "{item.request.id}", item: item.clone() }
                        }
                    }
                }
            } else {
                p { class: "ledger-status", "Loading decisions…" }
            }
        }
    }
}

#[component]
fn CountersBar(route: Route, totals: TaskCenterTotals) -> Element {
    let needs_you = use_context::<LedgerState>().requests.needs_you_count();
    let selected = match &route {
        Route::Ledger => Some(TaskCenterState::NeedsYou),
        Route::LedgerAll(filters) => filters.status,
        _ => None,
    };
    let conversation = match route {
        Route::LedgerAll(filters) => filters.conversation,
        _ => None,
    };
    rsx! {
        section { class: "task-center-counters", "aria-label": "Task Center totals",
            if let Some(message) = (totals.error)() {
                p { class: "ledger-error", role: "alert", "{message}" }
                button { r#type: "button", onclick: move |_| totals.retry.call(()), "Retry totals" }
            }
            if let Some(snapshot) = totals.snapshot.read().as_ref() {
                ul { class: "task-center-counter-grid",
                    for (state, count, unit) in counts(&snapshot.counters).map(|(state, count)| {
                        if state == TaskCenterState::NeedsYou {
                            (state, needs_you, if needs_you == 1 { "item" } else { "items" })
                        } else {
                            (state, count, counter_unit(state, count))
                        }
                    }) {
                        li { key: "{state_slug(state)}",
                            a { href: counter_route(state, conversation.clone()).hash(),
                                "aria-current": if selected == Some(state) && (state != TaskCenterState::NeedsYou || conversation.is_none()) { "true" },
                                span { "{state_label(state)}" }
                                strong { "{count}" }
                                small { "{unit}" }
                            }
                        }
                    }
                }
                p { class: "ledger-meta",
                    if snapshot.counters.exact { "{snapshot.counters.total} total tasks" } else { "{snapshot.counters.total} total tasks reported" }
                }
            } else if totals.error.read().is_none() {
                p { class: "ledger-status", role: "status", "Loading totals…" }
            }
        }
    }
}

fn counter_route(
    state: TaskCenterState,
    conversation: Option<orkestr_v2_contracts::ConversationId>,
) -> Route {
    if state == TaskCenterState::NeedsYou {
        Route::Ledger
    } else {
        Route::LedgerAll(TaskFilters {
            status: Some(state),
            conversation,
        })
    }
}

#[component]
fn NeedsYou() -> Element {
    let requests = use_context::<LedgerState>().requests;
    let snapshot = requests.snapshot.read();
    let read_error = requests.read_error;
    rsx! {
    section { class: "ledger-section", "aria-label": "Open requests",
        if !read_error().is_empty() {
            p { class: "ledger-error", role: "alert", "{read_error}" }
        }
        match snapshot.as_ref() {
            None if read_error.read().is_empty() => rsx! {
                p { class: "ledger-status", role: "status", "Loading requests…" }
            },
            None => rsx! {},
            Some(list) if list.total() == 0 => rsx! {
                p { class: "ledger-status", role: "status", "Nothing needs you right now." }
            },
            Some(list) => rsx! {
                p { class: "ledger-status",
                    "{list.total()} open"
                    if list.omitted() > 0 {
                        " · "
                        span { class: "ledger-omitted", "{list.omitted()} more not shown" }
                    }
                }
                for (optional, label, count) in [
                    (false, "Actions and questions", list.total().saturating_sub(list.optional_goal_reviews())),
                    (true, "Optional goal reviews", list.optional_goal_reviews()),
                ] {
                    if count > 0 {
                        section { key: "{label}", "aria-label": label,
                            h3 { "{label} · {count}" }
                            for (id, items) in list.threads() {
                                { request_thread(list, id, items, optional) }
                            }
                        }
                    }
                }
            },
        }
    }
    }
}

fn request_thread(
    list: &ledger::NeedsYou,
    id: &str,
    items: &[orkestr_v2_contracts::ledger::NeedsYouRequest],
    optional: bool,
) -> Element {
    let mut group = items
        .iter()
        .filter(|item| item.is_optional_goal_review() == optional)
        .peekable();
    if group.peek().is_none() {
        return rsx! {};
    }
    let title = ledger::conversation_label(items, id);
    rsx! {
        section { key: "{id}", class: "ledger-group ledger-thread",
            div { class: "ledger-group-heading",
                h3 {
                    "{title}"
                    if list.optional_goal_reviews() == 0 { " · {list.count(id)} open" }
                }
                a { class: "ledger-open-thread",
                    href: Route::Conversation { id: id.into(), tab: Tab::Chat }.hash(), "Open thread" }
            }
            ul { class: "ledger-cards",
                for item in group {
                    NeedsYouCard { key: "{item.request.id}", item: item.clone() }
                }
            }
        }
    }
}
