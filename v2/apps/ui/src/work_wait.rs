//! Surface recorded waits without turning thread notes into owner requests.
use crate::task_api::Task;
use dioxus::prelude::*;
use orkestr_v2_contracts::{
    ledger::{
        same_action, ActionGate, GoalStatus, IterationDecision, IterationKind, LedgerGoal,
        RecordedCondition, RecordedWait, RequestState, ResponsibleParty,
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
}

pub fn task_reason(task: &Task) -> Option<&str> {
    if !task.status.is_open()
        || task.task_center_state != orkestr_v2_contracts::task_center::TaskCenterState::Waiting
    {
        return None;
    }
    task.work
        .waiting_for
        .as_deref()
        .or_else(|| {
            conditions(&task.work.fields.wait)
                .first()
                .map(|wait| wait.reason.as_str())
        })
        .filter(|value| !value.trim().is_empty())
}

#[derive(Clone, PartialEq)]
pub struct ActionPlan {
    pub delta: String,
    pub next: Option<String>,
    pub alternate: Option<String>,
    pub gates: Vec<ActionGate>,
}

pub fn action_plan(goal: &LedgerGoal, task: Option<&Task>) -> ActionPlan {
    let latest = goal
        .continuous
        .as_ref()
        .and_then(|status| status.latest.as_ref());
    let mut gates = goal.work_fields.gates.clone();
    if let Some(task) = task {
        gates.extend(task.work.fields.gates.iter().cloned());
    }
    let candidates = latest
        .and_then(|pass| pass.priorities.as_deref())
        .unwrap_or_default();
    let allowed = |action: &&str| !gates.iter().any(|gate| gate.blocks(action));
    let decided = latest.and_then(|pass| match &pass.decision {
        Some(IterationDecision::Continue { action, .. }) => Some(action.as_str()),
        _ => None,
    });
    let recorded = goal
        .recorded
        .as_ref()
        .and_then(|state| state.next_step.as_deref());
    let suggested = goal
        .pending_decision
        .as_ref()
        .is_none_or(|request| {
            !matches!(
                request.state,
                RequestState::Open | RequestState::ResponseReceived
            )
        })
        .then_some(goal.state.next_recommendation.as_deref())
        .flatten();
    let mut ranked = [
        decided,
        recorded,
        suggested,
        task.and_then(|task| task.work.next_action.as_deref()),
    ]
    .into_iter()
    .flatten()
    .chain(candidates.iter().map(String::as_str))
    .filter(allowed);
    let next = ranked.next();
    let different = |candidate: &&str| next.is_none_or(|action| !same_action(action, candidate));
    let proposed = latest
        .and_then(|pass| pass.alternate_action.as_deref())
        .filter(allowed);
    let alternate = match proposed {
        Some(action) => Some(action).filter(different),
        None => ranked.find(different),
    };
    let result_missing = goal.continuous.as_ref().is_some_and(|status| {
        status.hold.as_deref() == Some("continuous_execution_result_missing")
    });
    let delta = match latest {
        _ if result_missing => "Unknown".into(),
        Some(pass) if pass.kind == IterationKind::Unknown => "Unknown".into(),
        Some(pass) if pass.kind == IterationKind::OutcomeDelta && pass.no_progress_passes == 0 => {
            pass.outcome_metric
                .clone()
                .unwrap_or_else(|| pass.result.clone())
        }
        _ => "Unchanged".into(),
    };
    ActionPlan {
        delta,
        next: next.map(str::to_owned),
        alternate: alternate.map(str::to_owned),
        gates,
    }
}

#[component]
pub fn PlanFields(plan: ActionPlan) -> Element {
    use crate::task_center_rows::Field;
    rsx! {
        Field { label: "Outcome delta", value: Some(plan.delta) }
        if plan.next.is_some() {
            Field { label: "Next", value: plan.next }
        }
        if plan.alternate.is_some() {
            Field { label: "Alternate", value: plan.alternate }
        }
        GateFields { gates: plan.gates }
    }
}

#[component]
pub fn GateFields(
    gates: Vec<ActionGate>,
    #[props(default)] superseded: Vec<ActionGate>,
    #[props(default)] superseded_wait: Option<String>,
) -> Element {
    rsx! {
        for gate in gates {
            crate::task_center_rows::Field { label: "Action blocked", value: Some(gate_line(&gate)) }
        }
        for gate in superseded {
            crate::task_center_rows::Field { label: "Superseded gate", value: Some(gate_line(&gate)) }
        }
        if superseded_wait.is_some() {
            crate::task_center_rows::Field { label: "Superseded wait", value: superseded_wait }
        }
    }
}

#[component]
pub fn DirectionCard(proposal: String, href: String) -> Element {
    rsx! {
        aside { class: "ledger-status",
            strong { "Needs you" }
            p { "Proposed next action: {proposal}" }
            a { href, "Give direction in the thread" }
        }
    }
}

pub fn gate_line(gate: &ActionGate) -> String {
    let details = match (&gate.owner_policy, &gate.failed_action) {
        (Some(policy), Some(action)) => format!("Policy: {policy} · Failed: {action}"),
        (Some(policy), None) => format!("Policy: {policy}"),
        (None, Some(action)) => format!("Failed: {action}"),
        (None, None) => return gate.blocked_action.clone(),
    };
    format!("{} · {details}", gate.blocked_action)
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
            if task.work.waiting_for.is_some() || waits.is_empty() {
                div { dt { "Waiting for" } dd { "{reason}" } }
            }
            if !waits.is_empty() {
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
