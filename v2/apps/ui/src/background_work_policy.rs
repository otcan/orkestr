//! Existing bounded-work controls, inspected only from thread settings.
use crate::{task_center_client, task_center_controller::TaskCenterAccess};
use dioxus::prelude::*;
use orkestr_v2_contracts::{
    ledger::{
        ContinuousGoalPolicy, GoalPage, GoalStatus, LedgerCommand, LedgerGoal, LedgerTaskId,
        CONTINUOUS_MAX_WAKES,
    },
    task_center::{TaskListPage, TaskRow},
    ConversationId,
};

#[component]
pub fn ContinuousPolicies(conversation: ConversationId, enabled: bool) -> Element {
    let access = use_context::<TaskCenterAccess>();
    let mut refresh = use_signal(|| 0_u64);
    let target = conversation.clone();
    let policies = use_resource(move || {
        let _ = refresh();
        let _ = (access.revision)();
        let _ = (access.ledger.write_revision)();
        let id = target.clone();
        let session = access.session();
        async move {
            let result = read(&id).await;
            if !access.current(session) {
                return Err("Sign in again to view background work.".to_owned());
            }
            result.map_err(|error| {
                access
                    .read_error(error)
                    .unwrap_or_else(|| "Sign in again to view background work.".into())
            })
        }
    });
    let read = policies.read();
    rsx! {
        section { class: "background-policies", "aria-label": "Continuous work settings",
            h4 { "Continuous work" }
            match read.as_ref() {
                None => rsx! { p { role: "status", "Loading background work…" } },
                Some(Err(message)) => rsx! { p { role: "alert", "{message}" } },
                Some(Ok((page, tasks))) => rsx! {
                    if page.goals.iter().all(|goal| goal.continuous.is_none() && goal.continuous_task_options.is_empty()) {
                        p { class: "field-help", "No continuous work is configured." }
                    }
                    for goal in page.goals.iter().filter(|goal| goal.continuous.is_some() || !goal.continuous_task_options.is_empty()) {
                        ContinuousWork { key: "{goal.id}:{goal.revision}:{goal.continuous.as_ref().map_or(0, |p| p.policy_revision)}",
                            goal: goal.clone(), conversation: conversation.clone(), enabled,
                            tasks: tasks.clone() }
                    }
                },
            }
            button { r#type: "button", onclick: move |_| refresh += 1, "Refresh continuous work" }
        }
    }
}

async fn read(
    conversation: &ConversationId,
) -> Result<(GoalPage, Vec<TaskRow>), crate::transport::Failure> {
    let page = task_center_client::get::<GoalPage>(&format!(
        "/api/v2/task-center/goals?conversation={conversation}"
    ))
    .await?;
    let needed: Vec<_> = page
        .goals
        .iter()
        .flat_map(|goal| {
            goal.continuous_task_options
                .iter()
                .copied()
                .chain(goal.continuous.as_ref().map(|policy| policy.task_id))
        })
        .collect();
    let mut tasks = Vec::<TaskRow>::new();
    let mut cursor = None::<String>;
    // Keep the previous thread-list bound. Missing labels never remove the
    // owner's ability to disable an existing policy.
    for _ in 0..20 {
        if needed
            .iter()
            .all(|id| tasks.iter().any(|task| task.task_id == *id))
        {
            break;
        }
        let mut path = format!("/api/v2/task-center/tasks?conversation={conversation}");
        if let Some(cursor) = &cursor {
            path.push_str(&format!("&cursor={}", task_center_client::escaped(cursor)));
        }
        path.push_str("&limit=100");
        let Ok(next) = task_center_client::get::<TaskListPage>(&path).await else {
            break;
        };
        tasks.extend(next.rows);
        if next.next_cursor.is_none() || next.next_cursor == cursor {
            break;
        }
        cursor = next.next_cursor;
    }
    Ok((page, tasks))
}

#[component]
fn ContinuousWork(
    goal: LedgerGoal,
    conversation: ConversationId,
    enabled: bool,
    tasks: Vec<TaskRow>,
) -> Element {
    let access = use_context::<TaskCenterAccess>();
    let policy = goal.continuous.as_ref();
    let options: Vec<_> = tasks
        .iter()
        .filter(|task| goal.continuous_task_options.contains(&task.task_id))
        .map(|task| {
            (
                task.task_id,
                task.current_task
                    .clone()
                    .unwrap_or_else(|| format!("Task {}", task.task_number)),
            )
        })
        .collect();
    let initial = policy.map(|row| row.task_id).or({
        if let [(id, _)] = options.as_slice() {
            Some(*id)
        } else {
            None
        }
    });
    let mut selected = use_signal(|| initial.map(|id| id.to_string()).unwrap_or_default());
    let mut cap = use_signal(|| policy.map_or(0, |row| row.max_wakes).to_string());
    let task_id = selected().parse().ok().map(LedgerTaskId);
    let budget = cap()
        .parse::<u8>()
        .ok()
        .filter(|cap| *cap <= CONTINUOUS_MAX_WAKES);
    let key = format!("continuous:{}", goal.id);
    let busy = access.ledger.busy.read().contains(&key);
    let can_enable =
        enabled && goal.state.owner_authored && goal.state.status == GoalStatus::Active;
    let can_save = !busy
        && budget.is_some()
        && if budget == Some(0) {
            policy.is_some_and(|policy| Some(policy.task_id) == task_id)
        } else {
            can_enable && task_id.is_some_and(|id| goal.continuous_task_options.contains(&id))
        };
    let policy_revision = policy.map_or(0, |row| row.policy_revision);
    let goal_id = goal.id;
    let goal_revision = goal.revision;
    let send = use_callback(move |(task_id, max_wakes)| {
        if busy {
            return;
        }
        access.ledger.send.call((
            Some(conversation.to_string()),
            (
                key.clone(),
                "Continuous work settings".into(),
                LedgerCommand::ContinuousGoalPolicy(ContinuousGoalPolicy {
                    goal_id,
                    task_id,
                    expected_goal_revision: goal_revision,
                    expected_policy_revision: policy_revision,
                    max_wakes,
                }),
            ),
        ));
    });
    rsx! {
        section { class: "background-policy", "data-goal": "{goal.id}",
            h5 { "{goal.state.title}" }
            if let Some(policy) = policy {
                p { class: "field-help",
                    if policy.max_wakes == 0 { "Automatic follow-ups off" }
                    else { "{policy.wakes_used} used of a lifetime limit of {policy.max_wakes}" }
                }
                if policy.max_wakes > 0 {
                    button { r#type: "button", disabled: busy, class: "disable-continuous-work",
                        onclick: { let task_id = policy.task_id; move |_| send.call((task_id, 0)) },
                        "Disable this background work" }
                }
            }
            details {
                summary { "Change follow-up limit" }
                p { class: "field-help", "A limit of zero disables this work. Changing a limit keeps its previous usage." }
                label { "Linked work"
                    select { value: selected(), disabled: busy, onchange: move |event| selected.set(event.value()),
                        option { value: "", "Choose linked work" }
                        if let Some(policy) = policy.filter(|policy| !options.iter().any(|(id, _)| *id == policy.task_id)) {
                            option { value: policy.task_id.to_string(), "Previously selected work" }
                        }
                        for (id, title) in &options { option { value: id.to_string(), "{title}" } }
                    }
                }
                if options.len() < goal.continuous_task_options.len() {
                    p { class: "field-help", "Some linked work could not be loaded. Existing work can still be disabled." }
                }
                label { "Lifetime follow-up limit"
                    input { r#type: "number", min: "0", max: CONTINUOUS_MAX_WAKES.to_string(), value: cap(), disabled: busy,
                        oninput: move |event| cap.set(event.value()) }
                }
                button { r#type: "button", disabled: !can_save,
                    onclick: move |_| { if let (Some(task), Some(cap)) = (task_id, budget) { send.call((task, cap)); } },
                    "Save follow-up limit" }
            }
        }
    }
}
