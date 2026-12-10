use crate::{
    live,
    task_center_client::{self, COUNTERS_PATH},
    task_center_controller::TaskCenterAccess,
    task_center_goal_editor::GoalEditor,
    task_center_goals::GoalChips,
    task_center_rows::Field,
    task_controller::{Dialog, ThreadTaskState},
    task_panel::{NewTaskButton, OpenTaskCount, TaskReadError, TaskRows},
    transport,
};
use dioxus::prelude::*;
use orkestr_v2_contracts::{ledger::GoalPage, ConversationId, SidebarGoalPreview};
use serde_json::Value;
use std::collections::BTreeMap;

const SHOW_GOALS: &str = "orkestr.sidebar.show-goals";

#[derive(Clone, Copy)]
pub struct SidebarGoals(pub Signal<BTreeMap<String, SidebarGoalPreview>>);

pub fn use_show_sidebar_goals() -> (Signal<bool>, Callback<bool>) {
    let mut shown = use_signal(|| true);
    let mut chosen = use_signal(|| false);
    use_future(move || async move {
        if let Some(value) = transport::stored_flag(SHOW_GOALS).await {
            if !chosen() {
                shown.set(value);
            }
        }
    });
    let toggle = use_callback(move |active| {
        chosen.set(true);
        shown.set(active);
        transport::store_flag(SHOW_GOALS, active);
    });
    (shown, toggle)
}

