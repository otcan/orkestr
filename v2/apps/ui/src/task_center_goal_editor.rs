use crate::{
    task_center_controller::TaskCenterAccess, task_center_goal_history::GoalHistory,
    task_center_goals::change_label, task_center_rows::Field, transport,
};
use dioxus::prelude::*;
use orkestr_v2_contracts::{
    ledger::{
        valid_ledger_text, GoalFields, GoalStatus, LedgerGoal, LedgerReceipt, GOAL_OBJECTIVE_MAX,
        LEDGER_LINE_MAX, LEDGER_TITLE_MAX,
    },
    task_center::GoalWrite,
    ConversationId,
};
use orkestr_v2_ui::ledger;
use serde_json::Value;

#[derive(Clone)]
struct Draft {
    fields: GoalFields,
    revision: Option<i64>,
    position: Option<u32>,
    tell_thread: bool,
}

impl Draft {
    fn new(goal: Option<&LedgerGoal>) -> Self {
        let Some(goal) = goal else {
            return Self {
                fields: GoalFields {
                    title: String::new(),
                    objective: String::new(),
                    status: GoalStatus::Active,
                    progress: None,
                    next_step: None,
                },
                revision: None,
                position: None,
                tell_thread: false,
            };
        };
        let state = &goal.state;
        let (status, next_step) = goal.recorded.as_ref().map_or_else(
            || (state.status, state.next_recommendation.clone()),
            |recorded| (recorded.status, recorded.next_step.clone()),
        );
        Self {
            fields: GoalFields {
                title: state.title.clone(),
                objective: state.objective.clone().unwrap_or_default(),
                status: match status {
                    GoalStatus::Failed | GoalStatus::Unknown => GoalStatus::Active,
                    known => known,
                },
                progress: state.progress.clone(),
                next_step,
            },
            revision: Some(goal.revision),
            position: None,
            tell_thread: false,
        }
    }

    fn write(self) -> Result<GoalWrite, &'static str> {
        let title = self.fields.title.trim();
        let objective = self.fields.objective.trim();
        if !valid_ledger_text(title, LEDGER_TITLE_MAX) {
            return Err("Enter a title of 1–200 bytes.");
        }
        if !valid_ledger_text(objective, GOAL_OBJECTIVE_MAX) {
            return Err("Enter a done condition of 1–2,000 bytes.");
        }
        let progress = nonblank(self.fields.progress.as_deref().unwrap_or_default());
        let next_step = nonblank(self.fields.next_step.as_deref().unwrap_or_default());
        if [&progress, &next_step]
            .into_iter()
            .flatten()
            .any(|value| !valid_ledger_text(value, LEDGER_LINE_MAX))
        {
            return Err("Progress and next step can each be up to 500 bytes.");
        }
        Ok(GoalWrite {
            command_id: String::new(),
            expected_revision: self.revision,
            position: self.position,
            tell_thread: self.tell_thread,
            title: title.into(),
            objective: objective.into(),
            status: self.fields.status,
            progress,
            next_step,
        })
    }
}

fn nonblank(value: &str) -> Option<String> {
    let value = value.trim();
    (!value.is_empty()).then(|| value.to_owned())
}

