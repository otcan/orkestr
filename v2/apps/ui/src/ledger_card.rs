//! One "Needs you" card: the request and the answer form for its kind.
use crate::ledger_post::Send;
use dioxus::prelude::*;
use orkestr_v2_contracts::ledger::{ApprovalDecision, NeedsYouItem, RequestKind, RequestState};
use orkestr_v2_ui::ledger;

#[component]
pub fn NeedsYouCard(item: NeedsYouItem, busy: bool, onsend: EventHandler<Send>) -> Element {
    let request = item.request.clone();
    let mut text = use_signal(String::new);
    let mut note = use_signal(String::new);
    // The revision the owner has read; a poll that brings a newer one asks
    // him to look again before anything is sent (the draft is kept).
    let mut seen = use_hook(|| Signal::new(item.request.revision));
    let changed = request.revision != seen();
    let submit = {
        let request = request.clone();
        use_callback(move |response| {
            if busy || request.revision != *seen.peek() {
                return;
            }
            let command = ledger::respond_command(&request, response);
            onsend.call((request.id.to_string(), request.short_ref.clone(), command));
        })
    };
    let heading = match (&item.task_short_ref, &item.task_title) {
        (Some(r), Some(t)) => format!("{r} {t}"),
        (None, Some(t)) => t.clone(),
        (Some(r), None) => r.clone(),
        (None, None) => "Thread request".to_owned(),
    };
    let conversation = item
        .conversation_title
        .clone()
        .filter(|t| !t.trim().is_empty())
        .unwrap_or_else(|| "Untitled conversation".into());
    let kind = ledger::kind_label(request.kind);
    let checking = request.state == RequestState::ResponseReceived;
    let action = request.action.clone();
    let request_for_approval = request.clone();
    rsx! {
        li { class: "ledger-card", "data-request": "{request.short_ref}",
            h3 { class: "ledger-card-title", "{heading}" }
            p { class: "ledger-meta", "{conversation} · {request.short_ref} · {kind} · {ledger::waiting_text(item.waiting_ms)}" }
            p { class: "ledger-question", "{request.question}" }
            if let Some(context) = request.context.as_deref() {
                p { class: "ledger-context", "{context}" }
            }
            if let Some(recommended) = request.recommended.as_deref() {
                p { class: "ledger-recommended", strong { "Recommended: " } "{recommended}" }
            }
            p { class: "ledger-after", "After your answer: {request.after_answer}" }
            if checking {
                p { class: "ledger-status", role: "status", "Your answer is recorded and is being checked." }
            } else if request.kind == RequestKind::Choice {
                div { class: "ledger-answer", role: "group", "aria-label": "Options for {request.short_ref}",
                    label { class: "ledger-label", "Note (optional)"
                        input { r#type: "text", value: "{note}", maxlength: "120", oninput: move |e| note.set(e.value()) }
                    }
                    div { class: "ledger-actions",
                        for option in request.options.iter() {
                            button { key: "{option.key}", r#type: "button", disabled: busy || changed,
                                onclick: {
                                    let key = option.key.clone();
                                    move |_| submit.call(ledger::choice_response(&key, &note.peek()))
                                },
                                "{option.label}"
                            }
                        }
                    }
                }
            } else if request.kind == RequestKind::Approval {
                div { class: "ledger-answer", role: "group", "aria-label": "Approval for {request.short_ref}",
                    if let Some(action) = action.as_ref() {
                        p { class: "ledger-action", strong { "Action: " } "{action.summary}" }
                    } else {
                        p { class: "ledger-status", "This approval has no action to show, so it cannot be answered here." }
                    }
                    label { class: "ledger-label", "Note (optional)"
                        input { r#type: "text", value: "{note}", maxlength: "120", oninput: move |e| note.set(e.value()) }
                    }
                    if action.is_some() {
                        div { class: "ledger-actions",
                            button { r#type: "button", disabled: busy || changed,
                                onclick: {
                                    let request = request_for_approval.clone();
                                    move |_| if let Some(r) = ledger::approval_response(&request, ApprovalDecision::Approve, &note.peek()) { submit.call(r) }
                                },
                                "Approve"
                            }
                            button { r#type: "button", disabled: busy || changed,
                                onclick: {
                                    let request = request_for_approval.clone();
                                    move |_| if let Some(r) = ledger::approval_response(&request, ApprovalDecision::Decline, &note.peek()) { submit.call(r) }
                                },
                                "Decline"
                            }
                        }
                    }
                }
            } else {
                form { class: "ledger-answer", onsubmit: move |e| {
                    e.prevent_default();
                    if let Some(r) = ledger::text_response(&text.peek()) { submit.call(r) }
                },
                    label { class: "ledger-label", "Your answer"
                        textarea { rows: "3", value: "{text}", oninput: move |e| text.set(e.value()) }
                    }
                    div { class: "ledger-actions",
                        button { r#type: "submit", disabled: busy || changed || ledger::text_response(&text()).is_none(), "Send answer" }
                    }
                }
            }
            if changed {
                div { class: "ledger-error", role: "alert",
                    p { "This request changed while you were looking at it. Read it again before you answer; your draft is kept." }
                    button { r#type: "button", onclick: move |_| seen.set(request.revision), "I have read the changed request" }
                }
            }
        }
    }
}
