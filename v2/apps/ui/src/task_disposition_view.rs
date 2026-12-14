use dioxus::prelude::*;
use orkestr_v2_contracts::ledger::{LedgerTaskId, LedgerTurnDisposition, TaskWorkState};

#[component]
pub fn WorkDisposition(
    turns: Vec<LedgerTurnDisposition>,
    task_id: LedgerTaskId,
    task_revision: i64,
) -> Element {
    let latest = turns.first();
    let task = latest
        .and_then(|turn| turn.record.as_ref())
        .and_then(|record| {
            record
                .tasks
                .iter()
                .find(|task| task.task_id == task_id && task.expected_revision == task_revision)
        });
    let label = match (latest, task) {
        (Some(turn), _) if turn.status == "unreconciled" => "Agent reconciliation needed",
        (_, Some(task)) => match task.state {
            TaskWorkState::WorkingInternally => "Working internally",
            TaskWorkState::Waiting => "Waiting on a recorded condition",
            TaskWorkState::Completed => "Task acceptance recorded",
            TaskWorkState::Paused => "Paused",
            TaskWorkState::Cancelled => "Cancelled",
            TaskWorkState::Unreconciled => "Agent reconciliation needed",
        },
        (Some(turn), _) if turn.status == "pending" => "Work disposition pending",
        (Some(_), _) => "Current task needs a fresh work disposition",
        _ => "No work disposition recorded",
    };
    let runtime = latest
        .and_then(|turn| turn.observed_run_state.as_deref())
        .unwrap_or("not observed");
    rsx! {
        section { "aria-label": "Work disposition",
            h3 { "Work disposition" }
            p { strong { "{label}" } }
            if let Some(task) = task {
                p { "{task.summary}" }
                if let Some(next) = &task.next_action { p { strong { "Next: " } "{next}" } }
            }
            if let Some(turn) = latest {
                if turn.status == "unreconciled" {
                    p { "The thread's agent must reconcile this turn. No owner decision is implied." }
                }
                p { class: "ledger-meta", "Last observed runtime: {runtime}" }
            }
        }
    }
}
