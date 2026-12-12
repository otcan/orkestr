//! Dispatch-time work context is an observation, never an operation grant.
use super::*;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkContextState {
    Available,
    NotEnrolled,
    Unavailable,
    DelegatedScope,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskWorkContext {
    pub task_id: LedgerTaskId,
    pub goal_id: Option<LedgerGoalId>,
    pub fields: WorkFields,
    pub last_verified_progress: Option<ProgressMark>,
}

/// A bounded, immutable observation captured with dispatch or steering.
/// All identities come from the already authenticated runtime capability.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentWorkContext {
    pub schema_version: u32,
    pub conversation_id: uuid::Uuid,
    pub run_id: uuid::Uuid,
    pub input_message_id: uuid::Uuid,
    pub sampled_ms: i64,
    pub read_only: bool,
    pub state: WorkContextState,
    /// Only explicit canonical message/run/continuation links select work.
    /// Empty means unassigned, not permission to invent a task or objective.
    pub current_task_ids: Vec<LedgerTaskId>,
    pub snapshot: Option<LedgerAgentSnapshot>,
    /// Bounded metadata for the selected/first tasks in the snapshot.
    pub task_work: Vec<TaskWorkContext>,
    pub dependencies: Option<WorkDependencies>,
    pub task_work_truncated: bool,
}
