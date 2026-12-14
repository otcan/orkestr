use crate::{
    task_api::{self, BrowserTasks, Chip, Command, MessageTasks, Status, Task},
    task_controller::{Dialog, TaskAccess, TaskMessage, ThreadTaskState},
    task_panel::StatusPill,
};
use dioxus::prelude::*;
use orkestr_v2_contracts::{ledger::TaskNotATask, MessageTime};
use orkestr_v2_ui::{
    accepted_payloads::Answer,
    chat_timeline::{Input, Row},
    message_file_refs::display_text,
};
use std::collections::{BTreeMap, BTreeSet};
use uuid::Uuid;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TimelineEntry {
    pub message: TaskMessage,
    pub owner: bool,
    pub linkable: bool,
    pub registered: Option<String>,
}

pub fn timeline_entry(
    row: &Row,
    answer: Option<&Answer>,
    times: &BTreeMap<i64, MessageTime>,
) -> Option<TimelineEntry> {
    let at = times.get(&row.sequence()).map(|time| time.at_ms);
    let (id, who, text, at_ms, owner, linkable) = match row {
        Row::Input(input) if row.is_replyable() => (
            input.id.clone(),
            if input.actor == "owner" {
                "You".into()
            } else {
                input.actor.clone()
            },
            input.text.as_str(),
            at,
            input.actor == "owner",
            true,
        ),
        Row::Reply(reply) if !reply.payload_removed => {
            let Some(Answer::Read(Some(text))) = answer else {
                return None;
            };
            (
                reply.completion_event_id.to_string(),
                "Assistant".into(),
                text.as_str(),
                at,
                false,
                false,
            )
        }
        Row::Update(update) if !update.payload_removed => {
            let Some(Answer::Read(Some(text))) = answer else {
                return None;
            };
            (
                update.payload_id.to_string(),
                "Assistant".into(),
                text.as_str(),
                Some(update.observed_at_ms),
                false,
                false,
            )
        }
        Row::Post(post) => (
            post.id.to_string(),
            post.label.clone(),
            post.text.as_str(),
            Some(post.created_ms),
            false,
            false,
        ),
        _ => return None,
    };
    let linkable = linkable && Uuid::parse_str(&id).is_ok();
    Some(TimelineEntry {
        message: TaskMessage {
            id,
            who,
            text: display_text(text),
            at_ms,
        },
        owner,
        linkable,
        registered: (!owner).then(|| registered_ref(text)).flatten(),
    })
}

pub fn registered_ref(text: &str) -> Option<String> {
    let words: Vec<_> = text
        .split(|c: char| !c.is_ascii_alphanumeric() && c != '-')
        .filter(|token| !token.is_empty())
        .collect();
    words.windows(3).find_map(|words| {
        let candidate = match words {
            ["Task", id, "registered"] | ["Registered", "as", id] => *id,
            _ => return None,
        };
        let digits = candidate.strip_prefix("T-")?;
        (digits.bytes().all(|byte| byte.is_ascii_digit()) && digits.parse::<u64>().ok()? > 0)
            .then(|| candidate.to_string())
    })
}

