use crate::{
    task_api::{Command, Goal, Status, Task},
    task_controller::{TaskAccess, TaskMessage},
    task_dialogs::{optional, GoalSelect, TaskDialogFrame},
    task_panel::MirroredPlan,
    task_plan_view::use_task_meta,
};
use dioxus::prelude::*;
use orkestr_v2_contracts::ledger::{valid_ledger_text, LEDGER_TEXT_MAX, LEDGER_TITLE_MAX};
use std::collections::BTreeSet;

#[derive(Clone, PartialEq, Eq)]
struct Draft {
    title: String,
    status: Status,
    goal: String,
    due: String,
    done_when: String,
    linked: BTreeSet<String>,
}

impl Draft {
    fn from_task(task: &Task) -> Self {
        Self {
            title: task.title.clone(),
            status: task.status,
            goal: task.goal_id.clone().unwrap_or_default(),
            due: task
                .due_ms
                .map(orkestr_v2_ui::message_time::date_input)
                .unwrap_or_default(),
            done_when: task.done_when.clone(),
            linked: task.linked_message_ids.iter().cloned().collect(),
        }
    }

    fn changes(&self, task: &Task) -> Vec<Command> {
        let saved = Self::from_task(task);
        let id = || task.task_id.clone();
        let mut commands = Vec::new();
        if self.title != saved.title
            || self.status != saved.status
            || self.done_when != saved.done_when
            || self.due != saved.due
        {
            commands.push(Command::Edit {
                task_id: id(),
                expected_revision: task.revision,
                title: (self.title != saved.title).then(|| self.title.clone()),
                status: (self.status != saved.status).then_some(self.status),
                done_when: (self.done_when != saved.done_when).then(|| self.done_when.clone()),
                due_ms: (self.due != saved.due)
                    .then(|| orkestr_v2_ui::message_time::end_of_date(&self.due)),
            });
        }
        if self.goal != saved.goal {
            commands.push(Command::SetGoal {
                task_id: id(),
                expected_revision: task.revision,
                goal_id: optional(&self.goal),
            });
        }
        commands.extend(
            saved
                .linked
                .difference(&self.linked)
                .map(|message_id| Command::Unlink {
                    task_id: id(),
                    expected_revision: task.revision,
                    message_id: message_id.clone(),
                }),
        );
        commands.extend(
            self.linked
                .difference(&saved.linked)
                .map(|message_id| Command::Link {
                    task_id: id(),
                    expected_revision: task.revision,
                    message_id: message_id.clone(),
                }),
        );
        commands
    }
}

#[component]
pub fn EditTaskDialog(
    task: Task,
    conversation: String,
    thread_name: String,
    goals: Vec<Goal>,
    messages: Signal<Vec<TaskMessage>>,
    has_transcript: bool,
    clock: Signal<i64>,
    close: EventHandler<()>,
) -> Element {
    let access = use_context::<TaskAccess>();
    crate::task_chips::use_linkable_history(conversation.clone(), has_transcript, messages);
    let read_meta = use_signal(|| true);
    let meta = use_task_meta(task.task_id.clone(), read_meta);
    let mut draft = use_signal(|| Draft::from_task(&task));
    let mut busy = use_signal(|| false);
    let mut error = use_signal(|| None::<String>);
    let mut retry = use_signal(|| None::<Vec<Command>>);
    let mut outdated = use_signal(|| false);
    let mut confirming = use_signal(|| false);
    let mut picking = use_signal(|| false);
    let mut save = {
        let task = task.clone();
        move |drop_task: bool| {
            if busy() || outdated() {
                return;
            }
            let mut next = draft();
            next.title = next.title.trim().into();
            next.done_when = next.done_when.trim().into();
            if !drop_task && retry.peek().is_none() {
                if !valid_ledger_text(&next.title, LEDGER_TITLE_MAX)
                    || (next.done_when != task.done_when
                        && !valid_ledger_text(&next.done_when, LEDGER_TEXT_MAX))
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
            let resuming = retry.peek().is_some();
            let commands = if let Some(remaining) = retry() {
                remaining
            } else if drop_task {
                let mut dropped = Draft::from_task(&task);
                dropped.status = Status::Dropped;
                dropped.changes(&task)
            } else {
                next.changes(&task)
            };
            busy.set(true);
            error.set(None);
            let conversation = conversation.clone();
            spawn(async move {
                // A failed follow-up cannot undo an accepted edit. Keep the
                // exact unsent suffix so retry skips already saved changes.
                let mut commands = commands.into_iter();
                let mut revision = None;
                while let Some(mut command) = commands.next() {
                    if let Some(revision) = revision {
                        command.set_revision(revision);
                    }
                    match access.send(&conversation, &command).await {
                        Ok(next) => revision = Some(next),
                        Err(failure) => {
                            if failure.status == 409 {
                                outdated.set(true);
                                error.set(Some(format!(
                                    "{} Reopen the task to edit its latest version.",
                                    failure.message
                                )));
                            } else if resuming
                                || revision.is_some()
                                || orkestr_v2_ui::ledger::outcome_unknown(failure.status)
                            {
                                retry.set(Some(std::iter::once(command).chain(commands).collect()));
                                error.set(Some(failure.message));
                            } else {
                                error.set(Some(failure.message));
                            }
                            busy.set(false);
                            return;
                        }
                    }
                }
                close.call(());
            });
        }
    };
    let mut submit = save.clone();
    let locked = busy() || outdated() || retry.read().is_some() || confirming();
    let current = draft();
    let available = messages.read();
    let candidates: Vec<_> = available
        .iter()
        .rev()
        .filter(|message| !current.linked.contains(&message.id))
        .collect();
    let link_count = current.linked.len();
    let now = clock();
    let meta = meta.read();
    let plan = task
        .plan
        .clone()
        .or_else(|| meta.as_ref().and_then(|meta| meta.agent_plan.clone()));
    let created_ms = task
        .created_ms
        .or_else(|| meta.as_ref().and_then(|meta| meta.created_ms()));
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
                if confirming() {
                    p { class: "ledger-meta", "Drop {task.t_ref}?" }
                }
                footer { class: "owner-task-footer",
                    if !confirming() && task.status != Status::Dropped {
                        button { class: "owner-task-drop", r#type: "button", disabled: locked,
                            onclick: move |_| confirming.set(true), "Drop task" }
                    }
                    button { r#type: "button", "data-task-cancel": "true", disabled: busy(),
                        onclick: move |_| if confirming() && retry.read().is_none() && !outdated() { confirming.set(false); } else { close.call(()); },
                        "Cancel"
                    }
                    if confirming() {
                        button { class: "owner-task-drop", r#type: "button", disabled: busy() || outdated(),
                            onclick: move |_| save(true),
                            if busy() { "Dropping…" } else if retry.read().is_some() { "Retry drop" } else { "Confirm drop" }
                        }
                    } else {
                        button { class: "owner-task-primary", r#type: "submit", disabled: busy() || outdated(),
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
