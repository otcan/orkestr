use crate::{task_center_controller::TaskCenterAccess, transport};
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
pub fn GoalEditor(conversation: ConversationId, goal: Option<LedgerGoal>) -> Element {
    let mut access = use_context::<TaskCenterAccess>();
    let mut draft = use_signal(|| None::<Draft>);
    let mut pending = use_signal(|| None::<(Value, String)>);
    let mut saving = use_signal(|| false);
    let mut error = use_signal(|| None::<String>);
    let mut saved = use_signal(|| false);
    let label = if goal.is_some() {
        "Edit goal"
    } else {
        "Set goal"
    };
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
                form { "aria-label": label,
                    onsubmit: move |event| { event.prevent_default(); submit.call(()); },
                    fieldset { disabled: saving(),
                        label { "Title"
                            input { required: true, maxlength: LEDGER_TITLE_MAX as i64,
                                value: entry.fields.title,
                                oninput: move |event| if let Some(d) = draft.write().as_mut() { d.fields.title = event.value(); }
                            }
                        }
                        label { "Done condition"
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
                        label { "Progress (optional)"
                            textarea { maxlength: LEDGER_LINE_MAX as i64, value: entry.fields.progress.unwrap_or_default(),
                                oninput: move |event| if let Some(d) = draft.write().as_mut() { d.fields.progress = Some(event.value()); }
                            }
                        }
                        label { "Next step (optional)"
                            textarea { maxlength: LEDGER_LINE_MAX as i64, value: entry.fields.next_step.unwrap_or_default(),
                                oninput: move |event| if let Some(d) = draft.write().as_mut() { d.fields.next_step = Some(event.value()); }
                            }
                        }
                        div { class: "ledger-actions",
                            button { r#type: "submit", "Save goal" }
                            button { r#type: "button", onclick: move |_| { draft.set(None); error.set(None); }, "Cancel" }
                        }
                    }
                }
            } else {
                button { class: "task-center-more", r#type: "button",
                    onclick: move |_| { saved.set(false); draft.set(Some(Draft::new(goal.as_ref()))); },
                    "{label}"
                }
            }
            if saving() {
                p { class: "ledger-status", role: "status", "Saving goal…" }
            }
            if saved() {
                p { class: "ledger-status", role: "status", "Goal saved." }
            }
            if let Some(message) = error() {
                p { class: "ledger-error", role: "alert", "{message}" }
            }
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
