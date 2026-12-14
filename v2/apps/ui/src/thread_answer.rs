//! Explicit answer intent in the conversation's single message composer.
//! Ordinary discussion never enters this mode and cannot satisfy a request.
use crate::session_scope::SessionScope;
use orkestr_v2_contracts::ledger::{
    LedgerRequest, QuestionAnchor, RequestDelivery, RequestKind, RequestSourceKind, RequestState,
    RequestThreadContext,
};

/// Canonical posts and updates have their own retained text; only accepted
/// result sources (or legacy in-reply requests) need an acceptance anchor.
pub fn source_available(value: &RequestThreadContext) -> bool {
    if value.item.request.requires_historical_question_anchor()
        && value.item.question_anchor.is_none()
    {
        return false;
    }
    match value.source.as_ref() {
        Some(source) => {
            source.request_revision == value.item.request.revision
                && value.source_text.is_some()
                && (source.reference.kind != RequestSourceKind::Result
                    || value.item.question_anchor.is_some())
        }
        None => {
            value.item.request.delivery != RequestDelivery::InReply
                || value.item.question_anchor.is_some()
        }
    }
}

#[derive(Clone, PartialEq)]
pub struct ThreadAnswer {
    pub request: LedgerRequest,
    pub source: Option<QuestionAnchor>,
    pub seen_revision: i64,
    pub generation: u64,
    pub source_available: bool,
}

impl ThreadAnswer {
    pub fn new(request: LedgerRequest, generation: u64, source: Option<QuestionAnchor>) -> Self {
        Self {
            seen_revision: request.revision,
            request,
            source,
            generation,
            source_available: true,
        }
    }

    pub fn belongs_to(&self, conversation: &str, scope: &SessionScope) -> bool {
        scope.is_current(self.generation)
            && self.request.conversation_id.to_string() == conversation
    }

    /// A refresh may strengthen an unanchored answer, but never silently
    /// remove or replace the accepted-message identity the owner opened.
    pub fn refresh(
        &mut self,
        request: LedgerRequest,
        source: Option<QuestionAnchor>,
        available: bool,
    ) {
        if self.request.id != request.id || self.request.conversation_id != request.conversation_id
        {
            self.source_available = false;
            return;
        }
        let changed = self
            .source
            .as_ref()
            .is_some_and(|pinned| Some(pinned) != source.as_ref());
        self.request = request;
        self.source_available = available && !changed;
        if !changed {
            self.source = source;
        }
    }

    pub fn blocked(&self, now: i64) -> Option<&'static str> {
        if !self.source_available
            || (self.request.requires_historical_question_anchor() && self.source.is_none())
        {
            Some("The request context is unavailable. Reopen it before sending an answer.")
        } else if self.request.revision != self.seen_revision {
            Some("This request changed. Read the updated question and confirm it above. Your draft is kept.")
        } else if self.request.state != RequestState::Open {
            Some("This request is no longer waiting for an answer. You can continue discussing it.")
        } else if self.request.expires_ms.is_some_and(|time| time <= now) {
            Some("This request has expired. You can continue discussing it.")
        } else if matches!(
            self.request.kind,
            RequestKind::Approval | RequestKind::Choice
        ) {
            Some("Use the explicit decision controls in this thread for this request.")
        } else {
            None
        }
    }
}

#[cfg(test)]
#[path = "thread_answer_tests.rs"]
mod tests;
