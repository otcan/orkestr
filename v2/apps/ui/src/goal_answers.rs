use crate::{task_api::Task, task_center_rows::Field, work_wait::action_plan};
use dioxus::prelude::*;
use orkestr_v2_contracts::ledger::{DisplayState, GoalStatus, LedgerGoal, RequestState};
use orkestr_v2_contracts::task_center::TaskRuntimeObservation;

#[derive(Clone, Debug, PartialEq)]
pub struct Answers {
    goal: String,
    changed: String,
    next: String,
    decision: String,
}

pub fn answers(goal: &LedgerGoal, task: Option<&Task>) -> Answers {
    let plan = action_plan(goal, task);
    let status = goal.continuous.as_ref();
    let pass = status.and_then(|status| status.latest.as_ref());
    let owner = goal
        .pending_decision
        .as_ref()
        .filter(|request| request.state == RequestState::Open)
        .map(|request| request.question.clone())
        .or_else(|| status.and_then(|status| status.owner_question.clone()));
    let verified = goal
        .last_verified_progress
        .iter()
        .chain(task.and_then(|task| task.work.verified_progress.as_ref()))
        .max_by_key(|result| result.occurred_ms);
    let changed = verified.map_or_else(
        || "No verified outcome recorded".into(),
        |result| {
            format!(
                "{} · {}",
                result.summary,
                orkestr_v2_ui::timer_labels::utc_time(result.occurred_ms)
            )
        },
    );
    let (observed, trigger) = if owner.is_some() {
        ("Needs a decision", "the decision stays open.")
    } else if goal.state.status == GoalStatus::Paused {
        ("Paused", "the goal stays paused.")
    } else if goal.state.status == GoalStatus::Done {
        ("Complete", "no further work is scheduled for this goal.")
    } else if let Some(TaskRuntimeObservation::Running) = task.and_then(|task| task.work.runtime) {
        ("Running", "the current run continues.")
    } else if let Some(wait) = task
        .filter(|task| task.work.display == Some(DisplayState::Waiting))
        .and_then(|task| task.work.waiting_for.as_deref())
    {
        ("Waiting", wait)
    } else if pass
        .and_then(|pass| pass.continuation_state.as_deref())
        .is_some_and(|state| matches!(state, "scheduled" | "pending" | "queued"))
    {
        (
            "Queued",
            "the follow-up starts when the supervisor admits it.",
        )
    } else {
        ("Idle", "no follow-up is scheduled.")
    };
    let next = format!(
        "{} · {observed}. If you do nothing, {trigger}",
        plan.next.as_deref().unwrap_or("No next action recorded")
    );
    let objective = goal.state.objective.as_deref().or_else(|| {
        task.map(|task| task.done_when.as_str())
            .filter(|value| !value.is_empty())
    });
    Answers {
        goal: objective.unwrap_or(&goal.state.title).to_owned(),
        changed,
        next,
        decision: owner.unwrap_or_else(|| "Nothing".into()),
    }
}

#[component]
pub fn GoalAnswers(answers: Answers) -> Element {
    rsx! {
        dl { class: "task-center-fields goal-answers",
            Field { label: "Goal", value: Some(answers.goal) }
            Field { label: "What changed", value: Some(answers.changed) }
            Field { label: "What happens next", value: Some(answers.next) }
            Field { label: "Why you’re needed", value: Some(answers.decision) }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use orkestr_v2_contracts::{ledger::TaskLifecycle, task_center::TaskRow};
    use serde_json::json;

    fn goal() -> LedgerGoal {
        serde_json::from_value(json!({
            "id":"00000000-0000-4000-8000-000000000001", "title":"Check a sample",
            "objective":"Verify ten sample checksums", "status":"active", "owner":"agent",
            "progress":"Reported checks", "next_recommendation":"Check sample six",
            "evidence":[], "blockers":[], "linked_task_ids":[], "revision":1, "last_actor":"agent",
            "last_verified_progress":{
                "subject":{"kind":"goal","id":"00000000-0000-4000-8000-000000000001"},
                "progress_kind":"deliverable", "occurred_ms":120000, "summary":"Five matching checksums",
                "evidence":{"id":"00000000-0000-4000-8000-000000000002","recorded_by":"agent",
                    "recorded_ms":120000,"evidence":{"kind":"receipt","source_id":"1","source_ms":120000,
                        "reason":"Verified sample receipt", "verification":{"kind":"verified",
                            "receipt":{"kind":"goal_event","sequence":1}}}}
            }
        })).unwrap()
    }

    #[test]
    fn four_goal_answers_show_verified_result_timestamp_next_trigger_and_real_decision() {
        let mut goal = goal();
        let view = answers(&goal, None);
        assert_eq!(view.goal, "Verify ten sample checksums");
        assert_eq!(
            view.changed,
            "Five matching checksums · 1970-01-01 00:02:00 UTC"
        );
        assert_eq!(
            view.next,
            "Check sample six · Idle. If you do nothing, no follow-up is scheduled."
        );
        assert_eq!(view.decision, "Nothing");
        goal.continuous = Some(serde_json::from_value(json!({
            "task_id":"00000000-0000-4000-8000-000000000003", "policy_revision":1,"max_wakes":24,"wakes_used":0,
            "owner_question":"Approve $10 to acquire the reference sample?"
        })).unwrap());
        let view = answers(&goal, None);
        assert_eq!(
            view.decision,
            "Approve $10 to acquire the reference sample?"
        );
        assert!(view
            .next
            .ends_with("If you do nothing, the decision stays open."));
    }

    #[test]
    fn task_lifecycle_and_current_execution_do_not_change_verified_goal_progress() {
        let goal = goal();
        let row: TaskRow = serde_json::from_value(json!({
            "conversation":{"id":"00000000-0000-4000-8000-000000000004"},
            "task_id":"00000000-0000-4000-8000-000000000003", "task_number":1,
            "state":"working", "display":"working", "lifecycle":"active", "linked_runtime":"running",
            "request_ids":[], "revision":1, "next_action":"Check sample six"
        })).unwrap();
        let mut task = Task::from(row);
        let running = answers(&goal, Some(&task));
        assert_eq!(task.work.lifecycle, Some(TaskLifecycle::Active));
        assert!(running
            .next
            .ends_with("Running. If you do nothing, the current run continues."));
        task.work.runtime = Some(TaskRuntimeObservation::Idle);
        let idle = answers(&goal, Some(&task));
        assert_eq!(task.work.lifecycle, Some(TaskLifecycle::Active));
        assert_eq!(running.changed, idle.changed);
        assert!(idle
            .next
            .ends_with("Idle. If you do nothing, no follow-up is scheduled."));
    }
}
