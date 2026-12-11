//! One "Needs you" card: the request and the answer form for its kind.
use crate::ledger_controller::LedgerState;
use dioxus::prelude::*;
use orkestr_v2_contracts::ledger::{
    ApprovalDecision, LedgerCommand, LedgerTaskId, NeedsYouRequest, RequestCancel, RequestKind,
    RequestState,
};
use orkestr_v2_ui::ledger;

#[component]
pub fn NeedsYouCard(item: NeedsYouRequest) -> Element {
    let ledger = use_context::<LedgerState>();
    let request = item.request.clone();
    let busy = ledger.busy.read().contains(&request.id.to_string());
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
            ledger.send.call((
                Some(request.conversation_id.to_string()),
                (request.id.to_string(), request.short_ref.clone(), command),
            ));
        })
    };
    let heading = match (&item.task_short_ref, &item.task_title) {
        (Some(r), Some(t)) => format!("{r} {t}"),
        (None, Some(t)) => t.clone(),
        (Some(r), None) => r.clone(),
        (None, None) => "Thread request".to_owned(),
    };
    let kind = ledger::kind_label(request.kind);
    let age = ledger::ago((ledger.clock)(), request.created_ms);
    let checking = request.state == RequestState::ResponseReceived;
    let action = request.action.clone();
    let request_for_approval = request.clone();
    let checkpoint_task = request.task_id.filter(|_| {
        request.kind == RequestKind::Review
            && request
                .context
                .as_deref()
                .is_none_or(|context| context.trim().is_empty())
    });
    rsx! {
        li { class: "ledger-card", "data-request": "{request.short_ref}",
            p { class: "ledger-card-ref",
                span { class: "ledger-kind", "{kind}" }
                span { class: "ledger-meta", "{request.short_ref}" }
            }
            h4 { class: "ledger-question", "{request.question}" }
            p { class: "ledger-meta",
                if request.asked_by_coordinator { "Asked by coordinator · " }
                "{heading} · {age}"
            }
            if let Some(task) = checkpoint_task {
                ReviewCheckpoint { key: "{task}", task }
            } else if let Some(context) = request.context.as_deref() {
                p { class: "ledger-context", "{context}" }
            }
            if let Some(recommended) = request.recommended.as_deref() {
                p { class: "ledger-recommended", strong { "Recommended: " } "{recommended}" }
            }
            if !request.asked_by_coordinator {
                p { class: "ledger-after", "After your answer: {request.after_answer}" }
            }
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
                        button { r#type: "submit", disabled: busy || changed || ledger::text_response(&text()).is_none(), "Send" }
                        if request.kind == RequestKind::Information && !request.blocking {
                            button { class: "ledger-clear-request", r#type: "button", disabled: busy || changed,
                                onclick: {
                                    let request = request.clone();
                                    move |_| {
                                        let key = request.id.to_string();
                                        if ledger.busy.peek().contains(&key) || request.revision != *seen.peek() {
                                            return;
                                        }
                                        ledger.send.call((
                                            Some(request.conversation_id.to_string()),
                                            (key, request.short_ref.clone(), LedgerCommand::RequestCancel(RequestCancel {
                                                request_id: request.id,
                                                reason: Some("Owner already answered in chat.".into()),
                                                expected_request_revision: Some(request.revision),
                                            })),
                                        ));
                                    }
                                },
                                "Already answered in chat"
                            }
                        }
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

// Core can mark a review ready based on the task checkpoint when the request
// itself carries no result text. Read that checkpoint through task detail.
#[component]
fn ReviewCheckpoint(task: LedgerTaskId) -> Element {
    let ledger = use_context::<LedgerState>();
    let sequence = use_memo(move || {
        ledger
            .requests
            .snapshot
            .read()
            .as_ref()
            .map(ledger::NeedsYou::sequence)
    });
    let checkpoint = use_resource(move || {
        let _ = sequence();
        let generation = ledger.scope.peek().generation();
        async move {
            let path = format!("/api/v2/ledger/tasks/{task}");
            let result = crate::task_center_client::get::<CheckpointDetail>(&path).await;
            if !ledger.scope.peek().is_current(generation) {
                return None;
            }
            result.ok().and_then(|detail| detail.task.checkpoint)
        }
    });
    rsx! {
        match checkpoint.read().as_ref() {
            Some(Some(result)) => rsx! { p { class: "ledger-context", strong { "Result " } "{result}" } },
            Some(None) => rsx! { p { class: "ledger-meta", "Result unknown." } },
            None => rsx! { p { class: "ledger-status", role: "status", "Loading review result…" } },
        }
    }
}

#[derive(serde::Deserialize)]
struct CheckpointDetail {
    task: Checkpoint,
}

#[derive(serde::Deserialize)]
struct Checkpoint {
    checkpoint: Option<String>,
}
