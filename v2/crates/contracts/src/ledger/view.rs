//! Read models of the ledger (owner web view, agent snapshot).
use super::*;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LedgerTask {
    pub id: LedgerTaskId,
    pub short_ref: String,
    pub conversation_id: uuid::Uuid,
    pub task_key: String,
    pub title: String,
    pub outcome: String,
    pub acceptance: String,
    pub lifecycle: TaskLifecycle,
    pub control: TaskControl,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub paused_until_ms: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub paused_by: Option<LedgerActor>,
    pub priority: u8,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deadline_ms: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deadline_timezone: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_task_id: Option<LedgerTaskId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checkpoint: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_step: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub completion: Option<TaskCompletion>,
    pub revision: i64,
    pub created_by: LedgerActor,
    pub created_ms: i64,
    pub updated_ms: i64,
    /// Derived from requests, controls, continuations and run observations.
    pub display: DisplayState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub waiting_for: Option<String>,
    /// Unresolved requests of this task.
    pub open_requests: u32,
    /// The open `task.wait`: its next automatic check and timezone.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_check_ms: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_check_timezone: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskCompletion {
    pub summary: String,
    pub evidence: Vec<Evidence>,
    /// Who asserted it (agent evidence is agent-reported, not a receipt).
    pub reported_by: LedgerActor,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_id: Option<uuid::Uuid>,
    pub completed_ms: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LedgerRequest {
    pub id: LedgerRequestId,
    pub short_ref: String,
    pub conversation_id: uuid::Uuid,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task_id: Option<LedgerTaskId>,
    pub request_key: String,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub asked_by_coordinator: bool,
    pub kind: RequestKind,
    pub question: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub options: Vec<RequestOption>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recommended: Option<String>,
    pub after_answer: String,
    pub blocking: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub action: Option<ApprovalAction>,
    pub state: RequestState,
    pub revision: i64,
    pub delivery: RequestDelivery,
    /// The Deep run that opened (or last revised) it; continuations of web
    /// answers are fenced to it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub opened_run_id: Option<uuid::Uuid>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_ms: Option<i64>,
    pub created_ms: i64,
    pub updated_ms: i64,
    /// The applied answer (satisfied or declined), if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub answer: Option<LedgerResponse>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LedgerResponse {
    pub id: LedgerResponseId,
    pub request_id: LedgerRequestId,
    pub request_revision: i64,
    pub actor: LedgerActor,
    pub channel: LedgerChannel,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_message_id: Option<uuid::Uuid>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub binding: Option<MessageBinding>,
    pub value: ResponseValue,
    pub validation: ResponseValidation,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    pub created_ms: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LedgerContinuation {
    pub id: LedgerContinuationId,
    pub conversation_id: uuid::Uuid,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task_id: Option<LedgerTaskId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request_id: Option<LedgerRequestId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub response_id: Option<LedgerResponseId>,
    pub purpose: ContinuationPurpose,
    pub dedupe_key: String,
    pub state: ContinuationState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hold: Option<ContinuationHold>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message_id: Option<uuid::Uuid>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_id: Option<uuid::Uuid>,
    pub created_ms: i64,
    pub updated_ms: i64,
}

/// A link between a task and an existing runtime run.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LedgerTaskRun {
    pub run_id: uuid::Uuid,
    pub linked_ms: i64,
    /// The production run state as observed (`starting`, `running`, ...).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_state: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LedgerEvent {
    pub sequence: i64,
    pub conversation_id: uuid::Uuid,
    /// `task`, `request`, `response` or `continuation`.
    pub entity: String,
    pub entity_id: uuid::Uuid,
    pub entity_revision: i64,
    /// e.g. `task.created`, `request.satisfied`, `continuation.held`.
    pub event: String,
    pub actor: LedgerActor,
    pub channel: LedgerChannel,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command_id: Option<String>,
    pub occurred_ms: i64,
}

/// One actionable item of the owner's Needs-you list.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NeedsYouItem {
    pub request: LedgerRequest,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task_title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task_short_ref: Option<String>,
    /// Conversation title as shown in the sidebar, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub conversation_title: Option<String>,
    pub waiting_ms: i64,
}

/// A request card without a read-time sample, so an unchanged watch keeps its ETag.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NeedsYouRequest {
    pub request: LedgerRequest,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task_title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task_short_ref: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub conversation_title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub goal_review: Option<GoalReview>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<RequestSource>,
    /// Present only when the current request has a verified accepted question.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub question_anchor: Option<QuestionAnchor>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QuestionAnchor {
    pub completion_event_id: crate::EventId,
    pub acceptance_sequence: i64,
}

