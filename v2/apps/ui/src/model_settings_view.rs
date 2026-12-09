use crate::transport::request;
use dioxus::prelude::*;
use orkestr_v2_contracts::ConversationSettings;
use orkestr_v2_ui::{
    model_settings::{heading_title, observed_model, RoleModel},
    session_scope::SessionScope,
};
use serde_json::Value;

/// The model the latest run reported, read once (no polling; the UI
/// never reads a second execution role). A chat without a run, or a read the
/// server refuses, has no evidence.
async fn last_model(path: String) -> Option<String> {
    request::<Value>("GET", &path, Value::Null, "", "")
        .await
        .ok()
        .and_then(|status| observed_model(&status))
}

/// The current model in the chat heading. It opens chat settings.
#[component]
pub fn HeadingModels(
    conversation: String,
    session_scope: Signal<SessionScope>,
    onopen: EventHandler<()>,
) -> Element {
    let owner = session_scope.read().generation();
    let mut label = use_signal(|| None::<(String, String)>);
    use_resource(move || {
        let base = format!("/api/v2/conversations/{conversation}");
        async move {
            let Ok(deep) = request::<ConversationSettings>(
                "GET",
                &format!("{base}/settings?include_default_model=true"),
                Value::Null,
                "",
                "",
            )
            .await
            else {
                return;
            };
            let last = if deep.model.is_none() && deep.default_model.is_none() {
                last_model(format!("{base}/execution")).await
            } else {
                None
            };
            if !session_scope.read().is_current(owner) {
                return;
            }
            let role = RoleModel::from_settings(&deep, last);
            label.set(Some((role.short(), heading_title(&role))));
        }
    });
    let Some((text, title)) = label() else {
        return rsx! {};
    };
    rsx! {
        button { class: "heading-models", r#type: "button", title: "{title}",
            onclick: move |_| onopen.call(()),
            "{text}"
        }
    }
}

/// Chat settings show the configured model and the model used by the last reply.
#[component]
pub fn ModelSummary(
    conversation: String,
    session_scope: Signal<SessionScope>,
    refresh: Signal<u32>,
    onexpired: EventHandler<()>,
) -> Element {
    let owner = session_scope.read().generation();
    let mut models = use_signal(|| None::<(ConversationSettings, Option<String>)>);
    let mut status = use_signal(String::new);
    let base = format!("/api/v2/conversations/{conversation}");
    use_resource(move || {
        let _ = refresh();
        let base = base.clone();
        async move {
            let settings = request::<ConversationSettings>(
                "GET",
                &format!("{base}/settings?include_default_model=true"),
                Value::Null,
                "",
                "",
            )
            .await;
            if !session_scope.read().is_current(owner) {
                return;
            }
            let settings = match settings {
                Ok(value) => value,
                Err(error) if error.status == 401 => {
                    onexpired.call(());
                    return;
                }
                Err(error) => {
                    status.set(format!("Model unavailable: {}", error.message));
                    return;
                }
            };
            let last = last_model(format!("{base}/execution")).await;
            if !session_scope.read().is_current(owner) {
                return;
            }
            models.set(Some((settings, last)));
        }
    });
    let Some((settings, last)) = models() else {
        return rsx! { p { class: "settings-loading", if status().is_empty() { "Loading model…" } else { "{status}" } } };
    };
    let entry = RoleModel::from_settings(&settings, last);
    let note = entry.drift();
    rsx! {
        section { class: "settings-form model-summary", "aria-label": "Model",
            h3 { "Model" }
            dl { class: "model-facts",
                div { dt { "Provider" } dd { "{entry.provider.as_str()}" } }
                div { dt { "Model" } dd { "{entry.model_text()}" } }
                div { dt { "Reasoning effort" } dd { "{entry.effort_text()}" } }
                div { dt { "Last reply" } dd { "{entry.last_text()}" } }
            }
            if let Some(note) = note {
                p { class: "field-help model-drift", "{note}" }
            }
            button { r#type: "button", class: "model-change",
                onclick: move |_| { let _ = document::eval("document.getElementById('settings-model')?.focus();return null;"); },
                "Change model"
            }
        }
    }
}
