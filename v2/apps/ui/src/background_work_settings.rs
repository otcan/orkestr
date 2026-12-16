//! Owner settings for one enrolled thread. Each write changes one existing
//! control. Enabling the thread never selects a standing task or spends a wake.
use crate::{task_center_client, task_center_controller::TaskCenterAccess, transport};
use dioxus::prelude::*;
use orkestr_v2_contracts::ledger::{GoalPage, LedgerSystemLimits, LedgerSystemLimitsView};
use orkestr_v2_contracts::ConversationId;
use serde_json::{json, Value};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Settings {
    Goals(bool),
    Limits(LedgerSystemLimitsView),
}

#[derive(Clone, Copy)]
enum Change {
    Goals(bool),
    Limits(LedgerSystemLimits),
}

fn bounded(limits: LedgerSystemLimits) -> LedgerSystemLimits {
    // When re-enabling, retain stricter nonzero limits.
    let cap = |n: u32| if n == 0 { 3 } else { n.min(3) };
    LedgerSystemLimits {
        per_hour: cap(limits.per_hour),
        per_day: cap(limits.per_day),
        max_hops: cap(limits.max_hops.into()) as u8,
    }
}

fn goals_path(id: &ConversationId) -> String {
    format!("/api/v2/task-center/goals?conversation={id}")
}
fn limits_path(id: &ConversationId) -> String {
    format!("/api/v2/conversations/{id}/ledger/system-limits")
}

async fn read(id: &ConversationId, goals: bool) -> Result<Settings, transport::Failure> {
    if goals {
        let page = task_center_client::get::<GoalPage>(&goals_path(id)).await?;
        Ok(Settings::Goals(page.goals_enabled))
    } else {
        task_center_client::get(&limits_path(id))
            .await
            .map(Settings::Limits)
    }
}

async fn update(
    id: &ConversationId,
    expected: Settings,
    change: Change,
    csrf: &str,
    session: u64,
    access: TaskCenterAccess,
) -> Result<Settings, transport::Failure> {
    let goals = matches!(change, Change::Goals(_));
    let before = read(id, goals).await?;
    if before != expected || !access.current(session) || csrf.is_empty() {
        return Err(
            "Settings or session changed. Refresh before making a change."
                .to_string()
                .into(),
        );
    }
    let (path, body) = match change {
        Change::Goals(enabled) => (goals_path(id), json!({"goals_enabled": enabled})),
        Change::Limits(limits) => (limits_path(id), json!({"limits": limits})),
    };
    transport::request::<Value>("PUT", &path, body, csrf, "").await?;
    let after = read(id, goals).await?;
    let verified = match (change, after) {
        (Change::Goals(enabled), Settings::Goals(actual)) => enabled == actual,
        (Change::Limits(limits), Settings::Limits(actual)) => limits == actual.limits,
        _ => false,
    };
    if !verified {
        return Err("Change unconfirmed. Refresh to see the current settings."
            .to_string()
            .into());
    }
    Ok(after)
}

#[component]
pub fn BackgroundWorkSettings(
    conversation: ConversationId,
    csrf: String,
    #[props(default)] goals: bool,
) -> Element {
    let mut access = use_context::<TaskCenterAccess>();
    let mut open = use_signal(|| false);
    let mut busy = use_signal(|| false);
    let mut current = use_signal(|| None::<Settings>);
    let mut error = use_signal(|| None::<String>);
    let target = conversation.clone();
    let submit = use_callback(move |change: Option<Change>| {
        if busy() {
            return;
        }
        let prior = current();
        let id = target.clone();
        let session = access.session();
        let csrf = csrf.clone();
        error.set(None);
        busy.set(true);
        spawn(async move {
            let result = match (change, prior) {
                (Some(edit), Some(before)) => {
                    update(&id, before, edit, &csrf, session, access).await
                }
                _ => read(&id, goals).await,
            };
            if !access.current(session) {
                return;
            }
            busy.set(false);
            if change.is_some() {
                access.revision += 1;
            }
            match result {
                Ok(data) => current.set(Some(data)),
                Err(failure) => {
                    current.set(None);
                    error.set(access.read_error(failure));
                }
            }
        });
    });
    let off = LedgerSystemLimits {
        per_hour: 0,
        per_day: 0,
        max_hops: 0,
    };
    rsx! {
        section { class: if goals { "background-goal-settings" } else { "background-work-settings" },
            "aria-label": if goals { "Goal tracking settings" } else { "Background work settings" },
            button { r#type: "button", "aria-expanded": open(), disabled: busy(),
                onclick: move |_| {
                    open.toggle();
                    if open() {
                        current.set(None);
                        submit.call(None);
                    }
                }, if goals { "Goal tracking" } else { "Background work" }
            }
            if open() {
                if busy() { p { role: "status", "Checking settings…" } }
                if let Some(message) = error() { p { role: "alert", "{message}" } }
                if let Some(Settings::Goals(enabled)) = current() {
                    div { role: "status",
                        if enabled { "Goal tracking on" } else { "Goal tracking off" }
                    }
                    p { "Goal tracking lets the agent update thread goals and is required to enable continuous work." }
                    button { r#type: "button", disabled: busy(), "data-goal-updates": "true",
                        onclick: move |_| submit.call(Some(Change::Goals(!enabled))),
                        if enabled { "Disable goal tracking" } else { "Enable goal tracking" }
                    }
                    crate::background_work_policy::ContinuousPolicies { conversation: conversation.clone(), enabled }
                    crate::ledger_controller::LedgerFeedback { thread: Some(conversation.to_string()) }
                }
                if let Some(Settings::Limits(LedgerSystemLimitsView { limits, .. })) = current() {
                    if limits.disabled() {
                        {
                            let cap = bounded(limits);
                            rsx! {
                                p { role: "status", "Automatic follow-ups off" }
                                button { r#type: "button", disabled: busy(), "data-follow-ups": "true",
                                    onclick: move |_| submit.call(Some(Change::Limits(cap))),
                                    "Allow up to {cap.per_hour} per hour, {cap.per_day} per day, {cap.max_hops} in a row"
                                }
                            }
                        }
                    } else {
                        p { role: "status",
                            "Automatic follow-ups on · {limits.per_hour} per hour, {limits.per_day} per day, {limits.max_hops} in a row"
                        }
                        button { r#type: "button", disabled: busy(), "data-follow-ups": "true",
                            onclick: move |_| submit.call(Some(Change::Limits(off))), "Disable automatic follow-ups"
                        }
                    }
                }
                button { r#type: "button", disabled: busy(), onclick: move |_| submit.call(None), "Refresh settings" }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn reenable_preserves_stricter_limits_and_caps_blank_or_higher_limits() {
        for (old, expected) in [
            ((0, 0, 0), (3, 3, 3)),
            ((1, 0, 2), (1, 3, 2)),
            ((0, 1, 5), (3, 1, 3)),
        ] {
            let cap = bounded(LedgerSystemLimits {
                per_hour: old.0,
                per_day: old.1,
                max_hops: old.2,
            });
            assert!(cap.is_valid() && !cap.disabled());
            assert_eq!((cap.per_hour, cap.per_day, cap.max_hops), expected);
        }
    }
}