#[component]
pub fn ChatGoals(conversation: String) -> Element {
    let previews = use_context::<SidebarGoals>().0;
    let tasks = use_context::<ThreadTaskState>();
    let snapshot = tasks.snapshot.read();
    let tasks_available = (tasks.available)();
    let mut dialog = tasks.dialog;
    let open_task = use_callback(move |task| dialog.set(Some(Dialog::for_task(&task))));
    let mut expanded = use_signal(|| true);
    let mut revision = use_signal(|| 0u64);
    let mut waiting = use_signal(|| None::<document::Eval>);
    use_drop(move || {
        if let Some(wait) = waiting.peek().as_ref() {
            let _ = wait.send(Value::Null);
        }
    });
    use_future(move || async move {
        let mut since = Some(0);
        loop {
            let watch = live::watch_only(COUNTERS_PATH, since);
            waiting.set(Some(watch));
            let result = watch.join::<live::Wake>().await;
            waiting.set(None);
            let Ok(wake) = result else { return };
            since = Some(wake.version);
            if matches!(wake.reason.as_str(), "changed" | "recovered" | "retry") {
                revision += 1;
            }
        }
    });
    let _ = revision();
    let preview = previews.read().get(&conversation).cloned();
    let page = use_goal_page(conversation.clone(), revision);
    let read = page.read();
    let Ok(conversation_id) = serde_json::from_value::<ConversationId>(conversation.into()) else {
        return rsx! {};
    };
    let goals = read.as_ref().and_then(|result| result.as_ref().ok());
    let total = goals.map_or_else(
        || preview.as_ref().map_or(0, |row| row.total),
        |page| page.total as usize,
    );
    let enrolled = preview.as_ref().is_some_and(|row| row.enrolled);
    if !enrolled && total == 0 && !tasks_available {
        return rsx! {};
    }
    let main = goals.and_then(|page| page.goals.first());
    let title = main
        .map(|goal| goal.state.title.as_str())
        .or_else(|| preview.as_ref().and_then(|row| row.title.as_deref()));
    let list = goals.map(|page| page.goals.clone()).unwrap_or_default();
    rsx! {
        section { class: "chat-goal-bar", "aria-label": "Thread goals",
            if let Some(title) = title {
                span { class: "chat-goal-bar-label", "Goal 1" }
                strong { class: "chat-goal-bar-title", title: "{title}", "{title}" }
                if total > 1 {
                    span { class: "ledger-meta", if total == 2 { "+1 goal" } else { "+{total - 1} goals" } }
                }
            } else {
                span { class: "ledger-meta", "No goal yet" }
            }
            span { "data-task-slot": "thread-open-task-count",
                if let Some(snapshot) = snapshot.as_ref() {
                    OpenTaskCount { count: snapshot.open_count() }
                }
            }
            if enrolled && goals.is_some() {
                if let Some(goal) = main {
                    GoalEditor { key: "{goal.id}", conversation: conversation_id.clone(), goal: goal.clone(), total,
                        action_label: "Edit goals".to_owned() }
                } else {
                    GoalEditor { conversation: conversation_id.clone(), total }
                }
            }
            if let Some(Err(message)) = read.as_ref() {
                p { class: "ledger-error", role: "alert", "{message}" }
                button { r#type: "button", onclick: move |_| revision += 1, "Retry goals" }
            }
            if total > 0 || tasks_available {
                button { class: "chat-goal-collapse", r#type: "button", "aria-expanded": expanded(),
                    "aria-label": if expanded() { "Collapse goals" } else { "Expand goals" },
                    onclick: move |_| expanded.set(!expanded()),
                    if expanded() { "Collapse" } else if total > 0 { "Goals · {total}" } else { "Show tasks" }
                }
            }
        }
        aside { class: "chat-goal-panel", "aria-label": "Goals and tasks",
            "data-expanded": expanded(),
            header {
                h3 { "Goals and tasks" }
                if snapshot.is_some() {
                    NewTaskButton { state: tasks }
                }
                if enrolled && total > 0 {
                    GoalEditor { conversation: conversation_id.clone(), total }
                }
            }
            TaskReadError { state: tasks }
            for (index, goal) in list.into_iter().enumerate() {
                section { class: "chat-goal", key: "{goal.id}", "data-goal": "{goal.id}",
                    h4 { class: "chat-goal-group-heading",
                        if index == 0 { "Goal 1 · main" } else { "Goal {index + 1}" }
                    }
                    div { class: "task-center-row-heading",
                        strong { "{goal.state.title}" }
                        GoalChips { status: goal.state.status, owner_authored: goal.state.owner_authored,
                            decision_needed: goal.pending_decision.is_some() }
                    }
                    if index == 0 {
                        dl { class: "task-center-fields",
                            Field { label: "Done when", value: goal.state.objective.clone() }
                            Field { label: "Progress", value: goal.state.progress.clone() }
                            Field { label: "Next step", value: goal.state.next_recommendation.clone() }
                        }
                    }
                    if enrolled {
                        GoalEditor { conversation: conversation_id.clone(), goal: goal.clone(), total }
                    }
                    div { "data-task-slot": "thread-goal-tasks",
                        if let Some(snapshot) = snapshot.as_ref() {
                            TaskRows { tasks: snapshot.for_goal(&goal.id.to_string()).to_vec(),
                                plan_now_ms: (tasks.clock)(), onopen: open_task }
                        }
                    }
                }
            }
            section { class: "chat-goal chat-goal-no-goal",
                h4 { class: "chat-goal-group-heading", "No goal" }
                div { "data-task-slot": "thread-unlinked-tasks",
                    if let Some(snapshot) = snapshot.as_ref() {
                        TaskRows { tasks: snapshot.no_goal.clone(),
                            plan_now_ms: (tasks.clock)(), onopen: open_task }
                    }
                }
            }
        }
    }
}

fn use_goal_page(conversation: String, refresh: Signal<u64>) -> Resource<Result<GoalPage, String>> {
    let access = use_context::<TaskCenterAccess>();
    use_resource(move || {
        let _ = refresh();
        let _ = (access.revision)();
        let path = format!("/api/v2/task-center/goals?conversation={conversation}");
        async move {
            task_center_client::get(&path).await.map_err(|error| {
                access
                    .read_error(error)
                    .unwrap_or_else(|| "Sign in again to view goals.".into())
            })
        }
    })
}

#[component]
pub fn SidebarGoalEditor(conversation: ConversationId, total: usize) -> Element {
    let mut open = use_signal(|| false);
    rsx! {
        div { class: "sidebar-goal-editor",
            if open() {
                SidebarGoalForm { conversation, total }
            } else {
                button { r#type: "button", onclick: move |_| open.set(true), "Edit main goal" }
            }
        }
    }
}

#[component]
fn SidebarGoalForm(conversation: ConversationId, total: usize) -> Element {
    let mut refresh = use_signal(|| 0u64);
    let page = use_goal_page(conversation.to_string(), refresh);
    rsx! {
        match page.read().as_ref() {
            Some(Ok(page)) => rsx! {
                if let Some(goal) = page.goals.first() {
                    GoalEditor { key: "{goal.id}", conversation, goal: goal.clone(), total, initially_open: true }
                }
            },
            Some(Err(message)) => rsx! {
                p { class: "ledger-error", role: "alert", "{message}" }
                button { r#type: "button", onclick: move |_| refresh += 1, "Retry main goal" }
            },
            None => rsx! { p { role: "status", "Loading goal…" } },
        }
    }
}
