use crate::{
    task_api::{Plan, Status, StepStatus, Task, TaskCounts},
    task_center_goals::{check_label, VerifiedEvidence},
    task_center_rows::{responsible_label, Field, RecordedConditions},
    task_controller::{Dialog, TaskAccess, ThreadTaskState},
    task_plan_view::ObservedPlan,
};
use dioxus::prelude::*;
use orkestr_v2_contracts::task_center::{TaskCenterConversation, TaskRuntimeObservation};

#[component]
pub fn StatusPill(status: Status, #[props(default)] label: Option<String>) -> Element {
    let icon = match status {
        Status::Planned => "○",
        Status::Active => "▶",
        Status::Waiting => "⏸",
        Status::Stalled => "!",
        Status::Done => "✓",
        Status::Dropped => "×",
    };
    rsx! {
        span { class: "task-center-chip owner-task-status", "data-state": status.slug(),
            span { "aria-hidden": "true", "{icon}" }
            "{label.as_deref().unwrap_or(status.label())}"
        }
    }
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

pub fn task_activity_label(task: &Task) -> String {
    use orkestr_v2_contracts::{
        ledger::DisplayState,
        task_center::{idle_task_label, TaskCenterState},
    };
    match task.work.display {
        Some(DisplayState::Idle) => idle_task_label(task.work.next_action.as_deref()),
        Some(display) => display.label().into(),
        None if task.task_center_state == TaskCenterState::Idle => {
            idle_task_label(task.work.next_action.as_deref())
        }
        None => orkestr_v2_ui::task_center::state_label(task.task_center_state).into(),
    }
}

/// The task rows inside one goal group, including the No goal group.
/// The goal-bar panel owns the surrounding heading and goal edit controls.
#[component]
pub fn TaskRows(
    tasks: Vec<Task>,
    onopen: EventHandler<Task>,
    #[props(default)] plan_now_ms: Option<i64>,
    #[props(default)] wait_context: Option<orkestr_v2_contracts::ConversationId>,
    #[props(default)] show_work: Option<TaskCenterConversation>,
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
                        StatusPill { status: task.status, label: task_activity_label(&task) }
                    }
                    if let Some(current) = &wait_context {
                        crate::work_wait::TaskWait { task: task.clone(), current: current.clone() }
                    }
                    if let Some(now_ms) = plan_now_ms {
                        ObservedPlan { task_id: task.task_id, revision: task.revision, now_ms }
                    }
                    if let Some(conversation) = &show_work {
                        TaskWorkDetails { task: task.clone(), conversation: conversation.clone() }
                    }
                }
            }
        }
    }
}

#[component]
fn TaskWorkDetails(task: Task, conversation: TaskCenterConversation) -> Element {
    let work = task.work;
    let responsible = work
        .responsible
        .or_else(|| responsible_label(&work.fields.responsible, Some(&conversation)));
    let next_check = task_check(work.next_check_ms, work.fields.next_check);
    let execution = match (work.runtime, work.active_run_id) {
        (Some(TaskRuntimeObservation::Running), Some(id)) => Some(format!("Run {id} in progress")),
        (Some(TaskRuntimeObservation::Running), None) => Some("Run receipt unavailable".into()),
        (Some(TaskRuntimeObservation::Queued), _) => Some("Continuation queued".into()),
        (Some(TaskRuntimeObservation::AwaitingAcceptance), _) => {
            Some("Result awaiting acceptance".into())
        }
        (Some(TaskRuntimeObservation::Idle), _) => Some("No active run".into()),
        (None, _) => None,
    };
    let reason = work.waiting_for.or(work.reason);
    let waiting =
        task.task_center_state == orkestr_v2_contracts::task_center::TaskCenterState::Waiting;
    rsx! {
        dl { class: "task-center-fields owner-task-work",
            if let Some(mark) = work.verified_progress {
                Field { label: "Last verified result", value: Some(mark.summary.clone()) }
                VerifiedEvidence { mark, conversation: conversation.id.clone() }
            } else if !task.status.is_open() && task.evidence.is_some() {
                Field { label: "Result evidence", value: task.evidence }
            }
            if let Some(execution) = execution.filter(|value| reason.as_ref() != Some(value)) {
                Field { label: "Execution", value: Some(execution) }
            }
            if reason.is_some() {
                Field { label: "Status detail", value: reason }
            }
            if task.status.is_open() {
                if work.next_action.is_some() {
                    Field { label: "Next action", value: work.next_action.filter(|action| !work.fields.gates.iter().any(|gate| gate.blocks(action))) }
                }
                crate::work_wait::GateFields { gates: work.fields.gates.clone() }
                if responsible.is_some() || task.status == Status::Waiting {
                    Field { label: "Responsible", value: responsible }
                }
                if next_check.is_some() {
                    Field { label: "Next check", value: next_check }
                }
                if waiting { RecordedConditions { wait: work.fields.wait, conversation } }
            }
        }
    }
}

