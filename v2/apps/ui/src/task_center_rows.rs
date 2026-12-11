use crate::{
    ledger_card::NeedsYouCard,
    ledger_detail::TaskDetail,
    task_center_client::{self, BrowserTaskCenter},
    task_center_controller::{use_pages, TaskCenterAccess},
};
use dioxus::prelude::*;
use orkestr_v2_contracts::{
    ledger::{LedgerTaskDetail, NeedsYouRequest},
    task_center::{TaskCenterConversation, TaskRow},
    SidebarEntry,
};
use orkestr_v2_ui::{
    ledger,
    route::{Route, Tab},
    task_center::{
        conversation_id, groups, state_from_slug, state_label, state_slug, TaskFilters, STATES,
    },
};
use std::collections::BTreeMap;

#[component]
pub fn TaskFiltersView(
    filters: TaskFilters,
    sidebar: Signal<Vec<SidebarEntry>>,
    onroute: EventHandler<Route>,
) -> Element {
    let by_status = filters.clone();
    let selected_status = filters.status;
    let selected_thread = filters
        .conversation
        .as_ref()
        .map(ToString::to_string)
        .unwrap_or_default();
    let mut conversations: BTreeMap<_, _> = sidebar
        .read()
        .iter()
        .filter_map(|row| {
            let id = row.conversation_id.as_ref()?.to_string();
            (!row.hidden).then(|| (id, row.name.clone()))
        })
        .collect();
    if let Some(id) = &filters.conversation {
        conversations
            .entry(id.to_string())
            .or_insert_with(|| format!("Thread {id}"));
    }
    let mut options: Vec<_> = conversations.into_iter().collect();
    options.sort_by(|(left_id, left), (right_id, right)| {
        left.to_lowercase()
            .cmp(&right.to_lowercase())
            .then_with(|| left_id.cmp(right_id))
    });
    rsx! {
        div { class: "task-center-filters",
            label { "Status"
                select { value: selected_status.map_or("", state_slug),
                    onchange: move |event| onroute.call(Route::LedgerAll(TaskFilters {
                        status: state_from_slug(&event.value()),
                        ..by_status.clone()
                    })),
                    option { value: "", selected: selected_status.is_none(), "All statuses" }
                    for state in STATES {
                        option { key: "{state_slug(state)}", value: state_slug(state), selected: selected_status == Some(state),
                            "{state_label(state)}"
                        }
                    }
                }
            }
            label { "Thread"
                select { value: selected_thread.clone(),
                    onchange: move |event| onroute.call(Route::LedgerAll(TaskFilters {
                        status: filters.status,
                        conversation: conversation_id(&event.value()),
                    })),
                    option { value: "", selected: selected_thread.is_empty(), "All threads" }
                    for (id, title) in options {
                        option { key: "{id}", value: "{id}", selected: id == selected_thread, "{title}" }
                    }
                }
            }
        }
    }
}

#[component]
pub fn AllTasks(filters: TaskFilters) -> Element {
    let tasks = use_pages(
        move |cursor| {
            let filters = filters.clone();
            async move { task_center_client::tasks(&BrowserTaskCenter, filters, cursor).await }
        },
        |row| row.task_id,
    );
    let displayed = tasks.displayed.read();
    rsx! {
        section { class: "ledger-section task-center-results", "aria-label": "All tasks",
            if let Some(value) = displayed.as_ref() {
                p { class: "ledger-meta", role: "status", "{value.page.total} matching tasks" }
                if value.page.rows.is_empty() {
                    p { class: "ledger-status", "No tasks match these filters." }
                }
                for (state, rows) in groups(&value.page.rows) {
                    section { key: "{state_slug(state)}", class: "task-center-group",
                        h3 { "{state_label(state)}" }
                        ul { class: "task-center-list",
                            for row in rows {
                                TaskItem { key: "{row.task_id}", row: row.clone() }
                            }
                        }
                    }
                }
            } else if (tasks.loading)() {
                p { class: "ledger-status", role: "status", "Loading tasks…" }
            }
            PageControls {
                has_more: displayed.as_ref().is_some_and(|p| p.page.next_cursor.is_some()),
                truncated: displayed.as_ref().is_some_and(|p| p.page.truncated),
                loading: tasks.loading, error: tasks.error, more: tasks.more, retry: tasks.retry,
                label: "Load more",
            }
        }
    }
}