pub fn use_message_tasks(
    conversation: String,
    state: Option<ThreadTaskState>,
    entries: &[TimelineEntry],
) -> Signal<Option<MessageTasks>> {
    let access = try_use_context::<TaskAccess>();
    let ids = entries
        .iter()
        .filter(|entry| Uuid::parse_str(&entry.message.id).is_ok())
        .map(|entry| entry.message.id.clone())
        .collect::<Vec<_>>();
    let candidates = entries
        .iter()
        .filter(|entry| entry.linkable)
        .map(|entry| entry.message.clone())
        .collect::<Vec<_>>();
    let registered: BTreeSet<_> = entries
        .iter()
        .filter_map(|entry| entry.registered.clone())
        .collect();
    let mut seen_refs = use_signal(BTreeSet::new);
    let mut requested_ids = use_signal(Vec::new);
    let mut linked = use_signal(|| None);
    use_effect(use_reactive(
        (&ids, &candidates, &registered),
        move |(ids, candidates, registered)| {
            if *requested_ids.peek() != ids {
                requested_ids.set(ids);
            }
            if let Some(state) = state {
                let mut messages = state.messages;
                if *messages.peek() != candidates {
                    messages.set(candidates);
                }
                let refs = seen_refs.peek();
                let new_registration = registered.iter().any(|short_ref| !refs.contains(short_ref));
                drop(refs);
                if new_registration {
                    seen_refs.write().extend(registered);
                    state.transcript_changed.call(());
                }
            }
        },
    ));
    use_resource(move || {
        let conversation = conversation.clone();
        let ids = requested_ids();
        let available = state.is_some_and(|state| (state.available)());
        if let Some(access) = access {
            let _ = (access.revision)();
        }
        async move {
            let Some(access) = access.filter(|_| available) else {
                return;
            };
            if ids.is_empty() {
                linked.set(Some(MessageTasks::default()));
                return;
            }
            let csrf = access.token();
            let result = task_api::for_messages(&BrowserTasks(&csrf), &conversation, &ids).await;
            if !access.current() {
                return;
            }
            match result {
                Ok(data) => linked.set(Some(data)),
                Err(error) => {
                    let _ = access.error(error);
                    linked.set(None);
                }
            }
        }
    });
    linked
}

/// Goal cards can open a task without mounting the conversation transcript.
pub fn use_linkable_history(
    conversation: String,
    from_chat: bool,
    mut messages: Signal<Vec<TaskMessage>>,
) {
    let access = use_context::<TaskAccess>();
    use_resource(move || {
        let conversation = conversation.clone();
        let token = access.token();
        async move {
            if from_chat || !access.current() {
                return;
            }
            let history = crate::transport::opening(&conversation, &token).await;
            if !access.current() {
                return;
            }
            match history {
                Ok(history) => {
                    let times = BTreeMap::new();
                    messages.set(
                        history
                            .messages
                            .values()
                            .filter_map(|message| {
                                timeline_entry(&Row::Input(Input::from(message)), None, &times)
                                    .filter(|entry| entry.linkable)
                                    .map(|entry| entry.message)
                            })
                            .collect(),
                    );
                }
                Err(error) => {
                    let _ = access.error(error);
                }
            }
        }
    });
}

#[component]
pub fn MessageTaskActions(
    conversation: String,
    entry: TimelineEntry,
    state: ThreadTaskState,
    lookup: Signal<Option<MessageTasks>>,
) -> Element {
    let mut dialog = state.dialog;
    let snapshot = state.snapshot.read();
    let linked = lookup.read();
    let read = linked
        .as_ref()
        .and_then(|lookup| lookup.get(&entry.message.id));
    let known = snapshot.as_ref();
    let registration = entry.registered.as_deref().and_then(|short_ref| {
        known
            .and_then(|snapshot| snapshot.tasks().find(|task| task.t_ref == short_ref))
            .cloned()
    });
    let mut chips: Vec<_> = known
        .into_iter()
        .flat_map(|data| data.tasks())
        .filter(|task| task.linked_message_ids.contains(&entry.message.id))
        .map(|task| Chip {
            task_id: task.task_id,
            t_ref: task.t_ref.clone(),
            title: task.title.clone(),
        })
        .collect();
    if let Some((tasks, _)) = read {
        for chip in tasks {
            if !chips
                .iter()
                .any(|existing| existing.task_id == chip.task_id)
            {
                chips.push(chip.clone());
            }
        }
    }
    let source = entry.message.clone();
    let known_links =
        known.is_some_and(|snapshot| !snapshot.tasks().any(|task| task.linked_messages_truncated));
    let can_link =
        entry.owner && entry.linkable && known.is_some() && (read.is_some() || known_links);
    rsx! {
        if !chips.is_empty() || can_link {
            div { class: "owner-task-message-actions",
                if chips.is_empty() {
                    button { r#type: "button", "aria-haspopup": "dialog",
                        onclick: move |_| dialog.set(Some(Dialog::New(Some(source.clone())))), "Make task" }
                    button { r#type: "button", "aria-haspopup": "dialog",
                        onclick: move |_| dialog.set(Some(Dialog::LinkTask(entry.message.clone()))), "Link to task" }
                } else {
                    for task in chips {
                        button { key: "{task.task_id}", class: "owner-task-message-chip", r#type: "button",
                            "aria-haspopup": "dialog",
                            onclick: move |_| dialog.set(Some(Dialog::Detail {
                                task_id: task.task_id, t_ref: task.t_ref.clone(),
                            })),
                            "{task.t_ref} {task.title}"
                        }
                    }
                }
                if read.is_some_and(|(_, truncated)| *truncated) {
                    small { class: "ledger-meta", "More linked tasks" }
                }
            }
        }
        if let Some(short_ref) = entry.registered {
            if registration.as_ref().is_none_or(|task| task.status != Status::Dropped) {
                RegisteredTaskCard { key: "{short_ref}", short_ref, task: registration, conversation, state }
            }
        }
    }
}

