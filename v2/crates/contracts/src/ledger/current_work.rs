//! Versioned, conversation-scoped work facts for native turns and agent refresh.
use super::*;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CurrentWork {
    pub version: u8,
    pub state: CurrentWorkState,
    pub conversation_id: uuid::Uuid,
    pub run_id: uuid::Uuid,
    /// Current scope, including the latest acknowledged steer.
    pub input_message_id: uuid::Uuid,
    /// Original input of this run, used by `work.commit.next`. Missing when
    /// unavailable or read from an older projection; never infer it from scope.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_input_message_id: Option<uuid::Uuid>,
    pub observed_ms: Option<i64>,
    pub snapshot_sequence: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub work_revision: Option<WorkSnapshotRevision>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub brief: Option<WorkBrief>,
    pub current_task_id: Option<LedgerTaskId>,
    pub current_task_ambiguous: bool,
    pub selected_goal_id: Option<LedgerGoalId>,
    pub goals_enabled: bool,
    pub tasks: Vec<CurrentWorkTask>,
    pub goals: Vec<CurrentWorkGoal>,
    pub requests: Vec<CurrentWorkRequest>,
    pub unpublished_questions: Vec<UnpublishedQuestion>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub unassigned_work: Vec<UnassignedWork>,
    pub more_rows: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CurrentWorkState {
    Available,
    Unavailable,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CurrentWorkFocus {
    Task(LedgerTaskId),
    Goal(LedgerGoalId),
    Request(LedgerRequestId),
}

/// Agent-reported scope reconciliation anchored to an authenticated primary
/// run and its original owner input. It is not a task, approval or run request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UnassignedWork {
    pub run_id: uuid::Uuid,
    pub source_message_id: uuid::Uuid,
    pub source_sequence: i64,
    pub declared_ms: i64,
    pub next_action: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CurrentWorkTask {
    pub id: LedgerTaskId,
    #[serde(rename = "ref")]
    pub short_ref: String,
    pub revision: i64,
    pub title: String,
    pub acceptance: String,
    pub lifecycle: TaskLifecycle,
    pub control: TaskControl,
    pub paused_until_ms: Option<i64>,
    pub next_step: Option<String>,
    pub next_check_ms: Option<i64>,
    pub goal_id: Option<LedgerGoalId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub authority_source: Option<WorkAuthoritySource>,
    pub work: WorkFields,
    pub dependencies: CurrentWorkDependencies,
    pub reconciliation: Option<crate::task_center::WorkTurnRepair>,
    pub verified_result: Option<CurrentWorkProgress>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CurrentWorkDependencies {
    pub waiting: Vec<CurrentWorkDependency>,
    pub more: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CurrentWorkDependency {
    pub kind: DependencyKind,
    pub condition: String,
    pub until_ms: Option<i64>,
    pub upstream_task_id: Option<LedgerTaskId>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CurrentWorkGoal {
    pub id: LedgerGoalId,
    pub title: String,
    pub revision: i64,
    pub status: GoalStatus,
    pub done_when: Option<String>,
    pub next_step: Option<String>,
    pub work: WorkFields,
    pub verified_result: Option<CurrentWorkProgress>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub continuous: Option<ContinuousGoalStatus>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CurrentWorkProgress {
    pub summary: String,
    pub occurred_ms: i64,
    pub evidence_id: uuid::Uuid,
    pub progress_kind: ProgressKind,
    pub evidence_kind: WorkEvidenceKind,
    pub evidence_source: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CurrentWorkRequest {
    pub id: LedgerRequestId,
    #[serde(rename = "ref")]
    pub short_ref: String,
    pub task_id: Option<LedgerTaskId>,
    pub blocking: bool,
    pub state: RequestState,
    pub kind: RequestKind,
    pub revision: i64,
    pub question: String,
    pub after_answer: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attention: Option<WorkAttention>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delivery: Option<RequestDelivery>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<RequestSource>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UnpublishedQuestion {
    #[serde(rename = "ref")]
    pub short_ref: String,
    pub task_id: Option<LedgerTaskId>,
    pub request_key: String,
    pub run_id: uuid::Uuid,
    pub state: QuestionPublicationState,
    pub receipt_event: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum QuestionPublicationState {
    PendingSource,
    PublicationUnverified,
    Unknown,
}
