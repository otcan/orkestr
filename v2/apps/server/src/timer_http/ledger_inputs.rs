//! Task ledger system continuation inputs in the timer-input listing
//! (ORK-896). Only with `include=ledger`: the compat WhatsApp adapter relays
//! them exactly like timer occurrences, so the turn's reply reaches the
//! group and its window watch keeps the dispatcher's credential current.
//! Without the parameter the listing is unchanged (older adapters reject
//! any row that is not a timer occurrence).
use super::conversation::Input;
use super::*;
use orkestr_v2_store_sqlite::{ledger::LedgerSystemInput, ResourceError};
use serde::Serialize;

/// Longest label of a ledger row (the adapter's timer text limit is 500).
const LABEL_MAX: usize = 200;

/// A system continuation input, in the timer-input row shape plus its origin.
#[derive(Serialize)]
pub struct LedgerInput {
    pub origin: &'static str,
    pub continuation_id: Uuid,
    pub task_id: Uuid,
    pub task_ref: String,
    pub label: String,
    pub due_ms: i64,
    pub message_id: String,
    pub event_id: String,
    pub sequence: i64,
    pub request_key: String,
    pub held: bool,
    pub window: Option<String>,
}

/// One listed input: a timer occurrence (unchanged shape) or a ledger one.
#[derive(Serialize)]
#[serde(untagged)]
pub enum InputRow {
    Timer(Input),
    Ledger(LedgerInput),
}
impl InputRow {
    fn sequence(&self) -> i64 {
        match self {
            Self::Timer(row) => row.sequence,
            Self::Ledger(row) => row.sequence,
        }
    }
}

fn label(value: &LedgerSystemInput) -> String {
    let text = format!("Automatic continuation {}: {}", value.task_ref, value.title);
    match text.char_indices().nth(LABEL_MAX) {
        Some((end, _)) => text[..end].to_owned(),
        None => text,
    }
}

fn ledger_error(error: ResourceError) -> Error {
    super::error(match error {
        ResourceError::Invalid => HistoryError::Invalid,
        ResourceError::Unauthorized => HistoryError::Unauthorized,
        ResourceError::NotFound => HistoryError::NotFound,
        ResourceError::Conflict(_) => HistoryError::Conflict,
        ResourceError::Unavailable => HistoryError::Unavailable,
    })
}

/// The timer rows and the conversation's ledger rows after the same
/// sequence, merged in conversation order and cut to `limit`.
pub(super) async fn merged(
    store: &Store,
    (credential, owner): (&str, &OwnerId),
    conversation: &orkestr_v2_contracts::ConversationId,
    after_sequence: i64,
    limit: u16,
    timers: Vec<Input>,
) -> Result<Vec<InputRow>, Error> {
    let ledger = store
        .ledger_system_inputs(credential, owner, conversation, after_sequence, limit)
        .await
        .map_err(ledger_error)?;
    let mut rows: Vec<InputRow> = timers
        .into_iter()
        .map(InputRow::Timer)
        .chain(ledger.into_iter().map(|value| {
            InputRow::Ledger(LedgerInput {
                origin: "ledger",
                continuation_id: value.continuation_id,
                task_id: value.task_id.0,
                label: label(&value),
                task_ref: value.task_ref,
                due_ms: value.due_ms,
                message_id: value.message_id,
                event_id: value.event_id,
                sequence: value.sequence,
                request_key: value.request_key,
                held: value.held,
                window: value.window,
            })
        }))
        .collect();
    rows.sort_by_key(InputRow::sequence);
    rows.truncate(usize::from(limit));
    Ok(rows)
}
