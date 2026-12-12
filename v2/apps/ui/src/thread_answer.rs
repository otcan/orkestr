//! Explicit answer intent in the conversation's single message composer.
//! Ordinary discussion never enters this mode and cannot satisfy a request.
use crate::session_scope::SessionScope;
use orkestr_v2_contracts::ledger::{LedgerRequest, RequestKind, RequestState};

#[derive(Clone, PartialEq)]
pub struct ThreadAnswer {
    pub request: LedgerRequest,
    pub seen_revision: i64,
    pub generation: u64,
    pub source_available: bool,
}

impl ThreadAnswer {
    pub fn new(request: LedgerRequest, generation: u64) -> Self {
        Self {
            seen_revision: request.revision,
            request,
            generation,
            source_available: true,
        }
    }

    pub fn belongs_to(&self, conversation: &str, scope: &SessionScope) -> bool {
        scope.is_current(self.generation)
            && self.request.conversation_id.to_string() == conversation
    }

    pub fn blocked(&self, now: i64) -> Option<&'static str> {
        if !self.source_available {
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
