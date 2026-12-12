//! A work disposition is separate from provider execution and task completion.
use super::*;

pub const LEDGER_TURN_TASKS_MAX: usize = 32;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskWorkState {
    WorkingInternally,
    Waiting,
    Completed,
    Paused,
    Cancelled,
    Unreconciled,
}

/// A recorded goal disposition references canonical work. It grants no authority.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum GoalAfterTask {
    RemainingTask {
        goal_id: LedgerGoalId,
        expected_goal_revision: i64,
        task_id: LedgerTaskId,
        expected_task_revision: i64,
    },
    Waiting {
        goal_id: LedgerGoalId,
        expected_goal_revision: i64,
        task_id: LedgerTaskId,
        expected_task_revision: i64,
        request_id: Option<LedgerRequestId>,
        dependency_key: Option<String>,
    },
    Completed {
        goal_id: LedgerGoalId,
        expected_goal_revision: i64,
    },
    Unreconciled {
        reason: String,
    },
}
impl GoalAfterTask {
    fn is_valid(&self) -> bool {
        match self {
            Self::RemainingTask {
                goal_id,
                expected_goal_revision,
                task_id,
                expected_task_revision,
            } => {
                !goal_id.0.is_nil()
                    && *expected_goal_revision > 0
                    && !task_id.0.is_nil()
                    && *expected_task_revision > 0
            }
            Self::Waiting {
                goal_id,
                expected_goal_revision,
                task_id,
                expected_task_revision,
                request_id,
                dependency_key,
            } => {
                !goal_id.0.is_nil()
                    && *expected_goal_revision > 0
                    && !task_id.0.is_nil()
                    && *expected_task_revision > 0
                    // Without a request/dependency, Core verifies a structured
                    // wait or review date on this exact task revision.
                    && request_id.is_none_or(|id| !id.0.is_nil())
                    && dependency_key.as_deref().is_none_or(valid_ledger_key)
            }
            Self::Completed {
                goal_id,
                expected_goal_revision,
            } => !goal_id.0.is_nil() && *expected_goal_revision > 0,
            Self::Unreconciled { reason } => valid_ledger_text(reason, LEDGER_LINE_MAX),
        }
    }
}

/// Describes the current canonical task revision; never changes its lifecycle.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TaskTurnDisposition {
    pub task_id: LedgerTaskId,
    pub expected_revision: i64,
    pub state: TaskWorkState,
    pub summary: String,
    /// A concrete action or condition, not a claim that a process is running.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_action: Option<String>,
    pub responsible: ResponsibleParty,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request_id: Option<LedgerRequestId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dependency_key: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub continuation_id: Option<LedgerContinuationId>,
    /// Required for completion: what happens to the goal after this task.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub goal_next: Option<GoalAfterTask>,
}
impl TaskTurnDisposition {
    fn is_valid(&self) -> bool {
        !self.task_id.0.is_nil()
            && self.expected_revision > 0
            && valid_ledger_text(&self.summary, LEDGER_TEXT_MAX)
            && self
                .next_action
                .as_deref()
                .is_none_or(|s| valid_ledger_text(s, LEDGER_LINE_MAX))
            && (matches!(
                self.state,
                TaskWorkState::Completed | TaskWorkState::Cancelled | TaskWorkState::Paused
            ) || self.next_action.is_some())
            && match &self.responsible {
                ResponsibleParty::Unknown => self.state == TaskWorkState::Unreconciled,
                ResponsibleParty::Agent { conversation_id }
                | ResponsibleParty::Thread { conversation_id } => !conversation_id.0.is_nil(),
                ResponsibleParty::External { label } => valid_ledger_text(label, LEDGER_TITLE_MAX),
                ResponsibleParty::Owner => true,
            }
            && self.request_id.is_none_or(|id| !id.0.is_nil())
            && self.dependency_key.as_deref().is_none_or(valid_ledger_key)
            && self.continuation_id.is_none_or(|id| !id.0.is_nil())
            && self.goal_next.as_ref().is_none_or(GoalAfterTask::is_valid)
            && (self.state != TaskWorkState::Completed || self.goal_next.is_some())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TurnReconciliation {
    pub run_id: uuid::Uuid,
    pub expected_revision: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TurnDispositionRecord {
    pub run_id: uuid::Uuid,
    pub input_message_id: uuid::Uuid,
    /// 1 for the pending dispatch record. Read snapshot after a conflict.
    pub expected_revision: i64,
    pub summary: String,
    /// An informational turn can record no change without creating a task.
    #[serde(default)]
    pub no_change: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unreconciled_reason: Option<String>,
    #[serde(default)]
    pub tasks: Vec<TaskTurnDisposition>,
    /// Old failures may be reconciled only by a fresh authenticated work turn.
    #[serde(default)]
    pub reconciles: Vec<TurnReconciliation>,
}
impl TurnDispositionRecord {
    pub fn is_valid(&self) -> bool {
        !self.run_id.is_nil()
            && !self.input_message_id.is_nil()
            && self.expected_revision > 0
            && valid_ledger_text(&self.summary, LEDGER_TEXT_MAX)
            && self.tasks.len() <= LEDGER_TURN_TASKS_MAX
            && if self.no_change {
                self.tasks.is_empty() && self.unreconciled_reason.is_none()
            } else {
                !self.tasks.is_empty() || self.unreconciled_reason.is_some()
            }
            && self
                .unreconciled_reason
                .as_deref()
                .is_none_or(|s| valid_ledger_text(s, LEDGER_LINE_MAX))
            && self.tasks.iter().enumerate().all(|(i, t)| {
                t.is_valid()
                    && !self.tasks[..i]
                        .iter()
                        .any(|other| other.task_id == t.task_id)
            })
            && self.reconciles.len() <= 16
            && self.reconciles.iter().enumerate().all(|(i, x)| {
                !x.run_id.is_nil()
                    && x.run_id != self.run_id
                    && x.expected_revision > 0
                    && !self.reconciles[..i]
                        .iter()
                        .any(|other| other.run_id == x.run_id)
            })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LedgerTurnDisposition {
    pub run_id: uuid::Uuid,
    pub conversation_id: uuid::Uuid,
    pub input_message_id: uuid::Uuid,
    /// pending, recorded, unreconciled or reconciled.
    pub status: String,
    pub revision: i64,
    /// Actual changed tasks, including Core follow-up mutations. Empty does
    /// not require creating work for an informational turn.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub affected_task_ids: Vec<LedgerTaskId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub record: Option<TurnDispositionRecord>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// Semantic responsibility only, never evidence of a running process.
    pub repair_owner: ResponsibleParty,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub observed_run_state: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reconciled_by_run_id: Option<uuid::Uuid>,
    pub created_ms: i64,
    pub updated_ms: i64,
}

/// A bounded projection of the latest affected turn for one current task revision.
/// A missing task record is an accountability gap, not an owner decision.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskDispositionView {
    pub run_id: uuid::Uuid,
    pub status: String,
    pub reason: Option<String>,
    pub task: Option<TaskTurnDisposition>,
    pub observed_run_state: Option<String>,
    pub updated_ms: i64,
}
