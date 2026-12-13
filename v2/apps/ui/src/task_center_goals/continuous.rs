use super::*;
use orkestr_v2_contracts::ledger::{
    ContinuousGoalPolicy, IterationDecision, IterationOutcome, LedgerCommand, LedgerTaskId,
    CONTINUOUS_MAX_WAKES,
};

#[component]
pub(super) fn ContinuousWork(
    goal: LedgerGoal,
    conversation: ConversationId,
    enabled: bool,
    #[props(default)] tasks: Vec<crate::task_api::Task>,
) -> Element {
    let access = use_context::<TaskCenterAccess>();
    let now = (access.ledger.clock)();
    let settings = goal.continuous.as_ref();
    let options = tasks
        .into_iter()
        .filter(|task| goal.continuous_task_options.contains(&task.task_id))
        .map(|task| (task.task_id, format!("{} · {}", task.t_ref, task.title)))
        .collect::<Vec<_>>();
    let mut task = use_signal(String::new);
    let mut cap = use_signal(|| None::<String>);
    let initial_task = settings.map(|p| p.task_id).or({
        if let [(only, _)] = options.as_slice() {
            Some(*only)
        } else {
            None
        }
    });
    let selected = if task.read().is_empty() {
        initial_task
    } else {
        task.read().parse().ok().map(LedgerTaskId)
    };
    let default_cap = settings.map_or(0, |row| row.max_wakes);
    let cap_input = cap
        .read()
        .clone()
        .unwrap_or_else(|| default_cap.to_string());
    let budget = cap_input
        .parse::<u8>()
        .ok()
        .filter(|n| *n <= CONTINUOUS_MAX_WAKES);
    let command_key = format!("continuous:{}", goal.id);
    let busy = access.ledger.busy.read().contains(&command_key);
    let can_edit = enabled
        && goal.state.owner_authored
        && (goal.state.status == GoalStatus::Active || settings.is_some());
    let can_save = selected.is_some()
        && budget.is_some()
        && !busy
        && if budget == Some(0) {
            settings.is_some_and(|policy| Some(policy.task_id) == selected)
        } else {
            selected.is_some_and(|task_id| goal.continuous_task_options.contains(&task_id))
        };
    let goal_id = goal.id;
    let revision = goal.revision;
    let policy_revision = settings.map_or(0, |p| p.policy_revision);
    rsx! {
        if let Some(policy) = settings {
            dl { class: "task-center-fields",
                Field { label: "Automatic follow-ups used", value: Some(format!("{} / {}", policy.wakes_used, policy.max_wakes)) }
                if let Some(hold) = &policy.hold {
                    Field { label: "Hold", value: Some(hold_label(hold).into()) }
                }
                if let Some(latest) = &policy.latest {
                    Field { label: "Last recorded result", value: Some(format!("{} · {} · {}", outcome_label(latest.outcome), latest.result, ledger::ago(now, latest.recorded_ms))) }
                    match &latest.decision {
                        Some(IterationDecision::Continue { action, reason, .. }) => rsx! {
                            Field { label: "Selected next action", value: Some(action.clone()) }
                            Field { label: "Reason", value: Some(reason.clone()) }
                        },
                        Some(IterationDecision::Wait { actor, condition, reason, .. }) => rsx! {
                            Field { label: "Wait", value: Some(format!("{actor} · {condition} · {reason}")) }
                        },
                        Some(IterationDecision::OwnerRequest { .. }) => rsx! {
                            if latest.request_unpublished {
                                Field { label: "Question", value: Some("Waiting for the question to appear in the thread.".into()) }
                            } else {
                                Field { label: "Next action", value: Some("See Needs You for the linked request.".into()) }
                            }
                        },
                        Some(IterationDecision::Complete { .. }) => rsx! {
                            Field { label: "Decision", value: Some("Goal completion confirmed".into()) }
                        },
                        Some(IterationDecision::Stop { reason }) => rsx! {
                            Field { label: "Stopped", value: Some(reason.clone()) }
                        },
                        None => rsx! {
                            Field { label: "Decision", value: Some("Open without a next action".into()) }
                        },
                    }
                    if let Some(state) = &latest.continuation_state {
                        Field { label: "Continuation", value: Some(state.clone()) }
                    }
                    if let Some(run) = latest.run_id {
                        Field { label: "Run receipt", value: Some(latest.run_state.as_ref().map_or_else(|| run.to_string(), |state| format!("{state} · {run}"))) }
                    }
                } else if policy.max_wakes > 0 {
                    Field { label: "Next action", value: Some("Open. The standing task has no recorded iteration yet.".into()) }
                }
            }
        }
        if can_edit && (!options.is_empty() || settings.is_some()) {
            details { class: "task-center-row-evidence",
                summary { "Continuous work settings" }
                p { "Allow a limited number of automatic follow-ups for one standing task. A limit of zero turns this off." }
                label { "Standing task"
                    select {
                        disabled: busy,
                        value: selected.map(|id| id.to_string()).unwrap_or_default(),
                        onchange: move |event| task.set(event.value()),
                        option { value: "", "Choose a task" }
                        if let Some(policy) = settings.filter(|policy| !options.iter().any(|(id, _)| *id == policy.task_id)) {
                            option { value: policy.task_id.to_string(), "Previously selected task" }
                        }
                        for (id, label) in options {
                            option { value: id.to_string(), "{label}" }
                        }
                    }
                }
                label { "Lifetime follow-up limit"
                    input {
                        r#type: "number", min: "0", max: CONTINUOUS_MAX_WAKES.to_string(),
                        value: cap_input,
                        oninput: move |event| cap.set(Some(event.value())),
                    }
                }
                button { disabled: !can_save,
                    onclick: move |_| {
                        if let (Some(task_id), Some(max_wakes)) = (selected, budget) {
                            access.ledger.send.call((Some(conversation.to_string()), (
                                command_key.clone(), "Continuous work settings".into(),
                                LedgerCommand::ContinuousGoalPolicy(ContinuousGoalPolicy {
                                    goal_id, task_id, expected_goal_revision: revision,
                                    expected_policy_revision: policy_revision, max_wakes,
                                }),
                            )));
                        }
                    }, "Save follow-up limit"
                }
            }
        }
    }
}

fn hold_label(code: &str) -> &str {
    match code {
        "disabled" => "Automatic follow-ups are off.",
        "continuous_budget_exhausted" => "The follow-up limit has been reached.",
        "standing_work_ineligible" | "continuous_iteration_stale" | "replaced" => {
            "The goal, task or its permission changed."
        }
        "owner_stop" => "Stopped by the owner.",
        "continuous_conversation_limits_disabled" => {
            "Automatic continuations are disabled for this thread."
        }
        "continuous_work_waiting" => "A request or dependency is blocking the standing task.",
        "continuous_planning_ended" => "The planning run ended without a decision.",
        "continuous_execution_result_missing" => "The follow-up ended without a recorded result.",
        "continuous_wait_or_limits" => {
            "The task is waiting or automatic continuations are disabled."
        }
        _ => code,
    }
}

fn outcome_label(outcome: IterationOutcome) -> &'static str {
    match outcome {
        IterationOutcome::Progress => "Progress",
        IterationOutcome::Negative => "Negative result",
        IterationOutcome::Inconclusive => "Inconclusive",
    }
}