#[component]
pub fn GoalEditor(
    conversation: ConversationId,
    goal: Option<LedgerGoal>,
    total: usize,
    #[props(default)] initially_open: bool,
    action_label: Option<String>,
) -> Element {
    let mut access = use_context::<TaskCenterAccess>();
    let mut draft = use_signal(|| initially_open.then(|| Draft::new(goal.as_ref())));
    let mut pending = use_signal(|| None::<(Value, String)>);
    let mut saving = use_signal(|| false);
    let mut error = use_signal(|| None::<String>);
    let mut saved = use_signal(|| false);
    let mut history = use_signal(|| false);
    let initial = goal
        .as_ref()
        .and_then(|goal| goal.state.priority)
        .map_or(total + 1, |n| n as usize);
    let label = if goal.is_some() {
        "Edit goal"
    } else if total == 0 {
        "Set goal"
    } else {
        "Add goal"
    };
    let button_label = action_label.as_deref().unwrap_or(label);
    let heading = if goal.is_some() {
        format!("Edit goal {initial} of {total}")
    } else {
        label.into()
    };
    let marker = goal
        .as_ref()
        .map(|goal| change_label(goal, (access.ledger.clock)()));
    let id = goal.as_ref().map(|goal| goal.id);
    let (method, path) = match &goal {
        Some(goal) => ("PUT", format!("/api/v2/task-center/goals/{}", goal.id)),
        None => (
            "POST",
            format!("/api/v2/task-center/goals?conversation={conversation}"),
        ),
    };
    let submit = use_callback(move |()| {
        if saving() {
            return;
        }
        let Some(entry) = draft.peek().clone() else {
            return;
        };
        let mut write = match entry.write() {
            Ok(write) => write,
            Err(message) => {
                error.set(Some(message.into()));
                return;
            }
        };
        let session = access.session();
        let csrf = (access.csrf)();
        let path = path.clone();
        error.set(None);
        saved.set(false);
        saving.set(true);
        spawn(async move {
            let result = async {
                let payload = serde_json::json!(write);
                let fresh = transport::key().await?;
                let key = ledger::reuse_or_new(pending.peek().as_ref(), &payload, &fresh);
                pending.set(Some((payload, key.clone())));
                write.command_id = key;
                transport::request::<LedgerReceipt>(
                    method,
                    &path,
                    serde_json::json!(write),
                    &csrf,
                    "",
                )
                .await
            }
            .await;
            if !access.current(session) {
                return;
            }
            saving.set(false);
            match result {
                Ok(_) => {
                    pending.set(None);
                    draft.set(None);
                    saved.set(true);
                    access.revision += 1;
                }
                Err(failure) => {
                    if !ledger::outcome_unknown(failure.status) {
                        pending.set(None);
                    }
                    // Refresh on conflict so reopening the form starts with
                    // the latest revision and leaves the current draft intact.
                    if failure.status == 409 {
                        access.revision += 1;
                    }
                    error.set(access.read_error(failure));
                }
            }
        });
    });

    rsx! {
        div { class: "task-center-goal-editor",
            if let Some(entry) = draft() {
                dialog { class: "task-center-goal-dialog", "aria-label": "{heading}",
                    onmounted: move |_| {
                        let _ = document::eval(
                            "const d=document.querySelector('dialog.task-center-goal-dialog:not([open])'); if(d) d.showModal();"
                        );
                    },
                    onkeydown: move |event| {
                        if event.key() == Key::Escape {
                            event.prevent_default();
                            if !saving() { draft.set(None); error.set(None); }
                        }
                    },
                    h3 { "{heading}" }
                    form { "aria-label": label,
                        onsubmit: move |event| { event.prevent_default(); submit.call(()); },
                        fieldset { disabled: saving(),
                            label { "Goal"
                                textarea { required: true, maxlength: LEDGER_TITLE_MAX as i64,
                                    value: entry.fields.title,
                                    oninput: move |event| if let Some(d) = draft.write().as_mut() { d.fields.title = event.value(); }
                                }
                            }
                            label { "Done when"
                                textarea { required: true, maxlength: GOAL_OBJECTIVE_MAX as i64,
                                    value: entry.fields.objective,
                                    oninput: move |event| if let Some(d) = draft.write().as_mut() { d.fields.objective = event.value(); }
                                }
                            }
                            label { "Status"
                                select {
                                    value: match entry.fields.status { GoalStatus::Paused => "paused", GoalStatus::Done => "done", _ => "active" },
                                    onchange: move |event| if let Some(d) = draft.write().as_mut() {
                                        d.fields.status = match event.value().as_str() {
                                            "paused" => GoalStatus::Paused,
                                            "done" => GoalStatus::Done,
                                            _ => GoalStatus::Active,
                                        };
                                    },
                                    option { value: "active", "Active" }
                                    option { value: "paused", "Paused" }
                                    option { value: "done", "Done" }
                                }
                            }
                            if id.is_some() {
                                dl { class: "task-center-fields", "aria-label": "Kept by the thread",
                                    Field { label: "Progress", value: entry.fields.progress }
                                    Field { label: "Next step", value: entry.fields.next_step }
                                }
                            }
                            label { class: "task-center-goal-check",
                                input { r#type: "checkbox",
                                    checked: entry.position.map_or(initial == 1, |n| n == 1),
                                    disabled: total + usize::from(id.is_none()) <= 1,
                                    onchange: move |event| if let Some(d) = draft.write().as_mut() {
                                        d.position = if event.checked() { Some(1) } else if id.is_some() { Some(2) } else { None };
                                    }
                                }
                                "Main goal of this thread (shown first)"
                            }
                            if id.is_some() && total > 1 {
                                GoalMoves { position: entry.position.map_or(initial, |n| n as usize), total,
                                    onmove: move |position| if let Some(d) = draft.write().as_mut() { d.position = Some(position as u32); } }
                            }
                            label { class: "task-center-goal-check",
                                input { r#type: "checkbox", checked: entry.tell_thread,
                                    onchange: move |event| if let Some(d) = draft.write().as_mut() { d.tell_thread = event.checked(); }
                                }
                                "Tell the thread now"
                            }
                            if let Some(marker) = marker {
                                div { class: "task-center-row-heading",
                                    small { class: "ledger-meta", "Last change · {marker}" }
                                    button { r#type: "button", "aria-expanded": history(),
                                        onclick: move |_| history.set(!history()), "History" }
                                }
                            }
                            div { class: "ledger-actions",
                                button { r#type: "submit", "Save goal" }
                                button { r#type: "button", onclick: move |_| { draft.set(None); error.set(None); }, "Cancel" }
                            }
                        }
                    }
                    if let Some(id) = id.filter(|_| history()) {
                        GoalHistory { id }
                    }
                    if saving() {
                        p { class: "ledger-status", role: "status", "Saving goal…" }
                    }
                    if let Some(message) = error() {
                        p { class: "ledger-error", role: "alert", "{message}" }
                    }
                }
            } else {
                button { class: "task-center-more", r#type: "button",
                    onclick: move |_| { saved.set(false); history.set(false); draft.set(Some(Draft::new(goal.as_ref()))); },
                    "{button_label}"
                }
            }
            if saved() {
                p { class: "ledger-status", role: "status", "Goal saved." }
            }
        }
    }
}

#[component]
fn GoalMoves(position: usize, total: usize, onmove: EventHandler<usize>) -> Element {
    rsx! {
        div { class: "ledger-actions",
            button { r#type: "button", disabled: position <= 1,
                onclick: move |_| onmove.call(position.saturating_sub(1)), "Move up" }
            button { r#type: "button", disabled: position >= total,
                onclick: move |_| onmove.call(position + 1), "Move down" }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn goal_form_validates_byte_caps_and_normalizes_optional_text() {
        let mut draft = Draft::new(None);
        assert!(draft.clone().write().is_err());
        draft.fields.title = "é".repeat(101);
        draft.fields.objective = "A receipt confirms the outcome.".into();
        assert!(draft.clone().write().is_err());
        draft.fields.title = " A verified outcome ".into();
        draft.fields.progress = Some("  ".into());
        draft.fields.next_step = Some(" Compare the sample ".into());
        let write = draft.write().unwrap();
        assert_eq!(write.title, "A verified outcome");
        assert!(write.progress.is_none());
        assert_eq!(write.next_step.as_deref(), Some("Compare the sample"));
    }

    #[test]
    fn goal_form_edits_recorded_fields_instead_of_live_overlays() {
        let goal: LedgerGoal = serde_json::from_value(json!({
            "id": "00000000-0000-4000-8000-000000000001", "title": "Synthetic goal",
            "objective": "Verify two samples", "status": "paused", "owner": "owner",
            "owner_authored": true, "evidence": [], "blockers": [], "linked_task_ids": [],
            "next_recommendation": "An unapproved proposal", "revision": 4, "last_actor": "owner",
            "recorded": { "status": "active", "next_step": "Compare the first sample" }
        }))
        .unwrap();
        let write = Draft::new(Some(&goal)).write().unwrap();
        assert_eq!(write.status, GoalStatus::Active);
        assert_eq!(write.expected_revision, Some(4));
        assert_eq!(write.next_step.as_deref(), Some("Compare the first sample"));
    }
}