pub(super) fn task_check(
    next_check_ms: Option<i64>,
    check: orkestr_v2_contracts::ledger::AdvisoryCheck,
) -> Option<String> {
    next_check_ms
        .map(|ms| format!("{} UTC", orkestr_v2_ui::host_metrics::clock(ms, 0, true)))
        .or_else(|| check_label(check))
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

#[component]
pub fn OpenTaskCount(count: usize) -> Element {
    let noun = if count == 1 { "task" } else { "tasks" };
    rsx! { span { class: "ledger-meta", "{count} open {noun}" } }
}

#[component]
pub fn PendingTaskCount(counts: TaskCounts) -> Element {
    rsx! {
        span { class: "owner-task-counts",
            OpenTaskCount { count: counts.open }
            if counts.waiting > 0 {
                StatusPill { status: Status::Waiting, label: format!("{} waiting", counts.waiting) }
            }
        }
    }
}

#[component]
pub fn SidebarTaskCounts(conversation: String) -> Element {
    let access = use_context::<TaskAccess>();
    let active = access.active_task_counts.read();
    rsx! {
        if let Some((_, counts)) = active.as_ref().filter(|(id, _)| id == &conversation) {
            PendingTaskCount { counts: *counts }
        }
    }
}

#[component]
pub fn TaskReadError(state: ThreadTaskState) -> Element {
    rsx! {
        if let Some(error) = (state.read_error)() {
            p { class: "ledger-error", role: "alert", "{error}" }
            button { class: "owner-task-retry", r#type: "button", onclick: move |_| state.retry.call(()), "Retry tasks" }
        }
    }
}

#[component]
pub fn GoalOpenTasks(
    tasks: Vec<Task>,
    onopen: EventHandler<Task>,
    #[props(default)] show_work: Option<TaskCenterConversation>,
) -> Element {
    let tasks: Vec<_> = tasks
        .into_iter()
        .filter(|task| task.status.is_open())
        .collect();
    rsx! {
        section { class: "owner-task-goal-list", "aria-label": "Open tasks",
            OpenTaskCount { count: tasks.len() }
            TaskRows { tasks, onopen, show_work }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use orkestr_v2_contracts::task_center::TaskRow;
    use serde_json::json;

    fn goal_card() -> Element {
        let task = |number, status, state, title, waiting_for| {
            let row: TaskRow = serde_json::from_value(json!({
                "conversation": { "id": "00000000-0000-4000-8000-000000000001" },
                "task_id": format!("00000000-0000-4000-8000-{number:012}"),
                "task_number": number, "state": state, "request_ids": [], "revision": 1,
                "current_task": title, "owner_status": status, "waiting_for": waiting_for,
            }))
            .unwrap();
            Task::from(row)
        };
        rsx! {
            GoalOpenTasks { tasks: vec![
                task(31, "waiting", "waiting", "Follow up on the sample", Some("Sample is available")),
                task(32, "done", "completed", "Finished sample task", None),
                task(33, "dropped", "unknown", "Abandoned sample task", None),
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

    fn goal_work_card() -> Element {
        let task = |number, active_run_id, linked_runtime| {
            let row: TaskRow = serde_json::from_value(json!({
                "conversation": { "id": "00000000-0000-4000-8000-000000000001" },
                "task_id": format!("00000000-0000-4000-8000-{number:012}"),
                "task_number": number, "state": "working", "request_ids": [], "revision": 1,
                "current_task": "Review the sample", "owner_status": "active",
                "active_run_id": active_run_id, "linked_runtime": linked_runtime,
            }))
            .unwrap();
            Task::from(row)
        };
        let conversation = serde_json::from_value(json!({
            "id": "00000000-0000-4000-8000-000000000001"
        }))
        .unwrap();
        let run = "00000000-0000-4000-8000-000000000009";
        rsx! {
            GoalOpenTasks { tasks: vec![
                task(31, Some(run), Some("running")),
                task(32, None, Some("idle")),
                task(33, None, Some("running")),
            ], show_work: Some(conversation), onopen: |_| {} }
        }
    }

    #[test]
    fn goal_task_execution_requires_the_actual_linked_run_receipt() {
        let mut dom = VirtualDom::new(goal_work_card);
        let rendered = format!("{:?}", dom.rebuild_to_vec().edits);
        assert!(rendered.contains("Run 00000000-0000-4000-8000-000000000009 in progress"));
        assert!(rendered.contains("No active run"));
        assert!(rendered.contains("Run receipt unavailable"));
        assert_eq!(rendered.matches("in progress").count(), 1);
    }
}
