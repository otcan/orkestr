//! Task Ledger contracts (docs/v2/task-ledger-architecture.md).
//!
//! A ledger task is a durable outcome that can span many agent runs; several
//! tasks may belong to one conversation (thread). A request is an input or
//! decision needed from the owner. Task lifecycle, task control, request
//! state, run links, continuation state and request delivery state are kept
//! separate: reading or delivering a message never resolves a request, and a
//! successful run never completes a task by itself.
//!
//! Every mutation is a [`LedgerCommand`] with a stable client `command_id`.
//! Repeating a command id with the same payload returns the original receipt;
//! reusing it with another payload is `ledger_command_conflict`. The actor is
//! established by authentication (owner session, agent grant, verified owner
//! message), never by a field of the command.
mod task_owner;
pub use task_owner::*;
mod brief;
mod command;
mod continuous;
mod coordinator;
mod current_work;
mod decision;
mod disposition;
mod goal;
mod orientation;
mod plan;
#[macro_use]
mod state;
mod view;
mod wait;
mod work;
mod work_contract;
mod work_dependencies;
mod work_evidence;
pub use brief::*;
pub mod whatsapp_goals;
pub use command::*;
pub use continuous::*;
pub use coordinator::*;
pub use current_work::*;
pub use decision::*;
pub use disposition::*;
pub use goal::*;
pub use orientation::*;
pub use plan::*;
pub use state::*;
pub use view::*;
pub use wait::*;
pub use work::*;
pub use work_contract::*;
pub use work_dependencies::*;
pub use work_evidence::*;

use serde::{Deserialize, Serialize};
use std::fmt;

macro_rules! ledger_id {
    ($($name:ident),+ $(,)?) => {$(
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
        #[serde(transparent)]
        pub struct $name(pub uuid::Uuid);
        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result { self.0.fmt(f) }
        }
    )+};
}
ledger_id!(
    LedgerTaskId,
    LedgerRequestId,
    LedgerResponseId,
    LedgerContinuationId,
    LedgerGoalId
);

/// Largest `command_id`, `task_key` and `request_key` in bytes.
pub const LEDGER_KEY_MAX: usize = 128;
/// Largest task title in bytes.
pub const LEDGER_TITLE_MAX: usize = 200;
/// Largest outcome, question, context or response text in bytes.
pub const LEDGER_TEXT_MAX: usize = 4_000;
/// Largest checkpoint in bytes (operational context, never reasoning traces).
pub const LEDGER_CHECKPOINT_MAX: usize = 8_000;
/// Largest short line (next step, after-answer, recommendation, reason).
pub const LEDGER_LINE_MAX: usize = 500;
/// Choice options per request.
pub const LEDGER_OPTIONS_MAX: usize = 8;
/// Evidence items per completion.
pub const LEDGER_EVIDENCE_MAX: usize = 16;
/// Largest page of tasks, requests or events.
pub const LEDGER_PAGE_MAX: u32 = 200;
/// Priority range: 0 (low) ..= 3 (urgent); default 1.
pub const LEDGER_PRIORITY_MAX: u8 = 3;

/// A key: 1..=128 bytes of printable ASCII without spaces.
pub fn valid_ledger_key(value: &str) -> bool {
    (1..=LEDGER_KEY_MAX).contains(&value.len()) && value.bytes().all(|b| b.is_ascii_graphic())
}

/// Non-blank text of at most `max` bytes without NUL.
pub fn valid_ledger_text(value: &str, max: usize) -> bool {
    !value.trim().is_empty() && value.len() <= max && !value.contains('\0')
}

/// Lowercase SHA-256 hex.
pub fn valid_ledger_digest(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// Short owner-facing reference of a task, e.g. `T-12`.
pub fn task_ref(number: i64) -> String {
    format!("T-{number}")
}

/// Short owner-facing reference of a request, e.g. `R-42`.
pub fn request_ref(number: i64) -> String {
    format!("R-{number}")
}

/// Parse `R-42` (case-insensitive) into 42.
pub fn parse_request_ref(value: &str) -> Option<i64> {
    let rest = value
        .strip_prefix("R-")
        .or_else(|| value.strip_prefix("r-"))?;
    (!rest.is_empty() && rest.len() <= 12 && rest.bytes().all(|b| b.is_ascii_digit()))
        .then(|| rest.parse().ok())
        .flatten()
        .filter(|n| *n > 0)
}

/// Whether the exact question was presented in the reply's opening block.
pub fn opening_question(text: &str, reference: &str, question: &str) -> bool {
    // Prepared questions go in the first contiguous plain block, immediately
    // after any required task registration line. Earlier markup could turn
    // an otherwise exact line into a code block or quoted excerpt.
    let mut lines = text
        .lines()
        .skip_while(|line| line.trim().is_empty())
        .peekable();
    if lines.peek().is_some_and(|line| registration_line(line)) {
        lines.next();
    }
    lines
        .map_while(|line| {
            let (label, question) = line.split_once(' ')?;
            (parse_request_ref(label).is_some() && !contains_literal_line_break(question))
                .then_some((label, question))
        })
        .any(|(label, line)| {
            label == reference && line.split_whitespace().eq(question.split_whitespace())
        })
}

fn registration_line(line: &str) -> bool {
    line.strip_prefix("Task T-")
        .and_then(|line| line.split_once(" registered: "))
        .is_some_and(|(number, tail)| {
            number.parse::<u64>().is_ok_and(|number| number > 0)
                && !contains_literal_line_break(tail)
        })
}

fn contains_literal_line_break(line: &str) -> bool {
    line.contains("\\n") || line.contains("\\r")
}

#[cfg(test)]
mod tests;

/// The maximum number of actionable items shown in a WhatsApp footer.
pub const WHATSAPP_LEDGER_ITEMS_MAX: usize = 3;

/// A stable request number and the revision shown in a delivered footer.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WhatsappLedgerItem {
    pub number: i64,
    pub revision: i64,
}

/// Transport evidence from the adapter's delivery journal at intake.
/// `text` is the owner's message before agent context is added.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WhatsappLedgerReply {
    pub text: String,
    pub items: Vec<WhatsappLedgerItem>,
    pub quoted: bool,
}
impl WhatsappLedgerReply {
    pub fn valid(&self) -> bool {
        self.text.len() <= LEDGER_TEXT_MAX
            && self.items.len() <= WHATSAPP_LEDGER_ITEMS_MAX
            && self.items.iter().enumerate().all(|(i, item)| {
                item.number > 0
                    && item.revision > 0
                    && !self.items[..i]
                        .iter()
                        .any(|other| other.number == item.number)
            })
    }
}
