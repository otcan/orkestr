//! Minimal navigation cards; explicit answer controls render in the thread.
use crate::ledger_controller::LedgerState;
use dioxus::prelude::*;
use orkestr_v2_contracts::ledger::{
    ApprovalDecision, LedgerTaskId, NeedsYouRequest, QuestionAnchor, RequestDelivery, RequestKind,
    RequestState,
};
use orkestr_v2_ui::{ledger, route::Route};

/// Keep a focused original message connected to its current request. The
/// existing thread route owns the controls; this never mounts another form.
#[component]
pub fn SourceRequestLinks(conversation: String, anchor: QuestionAnchor) -> Element {
    let ledger = use_context::<LedgerState>();
    if !ledger.requests.read_error.read().is_empty() {
        return rsx! {};
    }
    let snapshot = ledger.requests.snapshot.read();
    let items: Vec<_> = snapshot
        .as_ref()
        .into_iter()
        .flat_map(|list| list.requests_at_source(&conversation, &anchor))
        .collect();
    if items.is_empty() {
        return rsx! {};
    }
    rsx! {
        nav { class: "request-source-links", "aria-label": "Requests for this message",
            for item in items {
                a { key: "{item.request.id}", class: "ledger-open-request",
                    href: Route::ConversationRequest { id: conversation.clone(), request: item.request.id.to_string() }.hash(),
                    title: "{item.request.question}", "Open {item.request.short_ref} request"
                }
            }
        }
    }
}

#[component]
pub fn NeedsYouCard(item: NeedsYouRequest) -> Element {
    let request = &item.request;
    let optional = item.is_optional_goal_review();
    let checking = request.state == RequestState::ResponseReceived;
    let incomplete = request.question.trim().is_empty()
        || (request.kind == RequestKind::Approval
            && request
                .action
                .as_ref()
                .is_none_or(|action| action.summary.trim().is_empty()));
    let step = item
        .task_title
        .as_deref()
        .or(item.conversation_title.as_deref())
        .unwrap_or("Thread request");
    rsx! {
        li { class: "ledger-card", "data-request": "{request.short_ref}",
            p { class: "ledger-card-ref", "{request.short_ref} · "
                if checking { "Answer being checked" } else if optional { "Optional goal review" } else if request.blocking { "Needs your input" } else { "Your review" }
            }
            if incomplete {
                p { class: "ledger-error", "Decision details unavailable." }
            } else {
                h4 { class: "ledger-question", "{request.question}" }
            }
            p { class: "ledger-meta", "{step}" }
            if request.requires_historical_question_anchor() {
                p { class: "ledger-meta", "From an earlier message in this thread." }
            }
            if checking {
                p { class: "ledger-status", "Your answer is recorded and is being checked." }
            } else if request.blocking {
                p { class: "ledger-after", "Waiting for you. After your answer: {request.after_answer}" }
            } else {
                p { class: "ledger-meta", "Work can continue." }
            }
            a { class: "ledger-open-request", href: Route::ConversationRequest {
                    id: request.conversation_id.to_string(), request: request.id.to_string(),
                }.hash(), "Open in thread" }
        }
    }
}