#[component]
fn RegisteredTaskCard(
    short_ref: String,
    task: Option<Task>,
    conversation: String,
    state: ThreadTaskState,
) -> Element {
    let access = use_context::<TaskAccess>();
    let mut busy = use_signal(|| false);
    let mut dismissed = use_signal(|| false);
    let mut error = use_signal(|| None::<String>);
    let mut dialog = state.dialog;
    if dismissed() {
        return rsx! {};
    }
    let snapshot = state.snapshot.read();
    let group = task.as_ref().and_then(|task| {
        snapshot
            .as_ref()?
            .goals
            .iter()
            .find(|group| Some(&group.goal.id) == task.goal_id.as_ref())
            .map(|group| group.goal.number)
    });
    rsx! {
        section { class: "owner-task-registered", "aria-label": "Task registered",
            if let Some(task) = task {
                div { class: "owner-task-registered-head",
                    button { r#type: "button", "aria-haspopup": "dialog",
                        onclick: {
                            let task = task.clone();
                            move |_| dialog.set(Some(Dialog::for_task(&task)))
                        }, "{short_ref} {task.title}"
                    }
                    StatusPill { status: task.status }
                }
                if let Some(index) = group {
                    p { class: "ledger-meta", "→ Goal {index}" }
                }
                button { r#type: "button", disabled: busy(),
                    onclick: move |_| {
                        if busy() { return; }
                        busy.set(true);
                        error.set(None);
                        let conversation = conversation.clone();
                        let command = Command::TaskNotATask(TaskNotATask {
                            task_id: task.task_id, expected_revision: task.revision, source_message_id: None,
                        });
                        spawn(async move {
                            let result = access.send(&conversation, &command).await;
                            busy.set(false);
                            match result {
                                Ok(_) => dismissed.set(true),
                                Err(failure) => error.set(Some(failure.message)),
                            }
                        });
                    },
                    "Not a task"
                }
            } else {
                strong { "{short_ref} registered" }
                button { r#type: "button", disabled: true, "Not a task" }
                if (state.read_error)().is_some() {
                    button { r#type: "button", onclick: move |_| state.retry.call(()), "Retry tasks" }
                }
            }
            if let Some(message) = error() { p { class: "ledger-error", role: "alert", "{message}" } }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_uuid_input_ids_are_linkable() {
        for (id, linkable) in [
            ("legacy-message-31", false),
            ("00000000-0000-4000-8000-000000000031", true),
        ] {
            let row = Row::Input(Input {
                id: id.into(),
                sequence: 1,
                actor: "owner".into(),
                text: "Synthetic question".into(),
                reply_to: None,
                revisions: Default::default(),
            });
            let entry = timeline_entry(&row, None, &BTreeMap::new()).unwrap();
            assert!(entry.owner);
            assert_eq!(entry.message.id, id);
            assert_eq!(entry.linkable, linkable);
        }
    }

    #[test]
    fn registration_uses_core_phrases_and_whole_positive_refs() {
        for text in [
            "Task **T-31** registered: Review samples.",
            "Registered as T-31 → Goal 1.",
        ] {
            assert_eq!(registered_ref(text).as_deref(), Some("T-31"));
        }
        for text in [
            "Task T-31 was discussed",
            "Registered as T-31x.",
            "Task T-0 registered.",
        ] {
            assert_eq!(registered_ref(text), None);
        }
    }
}