#[component]
pub fn PageControls(
    has_more: bool,
    truncated: bool,
    loading: Signal<bool>,
    error: Signal<Option<String>>,
    more: Callback<()>,
    retry: Callback<()>,
    label: &'static str,
) -> Element {
    rsx! {
        if let Some(message) = error() {
            p { class: "ledger-error", role: "alert", "{message}" }
            button { class: "task-center-more", r#type: "button", onclick: move |_| retry.call(()), "Retry" }
        }
        if has_more {
            button { class: "task-center-more", r#type: "button", "aria-disabled": loading(),
                onclick: move |_| more.call(()), if loading() { "Loading…" } else { "{label}" } }
        } else if truncated {
            p { class: "ledger-status", "Some results could not be shown." }
        }
    }
}

#[component]
fn TaskItem(row: TaskRow) -> Element {
    let short_ref = crate::task_api::short_ref(&row);
    let access = use_context::<TaskCenterAccess>();
    let ledger = access.ledger;
    let mut show_detail = use_signal(|| false);
    let mut fallback = use_signal(|| None::<LedgerTaskDetail>);
    let mut detail_error = use_signal(|| None::<String>);
    let mut retry = use_signal(|| 0_u64);
    let snapshot = ledger.requests.snapshot.read();
    let thread_id = row.conversation.id.to_string();
    let shown = snapshot
        .as_ref()
        .map_or(&[][..], |list| list.items(&thread_id));
    let mut cards = Vec::new();
    let mut missing = false;
    let previous_detail = fallback.read();
    for id in &row.request_ids {
        if let Some(item) = shown.iter().find(|item| &item.request.id == id) {
            cards.push(item.clone());
        } else {
            missing = true;
            if let Some(detail) = previous_detail.as_ref() {
                if let Some(request) = detail
                    .requests
                    .iter()
                    .find(|request| &request.id == id && request.state.is_unresolved())
                {
                    cards.push(NeedsYouRequest {
                        request: request.clone(),
                        task_title: row.current_task.clone(),
                        task_short_ref: Some(short_ref.clone()),
                        conversation_title: row.conversation.title.clone(),
                    });
                }
            }
        }
    }
    let needs_fetch = use_signal(|| false);
    let mut needs_fetch_set = needs_fetch;
    let fetch_needed =
        missing && (snapshot.is_some() || !ledger.requests.read_error.read().is_empty());
    use_effect(use_reactive!(
        |fetch_needed| needs_fetch_set.set(fetch_needed)
    ));
    let task_path = format!("/api/v2/ledger/tasks/{}", row.task_id);
    let _load = use_resource(move || {
        let fetch = needs_fetch() || show_detail();
        let _ = retry();
        if fetch {
            let _ = (access.revision)();
        }
        let session = access.session();
        let task_path = task_path.clone();
        async move {
            if !fetch {
                return;
            }
            let result = task_center_client::get(&task_path).await;
            if access.current(session) {
                match result {
                    Ok(value) => {
                        fallback.set(Some(value));
                        detail_error.set(None);
                    }
                    Err(error) => {
                        fallback.set(None);
                        detail_error.set(access.read_error(error));
                    }
                }
            }
        }
    });
    let verified_progress = row.last_verified_progress.as_ref().map(|mark| {
        let age = ledger::ago((ledger.clock)(), mark.occurred_ms);
        format!("{} · {age}", mark.summary)
    });
    let status_reason = row
        .status
        .filter(|reason| row.waiting_for.as_ref() != Some(reason));
    rsx! {
        li { class: "task-center-row", "data-task": "{row.task_id}", "data-state": state_slug(row.state),
            div { class: "task-center-row-heading",
                h4 { class: if row.current_task.is_none() { "task-center-unknown" },
                    "{short_ref} {row.current_task.as_deref().unwrap_or(\"unknown\")}"
                }
                span { class: "task-center-chip", "data-state": state_slug(row.state), "{state_label(row.state)}" }
            }
            if let Some(signal) = row.signals.rows.first() {
                p { span { class: "task-center-chip", title: "{signal.rationale}", "Needs attention: {signal.reason}" } }
            }
            a { class: "ledger-open-thread", href: thread_route(&row.conversation).hash(),
                "{conversation_title(&row.conversation)}"
            }
            dl { class: "task-center-fields",
                if status_reason.is_some() {
                    Field { label: "Status detail", value: status_reason }
                }
                Field { label: "Waiting for", value: row.waiting_for }
                Field { label: "Responsible", value: row.responsible }
                Field { label: "Next action", value: row.next_action }
                if verified_progress.is_some() {
                    Field { label: "Last verified progress", value: verified_progress }
                } else {
                    Field { label: "Last recorded activity", value: row.last_progress_ms.map(|ms| ledger::ago((ledger.clock)(), ms)) }
                }
            }
            if let Some(evidence) = row.evidence.as_ref().filter(|items| !items.is_empty()) {
                details { class: "task-center-row-evidence",
                    summary { "Evidence ({evidence.len()})" }
                    ul { class: "ledger-list",
                        for (index, item) in evidence.iter().enumerate() {
                            li { key: "{index}", "{item.reference} · {item.validation}" }
                        }
                    }
                }
            }
            if !cards.is_empty() {
                ul { class: "ledger-cards",
                    for item in cards {
                        NeedsYouCard { key: "{item.request.id}", item }
                    }
                }
            }
            if let Some(error) = detail_error() {
                p { class: "ledger-error", role: "alert", "{error}" }
                button { r#type: "button", onclick: move |_| retry += 1, "Retry task details" }
            }
            button { class: "task-center-more", r#type: "button", "aria-expanded": show_detail(),
                onclick: move |_| show_detail.set(!show_detail()), "Task details" }
            if show_detail() {
                if let Some(detail) = previous_detail.as_ref() {
                    TaskDetail {
                        detail: detail.clone(), now_ms: (ledger.clock)(),
                        busy: ledger.busy.read().contains(&row.task_id.to_string()),
                        onsend: move |command| ledger.send.call((None, command)),
                        onclose: move |_| show_detail.set(false),
                    }
                } else if detail_error.read().is_none() {
                    p { class: "ledger-status", role: "status", "Loading task details…" }
                }
            }
        }
    }
}

#[component]
pub fn Field(label: &'static str, value: Option<String>) -> Element {
    let value = value.filter(|value| !value.trim().is_empty());
    rsx! {
        div {
            dt { "{label}" }
            dd { class: if value.is_none() { "task-center-unknown" },
                "{value.as_deref().unwrap_or(\"unknown\")}"
            }
        }
    }
}

pub fn thread_route(conversation: &TaskCenterConversation) -> Route {
    Route::Conversation {
        id: conversation.id.to_string(),
        tab: Tab::Chat,
    }
}

pub fn conversation_title(conversation: &TaskCenterConversation) -> &str {
    conversation
        .title
        .as_deref()
        .filter(|title| !title.trim().is_empty())
        .unwrap_or("Unknown thread")
}