/// Decision controls in the original conversation. Discussion uses that
/// conversation's normal composer, never an input on a global card.
#[component]
pub fn RequestControls(item: NeedsYouRequest, source_unavailable: bool) -> Element {
    let ledger = use_context::<LedgerState>();
    let request = item.request.clone();
    let historical = request.requires_historical_question_anchor();
    let goal_proposal = item.goal_review.is_some();
    let now = (ledger.clock)();
    let expired = request.expires_ms.is_some_and(|expires| expires <= now);
    let incomplete = source_unavailable
        || (historical && item.question_anchor.is_none())
        || request.question.trim().is_empty()
        || (request.kind == RequestKind::Approval
            && request
                .action
                .as_ref()
                .is_none_or(|action| action.summary.trim().is_empty()));
    let busy = ledger.busy.read().contains(&request.id.to_string());
    let mut note = use_signal(String::new);
    let mut answer_mode = ledger.thread_answer;
    // The revision the owner has read; a poll that brings a newer one asks
    // him to look again before anything is sent (the draft is kept).
    let mut seen = use_hook(|| Signal::new(item.request.revision));
    let changed = request.revision != seen();
    let submit = {
        let request = request.clone();
        let source = item.question_anchor.clone();
        use_callback(move |response| {
            if busy
                || incomplete
                || request.state != RequestState::Open
                || request
                    .expires_ms
                    .is_some_and(|expires| expires <= (ledger.clock)())
                || request.revision != *seen.peek()
            {
                return;
            }
            let command = ledger::respond_command(&request, response, source.clone());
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
        (None, None) => item
            .conversation_title
            .clone()
            .unwrap_or_else(|| "Thread request".into()),
    };
    let kind = if goal_proposal && !request.blocking {
        "Optional goal change"
    } else if goal_proposal {
        "Goal change"
    } else {
        ledger::kind_label(request.kind)
    };
    let age = ledger::ago(now, request.created_ms);
    let checking = request.state == RequestState::ResponseReceived;
    let action = request.action.clone();
    let id = request.conversation_id.to_string();
    let thread = item
        .question_anchor
        .clone()
        .map(|anchor| Route::ConversationQuestion { id, anchor });
    let request_for_approval = request.clone();
    let request_for_answer = request.clone();
    let source_for_answer = item.question_anchor.clone();
    let checkpoint_task = request.task_id.filter(|_| {
        request.kind == RequestKind::Review
            && request
                .context
                .as_deref()
                .is_none_or(|context| context.trim().is_empty())
    });
    rsx! {
        li { class: "ledger-card ledger-thread-decision", "data-request": "{request.short_ref}",
            p { class: "ledger-card-ref",
                span { class: "ledger-kind", "{kind}" }
                span { class: "ledger-meta", "{request.short_ref}" }
            }
            if !request.question.trim().is_empty() {
                h4 { class: "ledger-question", "{request.question}" }
            }
            if let Some(review) = item.goal_review.as_ref() {
                p { class: "ledger-meta",
                    if !request.blocking { "Work can continue. " }
                    if request.delivery == RequestDelivery::WebOnly { "Answer in the web app." }
                }
                p { class: "ledger-context",
                    strong { "Current objective " }
                    {review.current_objective.as_deref().unwrap_or("No accepted objective yet")}
                }
            } else {
                p { class: "ledger-meta",
                    if request.asked_by_coordinator { "Asked by coordinator · " }
                    "{heading} · {age}"
                }
            }
            if let Some(action) = action.as_ref() {
                p { class: "ledger-action", strong { "Action " } "{action.summary}" }
            }
            if let Some(expires) = request.expires_ms.filter(|_| !expired) {
                p { class: "ledger-meta",
                    "Respond by {orkestr_v2_ui::host_metrics::clock(expires, 0, true)} UTC"
                }
            }
            if let Some(task) = checkpoint_task {
                ReviewCheckpoint { key: "{task}", task }
            } else if let Some(context) = request.context.as_deref() {
                p { class: "ledger-context",
                    if goal_proposal { strong { "Proposed outcome" } " " }
                    "{context}"
                }
            }
            if let Some(recommended) = request.recommended.as_deref() {
                p { class: "ledger-recommended",
                    strong { if goal_proposal { "Proposed next step " } else { "Recommended: " } }
                    "{recommended}"
                }
            }
            if !request.asked_by_coordinator {
                p { class: "ledger-after", "After your answer: {request.after_answer}" }
            }
            if let Some(thread) = thread {
                a { class: "request-source-link", href: thread.hash(), "View original message" }
            }
            if historical {
                p { class: "ledger-meta", "Your answer is recorded against this original question." }
            }
            if checking {
                p { class: "ledger-status", role: "status", "Your answer is recorded and is being checked." }
            } else if !request.state.is_unresolved() {
                p { class: "ledger-status", role: "status", "This request is {request.state.as_str()}." }
            } else if expired {
                p { class: "ledger-status", role: "status", "This request has expired." }
            } else if incomplete {
                p { class: "ledger-error", role: "alert",
                    if historical { "The original question is unavailable." }
                    else { "Decision details unavailable." }
                }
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
                                if goal_proposal && option.key == "approve" {
                                    "Approve goal change"
                                } else if goal_proposal && option.key == "decline" {
                                    "Keep current goal"
                                } else {
                                    "{option.label}"
                                }
                            }
                        }
                    }
                }
            } else if request.kind == RequestKind::Approval {
                div { class: "ledger-answer", role: "group", "aria-label": "Approval for {request.short_ref}",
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
                button { r#type: "button", class: "request-answer-start", disabled: busy || changed,
                    onclick: move |_| {
                        answer_mode.set(Some(orkestr_v2_ui::thread_answer::ThreadAnswer::new(request_for_answer.clone(), ledger.scope.peek().generation(), source_for_answer.clone())));
                        let _ = document::eval("document.getElementById('composer')?.focus();return null;");
                    },
                    "Answer this request"
                }
            }
            if changed {
                div { class: "ledger-error", role: "alert",
                    p { "This request changed while you were looking at it. Read it again before you answer; your draft is kept." }
                    button { r#type: "button", onclick: move |_| {
                        seen.set(request.revision);
                        if let Some(mode) = answer_mode.write().as_mut().filter(|mode| mode.request.id == request.id) {
                            mode.seen_revision = request.revision;
                            // Continue the existing draft only after the owner
                            // explicitly acknowledges this request revision.
                            let _ = document::eval("document.getElementById('composer')?.focus();return null;");
                        }
                    }, "I have read the changed request" }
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
