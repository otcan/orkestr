//! Sending one ledger command with a `command_id` that survives a retry.
use dioxus::prelude::*;
use orkestr_v2_contracts::ledger::{LedgerCommand, LedgerReceipt};
use orkestr_v2_ui::ledger;
use serde_json::Value;
use std::collections::BTreeMap;

/// Per request or task: the command last sent and its id, kept while the
/// outcome is unknown. Owned by the workspace, so the same retry works from
/// the ledger or the chat.
pub type Pending = Signal<BTreeMap<String, (Value, String)>>;

/// Posts the command. A new submission gets a new `command_id`; sending the
/// same command again after a lost reply reuses it. Any answer from the
/// server (accepted or refused) ends the submission.
pub async fn send(
    csrf: &str,
    key: &str,
    command: LedgerCommand,
    mut pending: Pending,
) -> Result<LedgerReceipt, crate::transport::Failure> {
    let value = ledger::command_value(&command);
    let fresh = crate::transport::key().await.unwrap_or_default();
    let id = ledger::reuse_or_new(pending.peek().get(key), &value, &fresh);
    if id == "web-" {
        return Err("Secure request ID generation unavailable"
            .to_string()
            .into());
    }
    pending.write().insert(key.to_owned(), (value, id.clone()));
    let result = crate::transport::request::<LedgerReceipt>(
        "POST",
        "/api/v2/ledger/commands",
        ledger::envelope(&id, command),
        csrf,
        "",
    )
    .await;
    match &result {
        Err(e) if ledger::outcome_unknown(e.status) => {}
        _ => {
            pending.write().remove(key);
        }
    }
    result
}

/// One send from a card or the task detail: `(key, label, command)`.
pub type Send = (String, String, LedgerCommand);

/// A one-shot receipt observer, owned by the workspace send rather than the
/// composer's component lifetime. Callers must still fence owner generations.
pub type AnswerCompletion = Box<dyn FnOnce(bool)>;
pub type AnswerSend = (String, Send, AnswerCompletion);
pub type ObservedSend = (Option<String>, Send, Option<AnswerCompletion>);
