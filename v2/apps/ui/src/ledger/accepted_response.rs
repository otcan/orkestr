//! Saved answers can still leave independent work conditions outstanding.
use super::*;

pub(super) fn accepted_text(receipt: &LedgerReceipt) -> String {
    if !receipt.remaining_blockers.is_empty() {
        return format!(
            "Recorded. This still waits for {}.",
            receipt.remaining_blockers.join(", ")
        );
    }
    let independent_wait = match receipt.note.as_deref() {
        Some("waiting_on_dependency") => Some("an independent dependency"),
        Some("waiting_for_scheduled_check") => Some("a scheduled check"),
        Some("waiting_for_advisory_check") => Some("its recorded review date"),
        Some("waiting_on_recorded_condition") => Some("a recorded condition"),
        Some("waiting_on_goal_blocker") => Some("its goal's recorded blocker to be resolved"),
        Some("waiting_for_goal_recovery") => Some("its goal's recorded failure to be addressed"),
        Some("waiting_for_task_ledger_enrollment") => {
            return "The answer is saved. Task Ledger participation is off for this thread.".into()
        }
        Some("waiting_for_active_goal") => {
            return "The answer is saved. The task needs an active goal before work can continue."
                .into()
        }
        _ => None,
    };
    if let Some(wait) = independent_wait {
        return format!("The answer is saved. The task is still waiting for {wait}.");
    }
    match &receipt.continuation {
        Some(c) => match (c.state, c.hold) {
            (ContinuationState::Held, Some(ContinuationHold::Paused)) => {
                "The answer is saved. The task is paused.".into()
            }
            (ContinuationState::Held, Some(hold)) => format!(
                "The answer is saved. Execution is waiting for {}.",
                hold_label(hold)
            ),
            (ContinuationState::Held, None) => {
                "The answer is saved. Execution is waiting for a hold to clear.".into()
            }
            (ContinuationState::Carried, _) => "Recorded with your message.".into(),
            (ContinuationState::Pending | ContinuationState::Queued, _) => {
                "Recorded. The next step is queued.".into()
            }
            _ => "Recorded.".into(),
        },
        None => "Recorded.".into(),
    }
}
