use dioxus::prelude::*;
use orkestr_v2_contracts::{AcceptedResult, ReplyTo};
use orkestr_v2_ui::{
    accepted_payloads::Answer,
    chat_timeline::{self, Row},
};
use std::collections::{BTreeMap, BTreeSet};

pub fn anchor(id: &str) -> String {
    format!("transcript-message-{id}")
}

/// Only rows with visible text can serve as quote targets.
pub fn loaded_targets(
    rows: &[Row],
    silent: &BTreeSet<i64>,
    answers: &BTreeMap<i64, Answer>,
    updates: &BTreeMap<i64, Answer>,
) -> BTreeMap<String, String> {
    let visible_text = |answer: Option<&Answer>| matches!(answer, Some(Answer::Read(Some(text))) if !orkestr_v2_ui::payload::silent_assistant_reply(text));
    let visible = rows
        .iter()
        .filter(|row| row.is_replyable() && !row.is_silenced(silent))
        .filter(|row| match row {
            Row::Reply(row) => visible_text(answers.get(&row.acceptance_sequence)),
            Row::Update(row) => visible_text(updates.get(&row.sequence)),
            _ => true,
        });
    let mut targets = BTreeMap::new();
    for row in visible {
        let id = row.quote_id();
        // A quoted update can become the final answer while the owner replies.
        // Its payload still identifies the same text under the final row.
        if let Row::Reply(AcceptedResult {
            payload_id: Some(payload),
            ..
        }) = row
        {
            targets.insert(payload.to_string(), id.clone());
        }
        targets.insert(id.clone(), id);
    }
    targets
}

#[component]
pub fn TranscriptQuote(quote: ReplyTo, #[props(default)] target: Option<String>) -> Element {
    let available = target.is_some();
    let label = chat_timeline::quote_label(&quote);
    let snippet = chat_timeline::clip(&quote.text, chat_timeline::REPLY_SNIPPET_MAX);
    rsx! {
        blockquote { class: "reply-quote transcript-quote", "data-reply-quote": "true", "data-reply-unavailable": "{!available}",
            if let Some(target) = target {
                button { r#type: "button", class: "quote-jump", "aria-label": "Go to quoted message", "aria-description": "{label}. {snippet}",
                    onclick: move |_| {
                        let id = serde_json::json!(anchor(&target));
                        let _ = document::eval(&format!("const row = document.getElementById({id}); if (row) {{ row.focus({{preventScroll: true}}); row.scrollIntoView({{block: 'center', inline: 'nearest'}}); }} return null;"));
                    },
                    cite { "{label}" }
                    span { class: "quote-snippet", "{snippet}" }
                }
            } else {
                cite { "Message not available" }
            }
        }
    }
}
