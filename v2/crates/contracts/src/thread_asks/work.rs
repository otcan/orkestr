//! Read-only thread discovery and explicit task responsibility over thread asks.
use super::*;
use crate::ledger::{LedgerGoalId, LedgerTaskId, TaskControl, TaskLifecycle, WorkBrief};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ThreadWorkDirectory {
    pub threads: Vec<ThreadAskTarget>,
    /// Stable conversation ID cursor. Permission filtering happens before paging.
    pub next_after: Option<ConversationId>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ThreadWorkGoal {
    pub id: LedgerGoalId,
    pub revision: i64,
    pub title: String,
    pub objective: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ThreadWorkTask {
    pub id: LedgerTaskId,
    pub revision: i64,
    pub title: String,
    pub next_step: Option<String>,
    pub lifecycle: TaskLifecycle,
    pub control: TaskControl,
}

/// Bounded canonical context, not message history, secrets or execution authority.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ThreadWorkBrief {
    pub conversation_id: ConversationId,
    pub name: String,
    pub observed_ms: i64,
    pub context: Option<WorkBrief>,
    pub goals: Vec<ThreadWorkGoal>,
    pub tasks: Vec<ThreadWorkTask>,
    pub more_goals: bool,
    pub more_tasks: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ThreadHandoffRequest {
    pub source_task_id: LedgerTaskId,
    pub expected_source_task_revision: i64,
    pub desired_result: String,
    /// Existing evidence in the source task. These are pointers, not new proof.
    #[serde(default)]
    pub evidence_ids: Vec<Uuid>,
}

impl ThreadHandoffRequest {
    pub(super) fn is_valid(&self) -> bool {
        !self.source_task_id.0.is_nil()
            && self.expected_source_task_revision > 0
            && !self.desired_result.trim().is_empty()
            && self.desired_result.len() <= 1000
            && !self.desired_result.contains('\0')
            && self.evidence_ids.len() <= 8
            && self
                .evidence_ids
                .iter()
                .enumerate()
                .all(|(i, id)| !id.is_nil() && !self.evidence_ids[..i].contains(id))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "decision", rename_all = "snake_case", deny_unknown_fields)]
pub enum ThreadHandoffDecision {
    /// Accept into a canonical task in this receiver's conversation. This
    /// does not approve any external action or extend execution budgets.
    Accept {
        task_id: LedgerTaskId,
        expected_task_revision: i64,
    },
    Decline {
        reason: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ThreadHandoffRespond {
    pub request_key: String,
    pub expected_revision: i64,
    pub response: ThreadHandoffDecision,
}

impl ThreadHandoffRespond {
    pub fn is_valid(&self) -> bool {
        key(&self.request_key)
            && self.expected_revision > 0
            && match &self.response {
                ThreadHandoffDecision::Accept {
                    task_id,
                    expected_task_revision,
                } => !task_id.0.is_nil() && *expected_task_revision > 0,
                ThreadHandoffDecision::Decline { reason } => {
                    !reason.trim().is_empty() && reason.len() <= 500 && !reason.contains('\0')
                }
            }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ThreadHandoffState {
    Proposed,
    Accepted,
    Declined,
    Unavailable,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ThreadHandoffView {
    pub ask_id: Uuid,
    pub revision: i64,
    pub state: ThreadHandoffState,
    pub source_task_id: LedgerTaskId,
    pub source_task_revision: i64,
    pub desired_result: String,
    pub evidence_ids: Vec<Uuid>,
    /// Sending or answering alone leaves this as the source conversation.
    pub responsible_conversation_id: ConversationId,
    pub receiver_task_id: Option<LedgerTaskId>,
    /// The task revision accepted by the receiver, not its later revision.
    pub receiver_task_revision: Option<i64>,
    pub receiver_task_lifecycle: Option<TaskLifecycle>,
    pub receiver_task_control: Option<TaskControl>,
    pub decision_run_id: Option<Uuid>,
    pub decided_ms: Option<i64>,
    pub reason: Option<String>,
    /// Completion changes the canonical read projection. It has no automatic
    /// cross-thread event producer; use a recorded source task wait if needed.
    pub completion_wake: ThreadHandoffCompletionWake,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ThreadHandoffCompletionWake {
    None,
}
