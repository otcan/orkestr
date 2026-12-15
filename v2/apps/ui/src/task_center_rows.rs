use crate::{
    ledger_card::NeedsYouCard,
    ledger_detail::TaskDetail,
    task_api::Status,
    task_center_client::{self, BrowserTaskCenter},
    task_center_controller::{use_pages, TaskCenterAccess},
    task_center_goals::check_label,
    task_panel::StatusPill,
};
use dioxus::prelude::*;
use orkestr_v2_contracts::{
    ledger::{LedgerTaskDetail, NeedsYouRequest, RecordedWait, ResponsibleParty},
    task_center::{
        idle_task_label, TaskCenterConversation, TaskCenterState, TaskRow, TaskRuntimeObservation,
    },
    ConversationId, SidebarEntry,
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
                        goal_review: None,
                        source: None,
                        question_anchor: None,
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
        let open = show_detail();
        let fetch = needs_fetch() || open;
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
            loop {
                let result = task_center_client::get(&task_path).await;
                if !access.current(session) {
                    return;
                }
                let live = match result {
                    Ok(value) => {
                        let detail: LedgerTaskDetail = value;
                        let live = detail.runs.last().is_some_and(|run| {
                            matches!(run.run_state.as_deref(), Some("starting" | "running"))
                        });
                        fallback.set(Some(detail));
                        detail_error.set(None);
                        live
                    }
                    Err(error) => {
                        fallback.set(None);
                        detail_error.set(access.read_error(error));
                        false
                    }
                };
                if !open || !live {
                    return;
                }
                // Plan updates do not advance the Task Center counters revision.
                crate::transport::sleep(5_000).await;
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
    let goal_title = match (row.goal_id, row.goal_context.as_ref()) {
        (Some(_), Some(goal)) => goal.title.clone(),
        (Some(id), None) => format!("Linked goal {id}"),
        (None, _) => "No goal".into(),
    };
    let goal_objective = row.goal_context.and_then(|goal| goal.objective);
    let next_check = row
        .next_check_ms
        .map(|ms| format!("{} UTC", orkestr_v2_ui::host_metrics::clock(ms, 0, true)))
        .or_else(|| check_label(row.work_fields.next_check));
    let has_conditions = row.state == TaskCenterState::Waiting
        && matches!(&row.work_fields.wait, RecordedWait::Conditions { .. });
    let reconciliation = row
        .work_disposition
        .as_ref()
        .filter(|value| value.status == "unreconciled")
        .map(|value| match value.reason.as_deref() {
            Some("turn_disposition_missing") => {
                "The last run did not account for the work left.".to_owned()
            }
            Some("work_changed_after_disposition") => {
                "Work changed after the recorded outcome.".to_owned()
            }
            Some("disposition_no_longer_matches_work") => {
                "The recorded outcome no longer matches the current task or goal.".to_owned()
            }
            Some("turn_ended_without_verified_disposition") => {
                "The run ended before its work state was verified.".to_owned()
            }
            Some(reason) => reason.to_owned(),
            None => "The remaining work needs a current account.".to_owned(),
        });
    let turn_repair = row
        .work_turn_repair
        .as_ref()
        .filter(|_| row.work_disposition.is_none())
        .map(|repair| {
            use orkestr_v2_contracts::task_center::WorkTurnRepairReason;
            match repair.reason {
                WorkTurnRepairReason::MissingDisposition => {
                    "The thread agent finished its reply without recording an outcome or next step."
                }
                WorkTurnRepairReason::InterruptedWithoutDisposition => {
                    "The thread agent was interrupted before recording an outcome or next step."
                }
            }
            .to_owned()
        });
    let internal_work = row.internal_work.as_ref().filter(|_| {
        row.linked_runtime == Some(TaskRuntimeObservation::Idle)
            && row.waiting_for.is_none()
            && !has_conditions
            && row.request_ids.is_empty()
    });
    let show_internal_work = internal_work.is_some();
    let responsible = row
        .responsible
        .or_else(|| responsible_label(&row.work_fields.responsible, Some(&row.conversation)))
        .or_else(|| show_internal_work.then(|| "Thread agent".to_owned()));
    let lifecycle = row.lifecycle.map(|state| state.as_str().to_owned());
    let wait_label = if row.state == TaskCenterState::Waiting {
        "Resume when"
    } else {
        "Waiting for"
    };
    let internal_next_action = internal_work
        .map(|work| work.next_action.clone())
        .filter(|next| row.next_action.as_ref() != Some(next));
    rsx! {
        li { class: "task-center-row", "data-task": "{row.task_id}", "data-state": state_slug(row.state),
            "data-goal": row.goal_id.map(|id| id.to_string()),
            div { class: "task-center-row-heading",
                h4 { class: if row.current_task.is_none() { "task-center-unknown" },
                    "{short_ref} {row.current_task.as_deref().unwrap_or(\"unknown\")}"
                }
                {
                    match row.state {
                        TaskCenterState::Working => rsx! { StatusPill { status: Status::Active, label: state_label(row.state).to_owned() } },
                        TaskCenterState::Waiting => rsx! { StatusPill { status: Status::Waiting } },
                        TaskCenterState::Idle => rsx! {
                            span { class: "task-center-chip", "{idle_task_label(row.next_action.as_deref())}" }
                        },
                        TaskCenterState::Stalled => rsx! { StatusPill { status: Status::Stalled } },
                        TaskCenterState::Completed => rsx! { StatusPill { status: Status::Done, label: state_label(row.state).to_owned() } },
                        state => rsx! { span { class: "task-center-chip", "data-state": state_slug(state), "{state_label(state)}" } },
                    }
                }
            }
            if let Some(proposal) = row.direction_proposal {
                crate::work_wait::DirectionCard { proposal, href: thread_route(&row.conversation).hash() }
            }
            if let Some(signal) = row.signals.rows.first() {
                p { span { class: "task-center-chip", title: "{signal.rationale}", "Needs attention: {signal.reason}" } }
            }
            if let Some(reason) = reconciliation {
                p { class: "ledger-status", strong { "Agent reconciliation needed. " } "{reason}" }
            }
            a { class: "ledger-open-thread", href: thread_route(&row.conversation).hash(),
                "{conversation_title(&row.conversation)}"
            }
            dl { class: "task-center-fields",
                Field { label: "Goal", value: Some(goal_title) }
                crate::work_wait::GateFields { gates: row.work_fields.gates.clone(), superseded: row.work_fields.superseded_gates.clone(), superseded_wait: row.superseded_wait }
                if goal_objective.is_some() { Field { label: "Goal objective", value: goal_objective } }
                if status_reason.is_some() { Field { label: "Status detail", value: status_reason } }
                if lifecycle.is_some() { Field { label: "Task lifecycle", value: lifecycle } }
                Field { label: "Execution state", value: row.runtime_state }
                if let Some(run) = row.active_run_id {
                    Field { label: "Active run receipt", value: Some(run.to_string()) }
                }
                if turn_repair.is_some() {
                    Field { label: "Thread agent needs to reconcile", value: turn_repair }
                }
                if row.waiting_for.is_some() || (!has_conditions && !show_internal_work) {
                    Field { label: wait_label, value: row.waiting_for }
                }
                Field { label: "Responsible", value: responsible }
                Field { label: "Next action", value: row.next_action.filter(|action| !row.work_fields.gates.iter().any(|gate| gate.blocks(action))) }
                if internal_next_action.is_some() {
                    Field { label: "Thread agent’s next action", value: internal_next_action }
                }
                if next_check.is_some() {
                    Field { label: "Next check", value: next_check }
                }
                if has_conditions { RecordedConditions { wait: row.work_fields.wait, conversation: row.conversation.clone() } }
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

pub(super) fn responsible_label(
    actor: &ResponsibleParty,
    current: Option<&TaskCenterConversation>,
) -> Option<String> {
    let thread = |id: &ConversationId| {
        current
            .filter(|thread| &thread.id == id)
            .and_then(|thread| thread.title.clone())
            .unwrap_or_else(|| id.to_string())
    };
    match actor {
        ResponsibleParty::Unknown => None,
        ResponsibleParty::Owner => Some("Owner".into()),
        ResponsibleParty::Agent { conversation_id } => {
            Some(format!("Agent in {}", thread(conversation_id)))
        }
        ResponsibleParty::Thread { conversation_id } => {
            Some(format!("Thread {}", thread(conversation_id)))
        }
        ResponsibleParty::External { label } => Some(label.clone()),
    }
}

#[component]
pub(super) fn RecordedConditions(
    wait: RecordedWait,
    conversation: TaskCenterConversation,
) -> Element {
    let RecordedWait::Conditions { conditions } = wait else {
        return rsx! {};
    };
    rsx! {
        div {
            dt { "Resume when" }
            dd { ul {
                for (index, condition) in conditions.iter().enumerate() {
                    li { key: "{index}",
                        "{condition.condition} · {condition.reason}"
                        if let Some(actor) = responsible_label(&condition.actor, Some(&conversation)) {
                            " · {actor}"
                        }
                    }
                }
            } }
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
