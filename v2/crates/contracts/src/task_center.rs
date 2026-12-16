//! Owner-facing Task Center read models and enrollment control contracts.
use crate::{
    ledger::{
        AdvisoryCheck, DisplayState, Evidence, GoalFields, LedgerGoal, LedgerGoalId,
        LedgerRequestId, LedgerTaskId, OwnerTaskStatus, ProgressMark, TaskDispositionView,
        TaskLifecycle, UnassignedWork, WorkDependencies, WorkFields,
    },
    ConversationId,
};
use serde::{Deserialize, Serialize};

mod signals;
mod task_links;
pub use signals::*;
pub use task_links::*;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskCenterState {
    NeedsYou,
    Working,
    Waiting,
    Idle,
    ReadyForReview,
    Stalled,
    Completed,
    Unknown,
}

pub fn idle_task_label(next_action: Option<&str>) -> String {
    match next_action
        .map(str::trim)
        .filter(|action| !action.is_empty())
    {
        Some(action) => format!("Idle · next: {action}"),
        None => "Idle · no next action recorded".into(),
    }
}

/// `needs_you` counts actionable open request cards, including unlinked cards
/// and reviews. A card can remain open on a paused or completed task. The other
/// state counters count tasks in the named state. `total` counts all matching
/// tasks once, so adding the displayed counters does not yield `total`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Counters {
    pub needs_you: u64,
    pub working: u64,
    pub waiting: u64,
    #[serde(default)]
    pub idle: u64,
    pub ready_for_review: u64,
    pub stalled: u64,
    pub completed: u64,
    pub unknown: u64,
    pub total: u64,
    pub exact: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskCenterConversation {
    pub id: ConversationId,
    pub title: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskGoalContext {
    pub title: String,
    pub objective: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkTurnRepairReason {
    MissingDisposition,
    InterruptedWithoutDisposition,
}

/// A terminal turn left the associated work for the thread agent to reconcile.
/// This is separate from the observed provider-run state.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkTurnRepair {
    pub reason: WorkTurnRepairReason,
    pub run_id: uuid::Uuid,
    pub event_sequence: i64,
    pub occurred_ms: i64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskRuntimeObservation {
    Running,
    Queued,
    AwaitingAcceptance,
    Idle,
}

/// A durable continuation owned by the thread agent. The checkpoint receipt
/// records the reported work and exact next action, not external verification.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InternalTaskWork {
    pub run_id: uuid::Uuid,
    pub checkpoint_event_sequence: i64,
    pub next_action: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskRow {
    pub conversation: TaskCenterConversation,
    pub task_id: LedgerTaskId,
    pub task_number: i64,
    pub state: TaskCenterState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display: Option<DisplayState>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lifecycle: Option<TaskLifecycle>,
    pub request_ids: Vec<LedgerRequestId>,
    pub revision: i64,
    pub objective: Option<String>,
    pub current_task: Option<String>,
    /// Reason for the derived state, when Core has a recorded signal.
    pub status: Option<String>,
    /// Observed execution of the latest linked run, separate from responsibility.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runtime_state: Option<String>,
    /// Currently starting or running execution explicitly linked to this task.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_run_id: Option<uuid::Uuid>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub work_disposition: Option<TaskDispositionView>,
    pub waiting_for: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub superseded_wait: Option<String>,
    pub responsible: Option<String>,
    pub next_action: Option<String>,
    /// A read-only direction card for an idle task without a next action.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub direction_proposal: Option<String>,
    /// Timestamp of recorded checkpoint or completion activity. An unchanged
    /// legacy checkpoint can advance this timestamp.
    pub last_progress_ms: Option<i64>,
    pub next_check_ms: Option<i64>,
    pub evidence: Option<Vec<Evidence>>,
    pub completion_criteria: Option<String>,
    #[serde(default)]
    pub t_ref: String,
    #[serde(default)]
    pub goal_id: Option<LedgerGoalId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub goal_context: Option<TaskGoalContext>,
    #[serde(default)]
    pub linked_message_ids: Vec<uuid::Uuid>,
    #[serde(default)]
    pub linked_messages_truncated: bool,
    #[serde(default)]
    pub owner_status: OwnerTaskStatus,
    #[serde(default)]
    pub due_ms: Option<i64>,
    #[serde(default)]
    pub work_fields: WorkFields,
    #[serde(default)]
    pub last_verified_progress: Option<ProgressMark>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub work_turn_repair: Option<WorkTurnRepair>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub internal_work: Option<InternalTaskWork>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub linked_runtime: Option<TaskRuntimeObservation>,
    #[serde(default, skip_serializing_if = "SignalPreview::is_empty")]
    pub signals: SignalPreview,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskCenterProgress {
    pub task_id: LedgerTaskId,
    pub occurred_ms: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ThreadSummary {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub brief: Option<crate::ledger::ThreadBrief>,
    pub conversation: TaskCenterConversation,
    pub counters: Counters,
    pub objective: Option<String>,
    pub blockers: Vec<String>,
    pub latest_progress: Option<TaskCenterProgress>,
    pub enrolled: bool,
    pub enrollment_source: Option<String>,
    pub excluded_reason: Option<String>,
    #[serde(default)]
    pub goals_enabled: bool,
    #[serde(default)]
    pub goals: Vec<LedgerGoal>,
    #[serde(default)]
    pub dependencies: WorkDependencies,
    #[serde(default)]
    pub last_verified_progress: Option<ProgressMark>,
    /// Recent outcome kept visible when the latest verified mark is a checkpoint.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub outcome_before_checkpoint: Option<ProgressMark>,
    #[serde(default)]
    pub next_check: AdvisoryCheck,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unassigned_work: Option<UnassignedWork>,
    #[serde(default, skip_serializing_if = "SignalPreview::is_empty")]
    pub signals: SignalPreview,
}

/// Query for `GET /api/v2/task-center/tasks`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskListQuery {
    pub status: Option<TaskCenterState>,
    pub conversation: Option<ConversationId>,
    pub cursor: Option<String>,
    pub limit: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskListPage {
    pub rows: Vec<TaskRow>,
    pub next_cursor: Option<String>,
    /// Matching tasks, including for `status=needs_you`, which counts only tasks.
    pub total: u64,
    pub truncated: bool,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GoalThreadFilter {
    #[default]
    All,
    WithGoals,
    DecisionNeeded,
    NoGoalYet,
}

/// Query for `GET /api/v2/task-center/threads`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ThreadListQuery {
    pub without_goals: Option<bool>,
    pub goals: Option<GoalThreadFilter>,
    pub search: Option<String>,
    pub cursor: Option<String>,
    pub limit: Option<u32>,
}

/// Facet totals for visible threads matching the search, before applying the goal filter.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct GoalThreadCounts {
    pub all: u64,
    pub with_goals: u64,
    pub decision_needed: u64,
    pub no_goal_yet: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ThreadListPage {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub goal_counts: Option<GoalThreadCounts>,
    pub rows: Vec<ThreadSummary>,
    pub next_cursor: Option<String>,
    pub total: u64,
    pub truncated: bool,
}

/// Query for `GET /api/v2/task-center/goals/all`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GoalListQuery {
    pub cursor: Option<String>,
    pub limit: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GoalRow {
    pub conversation: TaskCenterConversation,
    pub enrolled: bool,
    pub goal: LedgerGoal,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GoalListPage {
    pub rows: Vec<GoalRow>,
    pub next_cursor: Option<String>,
    /// All goals in visible threads, including history from opted-out threads.
    pub total: u64,
    pub truncated: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GoalHistoryEntry {
    pub sequence: i64,
    pub revision: i64,
    pub event: String,
    pub actor: crate::ledger::LedgerActor,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub channel: Option<crate::ledger::LedgerChannel>,
    pub occurred_ms: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GoalHistoryPage {
    pub events: Vec<GoalHistoryEntry>,
    pub next_before: Option<i64>,
}

/// Owner browser write to the goal collection or a single goal.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GoalWrite {
    pub command_id: String,
    pub expected_revision: Option<i64>,
    pub position: Option<u32>,
    #[serde(default)]
    pub tell_thread: bool,
    pub title: String,
    pub objective: String,
    pub status: crate::ledger::GoalStatus,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub progress: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next_step: Option<String>,
}

impl GoalWrite {
    pub fn into_command(
        self,
        target: crate::ledger::GoalSetTarget,
    ) -> crate::ledger::LedgerCommandEnvelope {
        crate::ledger::LedgerCommandEnvelope {
            command_id: self.command_id,
            command: crate::ledger::LedgerCommand::GoalSet(crate::ledger::GoalSet {
                target,
                position: self.position,
                tell_thread: self.tell_thread,
                fields: GoalFields {
                    title: self.title,
                    objective: self.objective,
                    status: self.status,
                    progress: self.progress,
                    next_step: self.next_step,
                },
            }),
        }
    }
}

/// Response for `GET /api/v2/task-center/counters`.
pub type CountersResponse = Counters;

/// The live channel watches the counters URL. Its revision includes the
/// visible directory and task projection even if the numeric counts agree.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskCenterSnapshot {
    #[serde(flatten)]
    pub counters: Counters,
    pub snapshot_revision: String,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FooterMode {
    #[default]
    Compact,
    Off,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EnrollmentPolicy {
    pub conversation: ConversationId,
    pub enrolled: bool,
    pub opted_out: bool,
    pub source: Option<String>,
    pub footer_mode: FooterMode,
    pub system_caps_zero_at_enrollment: bool,
    pub updated_ms: Option<i64>,
}

/// Query for `GET /api/v2/task-center/enrollment-policy`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EnrollmentPolicyQuery {
    pub conversation: ConversationId,
}

/// Body for `PUT /api/v2/task-center/enrollment-policy`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EnrollmentPolicyUpdate {
    pub conversation: ConversationId,
    /// False opts out. True clears opt-out without inserting an enrollment.
    pub enrolled: Option<bool>,
    pub footer_mode: Option<FooterMode>,
}

pub type EnrollmentPolicyResponse = EnrollmentPolicy;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EnrollmentPlanAction {
    Enroll,
    Keep,
    Exclude,
    Skip,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EnrollmentPlanItem {
    pub conversation: TaskCenterConversation,
    pub wave: Option<u32>,
    pub action: EnrollmentPlanAction,
    pub reason: String,
}

/// Body for the dry-run `POST /api/v2/task-center/enrollment-plan`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EnrollmentPlanRequest {
    #[serde(default)]
    pub conversations: Vec<ConversationId>,
    pub wave: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EnrollmentPlanResponse {
    #[serde(default)]
    pub coverage: EnrollmentCoverage,
    #[serde(default)]
    pub plan_token: Option<String>,
    #[serde(default)]
    pub expires_ms: Option<i64>,
    pub items: Vec<EnrollmentPlanItem>,
    pub total: u64,
    pub truncated: bool,
}

/// Exact coverage within the requested conversation and wave scope.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct EnrollmentCoverage {
    pub enrolled: u64,
    pub pending: u64,
    pub excluded: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EnrollmentApplyRequest {
    pub plan: EnrollmentPlanRequest,
    pub plan_token: String,
    pub conversations: Vec<ConversationId>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EnrollmentBatch {
    pub batch_id: uuid::Uuid,
    pub conversations: Vec<ConversationId>,
    pub undone: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EnrollmentUndoRequest {
    pub batch_id: uuid::Uuid,
}

/// A processed undo receipt. The batch keeps its original conversation list.
/// The results report which conversations were restored and which were skipped.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EnrollmentUndoResponse {
    #[serde(flatten)]
    pub batch: EnrollmentBatch,
    pub results: Vec<EnrollmentUndoItem>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EnrollmentUndoItem {
    pub conversation: ConversationId,
    #[serde(flatten)]
    pub outcome: EnrollmentUndoOutcome,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum EnrollmentUndoOutcome {
    Restored,
    Skipped { reason: EnrollmentUndoSkipReason },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EnrollmentUndoSkipReason {
    EnrollmentBatchChanged,
}
