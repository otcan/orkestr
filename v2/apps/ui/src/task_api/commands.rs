//! Owner ledger commands and confirmed or uncertain receipts.
use super::{decode, TaskClient};
use crate::{ledger_post::Pending, transport};
use dioxus::prelude::{ReadableExt, WritableExt};
pub use orkestr_v2_contracts::ledger::LedgerCommand as Command;
use orkestr_v2_contracts::ledger::{LedgerCommandEnvelope, LedgerReceipt};
use serde_json::json;
use transport::Failure;

pub(super) const COMMANDS: &str = "/api/v2/ledger/commands";

pub fn set_revision(command: &mut Command, revision: i64) {
    match command {
        Command::TaskOwnerEdit(edit) => edit.expected_revision = revision,
        Command::TaskSetGoal(link) => link.expected_revision = revision,
        Command::TaskLinkMessage(link) | Command::TaskUnlinkMessage(link) => {
            link.expected_revision = revision;
        }
        Command::TaskNotATask(task) => task.expected_revision = revision,
        _ => {}
    }
}

pub fn applied_revision(receipt: LedgerReceipt) -> Result<i64, Failure> {
    if !receipt.applied {
        return Err(Failure {
            status: 422,
            message: receipt.note.map_or_else(
                || "Task change was not applied.".into(),
                |note| note.replace('_', " "),
            ),
        });
    }
    receipt
        .task
        .map(|task| task.revision)
        .ok_or_else(|| "Task receipt is missing its revision.".to_string().into())
}

pub(super) async fn post(
    client: &impl TaskClient,
    id: &str,
    command: &Command,
) -> Result<LedgerReceipt, Failure> {
    decode(
        client
            .request(
                "POST",
                COMMANDS,
                json!(LedgerCommandEnvelope {
                    command_id: id.into(),
                    command: command.clone()
                }),
            )
            .await?,
    )
}

pub async fn send(
    client: &impl TaskClient,
    conversation: &str,
    command: &Command,
    mut pending: Pending,
) -> Result<LedgerReceipt, Failure> {
    let value = json!(command);
    // Keep distinct uncertain submissions available across a failed batch or
    // navigation. Only an identical command to this conversation reuses an ID.
    let key = format!("{conversation}:{value}");
    let fresh = transport::key().await.unwrap_or_default();
    let id = orkestr_v2_ui::ledger::reuse_or_new(pending.peek().get(&key), &value, &fresh);
    if id == "web-" {
        return Err("Secure request ID generation unavailable"
            .to_string()
            .into());
    }
    pending.write().insert(key.clone(), (value, id.clone()));
    let result = post(client, &id, command).await;
    if !matches!(&result, Err(error) if orkestr_v2_ui::ledger::outcome_unknown(error.status)) {
        pending.write().remove(&key);
    }
    result
}
