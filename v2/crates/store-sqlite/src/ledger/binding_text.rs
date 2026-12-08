//! Reading an owner message for reply binding (`binding.rs`): the owner's
//! own words, the request references they name, and the exact answer forms a
//! message can carry without interpretation. Anything outside these forms is
//! no answer; the binder records it as ambiguous and never guesses.
use super::*;

/// Distinct references read from one message: naming more is never one answer.
pub(super) const REFS_MAX: usize = 16;

/// Approval keywords (folded: lowercase, dotless `ı` as `i`).
const APPROVE: [&str; 9] = [
    "approve",
    "approved",
    "yes",
    "ok",
    "ja",
    "genehmigt",
    "onay",
    "onayliyorum",
    "evet",
];
const DECLINE: [&str; 8] = [
    "decline",
    "declined",
    "no",
    "reject",
    "nein",
    "abgelehnt",
    "hayir",
    "ret",
];
/// Punctuation outside ASCII allowed around an approval keyword.
const PUNCTUATION: [char; 12] = ['–', '—', '…', '“', '”', '„', '‘', '’', '«', '»', '¡', '¿'];

/// The owner's own words: the text after the relay's leading marker lines
/// (one-line `[...]` paragraphs such as `[WhatsApp: ...]` or `[Replying to
/// ...]`, whose quoted excerpt is not the owner's).
pub(super) fn body(text: &str) -> &str {
    let mut rest = text;
    loop {
        let (paragraph, tail) = rest.split_once("\n\n").unwrap_or((rest, ""));
        let line = paragraph.trim();
        if !(line.starts_with('[') && line.ends_with(']') && !line.contains('\n')) {
            return rest;
        }
        rest = tail;
    }
}

/// Distinct request numbers named as whole `R-n` words (case-insensitive),
/// in order; at most one more than `REFS_MAX`.
pub(super) fn request_numbers(text: &str) -> Vec<i64> {
    let mut numbers = Vec::new();
    for word in text.split(|ch: char| !(ch.is_ascii_alphanumeric() || ch == '-')) {
        if let Some(number) = parse_request_ref(word) {
            if !numbers.contains(&number) {
                numbers.push(number);
                if numbers.len() > REFS_MAX {
                    break;
                }
            }
        }
    }
    numbers
}

/// `text` without a leading reference to request `number` (optionally in
/// brackets) and the separators after it; otherwise `text` unchanged.
pub(super) fn after_leading_ref(text: &str, number: i64) -> &str {
    let start = text.trim_start().trim_start_matches(['(', '[', '#']);
    let end = start
        .find(|ch: char| !(ch.is_ascii_alphanumeric() || ch == '-'))
        .unwrap_or(start.len());
    if parse_request_ref(&start[..end]) != Some(number) {
        return text;
    }
    start[end..].trim_start_matches(|ch: char| {
        ch.is_whitespace()
            || matches!(
                ch,
                ':' | ',' | ';' | '.' | '-' | '–' | '—' | ')' | ']' | '>' | '='
            )
    })
}

/// The option an answer names exactly: one option's key or label, or
/// `option <key>` (case-insensitive, ignoring spacing and a final `.`/`!`).
/// Anything else, or several options, is no choice.
pub(super) fn chosen(answer: &str, options: &[RequestOption]) -> Option<String> {
    fn norm(value: &str) -> String {
        let words: Vec<&str> = value
            .trim()
            .trim_end_matches(['.', '!'])
            .split_whitespace()
            .collect();
        words.join(" ").to_lowercase()
    }
    let said = norm(answer);
    let named: Vec<&RequestOption> = options
        .iter()
        .filter(|option| {
            let key = norm(&option.key);
            said == key || said == norm(&option.label) || said == format!("option {key}")
        })
        .collect();
    match named[..] {
        [option] if !said.is_empty() => Some(option.key.clone()),
        _ => None,
    }
}

/// The explicit approval form `R-<n> approve` / `R-<n> decline`: only the
/// request's own reference (optional here when the quoted card names it),
/// keywords of one kind, and punctuation. Both kinds, neither, another
/// reference or any other word or symbol is no decision.
pub(super) fn approval_decision(text: &str, number: i64) -> Option<ApprovalDecision> {
    let word_char = |ch: char| ch.is_alphanumeric() || ch == '-';
    if !text.chars().all(|ch| {
        word_char(ch)
            || ch.is_whitespace()
            || ch.is_ascii_punctuation()
            || PUNCTUATION.contains(&ch)
    }) {
        return None;
    }
    let (mut approve, mut decline) = (false, false);
    for word in text.split(|ch: char| !word_char(ch)) {
        let word = word.trim_matches('-');
        if word.is_empty() {
            continue;
        }
        if let Some(named) = parse_request_ref(word) {
            if named != number {
                return None;
            }
            continue;
        }
        let folded: String = word
            .to_lowercase()
            .chars()
            .filter(|ch| *ch != '\u{307}')
            .map(|ch| if ch == 'ı' { 'i' } else { ch })
            .collect();
        if APPROVE.contains(&folded.as_str()) {
            approve = true;
        } else if DECLINE.contains(&folded.as_str()) {
            decline = true;
        } else {
            return None;
        }
    }
    match (approve, decline) {
        (true, false) => Some(ApprovalDecision::Approve),
        (false, true) => Some(ApprovalDecision::Decline),
        _ => None,
    }
}
