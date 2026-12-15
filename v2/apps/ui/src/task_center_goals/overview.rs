//! The goal-first overview uses the same canonical task and decision reads as the detail views.
use super::*;

#[component]
pub(super) fn GoalItem(
    goal: LedgerGoal,
    total: usize,
    enrolled: bool,
    conversation: TaskCenterConversation,
    tasks: ThreadTaskState,
) -> Element {
    let access = use_context::<TaskCenterAccess>();
    let snapshot = tasks.snapshot.read();
    let task_read_failed = tasks.read_error.read().is_some();
    let goal_tasks = snapshot
        .as_ref()
        .map(|snapshot| snapshot.for_goal(&goal.id.to_string()));
    let healthy_tasks = goal_tasks.filter(|_| !task_read_failed);
    let no_open_tasks =
        healthy_tasks.is_some_and(|tasks| tasks.iter().all(|task| !task.status.is_open()));
    let sole_task = sole_open_task(healthy_tasks);
    let plan = crate::work_wait::action_plan(&goal, sole_task);
    let historical_next_label = if goal.recorded.is_some() {
        "Last recorded next step"
    } else if goal.state.next_recommendation.is_some() {
        "Suggested next step"
    } else {
        "Linked task next step"
    };
    let has_decision = goal.pending_decision.as_ref().is_some_and(|request| {
        matches!(
            request.state,
            RequestState::Open | RequestState::ResponseReceived
        )
    });
    let disposition = if goal.source_failure.is_some() || goal.state.status == GoalStatus::Unknown {
        Some("Goal status unknown")
    } else if goal.state.status == GoalStatus::Paused {
        Some("Paused")
    } else if task_read_failed {
        Some("Linked work unknown")
    } else if no_open_tasks {
        no_open_work(&goal)
    } else {
        None
    };
    let mut dialog = tasks.dialog;
    let now = (access.ledger.clock)();
    let answers = crate::goal_answers::answers(&goal, sole_task);
    let author = change_label(&goal, now);
    let completion = goal
        .completion_check
        .as_ref()
        .map(|check| completion_label(check, now));
    let editor = enrolled.then(|| goal.clone());
    let continuous_goal = goal.clone();
    let has_task = !goal.state.linked_task_ids.is_empty();
    let continuous_status = goal
        .continuous
        .as_ref()
        .and_then(|policy| policy.status_line.clone());
    let responsible = responsible_label(&goal.work_fields.responsible, Some(&conversation))
        .or_else(|| {
            sole_task.and_then(|task| {
                task.work.responsible.clone().or_else(|| {
                    responsible_label(&task.work.fields.responsible, Some(&conversation))
                })
            })
        });
    let waits = crate::work_wait::goal_wait(&goal).to_vec();
    let next_check = check_label(goal.work_fields.next_check).or_else(|| {
        sole_task.and_then(|task| {
            task_check(task.work.next_check_ms, task.work.fields.next_check.clone())
        })
    });
    let standing_tasks = healthy_tasks.unwrap_or_default().to_vec();
    let task_wait = healthy_tasks
        .unwrap_or_default()
        .iter()
        .filter_map(|task| crate::work_wait::task_reason(task).map(|why| (task, why)))
        .find(|(_, why)| !waits.iter().any(|w| w.reason == *why))
        .map(|(task, why)| format!("{} · {why}", task.title));
    let state = goal.state;
    let verified = goal
        .last_verified_progress
        .as_ref()
        .map(|mark| format!("{} · {}", mark.summary, ledger::ago(now, mark.occurred_ms)));
    let needs_reconciliation = disposition == Some("Needs next-task reconciliation");
    let next_responsible = responsible.or_else(|| {
        needs_reconciliation.then(|| format!("{} agent", conversation_title(&conversation)))
    });
    let show_next = state.status == GoalStatus::Active && goal.source_failure.is_none();
    rsx! {
        li { class: "task-center-row task-center-goal-overview", "data-goal": "{goal.id}",
            div { class: "task-center-row-heading",
                h4 { "{state.title}" }
                GoalChips { status: state.status, owner_authored: state.owner_authored }
            }
            crate::goal_answers::GoalAnswers { answers }
            details { class: "task-center-row-evidence",
                summary { "Advanced" }
            dl { class: "task-center-fields",
                if state.objective.as_ref().is_some_and(|objective| objective != &state.title) {
                    Field { label: "Outcome", value: state.objective.clone() }
                }
                Field { label: "Last verified result", value: Some(verified.unwrap_or_else(|| "No verified result recorded".into())) }
                if let Some(disposition) = disposition {
                    Field { label: "Status detail", value: Some(disposition.into()) }
                }
                if continuous_status.is_some() {
                    Field { label: "Continuous work", value: continuous_status }
                } else if state.progress.is_some() {
                    Field { label: "Pass", value: Some(goal.kind.label().into()) }
                }
                if !has_task {
                    Field { label: "Standing work", value: Some("No task".into()) }
                }
                if show_next && task_wait.is_some() {
                    Field { label: "Task waiting", value: task_wait }
                }
                if show_next {
                    crate::work_wait::PlanFields { plan: plan.clone() }
                } else {
                    Field { label: "Outcome delta", value: Some(plan.delta.clone()) }
                }
                if next_responsible.is_some() {
                    Field { label: "Responsible", value: next_responsible }
                }
                if next_check.is_some() {
                    Field { label: "Next check", value: next_check }
                }
                crate::work_wait::WaitFields { waits, current: conversation.id.clone() }
            }
                if !goal.work_fields.superseded_gates.is_empty() {
                    dl { class: "task-center-fields",
                        crate::work_wait::GateFields { gates: Vec::new(), superseded: goal.work_fields.superseded_gates.clone() }
                    }
                }
                super::continuous::ContinuousWork { goal: continuous_goal, conversation: conversation.id.clone(), enabled: enrolled, tasks: standing_tasks }
                if let Some(goal_tasks) = healthy_tasks {
                    div { "data-task-slot": "goal-open-tasks",
                        GoalOpenTasks { tasks: goal_tasks.to_vec(), show_work: Some(conversation.clone()),
                            onopen: move |task| dialog.set(Some(Dialog::for_task(&task))) }
                    }
                    if goal_tasks.iter().any(|task| task.status == crate::task_api::Status::Done) {
                        details { class: "task-center-row-evidence",
                            summary { "Completed tasks" }
                            TaskRows {
                                tasks: goal_tasks.iter().filter(|task| task.status == crate::task_api::Status::Done).cloned().collect::<Vec<_>>(),
                                show_work: Some(conversation.clone()),
                                onopen: move |task| dialog.set(Some(Dialog::for_task(&task))),
                            }
                        }
                    }
                } else if !task_read_failed {
                    p { class: "ledger-status", "Loading linked tasks…" }
                }
                dl { class: "task-center-fields",
                    if completion.is_some() {
                        Field { label: "Last completion check", value: completion }
                    }
                    if !show_next {
                        if let Some(next) = plan.next {
                            Field { label: historical_next_label, value: Some(next) }
                        }
                        if let Some(alternate) = plan.alternate {
                            Field { label: "Alternate", value: Some(alternate) }
                        }
                        crate::work_wait::GateFields { gates: plan.gates }
                    }
                    if let Some(mark) = goal.last_verified_progress {
                        VerifiedEvidence { mark, conversation: conversation.id.clone() }
                    }
                    if !state.blockers.is_empty() {
                        div {
                            dt { "Notes from the thread" }
                            dd { ul {
                                for (index, blocker) in state.blockers.iter().enumerate() {
                                    li { key: "{index}", {blocker.text()} }
                                }
                            } }
                        }
                    }
                }
                if let Some(request) = goal.pending_decision.filter(|_| has_decision) {
                    GoalDecisionCard { key: "{request.id}", request, inline: true,
                        review: GoalReview { goal_id: goal.id, current_objective: state.objective } }
                }
                if let Some(progress) = state.progress {
                    p { strong { "Reported progress " } "{progress}" }
                }
                small { class: "ledger-meta", "{author}" }
                if let Some(goal) = editor {
                    GoalEditor { conversation: conversation.id, goal, total }
                }
            }
        }
    }
}

fn sole_open_task(tasks: Option<&[crate::task_api::Task]>) -> Option<&crate::task_api::Task> {
    let mut open = tasks?.iter().filter(|task| task.status.is_open());
    let first = open.next()?;
    if open.next().is_some() {
        return None;
    }
    Some(first)
}
