use crate::transport;
use dioxus::prelude::*;
use orkestr_v2_contracts::task_center::{EnrollmentPolicy, EnrollmentPolicyUpdate, FooterMode};
use orkestr_v2_ui::session_scope::SessionScope;
use serde_json::{json, Value};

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
