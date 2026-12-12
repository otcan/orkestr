//! Submit an explicit answer from the normal composer through the canonical
//! ledger command. A failed or uncertain send keeps both the draft and intent.
use crate::ledger_controller::LedgerState;
use dioxus::prelude::*;
use orkestr_v2_ui::{composer_attachments::Attached, ledger, session_scope::SessionScope, Draft};
use std::collections::BTreeMap;

pub fn submit(
    conversation: String,
    scope: Signal<SessionScope>,
    mut drafts: Signal<BTreeMap<String, Draft>>,
    attached: Signal<Vec<Attached>>,
    state: LedgerState,
    mut status: Signal<String>,
) {
    let Some(answer) = state.thread_answer.peek().clone() else {
        return;
    };
    if !answer.belongs_to(&conversation, &scope.peek()) {
        return;
    }
    if let Some(reason) = answer.blocked((state.clock)()) {
        status.set(reason.into());
        return;
    }
    let Some(draft) = drafts.peek().get(&conversation).cloned() else {
        return;
    };
    if !attached.peek().is_empty() || draft.quote.is_some() {
        status.set("Send attachments or a quoted reply as discussion first, then answer this request. Your draft is kept.".into());
        return;
    }
    let Some(response) = ledger::text_response(&draft.text) else {
        status.set(
            "An answer must contain 1–4000 UTF-8 bytes. Longer context can be sent as discussion."
                .into(),
        );
        return;
    };
    let key = answer.request.id.to_string();
    if state.busy.peek().contains(&key) {
        return;
    }
    let command = ledger::respond_command(&answer.request, response, answer.source.clone());
    let label = answer.request.short_ref.clone();
    let thread = conversation.clone();
    let mut mode = state.thread_answer;
    let completed: crate::ledger_post::AnswerCompletion = Box::new(move |accepted| {
        if !accepted || !scope.peek().is_current(answer.generation) {
            return;
        }
        if let Some(current) = drafts.write().get_mut(&conversation) {
            // A reply arriving later must not erase text typed after Send.
            if current.revision == draft.revision && current.text == draft.text {
                current.edit(String::new());
                current.pending = None;
            }
        }
        if mode.peek().as_ref().is_some_and(|current| {
            current.request.id == answer.request.id
                && current.seen_revision == answer.seen_revision
                && current.generation == answer.generation
        }) {
            mode.set(None);
        }
    });
    status.set(String::new());
    state
        .send_answer
        .call((thread, (key, label, command), completed));
}
