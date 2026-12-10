//! Task Center navigation and the existing owner request list.
use crate::{
    ledger_card::NeedsYouCard,
    ledger_controller::{LedgerFeedback, LedgerState},
    task_center_client::{BrowserTaskCenter, TaskCenterRead},
    task_center_controller::TaskCenterAccess,
    task_center_rows::{AllTasks, TaskFiltersView},
    task_center_threads::ByThread,
};
use dioxus::prelude::*;
use orkestr_v2_contracts::{
    task_center::{Counters, TaskCenterState},
    SidebarEntry,
};
use orkestr_v2_ui::{
    ledger,
    route::{Route, Tab},
    task_center::{counts, state_label, state_slug, TaskFilters},
};

#[component]
pub fn Ledger(
    route: Route,
    sidebar: Signal<Vec<SidebarEntry>>,
    onroute: EventHandler<Route>,
    onexpired: EventHandler<()>,
) -> Element {
    let ledger = use_context::<LedgerState>();
    use_context_provider(|| TaskCenterAccess { ledger, onexpired });
    rsx! {
        section { class: "ledger-page task-center", "aria-label": "Task Center",
            CountersBar { route: route.clone() }
            nav { class: "task-center-views", "aria-label": "Task Center views",
                a { href: Route::Ledger.hash(), "aria-current": if route == Route::Ledger { "page" }, "Needs you" }
                a { href: Route::LedgerAll(TaskFilters::default()).hash(),
                    "aria-current": if matches!(route, Route::LedgerAll(_)) { "page" }, "All tasks" }
                a { href: Route::LedgerThreads.hash(), "aria-current": if route == Route::LedgerThreads { "page" }, "By thread" }
            }
            LedgerFeedback { thread: None }
            if let Route::LedgerAll(filters) = &route {
                TaskFiltersView { filters: filters.clone(), sidebar, onroute }
            }
            match &route {
                Route::LedgerAll(filters) => rsx! { AllTasks { key: "{filters.query()}", filters: filters.clone() } },
                Route::LedgerThreads => rsx! { ByThread {} },
                _ => rsx! { NeedsYou {} },
            }
        }
    }
}

#[component]
fn CountersBar(route: Route) -> Element {
    let access = use_context::<TaskCenterAccess>();
    let mut counters = use_signal(|| None::<Counters>);
    let mut error = use_signal(|| None::<String>);
    let mut retry = use_signal(|| 0_u64);
    let _load = use_resource(move || {
        let _ = (access.ledger.task_center_revision)();
        let _ = retry();
        let session = access.session();
        async move {
            let result = BrowserTaskCenter.counters().await;
            if access.current(session) {
                match result {
                    Ok(value) => {
                        counters.set(Some(value));
                        error.set(None);
                    }
                    Err(failure) => error.set(access.read_error(failure)),
                }
            }
        }
    });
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
            if let Some(message) = error() {
                p { class: "ledger-error", role: "alert", "{message}" }
                button { r#type: "button", onclick: move |_| retry += 1, "Retry totals" }
            }
            if let Some(value) = counters.read().as_ref() {
                ul { class: "task-center-counter-grid",
                    for (state, count) in counts(value) {
                        li { key: "{state_slug(state)}",
                            a { href: counter_route(state, conversation.clone()).hash(),
                                "aria-current": if selected == Some(state) && (state != TaskCenterState::NeedsYou || conversation.is_none()) { "true" },
                                span { "{state_label(state)}" }
                                strong { "{count}" }
                                small { if state == TaskCenterState::NeedsYou { "cards" } else { "tasks" } }
                            }
                        }
                    }
                }
                p { class: "ledger-meta",
                    if value.exact { "{value.total} total tasks" } else { "{value.total}+ total tasks" }
                }
            } else if error.read().is_none() {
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
                if list.omitted() > 0 {
                    p { class: "ledger-status",
                        "{list.total()} open · "
                        span { class: "ledger-omitted", "{list.omitted()} more not shown" }
                    }
                }
                for (id, items) in list.threads() {
                    section { key: "{id}", class: "ledger-group ledger-thread",
                        div { class: "ledger-group-heading",
                            h3 { "{ledger::conversation_label(items, id)} · {list.count(id)} open" }
                            a { class: "ledger-open-thread",
                                href: Route::Conversation { id: id.into(), tab: Tab::Chat }.hash(), "Open thread" }
                        }
                        ul { class: "ledger-cards",
                            for item in items {
                                NeedsYouCard { key: "{item.request.id}", item: item.clone() }
                            }
                        }
                    }
                }
            },
        }
    }
        // Alerts from PR #796 are composed here alongside the request list.
    }
}
