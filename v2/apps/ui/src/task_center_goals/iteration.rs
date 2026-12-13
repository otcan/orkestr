use super::*;
use orkestr_v2_contracts::ledger::{
    GoalIterationConfigure, GoalIterationDecision, LedgerCommand, LedgerTaskDetail, LedgerTaskId,
    GOAL_ITERATION_MAX_BUDGET,
};

#[component]
pub(super) fn ContinuousGoal(goal: LedgerGoal, enrolled: bool) -> Element {
    let mut access = use_context::<TaskCenterAccess>();
    let mut selected = use_signal(String::new);
    let mut budget = use_signal(String::new);
    let pending = use_signal(std::collections::BTreeMap::new);
    let mut saving = use_signal(|| false);
    let mut error = use_signal(|| None::<String>);
    let state = goal.iteration.as_ref();
    let goal_id = goal.id;
    let goal_revision = goal.revision;
    let linked = goal.state.linked_task_ids;
    let default_task = state
        .map(|state| state.task_id)
        .filter(|id| linked.contains(id))
        .or_else(|| linked.first().copied());
    let task_value = if selected().is_empty() {
        default_task.map_or_else(String::new, |task| task.to_string())
    } else {
        selected()
    };
    let default_budget = state.map_or(0, |state| state.max_dispatches).to_string();
    let budget_value = if budget().is_empty() { default_budget } else { budget() };
    let chosen_task = task_value.parse::<uuid::Uuid>().ok().map(LedgerTaskId);
    let chosen_budget = budget_value.parse::<u16>().ok().filter(|n| *n <= GOAL_ITERATION_MAX_BUDGET);
    let usage = state.map_or_else(
        || "Off".to_owned(),
        |state| if state.max_dispatches == 0 { "Off".to_owned() } else {
            format!("{} of {} automatic dispatches used", state.dispatches, state.max_dispatches)
        },
    );
    let latest = state.and_then(|state| state.latest.as_ref());
    let outcome = latest.map(|iteration| iteration.result.summary.clone());
    let next = latest.map(|iteration| match iteration.decision.as_ref() {
        Some(decision) => match &decision.decision {
            GoalIterationDecision::Continue { choice } => decision.choices.iter()
                .find(|option| &option.key == choice).map(|option| option.action.clone())
                .unwrap_or_default(),
            GoalIterationDecision::Wait { reason, .. }
            | GoalIterationDecision::Hold { reason, .. }
            | GoalIterationDecision::Complete { reason } => reason.clone(),
        },
        None => "Waiting for a decision".into(),
    });
    let wake = latest.and_then(|iteration| iteration.continuation.as_ref())
        .map(|run| format!("{} ({})", run.state.as_str(), run.id));
    rsx! {
        dl { class: "task-center-fields",
            Field { label: "Continuous goal", value: Some(usage) }
            Field { label: "Latest result", value: outcome }
            Field { label: "Iteration decision", value: next }
            Field { label: "Continuation receipt", value: wake }
        }
        if enrolled && !linked.is_empty() {
            form { onsubmit: move |event| {
                event.prevent_default();
                if saving() { return; }
                let (Some(task), Some(max_dispatches)) = (chosen_task, chosen_budget) else {
                    error.set(Some("Choose a linked task and a dispatch budget from 0 to 100.".into()));
                    return;
                };
                saving.set(true);
                error.set(None);
                let session = access.session();
                spawn(async move {
                    let result: Result<_, transport::Failure> = async {
                        let detail: LedgerTaskDetail = task_center_client::get(
                            &format!("/api/v2/ledger/tasks/{task}"),
                        ).await?;
                        let command = LedgerCommand::GoalIterationConfigure(GoalIterationConfigure {
                            goal_id,
                            task_id: task,
                            expected_goal_revision: goal_revision,
                            expected_task_revision: detail.task.revision,
                            max_dispatches,
                        });
                        crate::ledger_post::send(&(access.csrf)(), &format!("iteration:{goal_id}"), command, pending).await
                    }.await;
                    if !access.current(session) { return; }
                    saving.set(false);
                    match result {
                        Ok(_) => access.revision += 1,
                        Err(failure) => error.set(access.read_error(failure)),
                    }
                });
            },
                label {
                    "Continuing task"
                    select { value: "{task_value}", onchange: move |event| selected.set(event.value()),
                        for task in linked.iter() {
                            option { value: "{task}", "{task}" }
                        }
                    }
                }
                label {
                    "Automatic dispatch budget (0 turns it off)"
                    input { r#type: "number", min: "0", max: "100", required: true,
                        value: "{budget_value}", oninput: move |event| budget.set(event.value()) }
                }
                button { r#type: "submit", disabled: saving(), "Save continuous goal settings" }
                if let Some(message) = error() { p { role: "alert", "{message}" } }
            }
        }
    }
}