pub const HISTORICAL_QUESTION_KEY_PREFIX: &str = "historical-question:";

impl LedgerRequest {
    pub fn requires_historical_question_anchor(&self) -> bool {
        self.delivery == RequestDelivery::WebOnly
            && self.kind == RequestKind::Information
            && self.request_key.starts_with(HISTORICAL_QUESTION_KEY_PREFIX)
    }
}

impl QuestionAnchor {
    pub fn historical_request_key(&self) -> String {
        format!(
            "{HISTORICAL_QUESTION_KEY_PREFIX}{}",
            self.completion_event_id
        )
    }

    /// Proof for the narrowly scoped adoption of a whole historical reply.
    pub fn matches_historical_request(&self, request: &LedgerRequest, text: &str) -> bool {
        request.requires_historical_question_anchor()
            && request.request_key == self.historical_request_key()
            && is_exact_historical_question(text, &request.question)
    }
}

pub fn is_exact_historical_question(text: &str, question: &str) -> bool {
    // Historical replies have no R-number. A quote, excerpt or Markdown
    // block cannot establish that the reply asked this question.
    text.trim_end_matches(['\r', '\n']) == question
        && question == question.trim()
        && question.starts_with(char::is_alphanumeric)
        && question.ends_with('?')
        && !question.contains(['\n', '\r', '\\', '`', '<', '>'])
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GoalReview {
    pub goal_id: LedgerGoalId,
    pub current_objective: Option<String>,
}

impl NeedsYouRequest {
    pub fn is_optional_goal_review(&self) -> bool {
        self.goal_review.is_some() && !self.request.blocking
    }
}

/// `GET /api/v2/ledger/needs-you`. Counts include requests outside the card limit.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NeedsYouSnapshot {
    pub items: Vec<NeedsYouRequest>,
    pub by_conversation: std::collections::BTreeMap<String, u32>,
    pub total: u64,
    #[serde(default)]
    pub optional_goal_reviews: u64,
    pub truncated: bool,
    /// Also wakes an open Tasks view when a ledger event changes its details.
    pub snapshot_sequence: i64,
}

/// `GET /api/v2/ledger`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LedgerOverview {
    pub needs_you: Vec<NeedsYouItem>,
    /// Count of tasks per derived display state (states may overlap in the
    /// UI; these counts are of tasks, one state each).
    pub tasks_by_state: Vec<(DisplayState, u32)>,
    pub open_requests: u32,
    pub enrolled_conversations: u32,
    /// Event sequence this overview was read at.
    pub snapshot_sequence: i64,
    pub generated_ms: i64,
}

/// `GET /api/v2/ledger/tasks/{id}`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LedgerTaskDetail {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub turn_dispositions: Vec<LedgerTurnDisposition>,
    pub task: LedgerTask,
    pub requests: Vec<LedgerRequest>,
    /// Every response to this task's requests, including stale/conflicting.
    pub responses: Vec<LedgerResponse>,
    pub continuations: Vec<LedgerContinuation>,
    pub runs: Vec<LedgerTaskRun>,
    /// Most recent events of this task and its requests, newest last.
    pub events: Vec<LedgerEvent>,
    /// Typed waits and dependencies (who satisfied what, and why).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub dependencies: Vec<LedgerDependency>,
    /// System-originated continuations: cause, chain hop and admission.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub system_continuations: Vec<LedgerSystemContinuation>,
    /// Latest complete snapshot from the newest linked run, if it has one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_plan: Option<LedgerAgentPlan>,
}

/// Compact snapshot for an agent run (its own conversation only).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LedgerAgentSnapshot {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub turn_dispositions: Vec<LedgerTurnDisposition>,
    pub conversation_id: uuid::Uuid,
    #[serde(default)]
    pub run_id: Option<uuid::Uuid>,
    pub enrolled: bool,
    #[serde(default)]
    pub goals_enabled: bool,
    #[serde(default)]
    pub goals: Vec<LedgerGoal>,
    #[serde(default)]
    pub goals_total: u64,
    pub tasks: Vec<LedgerTask>,
    /// Unresolved requests plus requests answered since they were last seen.
    pub requests: Vec<LedgerRequest>,
    pub snapshot_sequence: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub current_work: Option<CurrentWork>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input_message_id: Option<uuid::Uuid>,
}
