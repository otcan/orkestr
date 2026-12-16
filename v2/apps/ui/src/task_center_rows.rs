//! Shared layout helpers for the compact catch-up.
use dioxus::prelude::*;
use orkestr_v2_contracts::task_center::TaskCenterConversation;

#[component]
pub fn PageControls(
    has_more: bool,
    truncated: bool,
    loading: Signal<bool>,
    error: Signal<Option<String>>,
    more: Callback<()>,
    retry: Callback<()>,
    label: &'static str,
) -> Element {
    rsx! {
        if let Some(message) = error() {
            p { class: "ledger-error", role: "alert", "{message}" }
            button { class: "task-center-more", r#type: "button", onclick: move |_| retry.call(()), "Retry" }
        }
        if has_more {
            button { class: "task-center-more", r#type: "button", "aria-disabled": loading(),
                onclick: move |_| more.call(()), if loading() { "Loading…" } else { "{label}" } }
        } else if truncated {
            p { class: "ledger-status", "Some results could not be shown." }
        }
    }
}

pub fn conversation_title(conversation: &TaskCenterConversation) -> &str {
    conversation
        .title
        .as_deref()
        .filter(|title| !title.trim().is_empty())
        .unwrap_or("Unknown thread")
}
