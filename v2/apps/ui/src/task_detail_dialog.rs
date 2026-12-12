use crate::{
    task_api::{Goal, Status, Task},
    task_controller::{TaskAccess, TaskMessage, ThreadTaskState},
    task_dialogs::{GoalSelect, TaskDialogFrame},
    task_panel::MirroredPlan,
    task_plan_view::use_task_meta,
};
use dioxus::prelude::*;
use orkestr_v2_contracts::ledger::{valid_ledger_text, LEDGER_TEXT_MAX, LEDGER_TITLE_MAX};
#[path = "task_edit_batch.rs"]
mod batch;
#[path = "task_disposition_view.rs"]
mod disposition;
#[path = "task_edit_draft.rs"]
mod draft;
use self::{batch::SaveBatch, draft::Draft};

#[derive(Clone, Copy)]
struct Conflict {
    discard_draft: bool,
    reload_after: Option<u64>,
}

#[component]
pub fn EditTaskDialog(
    task: Task,
    conversation: String,
    thread_name: String,
    goals: Vec<Goal>,
    state: ThreadTaskState,
    close: EventHandler<()>,
) -> Element {
    let access = use_context::<TaskAccess>();
    crate::task_chips::use_linkable_history(
        conversation.clone(),
        state.has_transcript,
        state.messages,
    );
    let read_meta = use_signal(|| true);
    let meta = use_task_meta(
        task.task_id,
        task.revision,
        read_meta,
        (state.reads_completed)(),
    );
    let mut baseline = use_signal(|| task.clone());
    let mut draft = use_signal(|| Draft::from_task(&task));
    let mut busy = use_signal(|| false);
    let mut error = use_signal(|| None::<String>);
    let mut retry = use_signal(|| None::<SaveBatch>);
    let mut conflict = use_signal(|| None::<Conflict>);
    let mut confirming = use_signal(|| false);
    let mut picking = use_signal(|| false);
    let task_id = task.task_id;
    use_effect(move || {
        if busy() || retry.read().is_some() {
            return;
        }
        let pending = conflict();
        let reloaded = pending
            .and_then(|pending| pending.reload_after)
            .is_some_and(|after| (state.reads_completed)() != after);
        let snapshot = state.snapshot.read();
        let Some(latest) = snapshot
            .as_ref()
            .and_then(|snapshot| snapshot.tasks().find(|task| task.task_id == task_id))
        else {
            return;
        };
        let saved = Draft::from_task(&baseline.peek());
        let current = draft();
        if reloaded {
            let latest_draft = Draft::from_task(latest);
            let rebased = if pending.is_some_and(|pending| pending.discard_draft) {
                latest_draft
            } else {
                current.rebase(&saved, latest_draft)
            };
            draft.set(rebased);
            baseline.set(latest.clone());
            conflict.set(None);
            error.set(None);
        } else if pending.is_some_and(|pending| pending.discard_draft)
            || (pending.is_none() && current == saved)
        {
            let next = Draft::from_task(latest);
            if current != next {
                draft.set(next);
            }
            if *baseline.peek() != *latest {
                baseline.set(latest.clone());
            }
        }
    });
    let mut save = move |drop_task: bool| {
        if *busy.peek() || conflict.peek().is_some() {
            return;
        }
        let resuming = retry.peek().is_some();
        let mut batch = if let Some(batch) = retry.write().take() {
            batch
        } else {
            let task = baseline.peek();
            let mut next = if drop_task {
                Draft::from_task(&task)
            } else {
                draft()
            };
            if drop_task {
                next.status = Status::Dropped;
            } else {
                let done_when = next.done_when.trim();
                if !valid_ledger_text(next.title.trim(), LEDGER_TITLE_MAX)
                    || (done_when != task.done_when.trim()
                        && !valid_ledger_text(done_when, LEDGER_TEXT_MAX))
                {
                    error.set(Some(
                        "Enter a task and its expected result within the field limits.".into(),
                    ));
                    return;
                }
                if !next.due.is_empty()
                    && orkestr_v2_ui::message_time::end_of_date(&next.due).is_none()
                {
                    error.set(Some("Enter a valid due date.".into()));
                    return;
                }
            }
            match next.changes(&task) {
                Ok(commands) => SaveBatch::new(commands),
                Err(failure) => {
                    error.set(Some(failure.message));
                    return;
                }
            }
        };
        busy.set(true);
        error.set(None);
        let conversation = conversation.clone();
        spawn(async move {
            let Err(failure) = batch
                .run(async |command| access.send(&conversation, command).await)
                .await
            else {
                close.call(());
                return;
            };
            let mut message = failure.message;
            if failure.status == 409 {
                let discard_draft = batch.applied > 0;
                let saved = match batch.applied {
                        0 => " Reload the task to keep editing your draft.".into(),
                        1 => " The first change was saved. The remaining edits were discarded.".into(),
                        count => format!(" The first {count} changes were saved. The remaining edits were discarded."),
                    };
                message.push_str(&saved);
                conflict.set(Some(Conflict {
                    discard_draft,
                    reload_after: None,
                }));
                confirming.set(false);
            } else if resuming
                || batch.applied > 0
                || orkestr_v2_ui::ledger::outcome_unknown(failure.status)
            {
                retry.set(Some(batch));
            }
            error.set(Some(message));
            busy.set(false);
        });
    };
    let mut submit = save.clone();
    let outdated = conflict().is_some();
    let locked = busy() || outdated || retry.read().is_some() || confirming();
    let current = draft();
    let available = state.messages.read();
    let candidates: Vec<_> = available
        .iter()
        .rev()
        .filter(|message| !current.linked.contains(&message.id))
        .collect();
    let link_count = current.linked.len();
    let now = (state.clock)();
    let meta = meta.read();
    let plan = meta.as_ref().and_then(|meta| meta.agent_plan.clone());
    let created_ms = meta.as_ref().map(|meta| meta.created_ms());
    let dispositions = meta
        .as_ref()
        .map(|meta| meta.turn_dispositions().to_vec())
        .unwrap_or_default();
    rsx! {
        TaskDialogFrame { title: format!("{} · {thread_name}", task.t_ref), busy: busy(),
            if let Some(at) = created_ms {
                p { class: "ledger-meta", "Created · {orkestr_v2_ui::message_time::short(at, now)}" }
            }
            form { class: "owner-task-form", onsubmit: move |event| {
                    event.prevent_default();
                    if !confirming() { submit(false); }
                },
                fieldset { disabled: locked,
                    label { class: "owner-task-field", "Task"
                        input { autofocus: true, required: true, maxlength: LEDGER_TITLE_MAX as i64, value: "{current.title}", oninput: move |event| draft.write().title = event.value() }
                    }
                    StatusButtons { selected: current.status, onchange: move |status| draft.write().status = status }
                    GoalSelect { goals, value: current.goal.clone(), onchange: move |goal| draft.write().goal = goal }
                    label { class: "owner-task-field", "Due"
                        input { r#type: "date", value: "{current.due}", oninput: move |event| draft.write().due = event.value() }
                    }
                    label { class: "owner-task-field", "Done when"
                        textarea { maxlength: LEDGER_TEXT_MAX as i64, value: "{current.done_when}", oninput: move |event| draft.write().done_when = event.value() }
                    }
                }
                disposition::WorkDisposition {
                    turns: dispositions, task_id, task_revision: baseline().revision
                }
                section { "aria-label": "Agent plan",
                    h3 { "Agent plan" }
                    if let Some(plan) = plan {
                        MirroredPlan { plan, now_ms: now, detail: true }
                    } else { p { class: "ledger-meta", "No mirrored plan." } }
                }
                section { "aria-label": "Linked messages",
                    h3 { "Linked messages ({link_count})" }
                    ul { class: "owner-task-links",
                        for id in &current.linked {
                            {
                                let remove_id = id.clone();
                                let item = available.iter().find(|message| &message.id == id);
                                rsx! { li { key: "{id}",
                                    div {
                                        if let Some(message) = item {
                                            MessagePreview { message: message.clone(), now }
                                        } else {
                                            span { class: "ledger-meta", "Message {id}" }
                                        }
                                    }
                                    button { r#type: "button", disabled: locked, onclick: move |_| { draft.write().linked.remove(&remove_id); focus_link_toggle(); }, "Unlink" }
                                } }
                            }
                        }
                    }
                    if task.linked_messages_truncated {
                        p { class: "ledger-meta", "More linked messages are recorded." }
                    }
                    button { id: "owner-task-link-toggle", r#type: "button", disabled: locked, "aria-expanded": picking(),
                        "aria-controls": "owner-task-message-options", onclick: move |_| picking.toggle(), "Link a message" }
                    div { id: "owner-task-message-options", hidden: !picking(),
                        if candidates.is_empty() {
                            p { class: "ledger-meta", "No other messages are available here." }
                        } else {
                            ul { class: "owner-task-links",
                                for message in candidates {
                                    {
                                        let id = message.id.clone();
                                        rsx! { li { key: "{id}",
                                            button { class: "owner-task-message-option", r#type: "button", disabled: locked,
                                                onclick: move |_| { draft.write().linked.insert(id.clone()); picking.set(false); focus_link_toggle(); },
                                                MessagePreview { message: message.clone(), now }
                                            }
                                        } }
                                    }
                                }
                            }
                        }
                    }
                }
                p { class: "owner-task-evidence", strong { "Evidence: " }
                    {task.evidence.as_deref().unwrap_or("No evidence recorded.")}
                }
                if let Some(message) = error() { p { class: "ledger-error", role: "alert", "{message}" } }
                if conflict().is_some_and(|pending| pending.reload_after.is_some()) {
                    if let Some(message) = (state.read_error)() {
                        p { class: "ledger-error", role: "alert", "{message}" }
                    }
                }
                if confirming() {
                    p { class: "ledger-meta", "Drop {task.t_ref}?" }
                }
                footer { class: "owner-task-footer",
                    if !confirming() && task.status != Status::Dropped {
                        button { class: "owner-task-drop", r#type: "button", disabled: locked,
                            onclick: move |_| confirming.set(true), "Drop task" }
                    }
                    button { r#type: "button", "data-task-cancel": "true", disabled: busy(),
                        onclick: move |_| if confirming() && retry.read().is_none() { confirming.set(false); } else { close.call(()); },
                        "Cancel"
                    }
                    if outdated {
                        button { class: "owner-task-primary", r#type: "button",
                            onclick: move |_| {
                                if let Some(pending) = conflict.write().as_mut() {
                                    pending.reload_after = Some(*state.reads_completed.peek());
                                }
                                state.retry.call(());
                            },
                            "Reload"
                        }
                    } else if confirming() {
                        button { class: "owner-task-drop", r#type: "button", disabled: busy(),
                            onclick: move |_| save(true),
                            if busy() { "Dropping…" } else if retry.read().is_some() { "Retry drop" } else { "Confirm drop" }
                        }
                    } else {
                        button { class: "owner-task-primary", r#type: "submit", disabled: busy(),
                            if busy() { "Saving…" } else if retry.read().is_some() { "Retry save" } else { "Save" }
                        }
                    }
                }
            }
        }
    }
}

#[component]
pub fn StatusButtons(selected: Status, onchange: EventHandler<Status>) -> Element {
    rsx! {
        fieldset { class: "owner-task-status-buttons",
            legend { "Status" }
            for status in Status::ALL {
                button { key: "{status.slug()}", r#type: "button", "aria-pressed": selected == status, disabled: status == Status::Stalled,
                    onclick: move |_| onchange.call(status), "{status.label()}" }
            }
        }
    }
}

fn focus_link_toggle() {
    let _ =
        document::eval("document.getElementById('owner-task-link-toggle')?.focus(); return null;");
}

#[component]
fn MessagePreview(message: TaskMessage, now: i64) -> Element {
    rsx! {
        span { class: "ledger-meta",
            "{message.who}"
            if let Some(at) = message.at_ms { " · {orkestr_v2_ui::ledger::ago(now, at)}" }
        }
        span { class: "owner-task-message-preview", "{message.text}" }
    }
}
