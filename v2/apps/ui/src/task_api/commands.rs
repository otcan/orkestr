//! Owner ledger command shapes and confirmed or uncertain receipts.
use super::{decode, Status, TaskClient};
use crate::{ledger_post::Pending, transport};
use dioxus::prelude::{ReadableExt, WritableExt};
use orkestr_v2_contracts::ledger::LedgerReceipt;
use serde::Serialize;
use serde_json::{json, Value};
use transport::Failure;

pub(super) const COMMANDS: &str = "/api/v2/ledger/commands";

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "kind")]
pub enum Command {
    #[serde(rename = "task.owner_create")]
    Create {
        conversation_id: String,
        title: String,
        done_when: String,
        due_ms: Option<i64>,
        goal_id: Option<String>,
        source_message_ids: Vec<String>,
        start_now: bool,
    },
    #[serde(rename = "task.owner_edit")]
    Edit {
        task_id: String,
        expected_revision: i64,
        #[serde(skip_serializing_if = "Option::is_none")]
        title: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        status: Option<Status>,
        #[serde(skip_serializing_if = "Option::is_none")]
        done_when: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        due_ms: Option<Option<i64>>,
    },
    #[serde(rename = "task.set_goal")]
    SetGoal {
        task_id: String,
        expected_revision: i64,
        goal_id: Option<String>,
    },
    #[serde(rename = "task.link_message")]
    Link {
        task_id: String,
        expected_revision: i64,
        message_id: String,
    },
    #[serde(rename = "task.unlink_message")]
    Unlink {
        task_id: String,
        expected_revision: i64,
        message_id: String,
    },
    #[serde(rename = "task.not_a_task")]
    NotATask {
        task_id: String,
        expected_revision: i64,
    },
}

impl Command {
    pub fn set_revision(&mut self, revision: i64) {
        match self {
            Self::Create { .. } => {}
            Self::Edit {
                expected_revision, ..
            }
            | Self::SetGoal {
                expected_revision, ..
            }
            | Self::Link {
                expected_revision, ..
            }
            | Self::Unlink {
                expected_revision, ..
            }
            | Self::NotATask {
                expected_revision, ..
            } => *expected_revision = revision,
        }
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
    command: &Value,
) -> Result<LedgerReceipt, Failure> {
    decode(
        client
            .request(
                "POST",
                COMMANDS,
                json!({ "command_id": id, "command": command }),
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
    pending
        .write()
        .insert(key.clone(), (value.clone(), id.clone()));
    let result = post(client, &id, &value).await;
    if !matches!(&result, Err(error) if orkestr_v2_ui::ledger::outcome_unknown(error.status)) {
        pending.write().remove(&key);
    }
    result
}
