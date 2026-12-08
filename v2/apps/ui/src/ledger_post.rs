//! Sending one ledger command with a `command_id` that survives a retry.
use dioxus::prelude::*;
use orkestr_v2_contracts::ledger::{LedgerCommand, LedgerReceipt};
use orkestr_v2_ui::ledger;
use serde_json::Value;

/// The command last sent and its id, kept while the outcome is unknown.
pub type Pending = Signal<Option<(Value, String)>>;

/// Posts the command. A new submission gets a new `command_id`; sending the
/// same command again after a lost reply reuses it. Any answer from the
/// server (accepted or refused) ends the submission.
pub async fn send(
    csrf: &str,
    command: LedgerCommand,
    mut pending: Pending,
) -> Result<LedgerReceipt, crate::transport::Failure> {
    let value = ledger::command_value(&command);
    let fresh = crate::transport::key().await.unwrap_or_default();
    let id = ledger::reuse_or_new(pending.peek().as_ref(), &value, &fresh);
    if id == "web-" {
        return Err("Secure request ID generation unavailable"
            .to_string()
            .into());
    }
    pending.set(Some((value, id.clone())));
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
        _ => pending.set(None),
    }
    result
}

/// What to tell the owner about a failed send.
pub fn failure_text(status: u16, message: &str) -> String {
    if ledger::outcome_unknown(status) {
        format!("{message} Press the button again to retry; it will not be recorded twice.")
    } else {
        message.to_owned()
    }
}
