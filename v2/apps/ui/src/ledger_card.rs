//! One "Needs you" card: the request and the answer form for its kind.
use crate::ledger_controller::LedgerState;
use dioxus::prelude::*;
use orkestr_v2_contracts::ledger::{
    ApprovalDecision, LedgerTaskId, NeedsYouRequest, QuestionAnchor, RequestDelivery, RequestKind,
    RequestState,
};
use orkestr_v2_ui::{
    ledger,
    route::{Route, Tab},
};

#[component]
pub fn AnchoredRequestControls(
    conversation: String,
    anchor: QuestionAnchor,
    source_text: String,
) -> Element {
    let ledger = use_context::<LedgerState>();
    let now = (ledger.clock)();
    if !ledger.requests.read_error.read().is_empty() {
        return rsx! {};
    }
    let snapshot = ledger.requests.snapshot.read();
    let cards: Vec<_> = snapshot
        .as_ref()
        .into_iter()
        .flat_map(|list| list.anchored_requests(&conversation, &anchor, &source_text, now))
        .cloned()
        .collect();
    if cards.is_empty() {
        return rsx! {};
    }
    rsx! {
        ul { class: "ledger-cards anchored-request-controls", "aria-label": "Requests for this reply",
            for item in cards {
                NeedsYouCard { key: "{item.request.id}", item, at_source: true }
            }
        }
    }
}

#[component]
pub fn NeedsYouCard(item: NeedsYouRequest, #[props(default)] at_source: bool) -> Element {
    let ledger = use_context::<LedgerState>();
    let request = item.request.clone();
    let historical = request.requires_historical_question_anchor();
    let goal_proposal = item.goal_review.is_some();
    let now = (ledger.clock)();
    let expired = request.expires_ms.is_some_and(|expires| expires <= now);
    let incomplete = request.question.trim().is_empty()
        || (request.kind == RequestKind::Approval
            && request
                .action
                .as_ref()
                .is_none_or(|action| action.summary.trim().is_empty()));
    let busy = ledger.busy.read().contains(&request.id.to_string());
    let mut text = use_signal(String::new);
    let mut note = use_signal(String::new);
    // The revision the owner has read; a poll that brings a newer one asks
    // him to look again before anything is sent (the draft is kept).
    let mut seen = use_hook(|| Signal::new(item.request.revision));
    let changed = request.revision != seen();
    let submit = {
        let request = request.clone();
        let source = if at_source {
            item.question_anchor.clone()
        } else {
            None
        };
        use_callback(move |response| {
            if busy
                || incomplete
                || ((at_source || historical) && source.is_none())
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
    let original_available = item.question_anchor.is_some();
    let thread = match item.question_anchor {
        Some(anchor) => Route::ConversationQuestion { id, anchor },
        None => Route::Conversation { id, tab: Tab::Chat },
    };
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
            if !at_source { a { href: thread.hash(), "Open in thread" } }
            if checking {
                p { class: "ledger-status", role: "status", "Your answer is recorded and is being checked." }
            } else if expired {
                p { class: "ledger-status", role: "status", "This request has expired." }
            } else if incomplete {
                p { class: "ledger-error", role: "alert", "Decision details unavailable." }
            } else if historical && !at_source {
                p { class: "ledger-status",
                    if original_available { "Answer at the original question in this thread." }
                    else { "The original question is unavailable." }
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
                form { class: "ledger-answer", onsubmit: move |e| {
                    e.prevent_default();
                    if let Some(r) = ledger::text_response(&text.peek()) { submit.call(r) }
                },
                    label { class: "ledger-label", "Your answer"
                        textarea { rows: "3", value: "{text}", oninput: move |e| text.set(e.value()) }
                    }
                    div { class: "ledger-actions",
                        button { r#type: "submit", disabled: busy || changed || ledger::text_response(&text()).is_none(), "Send" }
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
