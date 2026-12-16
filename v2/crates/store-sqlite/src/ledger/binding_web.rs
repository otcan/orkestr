//! Explicit answers from the authenticated original web composer. Ordinary
//! discussion stays ordinary input, including a quote or a bare "yes".
use super::*;

/// A version is mandatory. The UI's inline decision controls use the same
/// revision/digest contract through request.respond; this form also permits
/// an explicit answer in the normal conversation composer.
pub(super) fn form(text: &str) -> Option<(i64, i64, &str, &str)> {
    let (reference, rest) = text.trim().split_once(char::is_whitespace)?;
    let (reference, revision) = reference.split_once('@')?;
    let number = parse_request_ref(reference)?;
    let revision: i64 = revision.parse().ok().filter(|n| *n > 0)?;
    let (operation, value) = rest.trim().split_once(':')?;
    let operation = operation.trim();
    if !matches!(operation, "answer" | "choose" | "approve" | "decline") {
        return None;
    }
    let value = value.trim();
    valid_ledger_text(value, LEDGER_TEXT_MAX).then_some((number, revision, operation, value))
}

pub(super) fn value(
    request: &LedgerRequest,
    operation: &str,
    words: &str,
) -> Option<ResponseValue> {
    match (request.kind, operation) {
        (RequestKind::Approval, "approve" | "decline") => {
            let action = request.action.as_ref()?;
            (words == action.digest).then(|| ResponseValue::Approval {
                decision: if operation == "approve" {
                    ApprovalDecision::Approve
                } else {
                    ApprovalDecision::Decline
                },
                action_digest: action.digest.clone(),
                note: None,
            })
        }
        (RequestKind::Approval, "answer")
            if request
                .request_key
                .starts_with(CONTINUOUS_NO_PROGRESS_REQUEST) =>
        {
            Some(ResponseValue::Text {
                text: words.to_owned(),
            })
        }
        (RequestKind::Choice, "choose") => {
            super::binding_text::choice(words, &request.options, false)
                .map(|option| ResponseValue::Choice { option, note: None })
        }
        (
            RequestKind::Information
            | RequestKind::Review
            | RequestKind::Access
            | RequestKind::Direction,
            "answer",
        ) => Some(ResponseValue::Text {
            text: words.to_owned(),
        }),
        _ => None,
    }
}

/// A delivered, revision-scoped WhatsApp question already supplies the
/// reference. Information answers still require an explicit answer marker.
pub(super) fn explicit_text(words: &str) -> Option<ResponseValue> {
    let (marker, answer) = words.trim().split_once(':')?;
    marker.eq_ignore_ascii_case("answer").then_some(())?;
    super::binding_text::answer_text(answer.trim()).map(|text| ResponseValue::Text { text })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn discussion_is_never_an_explicit_answer() {
        for text in [
            "Why?",
            "R-1 Why?",
            "R-1 yes",
            "R-1 approve",
            "R-1@1 why?",
            "R-1@0 answer: yes",
            "R-1@1 answer:",
        ] {
            assert!(form(text).is_none(), "{text}");
        }
        assert_eq!(
            form("R-1@2 answer: Main street 1"),
            Some((1, 2, "answer", "Main street 1"))
        );
    }
}
