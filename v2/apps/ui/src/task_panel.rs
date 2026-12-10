use crate::{
    task_api::{Plan, Status, StepStatus, Task},
    task_controller::{Dialog, ThreadTaskState},
    task_plan_view::ObservedPlan,
};
use dioxus::prelude::*;

#[component]
pub fn StatusPill(status: Status) -> Element {
    rsx! { span { class: "task-center-chip owner-task-status", "data-state": status.slug(), "{status.label()}" } }
}

#[component]
pub fn MirroredPlan(plan: Plan, now_ms: i64, #[props(default)] detail: bool) -> Element {
    let provider = plan.provider.label();
    let age = orkestr_v2_ui::ledger::ago(now_ms, plan.updated_ms);
    rsx! {
        div { class: "owner-task-plan",
            p { class: "ledger-meta",
                if detail { "Mirrored from {provider}'s to-do list · {age} · read-only" }
                else { "Plan mirrored from {provider} · {age}" }
            }
            ul {
                for (index, step) in plan.steps.iter().enumerate() {
                    {
                        let (mark, label) = match step.status {
                            StepStatus::Completed => ("✓", "Done"),
                            StepStatus::InProgress => ("▸", "In progress"),
                            StepStatus::Pending => ("○", "Pending"),
                        };
                        rsx! { li { key: "{index}", "data-step": label,
                            span { "aria-hidden": "true", "{mark}" }
                            span { class: "visually-hidden", "{label} " }
                            span { "{step.text}" }
                        } }
                    }
                }
            }
        }
    }
}

/// The task rows inside one goal group, including the No goal group.
/// The goal-bar panel owns the surrounding heading and goal edit controls.
#[component]
pub fn TaskRows(
    tasks: Vec<Task>,
    onopen: EventHandler<Task>,
    #[props(default)] plan_now_ms: Option<i64>,
) -> Element {
    rsx! {
        ul { class: "owner-task-rows",
            for task in tasks {
                li { key: "{task.task_id}",
                    button { class: "owner-task-row", r#type: "button", "aria-haspopup": "dialog", "data-task": "{task.task_id}",
                        id: plan_now_ms.map(|_| format!("owner-task-row-{}", task.task_id)),
                        onclick: {
                            let task = task.clone();
                            move |_| onopen.call(task.clone())
                        },
                        strong { class: "owner-task-ref", "{task.t_ref}" }
                        span { class: "owner-task-title", "{task.title}" }
                        StatusPill { status: task.status }
                    }
                    if let Some(now_ms) = plan_now_ms {
                        if let Some(plan) = task.plan.clone() {
                            MirroredPlan { plan, now_ms }
                        } else {
                            ObservedPlan { task_id: task.task_id.clone(), now_ms }
                        }
                    }
                }
            }
        }
    }
}

/// Use in the lead's goal panel header.
#[component]
pub fn NewTaskButton(state: ThreadTaskState) -> Element {
    let mut dialog = state.dialog;
    rsx! {
        button { class: "owner-task-primary", r#type: "button", "aria-haspopup": "dialog",
            onclick: move |_| dialog.set(Some(Dialog::New(None))), "New task" }
    }
}

/// Temporary shell until the goal-bar branch supplies the thread panel. Keep
/// TaskDialogs and the shared state at the Conversation boundary when replaced.
#[component]
pub fn TemporaryTaskPanel(state: ThreadTaskState) -> Element {
    let mut expanded = use_signal(|| false);
    let mut dialog = state.dialog;
    let now = (state.clock)();
    let snapshot = state.snapshot.read();
    rsx! {
        aside { class: "owner-task-panel", "aria-labelledby": "owner-task-panel-title",
            "data-expanded": expanded(),
            header {
                h2 { id: "owner-task-panel-title", "Goals and tasks" }
                if snapshot.is_some() {
                    div { class: "owner-task-panel-new", NewTaskButton { state } }
                }
                button { class: "owner-task-panel-toggle", r#type: "button", "aria-expanded": expanded(),
                    "aria-controls": "owner-task-panel-content", onclick: move |_| expanded.toggle(),
                    if expanded() { "Hide" } else { "Show" }
                }
            }
            div { id: "owner-task-panel-content", class: "owner-task-panel-content",
                if let Some(data) = snapshot.as_ref() {
                    for group in &data.goals {
                        section { key: "{group.goal.id}", class: "owner-task-group",
                            h3 {
                                "Goal {group.goal.number}"
                                if group.goal.number == 1 { " · main" }
                            }
                            p { "{group.goal.title}" }
                            TaskRows { tasks: group.tasks.clone(), plan_now_ms: now,
                                onopen: move |task| dialog.set(Some(Dialog::Detail(task))) }
                        }
                    }
                    section { class: "owner-task-group",
                        h3 { "No goal" }
                        TaskRows { tasks: data.no_goal.clone(), plan_now_ms: now,
                            onopen: move |task| dialog.set(Some(Dialog::Detail(task))) }
                    }
                } else if (state.read_error)().is_none() {
                    p { class: "ledger-meta", role: "status", "Loading tasks…" }
                }
                if let Some(error) = (state.read_error)() {
                    p { class: "ledger-error", role: "alert", "{error}" }
                    button { r#type: "button", onclick: move |_| state.retry.call(()), "Retry tasks" }
                }
            }
        }
    }
}

/// Render this inside one Goals tab card with a shared conversation snapshot
/// and detail handler when the Goals tab already owns those.
#[allow(
    dead_code,
    reason = "The Goals tab branch mounts this inside goal cards."
)]
#[component]
pub fn GoalOpenTasks(tasks: Vec<Task>, onopen: EventHandler<Task>) -> Element {
    let tasks: Vec<_> = tasks
        .into_iter()
        .filter(|task| task.status.is_open())
        .collect();
    let count = tasks.len();
    let noun = if count == 1 { "task" } else { "tasks" };
    rsx! {
        section { class: "owner-task-goal-list", "aria-label": "Open tasks",
            p { class: "ledger-meta", "{count} open {noun}" }
            TaskRows { tasks, onopen }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::task_api::SnapshotRow;
    use serde_json::json;

    fn goal_card() -> Element {
        let task = |number, status, title| {
            let row: SnapshotRow = serde_json::from_value(json!({
                "conversation": { "id": "00000000-0000-4000-8000-000000000001" },
                "task_id": format!("00000000-0000-4000-8000-{number:012}"),
                "task_number": number, "state": "unknown", "request_ids": [], "revision": 1,
                "current_task": title, "owner_status": status,
            }))
            .unwrap();
            row.task()
        };
        rsx! {
            GoalOpenTasks { tasks: vec![
                task(31, "waiting", "Follow up on the sample"),
                task(32, "done", "Finished sample task"),
                task(33, "dropped", "Abandoned sample task"),
            ], onopen: |_| {} }
        }
    }

    #[test]
    fn goal_card_renders_only_open_tasks_and_the_count() {
        let mut dom = VirtualDom::new(goal_card);
        let rendered = format!("{:?}", dom.rebuild_to_vec().edits);
        assert!(rendered.contains("1 open task"));
        assert!(rendered.contains("T-31"));
        assert!(rendered.contains("Follow up on the sample"));
        assert!(rendered.contains("Waiting"));
        assert!(!rendered.contains("Finished sample task"));
        assert!(!rendered.contains("Abandoned sample task"));
    }
}
