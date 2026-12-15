use crate::{
    live,
    task_center_client::{self, COUNTERS_PATH},
    task_center_controller::TaskCenterAccess,
    task_center_goal_editor::GoalEditor,
    task_center_goals::GoalChips,
    task_center_rows::Field,
    task_controller::{Dialog, ThreadTaskState},
    task_panel::{NewTaskButton, PendingTaskCount, TaskReadError, TaskRows},
    transport,
    work_wait::{self, WaitFields},
};
use dioxus::prelude::*;
use orkestr_v2_contracts::{ledger::GoalPage, ConversationId, SidebarGoalPreview};
use serde_json::Value;
use std::collections::BTreeMap;

const SHOW_GOALS: &str = "orkestr.sidebar.show-goals";

#[derive(Clone, Copy)]
pub struct SidebarGoals(pub Signal<BTreeMap<String, SidebarGoalPreview>>);

fn initial_show_goals(stored: Option<bool>, chosen: bool) -> Option<bool> {
    (!chosen).then(|| stored.unwrap_or(true))
}

pub fn use_show_sidebar_goals() -> (Signal<Option<bool>>, Callback<bool>) {
    let mut shown = use_signal(|| None);
    let mut chosen = use_signal(|| false);
    use_future(move || async move {
        let stored = transport::stored_flag(SHOW_GOALS).await;
        if let Some(value) = initial_show_goals(stored, *chosen.peek()) {
            shown.set(Some(value));
        }
    });
    let toggle = use_callback(move |active| {
        chosen.set(true);
        shown.set(Some(active));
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
    let mut expanded = use_signal(|| false);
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
    let goals = read
        .as_ref()
        .and_then(|result| result.as_ref().ok())
        .and_then(Option::as_ref);
    let total = goals.map_or_else(
        || preview.as_ref().map_or(0, |row| row.total),
        |page| page.total as usize,
    );
    let enrolled = preview.as_ref().is_some_and(|row| row.enrolled)
        || goals.is_some_and(|page| page.goals_enabled);
    let failed = read.as_ref().is_some_and(Result::is_err);
    let (show_bar, show_panel) = goal_visibility(total, enrolled, failed, tasks_available);
    if !show_bar {
        return rsx! {};
    }
    let main = goals.and_then(|page| page.goals.first());
    let title = main
        .map(|goal| goal.state.title.as_str())
        .or_else(|| preview.as_ref().and_then(|row| row.title.as_deref()));
    let list = goals.map(|page| page.goals.clone()).unwrap_or_default();
    let pane_expanded = expanded();
    let task_read_ok = tasks.read_error.read().is_none();
    let (plan, wait) = main.map_or((None, None), |goal| {
        let linked = snapshot
            .as_ref()
            .filter(|_| task_read_ok)
            .map(|s| s.for_goal(&goal.id.to_string()))
            .unwrap_or_default();
        let task = linked
            .iter()
            .find(|task| {
                goal.continuous
                    .as_ref()
                    .is_some_and(|policy| task.task_id == policy.task_id)
            })
            .or_else(|| (linked.len() == 1).then(|| &linked[0]));
        (
            Some(work_wait::action_plan(goal, task)),
            work_wait::summary(goal, linked),
        )
    });
    let plan_line = plan.as_ref().and_then(|plan| {
        let mut parts = Vec::new();
        if let Some(next) = &plan.next {
            parts.push(format!("Next: {next}"));
        }
        if let Some(alternate) = &plan.alternate {
            parts.push(format!("Alternate: {alternate}"));
        }
        parts.extend(
            plan.gates
                .iter()
                .map(|gate| format!("Action blocked: {}", work_wait::gate_line(gate))),
        );
        if parts.is_empty() {
            return None;
        }
        parts.push(format!("Outcome delta: {}", plan.delta));
        Some(parts.join(" · "))
    });
    rsx! {
        section { class: "chat-goal-bar", "aria-label": "Thread goals",
            if let Some(title) = title {
                span { class: "chat-goal-bar-label", "Goal 1" }
                div { class: "chat-goal-bar-title",
                    strong { title: "{title}", "{title}" }
                    if let Some(line) = plan_line.as_ref() {
                        span { class: "ledger-meta chat-goal-compact-plan", title: "{line}", "{line}" }
                    } else if let Some(plan) = plan.as_ref() {
                        span { class: "ledger-meta", title: "Outcome delta: {plan.delta}", "{plan.delta}" }
                    }
                }
                if total > 1 {
                    span { class: "ledger-meta", if total == 2 { "+1 goal" } else { "+{total - 1} goals" } }
                }
            } else {
                span { class: "ledger-meta", "No goal yet" }
            }
            if let Some(line) = plan_line {
                div { class: "chat-goal-plan", "{line}" }
            }
            if let Some((scope, reason)) = wait {
                div { class: "chat-goal-wait", title: "{reason}",
                    strong { "{scope} · " } "{reason}"
                }
            }
            span { "data-task-slot": "thread-open-task-count",
                if let Some(snapshot) = snapshot.as_ref() {
                    PendingTaskCount { counts: snapshot.counts() }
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
            if let Some(brief) = goals.and_then(|page|page.brief.as_ref()).filter(|b|!b.work.is_empty()) {
                crate::thread_overview::WorkList {rows:brief.work.clone()}
            }
            if let Some(brief) = goals.and_then(|page|page.brief.as_ref()).filter(|b|b.goal.is_some() || b.attention || b.next.is_some() || b.result.is_some()) {
                details { class:"thread-brief-line",
                    summary {
                        "{brief.state}"
                        if let Some(line)=brief.owner_action.as_ref().or(brief.reason.as_ref()).or(brief.result.as_ref()).or(brief.next.as_ref()) {
                            " · {line}"
                        }
                    }
                    crate::thread_overview::BriefContent { brief:brief.clone() }
                }
            }
            if let Some(Err(message)) = read.as_ref() {
                p { class: "ledger-error", role: "alert", "{message}" }
                button { r#type: "button", onclick: move |_| revision += 1, "Retry goals" }
            }
            if show_panel {
                button { class: "chat-goal-collapse", r#type: "button", "aria-expanded": expanded(),
                    "aria-label": if expanded() { "Collapse goals" } else { "Expand goals" },
                    onclick: move |_| expanded.set(!expanded()),
                    if expanded() { "Collapse" } else if total > 0 { "Goals · {total}" } else { "Show tasks" }
                }
            }
        }
        if show_panel {
        aside { class: "chat-goal-panel", "aria-label": "Goals and tasks",
            "data-expanded": "{pane_expanded}", "aria-busy": read.is_none(),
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
            if read.is_none() {
                p { class: "ledger-status", role: "status", "Loading goals…" }
            }
            for (index, goal) in list.into_iter().enumerate() {
                section { class: "chat-goal", key: "{goal.id}", "data-goal": "{goal.id}",
                    h4 { class: "chat-goal-group-heading",
                        if index == 0 { "Goal 1 · main" } else { "Goal {index + 1}" }
                    }
                    div { class: "task-center-row-heading",
                        strong { "{goal.state.title}" }
                        GoalChips { status: goal.state.status, owner_authored: goal.state.owner_authored,
                            decision: goal.pending_decision.clone() }
                    }
                    crate::goal_answers::GoalAnswers {
                        answers: crate::goal_answers::answers(
                            &goal,
                            snapshot.as_ref().and_then(|snapshot| {
                                let linked = snapshot.for_goal(&goal.id.to_string());
                                goal.continuous.as_ref().and_then(|status| linked.iter().find(|task| status.task_id == task.task_id))
                                    .or_else(|| if linked.len() == 1 { linked.first() } else { None })
                            }),
                        ),
                    }
                    details {
                        summary { "Advanced" }
                    if !work_wait::goal_wait(&goal).is_empty() {
                        dl { class: "task-center-fields",
                            WaitFields { waits: work_wait::goal_wait(&goal).to_vec(), current: conversation_id.clone() }
                        }
                    }
                    dl { class: "task-center-fields",
                        if index == 0 {
                            Field { label: "Done when", value: goal.state.objective.clone() }
                            Field { label: "Progress", value: goal.state.progress.clone() }
                        }
                        work_wait::PlanFields { plan: work_wait::action_plan(&goal, None) }
                    }
                    }
                    if enrolled {
                        GoalEditor { conversation: conversation_id.clone(), goal: goal.clone(), total }
                    }
                    div { "data-task-slot": "thread-goal-tasks",
                        if let Some(snapshot) = snapshot.as_ref() {
                            TaskRows { tasks: snapshot.for_goal(&goal.id.to_string()).to_vec(),
                                plan_now_ms: (tasks.clock)(), onopen: open_task,
                                wait_context: task_read_ok.then(|| conversation_id.clone()) }
                        }
                    }
                }
            }
            section { class: "chat-goal chat-goal-no-goal",
                h4 { class: "chat-goal-group-heading", "No goal" }
                div { "data-task-slot": "thread-unlinked-tasks",
                    if let Some(snapshot) = snapshot.as_ref() {
                        TaskRows { tasks: snapshot.no_goal.clone(),
                            plan_now_ms: (tasks.clock)(), onopen: open_task,
                                wait_context: task_read_ok.then(|| conversation_id.clone()) }
                    }
                }
            }
        }
        }
    }
}

fn use_goal_page(
    conversation: String,
    refresh: Signal<u64>,
) -> Resource<Result<Option<GoalPage>, String>> {
    let access = use_context::<TaskCenterAccess>();
    use_resource(move || {
        let _ = refresh();
        let _ = (access.revision)();
        let path = format!("/api/v2/task-center/goals?conversation={conversation}");
        async move {
            match task_center_client::get(&path).await {
                Ok(goals) => Ok(Some(goals)),
                Err(error) if error.status == 404 => Ok(None),
                Err(error) => Err(access
                    .read_error(error)
                    .unwrap_or_else(|| "Sign in again to view goals.".into())),
            }
        }
    })
}

fn goal_visibility(
    total: usize,
    enrolled: bool,
    failed: bool,
    tasks_available: bool,
) -> (bool, bool) {
    let show_panel = total > 0 || tasks_available;
    (show_panel || enrolled || failed, show_panel)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sidebar_preference_uses_storage_or_default_unless_owner_already_toggled() {
        assert_eq!(initial_show_goals(None, false), Some(true));
        assert_eq!(initial_show_goals(Some(false), false), Some(false));
        assert_eq!(initial_show_goals(Some(true), false), Some(true));
        assert_eq!(initial_show_goals(Some(true), true), None);
    }

    #[test]
    fn empty_threads_keep_only_the_bar_if_they_can_set_goals_or_retry() {
        assert_eq!(goal_visibility(0, false, false, false), (false, false));
        assert_eq!(goal_visibility(0, true, false, false), (true, false));
        assert_eq!(goal_visibility(0, false, true, false), (true, false));
        assert_eq!(goal_visibility(2, false, false, false), (true, true));
    }

    #[test]
    fn tasks_keep_the_panel_accessible_without_goals_or_enrollment() {
        assert_eq!(goal_visibility(0, false, false, true), (true, true));
    }
}
