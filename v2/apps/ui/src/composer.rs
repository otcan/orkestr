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
    let ledger = use_context::<crate::ledger_controller::LedgerState>();
    let mut answer_mode = ledger.thread_answer;
    let status = use_signal(String::new);
    let preparing = use_signal(|| false);
    let send_csrf = csrf.clone();
    let attached = use_signal(Vec::<Attached>::new);
    let answer = answer_mode
        .read()
        .clone()
        .filter(|mode| mode.belongs_to(&id, &session_scope.read()));
    let answering = answer.is_some();
    let answer_busy = answer
        .as_ref()
        .is_some_and(|mode| ledger.busy.read().contains(&mode.request.id.to_string()));
    let answer_blocked = answer
        .as_ref()
        .and_then(|mode| mode.blocked((ledger.clock)()));
    let has_context = !attached.read().is_empty()
        || drafts
            .read()
            .get(&id)
            .is_some_and(|draft| draft.quote.is_some());
    let drop_id = id.clone();
    use_drop(move || {
        if answer_mode.peek().as_ref().is_some_and(|mode| {
            mode.request.conversation_id.to_string() == drop_id && mode.generation == owner
        }) {
            answer_mode.set(None);
        }
    });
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
            if answer_mode.peek().is_some() {
                crate::composer_answer::submit(id.clone(), session_scope, drafts, attached, ledger, status);
                return;
            }
            crate::oversized_composer::submit(id.clone(), send_csrf.clone(), session_scope, preparing, drafts, attached, outbox, status);
        },
            if let Some(mode) = answer.as_ref() {
                div { class: "composer-answer-mode", role: "status",
                    strong { "Answering {mode.request.short_ref}" }
                    p { "{mode.request.question}" }
                    button { r#type: "button", class: "composer-discuss", onclick: move |_| answer_mode.set(None), "Discuss instead" }
                    if let Some(reason) = answer_blocked {
                        p { class: "ledger-error", role: "alert", "{reason}" }
                    }
                    if has_context {
                        p { class: "ledger-error", "Send attachments or a quoted reply as discussion first, then answer this request. Your draft is kept." }
                    }
                }
            }
            label { r#for: "composer", if answering { "Your answer" } else { "Message" } }
            textarea { id: "composer", disabled: preparing(), rows: 3, value: "{text}", "aria-describedby": "composer-help",
                oninput: move |event| { if session_scope.read().is_current(owner) { drafts.write().entry(input_id.clone()).or_default().edit(event.value()); } }
            }
            div { class: "composer-actions",
                crate::composer_tools::AttachTools { target: crate::composer_tools::AttachTarget::Native(attach_id.clone()), csrf: csrf.clone(), attached, disabled: preparing() || answering }
                div { class: "composer-context", role: "group", "aria-label": "Your folder", {children} }
            }
            crate::composer_tools::EnterSend { id: "composer" }
            p { id: "composer-help", if answering { "Send answer records your answer to this request. Choose Discuss instead to ask a question or suggest changes." } else { "Enter sends · Shift+Enter adds a new line. You can keep sending; each message shows its own state." } }
            button { r#type: "submit", disabled: preparing() || answer_busy || answer_blocked.is_some() || (answering && (has_context || orkestr_v2_ui::ledger::text_response(&text).is_none())), if preparing() { "Preparing attachment…" } else if answer_busy { "Sending answer…" } else if answering { "Send answer" } else { "Send" } }
            if !status().is_empty() { p { class: "composer-notice", role: "status", "{status}" } }
        }
    }
}
