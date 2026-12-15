//! Surface recorded waits without turning thread notes into owner requests.
use crate::task_api::Task;
use dioxus::prelude::*;
use orkestr_v2_contracts::{
    ledger::{
        GoalBlocker, GoalStatus, LedgerGoal, NamedBlocker, RecordedCondition, RecordedWait,
        ResponsibleParty,
    },
    ConversationId,
};

pub fn goal_wait(goal: &LedgerGoal) -> &[RecordedCondition] {
    if goal.state.status != GoalStatus::Active || goal.source_failure.is_some() {
        return &[];
    }
    conditions(&goal.work_fields.wait)
}

fn conditions(wait: &RecordedWait) -> &[RecordedCondition] {
    match wait {
        RecordedWait::Conditions { conditions } => conditions,
        _ => &[],
    }
}

fn actor(party: &ResponsibleParty, current: &ConversationId) -> Option<String> {
    match party {
        ResponsibleParty::Agent { conversation_id }
        | ResponsibleParty::Thread { conversation_id } => Some(
            if conversation_id == current {
                "This thread"
            } else {
                "Another thread"
            }
            .into(),
        ),
        ResponsibleParty::External { label } => Some(label.clone()),
        ResponsibleParty::Owner => Some("Owner".into()),
        ResponsibleParty::Unknown => None,
    }
}

/// Prefer a concrete step over a broad goal condition. The scope label
/// matters when other tasks in the same thread can still proceed.
pub fn summary(goal: &LedgerGoal, tasks: &[Task]) -> Option<(&'static str, String)> {
    if goal.state.status != GoalStatus::Active || goal.source_failure.is_some() {
        return None;
    }
    for task in tasks {
        if let Some(reason) = task_reason(task) {
            let text = if task.title.trim().is_empty() {
                reason.to_owned()
            } else {
                format!("{} · {reason}", task.title)
            };
            return Some(("Task waiting", text));
        }
    }
    goal_wait(goal)
        .first()
        .map(|wait| ("Goal waiting", wait.reason.clone()))
        .or_else(|| {
            goal.state
                .blockers
                .iter()
                .find_map(|blocker| match blocker {
                    GoalBlocker::Named(blocker) => Some(("Goal blocked", blocker_line(blocker))),
                    GoalBlocker::Legacy(_) => None,
                })
        })
}

pub fn task_reason(task: &Task) -> Option<&str> {
    if !task.status.is_open() {
        return None;
    }
    task.work
        .fields
        .blockers
        .first()
        .map(|blocker| blocker.text.as_str())
        .or_else(|| {
            conditions(&task.work.fields.wait)
                .first()
                .map(|wait| wait.reason.as_str())
        })
        .or(task.work.waiting_for.as_deref())
        .filter(|value| !value.trim().is_empty())
}

fn blocker_line(blocker: &NamedBlocker) -> String {
    format!(
        "{} · Blocked since {} by {}",
        blocker.text,
        orkestr_v2_ui::message_time::utc_date(blocker.since_ms),
        blocker.owner
    )
}

pub fn goal_blocker_line(blocker: &GoalBlocker) -> String {
    match blocker {
        GoalBlocker::Named(blocker) => blocker_line(blocker),
        GoalBlocker::Legacy(text) => text.clone(),
    }
}

#[component]
pub(super) fn TaskBlockerFields(blockers: Vec<NamedBlocker>, linked: bool) -> Element {
    rsx! {
        if !linked && !blockers.is_empty() {
            crate::task_center_rows::Field { label: "Goal", value: Some("No goal".into()) }
        }
        for blocker in blockers {
            div { dt { "Blocker" } dd { {blocker_line(&blocker)} } }
        }
    }
}

#[component]
pub fn WaitFields(waits: Vec<RecordedCondition>, current: ConversationId) -> Element {
    rsx! {
        for (index, wait) in waits.iter().enumerate() {
            div { key: "{index}", class: "recorded-work-wait",
                dt { "Why it’s waiting" }
                dd { "{wait.reason}" }
                if let Some(who) = actor(&wait.actor, &current) {
                    dt { "Who acts next" }
                    dd { "{who}" }
                }
                dt { "Resume when" }
                dd { "{wait.condition}" }
            }
        }
    }
}

