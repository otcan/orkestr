//! The global Needs you page and its open task list.
use crate::{
    ledger_card::NeedsYouCard,
    ledger_controller::{LedgerFeedback, LedgerState},
    ledger_detail::TaskDetail,
};
use dioxus::prelude::*;
use orkestr_v2_ui::{
    ledger,
    route::{Route, Tab},
};

#[component]
pub fn Ledger() -> Element {
    let LedgerState {
        requests,
        tasks,
        mut selected,
        mut detail,
        task_error,
        clock,
        busy,
        send,
        mut refresh,
        ..
    } = use_context();
    let snapshot = requests.snapshot.read();
    let read_error = requests.read_error;
    let now_ms = clock();
    let tasks = tasks.read();
    let task_groups = tasks
        .as_ref()
        .map(|list| ledger::group_by_conversation(&list.tasks));
    rsx! {
        section { class: "ledger-page", "aria-label": "Needs you",
            LedgerFeedback { thread: None }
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
                        p { class: "ledger-status", role: "status", "No open requests." }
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
            crate::operator_alerts_view::Alerts { now_ms }
            section { class: "ledger-section", "aria-label": "Tasks",
                h2 { "Tasks" }
                if !task_error().is_empty() {
                    p { class: "ledger-error", role: "alert", "{task_error}" }
                }
                if let (Some(list), Some(groups)) = (tasks.as_ref(), task_groups) {
                    if list.tasks.is_empty() {
                        p { class: "ledger-status", "No open tasks." }
                    } else {
                        p { class: "ledger-meta", "{ledger::tasks_summary(ledger::open_task_total(&list.overview.tasks_by_state), list.tasks.len(), groups.len())}" }
                    }
                    for (id, rows) in groups {
                        section { key: "{id}", class: "ledger-group",
                            h3 { "{ledger::conversation_label(snapshot.as_ref().map_or(&[], |list| list.items(&id)), &id)}" }
                            ul { class: "ledger-tasks",
                                for t in rows {
                                    li { key: "{t.id}",
                                        button { r#type: "button", class: "ledger-task",
                                            "aria-pressed": if selected().as_deref() == Some(&t.id.to_string()) { "true" } else { "false" },
                                            onclick: { let id = t.id.to_string(); move |_| { selected.set(Some(id.clone())); detail.set(None); refresh += 1; } },
                                            span { class: "ledger-task-title", "{t.short_ref} {t.title}" }
                                            span { class: "ledger-task-state", "{ledger::state_label(t.display)}" }
                                            span { class: "ledger-task-next", "{t.next_step.clone().unwrap_or_else(|| \"No next step recorded\".into())}" }
                                            span { class: "ledger-task-meta", "{ledger::open_requests_text(t.open_requests)} · updated {ledger::ago(now_ms, t.updated_ms)}" }
                                        }
                                    }
                                }
                            }
                        }
                    }
                } else if task_error.read().is_empty() {
                    p { class: "ledger-status", role: "status", "Loading tasks…" }
                }
            }
            if let Some(d) = detail() {
                TaskDetail {
                    key: "{d.task.id}",
                    busy: busy.read().contains(&d.task.id.to_string()),
                    detail: d, now_ms,
                    onsend: move |command| send.call((None, command)),
                    onclose: move |_| { selected.set(None); detail.set(None); },
                }
            }
        }
    }
}
