use crate::transport;
use dioxus::prelude::*;
use orkestr_v2_contracts::task_center::{
    EnrollmentPlanAction, EnrollmentPlanRequest, EnrollmentPlanResponse, EnrollmentPolicy,
    EnrollmentPolicyUpdate, FooterMode,
};
use orkestr_v2_ui::{route::Route, session_scope::SessionScope};
use serde_json::{json, Value};

const PLAN: &str = "/api/v2/task-center/enrollment-plan";

#[component]
pub fn Coverage(
    csrf: String,
    session_scope: Signal<SessionScope>,
    onexpired: EventHandler<()>,
) -> Element {
    let owner = session_scope.read().generation();
    let mut wave_input = use_signal(String::new);
    let mut requested = use_signal(|| (None::<u32>, 0_u64));
    let mut plan = use_signal(|| None::<EnrollmentPlanResponse>);
    let mut status = use_signal(String::new);
    let mut busy = use_signal(|| true);

    use_resource(move || {
        let (wave, _) = requested();
        let csrf = csrf.clone();
        async move {
            let input = EnrollmentPlanRequest {
                wave,
                ..Default::default()
            };
            let result =
                transport::request::<EnrollmentPlanResponse>("POST", PLAN, json!(input), &csrf, "")
                    .await;
            if !session_scope.peek().is_current(owner) {
                return;
            }
            busy.set(false);
            match result {
                Ok(preview) => plan.set(Some(preview)),
                Err(error) if error.status == 401 => onexpired.call(()),
                Err(error) => status.set(error.message),
            }
        }
    });
    let preview = plan.read();
    rsx! {
        section { class: "ledger-page", "aria-label": "Task Center coverage",
            a { href: Route::Ledger.hash(), "Task Center" }
            h2 { "Coverage" }
            form { onsubmit: move |event| {
                event.prevent_default();
                if busy() { return; }
                let wave = if wave_input().is_empty() {
                    None
                } else {
                    match wave_input().parse::<u32>() {
                        Ok(wave) => Some(wave),
                        Err(_) => {
                            status.set("Enter a whole wave number from 0 to 4294967295.".into());
                            return;
                        }
                    }
                };
                let revision = requested.peek().1 + 1;
                status.set(String::new());
                plan.set(None);
                busy.set(true);
                requested.set((wave, revision));
            },
                label { "Wave", input {
                    r#type: "number", min: "0", step: "1", max: "4294967295",
                    value: "{wave_input}", oninput: move |event| wave_input.set(event.value())
                } }
                button { r#type: "submit", disabled: busy(), "Preview plan" }
            }
            if busy() {
                p { role: "status", "Loading coverage…" }
            }
            if !status().is_empty() {
                p { role: "alert", class: "ledger-error", "{status}" }
            }
            if let Some(preview) = preview.as_ref() {
                p { "{preview.coverage.enrolled} enrolled · {preview.coverage.pending} pending · {preview.coverage.excluded} excluded" }
                if preview.truncated {
                    p { "Showing {preview.items.len()} of {preview.total} conversations." }
                }
                div { style: "overflow-x:auto",
                  table {
                    caption { "Enrollment plan preview" }
                    thead {
                        tr { th { "Conversation" } th { "Wave" } th { "Action" } th { "Reason" } }
                    }
                    tbody {
                        for row in &preview.items {
                            tr { key: "{row.conversation.id}",
                                td { {row.conversation.title.clone().unwrap_or_else(|| row.conversation.id.to_string())} }
                                td { {row.wave.map_or_else(|| "—".into(), |wave| wave.to_string())} }
                                td { if row.action == EnrollmentPlanAction::Enroll { "Enroll" } else { "Skip" } }
                                td { "{row.reason}" }
                            }
                        }
                    }
                  }
                }
            }
        }
    }
}

#[component]
pub fn Participation(
    conversation: String,
    csrf: String,
    session_scope: Signal<SessionScope>,
    onexpired: EventHandler<()>,
) -> Element {
    let owner = session_scope.read().generation();
    let mut policy = use_signal(|| None::<EnrollmentPolicy>);
    let mut status = use_signal(String::new);
    let mut busy = use_signal(|| false);
    let path = format!("/api/v2/task-center/enrollment-policy?conversation={conversation}");
    let read_path = path.clone();
    use_resource(move || {
        let path = read_path.clone();
        async move {
            let result =
                transport::request::<EnrollmentPolicy>("GET", &path, Value::Null, "", "").await;
            if !session_scope.peek().is_current(owner) {
                return;
            }
            match result {
                Ok(value) => policy.set(Some(value)),
                Err(error) if error.status == 401 => onexpired.call(()),
                Err(error) => status.set(error.message),
            }
        }
    });
    let save = move |update: EnrollmentPolicyUpdate| {
        if busy() {
            return;
        }
        let (path, csrf) = (path.clone(), csrf.clone());
        busy.set(true);
        status.set(String::new());
        spawn(async move {
            let result =
                transport::request::<EnrollmentPolicy>("PUT", &path, json!(update), &csrf, "")
                    .await;
            if !session_scope.peek().is_current(owner) {
                return;
            }
            busy.set(false);
            match result {
                Ok(value) => policy.set(Some(value)),
                Err(error) if error.status == 401 => onexpired.call(()),
                Err(error) => status.set(error.message),
            }
        });
    };
    let value = policy.read();
    rsx! {
        section { class: "settings-form", "aria-label": "Task Center enrollment",
            h3 { "Task Center enrollment" }
            if let Some(value) = value.as_ref() {
                p { role: "status",
                    if value.opted_out { "Opted out" }
                    else if value.enrolled { "Enrolled" }
                    else { "Pending enrollment" }
                }
                label {
                    input {
                        r#type: "checkbox", checked: value.opted_out, disabled: busy(),
                        onchange: {
                            let conversation = value.conversation.clone();
                            let mut save = save.clone();
                            move |event| save(EnrollmentPolicyUpdate {
                                conversation: conversation.clone(),
                                enrolled: Some(!event.checked()),
                                footer_mode: None,
                            })
                        }
                    }
                    "Opt out of Task Center"
                }
                label {
                    input {
                        r#type: "checkbox", checked: value.footer_mode == FooterMode::Compact, disabled: busy(),
                        onchange: {
                            let conversation = value.conversation.clone();
                            let mut save = save;
                            move |event| save(EnrollmentPolicyUpdate {
                                conversation: conversation.clone(),
                                enrolled: None,
                                footer_mode: Some(if event.checked() { FooterMode::Compact } else { FooterMode::Off }),
                            })
                        }
                    }
                    "Show compact WhatsApp footer"
                }
            } else if status().is_empty() {
                p { role: "status", "Loading enrollment…" }
            }
            if !status().is_empty() {
                p { role: "alert", class: "ledger-error", "{status}" }
            }
        }
    }
}
