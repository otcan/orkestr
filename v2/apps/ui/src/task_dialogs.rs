use crate::{
    task_api::{goal_id, message_id, Command, Goal, Task},
    task_controller::{Dialog, TaskAccess, TaskMessage, ThreadTaskState},
    task_detail_dialog::EditTaskDialog,
    task_panel::TaskRows,
};
use dioxus::prelude::*;
use orkestr_v2_contracts::{
    ledger::{
        valid_ledger_text, TaskLinkOrigin, TaskMessageLink, TaskOwnerCreate, LEDGER_TEXT_MAX,
        LEDGER_TITLE_MAX,
    },
    ConversationId,
};
use uuid::Uuid;

#[component]
pub fn TaskDialogs(state: ThreadTaskState, conversation: String, thread_name: String) -> Element {
    let mut dialog = state.dialog;
    let snapshot = state.snapshot.read();
    let active = dialog();
    // Closing a native modal restores focus to its opener, including when a
    // save finishes asynchronously. The transcript can refresh after this.
    let close = use_callback(move |()| {
        spawn(async move {
            let _ = document::eval(
                "document.getElementById('owner-task-dialog')?.close(); return null;",
            )
            .await;
            dialog.set(None);
        });
    });
    let goals: Vec<Goal> = snapshot
        .as_ref()
        .into_iter()
        .flat_map(|data| data.goals.iter().map(|group| group.goal.clone()))
        .collect();
    rsx! {
        match active {
            Some(Dialog::New(source)) => rsx! { NewTaskDialog { source, conversation, thread_name, goals, close } },
            Some(Dialog::Detail { task_id, t_ref }) => if let Some(task) = snapshot
                .as_ref()
                .and_then(|data| data.tasks().find(|task| task.task_id == task_id))
            {
                rsx! { EditTaskDialog { key: "{task_id}", task: task.clone(), conversation, thread_name, goals, state, close } }
            } else {
                rsx! { TaskDialogFrame { title: format!("{t_ref} · {thread_name}"), busy: false,
                    if let Some(message) = (state.read_error)() {
                        p { class: "ledger-error", role: "alert", "{message}" }
                    } else if snapshot.is_some() {
                        p { class: "ledger-meta", "Task details are unavailable." }
                    } else {
                        p { class: "ledger-meta", role: "status", "Loading task…" }
                    }
                    footer { class: "owner-task-footer",
                        button { r#type: "button", "data-task-cancel": "true", onclick: move |_| close.call(()), "Cancel" }
                        button { r#type: "button", onclick: move |_| state.retry.call(()), "Retry tasks" }
                    }
                } }
            },
            Some(Dialog::LinkTask(source)) => {
                let tasks = snapshot.as_ref().into_iter()
                    .flat_map(|data| data.tasks())
                    .filter(|task| task.status.is_open())
                    .cloned().collect::<Vec<_>>();
                rsx! { LinkTaskDialog { source, tasks, conversation, close } }
            }
            None => rsx! {},
        }
    }
}

#[component]
pub fn TaskDialogFrame(title: String, busy: bool, children: Element) -> Element {
    rsx! {
        dialog { id: "owner-task-dialog", class: "owner-task-dialog owner-task-dialog-full-width",
            role: "dialog", "aria-modal": "true", "aria-labelledby": "owner-task-dialog-title",
            "data-busy": busy,
            onmounted: move |_| {
                let _ = document::eval(include_str!("task_dialog_focus.js"));
            },
            h2 { id: "owner-task-dialog-title", "{title}" }
            {children}
        }
    }
}

#[component]
pub fn GoalSelect(goals: Vec<Goal>, value: String, onchange: EventHandler<String>) -> Element {
    rsx! {
        label { class: "owner-task-field", "Serves goal"
            select { value: "{value}", onchange: move |event| onchange.call(event.value()),
                for goal in &goals {
                    option { key: "{goal.id}", value: "{goal.id}", selected: goal.id == value,
                        "{goal.number} · {goal.title}"
                    }
                }
                if !value.is_empty() && !goals.iter().any(|goal| goal.id == value) {
                    option { value: "{value}", selected: true, "Current goal" }
                }
                option { value: "", selected: value.is_empty(), "No goal" }
            }
        }
    }
}

#[component]
pub fn NewTaskDialog(
    source: Option<TaskMessage>,
    conversation: String,
    thread_name: String,
    goals: Vec<Goal>,
    close: EventHandler<()>,
) -> Element {
    let access = use_context::<TaskAccess>();
    let original = source
        .as_ref()
        .map(|message| {
            let text = message
                .text
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ");
            text[..text.floor_char_boundary(LEDGER_TITLE_MAX)].to_string()
        })
        .unwrap_or_default();
    let mut title = use_signal(|| original);
    let mut done = use_signal(String::new);
    let mut goal = use_signal(String::new);
    let mut due = use_signal(String::new);
    let mut start = use_signal(|| false);
    let mut busy = use_signal(|| false);
    let mut uncertain = use_signal(|| false);
    let mut error = use_signal(|| None::<String>);
    let source_ids: Vec<_> = source.into_iter().map(|message| message.id).collect();
    rsx! {
        TaskDialogFrame { title: format!("New task · {thread_name}"), busy: busy(),
            p { class: "ledger-meta", "A concrete piece of work with a clear result. Tip: in any chat, start a message with \"Task:\"." }
            form { class: "owner-task-form",
                onsubmit: move |event| {
                    event.prevent_default();
                    if busy() { return; }
                    let clean_title = title().trim().to_owned();
                    let done_when = done().trim().to_owned();
                    if !valid_ledger_text(&clean_title, LEDGER_TITLE_MAX)
                        || !valid_ledger_text(&done_when, LEDGER_TEXT_MAX) {
                        error.set(Some("Enter a task and its expected result within the field limits.".into()));
                        return;
                    }
                    let due_value = due();
                    let due_ms = orkestr_v2_ui::message_time::end_of_date(&due_value);
                    if !due_value.is_empty() && due_ms.is_none() {
                        error.set(Some("Enter a valid due date.".into()));
                        return;
                    }
                    let (Ok(id), Ok(goal_id), Ok(source_message_ids)) = (
                        Uuid::parse_str(&conversation),
                        goal_id(&goal()),
                        source_ids.iter().map(|id| message_id(id)).collect::<Result<Vec<_>, _>>(),
                    ) else {
                        error.set(Some("Invalid conversation, goal, or source message.".into()));
                        return;
                    };
                    let command = Command::TaskOwnerCreate(TaskOwnerCreate {
                        conversation_id: ConversationId(id),
                        title: clean_title, done_when, due_ms, goal_id,
                        source_message_ids, origin: TaskLinkOrigin::Owner, start_now: start(),
                    });
                    let conversation = conversation.clone();
                    busy.set(true);
                    error.set(None);
                    spawn(async move {
                        let outcome = access.send(&conversation, &command).await;
                        match outcome {
                            Ok(_) => close.call(()),
                            Err(failure) => {
                                busy.set(false);
                                uncertain.set(orkestr_v2_ui::ledger::outcome_unknown(failure.status));
                                error.set(Some(failure.message));
                            }
                        }
                    });
                },
                fieldset { disabled: busy() || uncertain(),
                    label { class: "owner-task-field", "What should be done"
                        input { autofocus: true, required: true, maxlength: LEDGER_TITLE_MAX as i64, value: "{title}", oninput: move |event| title.set(event.value()) }
                    }
                    label { class: "owner-task-field", "Done when"
                        textarea { required: true, maxlength: LEDGER_TEXT_MAX as i64, value: "{done}", oninput: move |event| done.set(event.value()) }
                    }
                    GoalSelect { goals, value: goal(), onchange: move |value| goal.set(value) }
                    label { class: "owner-task-field", "Due (optional)"
                        input { r#type: "date", value: "{due}", oninput: move |event| due.set(event.value()) }
                    }
                    label { class: "owner-task-checkbox",
                        input { r#type: "checkbox", checked: start(), onchange: move |event| start.set(event.checked()) }
                        "Start now (the thread picks it up and confirms in its chat)"
                    }
                }
                if let Some(message) = error() { p { class: "ledger-error", role: "alert", "{message}" } }
                footer { class: "owner-task-footer",
                    button { r#type: "button", "data-task-cancel": "true", disabled: busy(), onclick: move |_| close.call(()), "Cancel" }
                    button { r#type: "submit", class: "owner-task-primary", disabled: busy(),
                        if busy() { "Creating…" } else if uncertain() { "Retry creation" } else { "Create task" }
                    }
                }
            }
        }
    }
}

#[component]
fn LinkTaskDialog(
    source: TaskMessage,
    tasks: Vec<Task>,
    conversation: String,
    close: EventHandler<()>,
) -> Element {
    let access = use_context::<TaskAccess>();
    let mut busy = use_signal(|| false);
    let mut error = use_signal(|| None::<String>);
    rsx! {
        TaskDialogFrame { title: "Link to task".to_string(), busy: busy(),
            p { class: "owner-task-message-preview", "{source.text}" }
            if tasks.is_empty() {
                p { class: "ledger-meta", "No open tasks in this thread." }
            } else {
                fieldset { class: "owner-task-picker", disabled: busy(),
                    legend { "Open tasks" }
                    TaskRows { tasks, onopen: move |task: Task| {
                        if busy() { return; }
                        let message_id = match message_id(&source.id) {
                            Ok(id) => id,
                            Err(failure) => {
                                error.set(Some(failure.message));
                                return;
                            }
                        };
                        busy.set(true);
                        error.set(None);
                        let conversation = conversation.clone();
                        let command = Command::TaskLinkMessage(TaskMessageLink {
                            task_id: task.task_id, expected_revision: task.revision, message_id,
                        });
                        spawn(async move {
                            let outcome = access.send(&conversation, &command).await;
                            match outcome {
                                Ok(_) => close.call(()),
                                Err(failure) => {
                                    busy.set(false);
                                    error.set(Some(failure.message));
                                }
                            }
                        });
                    } }
                }
            }
            if let Some(message) = error() { p { class: "ledger-error", role: "alert", "{message}" } }
            footer { class: "owner-task-footer",
                button { r#type: "button", "data-task-cancel": "true", disabled: busy(), onclick: move |_| close.call(()), "Cancel" }
            }
        }
    }
}
