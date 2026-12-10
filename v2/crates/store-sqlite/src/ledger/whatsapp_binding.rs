//! Compact answer forms backed by the adapter's delivered footer evidence.
use super::{binding_text, *};

pub(super) fn form<'a>(
    evidence: &'a WhatsappLedgerReply,
    words: &'a str,
) -> Option<(&'a WhatsappLedgerItem, &'a str)> {
    let words = words.trim();
    if let Some((digits, answer)) = words.split_once(char::is_whitespace) {
        if !digits.is_empty() && digits.bytes().all(|byte| byte.is_ascii_digit()) {
            let number: i64 = digits.parse().ok()?;
            let item = evidence.items.iter().find(|item| item.number == number)?;
            return no_other_refs(answer.trim(), item.number).map(|answer| (item, answer));
        }
    }
    // A bare quoted answer supplies a reference only if that exact footer
    // offered a single action. Later closures must never disambiguate it.
    match evidence.items.as_slice() {
        [item] if evidence.quoted => no_other_refs(words, item.number).map(|answer| (item, answer)),
        _ => None,
    }
}

fn no_other_refs(answer: &str, number: i64) -> Option<&str> {
    binding_text::request_numbers(answer)
        .iter()
        .all(|named| *named == number)
        .then_some(answer)
}

pub(super) fn value(request: &LedgerRequest, answer: &str) -> Option<ResponseValue> {
    match request.kind {
        RequestKind::Approval => {
            let action = request.action.as_ref()?;
            let decision = if answer.eq_ignore_ascii_case("yes") {
                ApprovalDecision::Approve
            } else if answer.eq_ignore_ascii_case("no") {
                ApprovalDecision::Decline
            } else {
                return None;
            };
            Some(ResponseValue::Approval {
                decision,
                action_digest: action.digest.clone(),
                note: None,
            })
        }
        RequestKind::Choice => binding_text::choice(answer, &request.options, false)
            .map(|option| ResponseValue::Choice { option, note: None }),
        RequestKind::Information => {
            binding_text::answer_text(answer).map(|text| ResponseValue::Text { text })
        }
        _ => None,
    }
}

/// Task actions require the owner's exact verb and explicit task reference.
pub(super) fn task_command_matches(
    words: &str,
    kind: WhatsappTaskCommandKind,
    task_n: i64,
) -> bool {
    let verb = match kind {
        WhatsappTaskCommandKind::Done => "done",
        WhatsappTaskCommandKind::Drop => "drop",
    };
    let mut words = words.split_whitespace();
    words
        .next()
        .is_some_and(|word| word.eq_ignore_ascii_case(verb))
        && words
            .next()
            .is_some_and(|word| word.eq_ignore_ascii_case(&task_ref(task_n)))
        && words.next().is_none()
}
