use crate::{
    task_center_client, task_center_controller::TaskCenterAccess,
    task_center_goal_history::GoalHistory, task_center_goals::change_label,
    task_center_rows::Field, transport,
};
use dioxus::prelude::*;
use orkestr_v2_contracts::{
    ledger::{
        valid_ledger_text, GoalFields, GoalPage, GoalStatus, LedgerGoal, LedgerReceipt,
        GOAL_OBJECTIVE_MAX, LEDGER_TITLE_MAX,
    },
    task_center::GoalWrite,
    ConversationId,
};
use orkestr_v2_ui::ledger;
use serde_json::Value;
use std::sync::atomic::{AtomicUsize, Ordering};

static MODAL_COUNT: AtomicUsize = AtomicUsize::new(0);

#[derive(Clone)]
struct Draft {
    fields: GoalFields,
    revision: Option<i64>,
    baseline: Option<GoalFields>,
    baseline_position: Option<u32>,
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
                baseline: None,
                baseline_position: None,
                position: None,
                tell_thread: false,
            };
        };
        let state = &goal.state;
        let (status, next_step) = goal.recorded.as_ref().map_or_else(
            || (state.status, state.next_recommendation.clone()),
            |recorded| (recorded.status, recorded.next_step.clone()),
        );
        let fields = GoalFields {
            title: state.title.clone(),
            objective: state.objective.clone().unwrap_or_default(),
            status: match status {
                GoalStatus::Failed | GoalStatus::Unknown => GoalStatus::Active,
                known => known,
            },
            progress: state.progress.clone(),
            next_step,
        };
        Self {
            baseline: Some(fields.clone()),
            baseline_position: state.priority,
            fields,
            revision: Some(goal.revision),
            position: None,
            tell_thread: false,
        }
    }

    fn changed(&self) -> bool {
        self.tell_thread
            || self
                .position
                .is_some_and(|position| Some(position) != self.baseline_position)
            || self.baseline.as_ref().is_none_or(|baseline| {
                self.fields.title.trim() != baseline.title.trim()
                    || self.fields.objective.trim() != baseline.objective.trim()
                    || self.fields.status != baseline.status
            })
    }

    fn rebase(&mut self, goal: &LedgerGoal) {
        let mut latest = Self::new(Some(goal));
        if let Some(baseline) = &self.baseline {
            if self.fields.title != baseline.title {
                latest.fields.title.clone_from(&self.fields.title);
            }
            if self.fields.objective != baseline.objective {
                latest.fields.objective.clone_from(&self.fields.objective);
            }
            if self.fields.status != baseline.status {
                latest.fields.status = self.fields.status;
            }
        }
        latest.position = self.position;
        latest.tell_thread = self.tell_thread;
        *self = latest;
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
        Ok(GoalWrite {
            command_id: String::new(),
            expected_revision: self.revision,
            position: self.position,
            tell_thread: self.tell_thread,
            title: title.into(),
            objective: objective.into(),
            status: self.fields.status,
            progress: None,
            next_step: None,
        })
    }
}

fn open_dialog(id: usize) {
    let _ = document::eval(&format!(
        "const d=document.getElementById('goal-editor-{id}'); if(d && !d.open) {{ d.showModal(); d.querySelector('textarea')?.focus(); }}"
    ));
}

fn close_dialog(id: usize) {
    let _ = document::eval(&format!(
        "document.getElementById('goal-editor-{id}')?.close(); \
         requestAnimationFrame(() => {{ (document.getElementById('goal-opener-{id}') ?? document.querySelector('.task-center-goal-search, .chat-goal-bar button[aria-haspopup=dialog]'))?.focus(); }});"
    ));
}

