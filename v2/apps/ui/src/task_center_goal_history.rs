use crate::{task_center_client, task_center_controller::TaskCenterAccess};
use dioxus::prelude::*;
use orkestr_v2_contracts::{
    ledger::{LedgerActor, LedgerGoalId},
    task_center::GoalHistoryPage,
};
use orkestr_v2_ui::ledger;

#[component]
pub fn GoalHistory(id: LedgerGoalId) -> Element {
    let access = use_context::<TaskCenterAccess>();
    let mut history = use_signal(|| None::<GoalHistoryPage>);
    let mut error = use_signal(|| None::<String>);
    let mut loading = use_signal(|| true);
    let mut requested = use_signal(|| 0u64);
    let _load = use_resource(move || {
        let _ = requested();
        let before = history.peek().as_ref().and_then(|page| page.next_before);
        let path = match before {
            Some(sequence) => format!("/api/v2/task-center/goals/{id}/history?before={sequence}"),
            None => format!("/api/v2/task-center/goals/{id}/history"),
        };
        let session = access.session();
        async move {
            loading.set(true);
            error.set(None);
            let result = task_center_client::get::<GoalHistoryPage>(&path).await;
            if !access.current(session) {
                return;
            }
            loading.set(false);
            match result {
                Ok(page) => {
                    let mut shown = history.write();
                    if let Some(current) = shown.as_mut() {
                        current.events.extend(page.events);
                        current.next_before = page.next_before;
                    } else {
                        *shown = Some(page);
                    }
                }
                Err(failure) => error.set(access.read_error(failure)),
            }
        }
    });
    let now = (access.ledger.clock)();
    rsx! {
        section { "aria-label": "Goal history",
            h4 { "History" }
            if let Some(page) = history.read().as_ref() {
                if page.events.is_empty() {
                    p { "No changes recorded." }
                }
                ul {
                    for event in &page.events {
                        li { key: "{event.sequence}",
                            "{event_label(&event.event)} · "
                            if event.actor == LedgerActor::Owner { "owner" } else { "thread" }
                            " · {ledger::ago(now, event.occurred_ms)}"
                        }
                    }
                }
                if page.next_before.is_some() && error.read().is_none() {
                    button { r#type: "button", disabled: loading(), onclick: move |_| requested += 1, "Load earlier changes" }
                }
            }
            if loading() {
                p { role: "status", "Loading history…" }
            }
            if let Some(message) = error() {
                p { class: "ledger-error", role: "alert", "{message}" }
                button { r#type: "button", onclick: move |_| requested += 1, "Retry history" }
            }
        }
    }
}

fn event_label(event: &str) -> &str {
    match event {
        "goal.set" => "Goal set",
        "goal.reordered" => "Priority changed",
        "goal.updated" => "Goal updated",
        "goal.proposed" => "Objective proposed",
        "goal.approved" => "Objective approved",
        "goal.declined" => "Objective declined",
        "goal.completed_event" => "Run completed",
        "goal.failed_event" => "Run failed",
        _ => "Goal change",
    }
}
