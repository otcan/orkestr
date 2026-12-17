//! Compact answer forms backed by the adapter's delivered footer evidence.
use super::{binding_text, *};

/// The frozen answer must still be the admitted owner body. The verified
/// adapter may add one participant label after its transport headers.
pub(super) fn words_match(input: &str, answer: &str) -> bool {
    let words = binding_text::body(input).trim();
    let answer = answer.trim();
    words == answer
        || words.split_once(": ").is_some_and(|(label, body)| {
            !label.is_empty() && !label.contains(['\n', '\r']) && body == answer
        })
}

pub(super) fn form<'a>(
    evidence: &'a WhatsappLedgerReply,
    words: &'a str,
) -> Option<(&'a WhatsappLedgerItem, &'a str)> {
    let words = words.trim();
    if let Some(pasted) = pasted_card_reply(evidence, words) {
        return Some(pasted);
    }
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

/// The owner pasted the delivered footer card back and wrote the decision
/// after `-->` (`29 · Approve ... Reply 29 yes / 29 no  --> YES`). Only the
/// words after the last arrow are the answer, and the pasted part must be
/// nothing but the footer: one numbered card the footer actually offered, its
/// header and its closing line. Anything else in front of the arrow, a second
/// card, or a reference to another request is no answer.
fn pasted_card_reply<'a>(
    evidence: &'a WhatsappLedgerReply,
    words: &'a str,
) -> Option<(&'a WhatsappLedgerItem, &'a str)> {
    let (pasted, answer) = words.rsplit_once("-->")?;
    let answer = answer.trim();
    if answer.is_empty() {
        return None;
    }
    let mut cards = Vec::new();
    for line in pasted
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
    {
        if let Some((digits, _)) = line.split_once(" · ") {
            if !digits.is_empty() && digits.bytes().all(|byte| byte.is_ascii_digit()) {
                cards.push(digits.parse::<i64>().ok()?);
                continue;
            }
        }
        let line = line.trim_matches('*');
        if !(line == "—" || line.starts_with("Needs you here") || line.starts_with("All open:")) {
            return None;
        }
    }
    let [number] = cards[..] else {
        return None;
    };
    let item = evidence.items.iter().find(|item| item.number == number)?;
    no_other_refs(answer, number).map(|answer| (item, answer))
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
                return request
                    .request_key
                    .starts_with(CONTINUOUS_NO_PROGRESS_REQUEST)
                    .then(|| super::binding_web::explicit_text(answer))
                    .flatten();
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
pub(super) fn task_command(words: &str) -> Option<(WhatsappTaskCommandKind, i64)> {
    let mut words = words.split_whitespace();
    let verb = words.next()?;
    let kind = if verb.eq_ignore_ascii_case("done") {
        WhatsappTaskCommandKind::Done
    } else if verb.eq_ignore_ascii_case("drop") {
        WhatsappTaskCommandKind::Drop
    } else {
        return None;
    };
    let reference = words.next()?;
    let number: i64 = reference.get(2..)?.parse().ok()?;
    (number > 0 && reference.eq_ignore_ascii_case(&task_ref(number)) && words.next().is_none())
        .then_some((kind, number))
}