#[component]
pub fn TaskWait(task: Task, current: ConversationId) -> Element {
    let Some(reason) = task_reason(&task) else {
        return rsx! {};
    };
    let waits = conditions(&task.work.fields.wait);
    rsx! {
        dl { class: "task-center-fields owner-task-work",
            TaskBlockerFields { blockers: task.work.fields.blockers.clone(), linked: task.goal_id.is_some() }
            if waits.is_empty() && task.work.fields.blockers.is_empty() {
                div { dt { "Waiting for" } dd { "{reason}" } }
            } else {
                WaitFields { waits: waits.to_vec(), current }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::task_api::Status;
    use orkestr_v2_contracts::task_center::TaskRow;
    use serde_json::json;

    const THREAD: &str = "00000000-0000-4000-8000-000000000001";
    fn goal() -> LedgerGoal {
        serde_json::from_value(json!({
            "id": THREAD, "title": "Sample verification", "status": "active", "owner": "agent",
            "evidence": [], "blockers": ["Routine eligibility check"], "linked_task_ids": [],
            "revision": 1, "last_actor": "agent"
        }))
        .unwrap()
    }
    fn sample() -> Task {
        let row: TaskRow = serde_json::from_value(json!({
            "conversation":{"id":THREAD}, "task_id":"00000000-0000-4000-8000-000000000002",
            "task_number": 2, "state":"waiting", "request_ids":[], "revision":1,
            "current_task":"Check the sender", "owner_status":"active",
            "work_fields": {"wait":{"kind":"conditions","conditions":[{
                "condition":"The sender check passes", "reason":"The account menu changed",
                "actor":{"kind":"agent","conversation_id":THREAD}
            }]}}
        }))
        .unwrap();
        Task::from(row)
    }
    #[test]
    fn one_wait_does_not_block_the_whole_goal_or_require_an_owner() {
        let mut other = sample();
        other.work.fields.wait = RecordedWait::NoBlocker;
        assert_eq!(task_reason(&other), None);
        assert_eq!(
            summary(&goal(), &[other, sample()]),
            Some((
                "Task waiting",
                "Check the sender · The account menu changed".into()
            ))
        );
        let mut dom = VirtualDom::new(|| {
            let current: ConversationId = serde_json::from_value(json!(THREAD)).unwrap();
            rsx! { TaskWait { task: sample(), current } }
        });
        let result = format!("{:?}", dom.rebuild_to_vec().edits);
        for text in [
            "The account menu changed",
            "This thread",
            "The sender check passes",
        ] {
            assert!(result.contains(text), "{text}");
        }
        assert!(!result.contains("Owner"));
        assert!(!result.contains(THREAD));
    }
    #[test]
    fn closed_tasks_and_free_text_are_not_live_waits() {
        let mut task = sample();
        task.status = Status::Done;
        assert_eq!(summary(&goal(), &[task]), None);
        let mut task = sample();
        task.work.fields.wait = RecordedWait::Unknown;
        task.work.waiting_for = Some("Independent review".into());
        assert_eq!(task_reason(&task), Some("Independent review"));
        task.status = Status::Dropped;
        assert_eq!(task_reason(&task), None);
    }
    #[test]
    fn goal_condition_clears_on_resolution_or_pause() {
        let mut goal = goal();
        goal.work_fields.wait = sample().work.fields.wait;
        assert_eq!(
            summary(&goal, &[]),
            Some(("Goal waiting", "The account menu changed".into()))
        );
        goal.state.status = GoalStatus::Paused;
        assert_eq!(summary(&goal, &[sample()]), None);
        goal.state.status = GoalStatus::Active;
        goal.work_fields.wait = RecordedWait::NoBlocker;
        assert_eq!(summary(&goal, &[]), None);
    }
}
