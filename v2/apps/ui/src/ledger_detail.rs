//! One task: its requests and answers, continuations, runs, checkpoint,
//! completion evidence and recent events, with Pause / Resume / Cancel.
use crate::ledger_post::{self, Pending};
use dioxus::prelude::*;
use orkestr_v2_contracts::ledger::{
    LedgerRequest, LedgerResponse, LedgerTaskDetail, ResponseValue, TaskControlOp,
};
use orkestr_v2_ui::ledger;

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
    csrf: String,
    onreceipt: EventHandler<String>,
    onexpired: EventHandler<()>,
    onclose: EventHandler<()>,
) -> Element {
    let task = detail.task.clone();
    let mut busy = use_signal(|| false);
    let mut error = use_signal(String::new);
    let mut confirm = use_signal(|| false);
    let pending: Pending = use_signal(|| None);
    let control = {
        let task = task.clone();
        use_callback(move |op: TaskControlOp| {
            if busy() {
                return;
            }
            busy.set(true);
            error.set(String::new());
            let command = ledger::control_command(&task, op);
            let (csrf, short) = (csrf.clone(), task.short_ref.clone());
            spawn(async move {
                match ledger_post::send(&csrf, command, pending).await {
                    Ok(receipt) => {
                        confirm.set(false);
                        onreceipt.call(format!("{short}: {}", ledger::receipt_text(&receipt)));
                    }
                    Err(e) if e.status == 401 => onexpired.call(()),
                    Err(e) => error.set(ledger_post::failure_text(e.status, &e.message)),
                }
                busy.set(false);
            });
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
            p { class: "ledger-meta", "{ledger::state_label(task.display)} · updated {ledger::ago(now_ms, task.updated_ms)}" }
            p { strong { "Outcome: " } "{task.outcome}" }
            p { strong { "Done when: " } "{task.acceptance}" }
            if let Some(next) = task.next_step.as_deref() {
                p { strong { "Next step: " } "{next}" }
            }
            if let Some(checkpoint) = task.checkpoint.as_deref() {
                p { class: "ledger-checkpoint", strong { "Checkpoint: " } "{checkpoint}" }
            }
            if !options.is_empty() {
                div { class: "ledger-actions", role: "group", "aria-label": "Task controls",
                    for (op, label) in options {
                        button { key: "{label}", r#type: "button", disabled: busy(),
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
                        button { r#type: "button", disabled: busy(), onclick: move |_| control.call(TaskControlOp::Cancel), "Yes, cancel the task" }
                        button { r#type: "button", onclick: move |_| confirm.set(false), "Keep the task" }
                    }
                }
            }
            if !error().is_empty() {
                p { class: "ledger-error", role: "alert", "{error}" }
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
                    if done.reported_by.as_str() == "agent" { " (agent-reported, not an external receipt)" }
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
