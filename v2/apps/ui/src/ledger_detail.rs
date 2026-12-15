//! One task: its requests and answers, continuations, waits and automatic
//! continuations (who unblocked what and why, ORK-896), runs, checkpoint,
//! completion evidence and recent events, with Pause / Resume / Cancel.
use crate::ledger_post::Send;
use dioxus::prelude::*;
use orkestr_v2_contracts::ledger::{
    LedgerActor, LedgerRequest, LedgerResponse, LedgerTaskDetail, ResponseValue, TaskControlOp,
};
use orkestr_v2_ui::{ledger, ledger_waits};

fn value_text(value: &ResponseValue) -> String {
    match value {
        ResponseValue::Text { text } => text.clone(),
        ResponseValue::Choice { option, note } => match note {
            Some(n) => format!("Option {option} ({n})"),
            None => format!("Option {option}"),
        },
        ResponseValue::Approval { decision, note, .. } => {
            let d = format!("{decision:?}");
            match note {
                Some(n) => format!("{d} ({n})"),
                None => d,
            }
        }
    }
}

fn response_line(r: &LedgerResponse, now: i64) -> String {
    format!(
        "{} via {}, {}: {} [{}]",
        r.actor.as_str(),
        r.channel.as_str(),
        ledger::ago(now, r.created_ms),
        value_text(&r.value),
        r.validation.as_str()
    )
}

#[component]
pub fn TaskDetail(
    detail: LedgerTaskDetail,
    now_ms: i64,
    busy: bool,
    onsend: EventHandler<Send>,
    onclose: EventHandler<()>,
) -> Element {
    let task = detail.task.clone();
    let mut confirm = use_signal(|| false);
    let control = {
        let task = task.clone();
        use_callback(move |op: TaskControlOp| {
            if busy {
                return;
            }
            confirm.set(false);
            let command = ledger::control_command(&task, op);
            onsend.call((task.id.to_string(), task.short_ref.clone(), command));
        })
    };
    let options = ledger::control_options(&task);
    let responses_of = |r: &LedgerRequest| -> Vec<String> {
        detail
            .responses
            .iter()
            .filter(|x| x.request_id == r.id)
            .map(|x| response_line(x, now_ms))
            .collect()
    };
    rsx! {
        section { class: "ledger-detail", "aria-label": "Task {task.short_ref}",
            div { class: "ledger-detail-head",
                h3 { "{task.short_ref} {task.title}" }
                button { r#type: "button", onclick: move |_| onclose.call(()), "Close" }
            }
            p { class: "ledger-meta",
                if task.display == orkestr_v2_contracts::ledger::DisplayState::Idle {
                    "{orkestr_v2_contracts::task_center::idle_task_label(task.next_step.as_deref())}"
                } else {
                    "{ledger::state_label(task.display)}"
                }
                " · updated {ledger::ago(now_ms, task.updated_ms)}"
            }
            if let Some(wait) = &task.waiting_for {
                p { "{wait}" }
            }
            p { strong { "Outcome: " } "{task.outcome}" }
            p { strong { "Done when: " } "{task.acceptance}" }
            if let Some(next) = task.next_step.as_deref() {
                p { strong { "Next step: " } "{next}" }
            }
            if let Some(checkpoint) = task.checkpoint.as_deref() {
                p { class: "ledger-checkpoint", strong { "Checkpoint: " } "{checkpoint}" }
            }
            if let Some(plan) = detail.agent_plan.as_ref() {
                if !plan.items.is_empty() {
                    h4 { "Agent plan" }
                    ol {
                        for item in plan.items.iter() {
                            li { "{item.text} · {plan_status(item.status)}" }
                        }
                    }
                }
            }
            if !options.is_empty() {
                div { class: "ledger-actions", role: "group", "aria-label": "Task controls",
                    for (op, label) in options {
                        button { key: "{label}", r#type: "button", disabled: busy,
                            onclick: move |_| if op == TaskControlOp::Cancel { confirm.set(true) } else { control.call(op) },
                            "{label}"
                        }
                    }
                }
            }
            if confirm() {
                div { class: "ledger-confirm", role: "alertdialog", "aria-label": "Confirm cancel",
                    p { "Cancel {task.short_ref}? Its open requests are closed and no further steps are queued." }
                    div { class: "ledger-actions",
                        button { r#type: "button", disabled: busy, onclick: move |_| control.call(TaskControlOp::Cancel), "Yes, cancel the task" }
                        button { r#type: "button", onclick: move |_| confirm.set(false), "Keep the task" }
                    }
                }
            }
            h4 { "Requests" }
            if detail.requests.is_empty() { p { class: "ledger-status", "No requests." } }
            ul { class: "ledger-list",
                for r in detail.requests.iter() {
                    li { key: "{r.id}",
                        p { strong { "{r.short_ref} " } "{ledger::kind_label(r.kind)} · {r.state.as_str()}" }
                        p { "{r.question}" }
                        for line in responses_of(r) {
                            p { class: "ledger-response", "{line}" }
                        }
                    }
                }
            }
            h4 { "Continuations" }
            if detail.continuations.is_empty() { p { class: "ledger-status", "None." } }
            ul { class: "ledger-list",
                for c in detail.continuations.iter() {
                    li { key: "{c.id}",
                        "{c.purpose.as_str()} · {c.state.as_str()}"
                        if let Some(hold) = c.hold { " (held: {hold.as_str()})" }
                        " · {ledger::ago(now_ms, c.updated_ms)}"
                    }
                }
            }
            if !detail.dependencies.is_empty() || !detail.system_continuations.is_empty() {
                h4 { "Waits and automatic continuations" }
                ul { class: "ledger-list",
                    for d in detail.dependencies.iter() {
                        li { key: "{d.id}", "{ledger_waits::dependency_line(d)}" }
                    }
                    for k in detail.system_continuations.iter() {
                        li { key: "{k.id}", "{ledger_waits::system_line(k)}" }
                    }
                }
            }
            h4 { "Linked runs" }
            if detail.runs.is_empty() { p { class: "ledger-status", "None." } }
            ul { class: "ledger-list",
                for run in detail.runs.iter() {
                    li { key: "{run.run_id}", "{run.run_id} · {run.run_state.clone().unwrap_or_else(|| \"state unknown\".into())}" }
                }
            }
            if let Some(done) = task.completion.as_ref() {
                h4 { "Completion" }
                p { "{done.summary}" }
                p { class: "ledger-meta",
                    "Reported by {done.reported_by.as_str()}"
                    if done.reported_by == LedgerActor::Agent { " (agent-reported, not an external receipt)" }
                }
                ul { class: "ledger-list",
                    for (i, e) in done.evidence.iter().enumerate() {
                        li { key: "{i}", "{e.kind:?}: {e.reference} · {e.validation}" }
                    }
                }
            }
            h4 { "Recent events" }
            ul { class: "ledger-list",
                for e in detail.events.iter().rev().take(15) {
                    li { key: "{e.sequence}", "{e.event} by {e.actor.as_str()} via {e.channel.as_str()} · {ledger::ago(now_ms, e.occurred_ms)}" }
                }
            }
        }
    }
}

fn plan_status(status: orkestr_v2_contracts::ledger::LedgerAgentPlanStatus) -> &'static str {
    use orkestr_v2_contracts::ledger::LedgerAgentPlanStatus::*;
    match status {
        Pending => "Pending",
        InProgress => "In progress",
        Completed => "Completed",
    }
}
