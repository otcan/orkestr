use dioxus::prelude::*;
use orkestr_v2_ui::{
    composer_attachments::Attached, outbox::Outbox, session_scope::SessionScope, Draft,
};
use std::collections::BTreeMap;

/// Owner composer of a native conversation. Send never waits: each message
/// goes to the outbox (its own key, its own state in the timeline) and the
/// composer is free for the next one at once. A message sent while a turn
/// runs joins that turn as a follow-up input.
///
/// `children` are the conversation's context actions (the folder chip,
/// ORK-809), shown beside Attach and Paste text.
#[component]
pub fn Composer(
    id: String,
    csrf: String,
    session_scope: Signal<SessionScope>,
    mut drafts: Signal<BTreeMap<String, Draft>>,
    onexpired: EventHandler<()>,
    children: Element,
) -> Element {
    let _ = onexpired;
    let owner = session_scope.read().generation();
    let outbox = use_context::<Signal<Outbox>>();
    let status = use_signal(String::new);
    let preparing = use_signal(|| false);
    let send_csrf = csrf.clone();
    let attached = use_signal(Vec::<Attached>::new);
    let text = drafts
        .read()
        .get(&id)
        .map(|d| d.text.clone())
        .unwrap_or_default();
    let input_id = id.clone();
    let attach_id = id.clone();
    let preview_id = id.clone();
    let escape_id = id.clone();
    rsx! {
        crate::outbox_view::ReplyPreview { draft_key: preview_id, composer: "composer" }
        form { class: "message-composer", onkeydown: move |event| {
            if event.key() == Key::Escape && session_scope.read().is_current(owner)
                && drafts.write().get_mut(&escape_id).and_then(|draft| draft.quote.take()).is_some()
            {
                event.stop_propagation();
            }
        }, onsubmit: move |event| {
            event.prevent_default();
            if !session_scope.read().is_current(owner) { return; }
            crate::oversized_composer::submit(id.clone(), send_csrf.clone(), session_scope, preparing, drafts, attached, outbox, status);
        },
            label { r#for: "composer", "Message" }
            textarea { id: "composer", disabled: preparing(), rows: 3, value: "{text}", "aria-describedby": "composer-help",
                oninput: move |event| { if session_scope.read().is_current(owner) { drafts.write().entry(input_id.clone()).or_default().edit(event.value()); } }
            }
            div { class: "composer-actions",
                crate::composer_tools::AttachTools { target: crate::composer_tools::AttachTarget::Native(attach_id.clone()), csrf: csrf.clone(), attached, disabled: preparing() }
                div { class: "composer-context", role: "group", "aria-label": "Your folder", {children} }
            }
            crate::composer_tools::EnterSend { id: "composer" }
            p { id: "composer-help", "Enter sends · Shift+Enter adds a new line. You can keep sending; each message shows its own state." }
            button { r#type: "submit", disabled: preparing(), if preparing() { "Preparing attachment…" } else { "Send" } }
            if !status().is_empty() { p { class: "composer-notice", role: "status", "{status}" } }
        }
    }
}
