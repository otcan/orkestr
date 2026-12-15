//! Task registration, owner edits, and conversation-scoped links.
use super::*;
use crate::ConversationId;
use uuid::Uuid;

pub const TASK_SOURCE_MESSAGES_MAX: usize = 32;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskLinkOrigin {
    #[default]
    Owner,
    Agent,
    Intake,
    Auto,
}

impl TaskLinkOrigin {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Owner => "owner",
            Self::Agent => "agent",
            Self::Intake => "intake",
            Self::Auto => "auto",
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OwnerTaskStatus {
    #[default]
    Planned,
    Active,
    Waiting,
    Done,
    Dropped,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TaskOwnerCreate {
    pub conversation_id: ConversationId,
    pub title: String,
    pub done_when: String,
    #[serde(default)]
    pub due_ms: Option<i64>,
    #[serde(default)]
    pub goal_id: Option<LedgerGoalId>,
    #[serde(default)]
    pub source_message_ids: Vec<Uuid>,
    #[serde(default)]
    pub origin: TaskLinkOrigin,
    #[serde(default)]
    pub start_now: bool,
}

impl TaskOwnerCreate {
    pub(super) fn is_valid(&self) -> bool {
        !self.conversation_id.0.is_nil()
            && valid_ledger_text(&self.title, LEDGER_TITLE_MAX)
            && valid_ledger_text(&self.done_when, LEDGER_TEXT_MAX)
            && self.due_ms.is_none_or(|due| due > 0)
            && self.goal_id.is_none_or(|goal| !goal.0.is_nil())
            && self.source_message_ids.len() <= TASK_SOURCE_MESSAGES_MAX
            && self.source_message_ids.iter().all(|id| !id.is_nil())
    }
}

/// A missing field leaves its value unchanged. Explicit null clears a due date
/// or goal. Waiting is an indefinite owner pause using the ledger controls.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TaskOwnerEdit {
    pub task_id: LedgerTaskId,
    pub expected_revision: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<OwnerTaskStatus>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub done_when: Option<String>,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    pub due_ms: Option<Option<i64>>,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    pub goal_id: Option<Option<LedgerGoalId>>,
}

fn present<'de, D, T>(deserializer: D) -> Result<Option<T>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Deserialize<'de>,
{
    T::deserialize(deserializer).map(Some)
}

impl TaskOwnerEdit {
    pub(super) fn is_valid(&self) -> bool {
        valid_task_revision(self.task_id, self.expected_revision)
            && self
                .title
                .as_deref()
                .is_none_or(|v| valid_ledger_text(v, LEDGER_TITLE_MAX))
            && self
                .done_when
                .as_deref()
                .is_none_or(|v| valid_ledger_text(v, LEDGER_TEXT_MAX))
            && self.due_ms.flatten().is_none_or(|due| due > 0)
            && self.goal_id.flatten().is_none_or(|goal| !goal.0.is_nil())
    }
}

fn valid_task_revision(task: LedgerTaskId, revision: i64) -> bool {
    !task.0.is_nil() && revision > 0
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TaskSetGoal {
    pub task_id: LedgerTaskId,
    pub expected_revision: i64,
    pub goal_id: Option<LedgerGoalId>,
}

impl TaskSetGoal {
    pub(super) fn is_valid(&self) -> bool {
        valid_task_revision(self.task_id, self.expected_revision)
            && self.goal_id.is_none_or(|goal| !goal.0.is_nil())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TaskMessageLink {
    pub task_id: LedgerTaskId,
    pub expected_revision: i64,
    pub message_id: Uuid,
}

impl TaskMessageLink {
    pub(super) fn is_valid(&self) -> bool {
        valid_task_revision(self.task_id, self.expected_revision) && !self.message_id.is_nil()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TaskNotATask {
    pub task_id: LedgerTaskId,
    pub expected_revision: i64,
    /// An agent can identify a grouped input. Otherwise Core checks the current input.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_message_id: Option<Uuid>,
}

impl TaskNotATask {
    pub(super) fn is_valid(&self) -> bool {
        valid_task_revision(self.task_id, self.expected_revision)
            && self
                .source_message_id
                .is_none_or(|message| !message.is_nil())
    }
}

/// Optional automatic registration on the ordinary agent task.create. The
/// source defaults to the current input and can name a grouped/steered input.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TaskAutoRegistration {
    #[serde(default)]
    pub source_message_id: Option<Uuid>,
    #[serde(default)]
    pub goal_id: Option<LedgerGoalId>,
}

impl TaskAutoRegistration {
    pub(super) fn is_valid(&self) -> bool {
        self.source_message_id
            .is_none_or(|message| !message.is_nil())
            && self.goal_id.is_none_or(|goal| !goal.0.is_nil())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WhatsappTaskState {
    Planned,
    Waiting,
    Working,
    Idle,
    NeedsYou,
    Stalled,
    Due,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WhatsappOpenTask {
    pub t_number: i64,
    pub title: String,
    pub goal_n: Option<i64>,
    /// Legacy WhatsApp display bucket with deadline precedence.
    pub state: WhatsappTaskState,
    pub due_ms: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status_label: Option<String>,
    /// Compact reason for a task projected as Waiting in Task Center.
    /// Adapters must render this as plain data, preserving literal punctuation
    /// and keeping the value out of formatting and mention metadata.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub waiting_reason: Option<String>,
    /// The first recorded resume condition, when available.
    /// The same plain-data handling as `waiting_reason` applies.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resume_condition: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WhatsappOpenTasks {
    pub tasks: Vec<WhatsappOpenTask>,
    pub open_count: u64,
    /// Uses Task Center's projection. A waiting task can also be due.
    #[serde(default)]
    pub waiting_count: u64,
    #[serde(default)]
    pub idle_count: u64,
    /// Uses Task Center's projection. A stalled task can also be due.
    #[serde(default)]
    pub stalled_count: u64,
    /// Open tasks with a deadline at or before the snapshot time.
    #[serde(default)]
    pub due_count: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WhatsappTaskCommandKind {
    Done,
    Drop,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WhatsappTaskCommand {
    pub command_id: String,
    pub source_message_id: Uuid,
    pub kind: WhatsappTaskCommandKind,
    pub task_n: i64,
}

/// Register one adapter-verified WhatsApp task action without starting a turn.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WhatsappTaskSource {
    pub command_id: Uuid,
    pub kind: WhatsappTaskCommandKind,
    pub task_n: i64,
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn whatsapp_open_tasks_accept_legacy_rows() {
        let old_row = json!({
            "t_number": 1, "title": "Check the sample", "goal_n": null,
            "state": "planned", "due_ms": null
        });
        let page: WhatsappOpenTasks = serde_json::from_value(json!({
            "tasks": [old_row], "open_count": 1
        }))
        .unwrap();
        assert_eq!(
            (
                page.open_count,
                page.waiting_count,
                page.stalled_count,
                page.due_count
            ),
            (1, 0, 0, 0)
        );
        assert_eq!(serde_json::to_value(&page.tasks[0]).unwrap(), old_row);
    }

    #[test]
    fn task_registration_edit_distinguishes_ignored_and_cleared_fields() {
        let task = Uuid::new_v4();
        let omitted = json!({"command_id": "edit", "command": {
            "kind": "task.owner_edit", "task_id": task, "expected_revision": 1,
        }});
        let mut cleared = omitted.clone();
        cleared["command"]["due_ms"] = serde_json::Value::Null;
        cleared["command"]["goal_id"] = serde_json::Value::Null;
        for (wire, expected) in [(omitted, None), (cleared, Some(None))] {
            let envelope: LedgerCommandEnvelope = serde_json::from_value(wire.clone()).unwrap();
            assert!(envelope.is_valid());
            let LedgerCommand::TaskOwnerEdit(edit) = &envelope.command else {
                panic!("expected owner edit")
            };
            assert_eq!(edit.due_ms, expected);
            assert_eq!(edit.goal_id, expected.map(|_| None));
            assert_eq!(serde_json::to_value(envelope).unwrap(), wire);
        }
    }
}
