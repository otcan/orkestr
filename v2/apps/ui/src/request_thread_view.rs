//! One request opened inside its original conversation. The normal transcript
//! and composer stay mounted; this is source context, not a second chat.
use crate::ledger_controller::LedgerState;
use dioxus::prelude::*;
use orkestr_v2_contracts::ledger::{ApprovalDecision, RequestThreadContext, ResponseValue};
use orkestr_v2_ui::route::{Route, Tab};
use orkestr_v2_ui::thread_answer::source_available;
use serde_json::Value;

#[component]
pub fn RequestInThread(conversation: String) -> Element {
    let ledger = use_context::<LedgerState>();
    let selected = ledger
        .thread_request
        .read()
        .clone()
        .filter(|(id, _)| id == &conversation);
    let Some((_, request)) = selected else {
        return rsx! {};
    };
    rsx! { RequestContext { key: "{conversation}-{request}", conversation, request } }
}

#[component]
fn RequestContext(conversation: String, request: String) -> Element {
    let ledger = use_context::<LedgerState>();
    let mut retry = use_signal(|| 0_u64);
    let reading_conversation = conversation.clone();
    let reading_request = request.clone();
    let context = use_resource(move || {
        let _ = retry();
        let _ = (ledger.write_revision)();
        let _ = ledger
            .requests
            .snapshot
            .read()
            .as_ref()
            .map(orkestr_v2_ui::ledger::NeedsYou::sequence);
        let path = format!(
            "/api/v2/conversations/{reading_conversation}/ledger/requests/{reading_request}"
        );
        let generation = ledger.scope.peek().generation();
        async move {
            let result = crate::transport::request::<RequestThreadContext>(
                "GET",
                &path,
                Value::Null,
                "",
                "",
            )
            .await;
            ledger.scope.peek().is_current(generation).then_some(result)
        }
    });
    let mut answer_mode = ledger.thread_answer;
    use_effect(move || {
        let value = context.read();
        let Some(mut mode) = answer_mode.peek().clone() else {
            return;
        };
        match value.as_ref() {
            Some(Some(Ok(value))) if value.item.request.id == mode.request.id => {
                mode.refresh(
                    value.item.request.clone(),
                    value.item.question_anchor.clone(),
                    source_available(value),
                );
            }
            Some(Some(Err(_))) => mode.source_available = false,
            _ => return,
        }
        if answer_mode.peek().as_ref() != Some(&mode) {
            answer_mode.set(Some(mode));
        }
    });
    let anchor = format!("request-context-{request}");
    let focus = anchor.clone();
    let mut focused = use_signal(|| false);
    use_effect(move || {
        let ready = context.read().is_some();
        if ready && !*focused.peek() {
            focused.set(true);
            let target = serde_json::json!(&focus);
            let source = include_str!("request_context_focus.mjs").replace("export ", "");
            let _ = document::eval(&format!(
                "{source}\nfocusRequestContext({target});return null;"
            ));
        }
    });
    rsx! {
        section { id: "{anchor}", class: "request-thread-context", tabindex: "-1", "aria-label": "Request in this conversation",
            a { href: Route::Conversation { id: conversation.clone(), tab: Tab::Chat }.hash(), "Close request context" }
            match context.read().as_ref() {
                Some(Some(Ok(value))) if value.item.request.conversation_id.to_string() == conversation && value.item.request.id.to_string() == request => rsx! {
                    h3 { "{value.item.request.short_ref} · In this conversation" }
                    if let Some(text) = &value.source_text {
                        details { open: true, class: "request-original-question",
                            summary { "Original question and context" }
                            crate::rich_text_view::RichText { text: text.clone() }
                        }
                    } else {
                        p { class: "ledger-meta", "The original message is not linked or is unavailable. The current request details are below." }
                    }
                    p { "Ask for context or changes in this conversation's Message box. Discussing a request does not approve it." }
                    button { r#type: "button", onclick: move |_| {
                        answer_mode.set(None);
                        let _ = document::eval("document.getElementById('composer')?.focus();return null;");
                    }, "Discuss in this conversation" }
                    ul { class: "ledger-cards", crate::ledger_card::RequestControls {
                        item: value.item.clone(), source_unavailable: !source_available(value),
                    } }
                    if let Some(answer) = &value.item.request.answer {
                        section { class: "request-recorded-answer", "aria-label": "Recorded answer",
                            h4 { "Your recorded answer" }
                            p { "{answer_text(&answer.value)}" }
                        }
                    }
                },
                Some(Some(Err(_))) | Some(Some(Ok(_))) => rsx! {
                    p { role: "alert", "This request is unavailable in this conversation." }
                    button { r#type: "button", onclick: move |_| retry += 1, "Retry" }
                },
                _ => rsx! { p { role: "status", "Loading the original question…" } },
            }
        }
    }
}

fn answer_text(value: &ResponseValue) -> String {
    match value {
        ResponseValue::Text { text } => text.clone(),
        ResponseValue::Choice { option, note } => with_note(format!("Selected: {option}"), note),
        ResponseValue::Approval { decision, note, .. } => with_note(
            match decision {
                ApprovalDecision::Approve => "Approved",
                ApprovalDecision::Decline => "Declined",
            }
            .into(),
            note,
        ),
    }
}

fn with_note(mut text: String, note: &Option<String>) -> String {
    if let Some(note) = note {
        text.push_str(": ");
        text.push_str(note);
    }
    text
}