#[component]
pub fn GoalEditor(
    conversation: ConversationId,
    goal: Option<LedgerGoal>,
    total: usize,
    action_label: Option<String>,
) -> Element {
    let mut access = use_context::<TaskCenterAccess>();
    let mut draft = use_signal(|| None::<Draft>);
    let mut pending = use_signal(|| None::<(Value, String)>);
    let mut saving = use_signal(|| false);
    let mut error = use_signal(|| None::<String>);
    let mut saved = use_signal(|| false);
    let mut history = use_signal(|| false);
    let mut need_reload = use_signal(|| false);
    let mut reloading = use_signal(|| false);
    let modal = use_hook(|| MODAL_COUNT.fetch_add(1, Ordering::Relaxed));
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
    let opener = action_label.as_deref().unwrap_or(label);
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
    let close = use_callback(move |()| {
        if !saving() && !reloading() {
            close_dialog(modal);
            draft.set(None);
            error.set(None);
            need_reload.set(false);
        }
    });
    let reload = use_callback(move |()| {
        let Some(id) = id else { return };
        if !need_reload() || reloading() {
            return;
        }
        reloading.set(true);
        let path = format!("/api/v2/task-center/goals?conversation={conversation}");
        let session = access.session();
        spawn(async move {
            let result = task_center_client::get::<GoalPage>(&path).await;
            if !access.current(session) {
                return;
            }
            reloading.set(false);
            match result {
                Ok(page) => {
                    let Some(goal) = page.goals.iter().find(|goal| goal.id == id) else {
                        error.set(Some("This goal is no longer available.".into()));
                        return;
                    };
                    if let Some(entry) = draft.write().as_mut() {
                        entry.rebase(goal);
                    }
                    pending.set(None);
                    need_reload.set(false);
                    error.set(None);
                    access.revision += 1;
                }
                Err(failure) => error.set(access.read_error(failure)),
            }
        });
    });
    let submit = use_callback(move |()| {
        if saving() || need_reload() {
            return;
        }
        let Some(entry) = draft.peek().clone() else {
            return;
        };
        if !entry.changed() {
            return;
        }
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
                    close.call(());
                    saved.set(true);
                    access.revision += 1;
                }
                Err(failure) => {
                    if !ledger::outcome_unknown(failure.status) {
                        pending.set(None);
                    }
                    if failure.status == 409 && id.is_some() {
                        need_reload.set(true);
                        error.set(Some("This goal changed. Reload latest to keep your edits and review the current revision.".into()));
                    } else {
                        error.set(access.read_error(failure));
                    }
                }
            }
        });
    });

    let can_save = draft.read().as_ref().is_some_and(Draft::changed) && !need_reload();
    rsx! {
        div { class: "task-center-goal-editor",
            button { id: "goal-opener-{modal}", class: "task-center-more", r#type: "button", "aria-haspopup": "dialog",
                onclick: move |_| {
                    if draft.peek().is_none() {
                        saved.set(false); history.set(false); draft.set(Some(Draft::new(goal.as_ref())));
                    }
                },
                "{opener}"
            }
            if let Some(entry) = draft() {
                dialog { id: "goal-editor-{modal}", class: "task-center-goal-dialog", "aria-modal": "true", "aria-label": "{heading}",
                    onmounted: move |_| open_dialog(modal),
                    onkeydown: move |event| {
                        if event.key() == Key::Escape {
                            event.prevent_default();
                            event.stop_propagation();
                            close.call(());
                        }
                    },
                    h3 { "{heading}" }

                    form { "aria-label": label,
                        onsubmit: move |event| { event.prevent_default(); submit.call(()); },
                        fieldset { disabled: saving() || reloading(),
                            label { "Goal"
                                textarea { required: true,
                                    value: entry.fields.title,
                                    oninput: move |event| if let Some(d) = draft.write().as_mut() { d.fields.title = event.value(); }
                                }
                                if entry.fields.title.trim().len() > LEDGER_TITLE_MAX {
                                    small { "Use at most {LEDGER_TITLE_MAX} bytes for the title." }
                                }
                            }
                            label { "Done when"
                                textarea { required: true,
                                    value: entry.fields.objective,
                                    oninput: move |event| if let Some(d) = draft.write().as_mut() { d.fields.objective = event.value(); }
                                }
                                if entry.fields.objective.trim().len() > GOAL_OBJECTIVE_MAX {
                                    small { "Use at most {GOAL_OBJECTIVE_MAX} bytes for the done condition." }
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
                                    checked: entry.position.or(entry.baseline_position).map_or(initial == 1, |n| n == 1),
                                    disabled: total + usize::from(id.is_none()) <= 1,
                                    onchange: move |event| if let Some(d) = draft.write().as_mut() {
                                        d.position = if event.checked() { Some(1) } else if id.is_some() { Some(2) } else { None };
                                    }
                                }
                                "Main goal of this thread (shown first)"
                            }
                            if id.is_some() && total > 1 {
                                GoalMoves { position: entry.position.or(entry.baseline_position).map_or(initial, |n| n as usize), total,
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
                                button { r#type: "submit", disabled: !can_save, "Save goal" }
                                button { r#type: "button", onclick: move |_| close.call(()), "Cancel" }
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
                    if need_reload() {
                        button { r#type: "button", disabled: reloading(), onclick: move |_| reload.call(()),
                            if reloading() { "Reloading…" } else { "Reload latest" }
                        }
                    }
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
#[path = "task_center_goal_editor_tests.rs"]
mod tests;
