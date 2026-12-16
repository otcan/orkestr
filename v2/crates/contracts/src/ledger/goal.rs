//! Goals describe conversation-level outcomes. A proposed objective lives on
//! an ordinary owner decision card until an explicit answer accepts it.
use super::*;

pub const GOALS_PER_CONVERSATION: usize = 32;
pub const GOAL_CHANGE_NOTE: &str = "[The owner changed your goals. Re-read your ledger snapshot.]";
pub const GOAL_OBJECTIVE_MAX: usize = 2_000;
pub const GOAL_BLOCKERS_MAX: usize = 8;
pub const GOAL_EVIDENCE_MAX: usize = 8;
pub const GOAL_TASKS_MAX: usize = 16;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GoalStatus {
    Active,
    Paused,
    Done,
    Failed,
    #[default]
    Unknown,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GoalOwner {
    Owner,
    Agent,
    Coordinator,
    #[default]
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum GoalEvidence {
    Message { id: uuid::Uuid },
    Run { id: uuid::Uuid },
    PullRequest { reference: String },
}

/// Optional notes, including earlier records with ownership metadata.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(untagged)]
pub enum GoalBlocker {
    Named(NamedBlocker),
    Legacy(String),
}

impl GoalBlocker {
    pub fn text(&self) -> &str {
        match self {
            Self::Named(note) => &note.text,
            Self::Legacy(text) => text,
        }
    }

    pub(super) fn valid_list(notes: &[Self]) -> bool {
        notes.len() <= GOAL_BLOCKERS_MAX
            && notes.iter().all(|note| {
                valid_ledger_text(note.text(), 200) && !note.text().contains(['\n', '\r'])
            })
    }
}

impl GoalEvidence {
    fn is_valid(&self) -> bool {
        match self {
            Self::Message { id } | Self::Run { id } => !id.is_nil(),
            Self::PullRequest { reference } => {
                valid_ledger_key(reference) && reference.starts_with("https://")
            }
        }
    }
}

/// The goal's factual state. The objective changes only by accepting a
/// proposal. Recommendations are advisory text.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct GoalState {
    pub title: String,
    pub objective: Option<String>,
    pub status: GoalStatus,
    pub owner: GoalOwner,
    /// Durable provenance of an explicit owner edit, independent of last actor.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub owner_authored: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub priority: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notify_revision: Option<i64>,
    pub as_of_ms: Option<i64>,
    pub progress: Option<String>,
    pub evidence: Vec<GoalEvidence>,
    pub blockers: Vec<GoalBlocker>,
    #[serde(default)]
    pub linked_task_ids: Vec<LedgerTaskId>,
    pub next_recommendation: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LedgerGoal {
    pub id: LedgerGoalId,
    #[serde(flatten)]
    pub state: GoalState,
    #[serde(default)]
    pub kind: IterationKind,
    pub revision: i64,
    #[serde(default)]
    pub updated_ms: Option<i64>,
    pub source_failure: Option<GoalFailure>,
    pub last_actor: LedgerActor,
    pub last_agent_run_id: Option<uuid::Uuid>,
    pub pending_decision: Option<LedgerRequest>,
    pub latest_decision: Option<RequestRef>,
    #[serde(default)]
    pub work_fields: WorkFields,
    #[serde(default)]
    pub last_verified_progress: Option<ProgressMark>,
    /// What Core found when it checked the latest recorded completion.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub completion_check: Option<GoalCompletionCheck>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub continuous: Option<ContinuousGoalStatus>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub continuous_task_options: Vec<LedgerTaskId>,
    /// Original fields when the read model overlays a proposal or task pause.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recorded: Option<GoalRecordedFields>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GoalCompletionFinding {
    NoMatchingSuccessor,
    MultipleMatchingSuccessors,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GoalCompletionCheck {
    pub finding: GoalCompletionFinding,
    pub task_id: LedgerTaskId,
    pub task_short_ref: String,
    pub task_revision: i64,
    pub completion_event_sequence: i64,
    pub checked_ms: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GoalRecordedFields {
    pub status: GoalStatus,
    pub next_step: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GoalFields {
    pub title: String,
    pub objective: String,
    pub status: GoalStatus,
    pub progress: Option<String>,
    pub next_step: Option<String>,
}

impl GoalFields {
    pub fn is_valid(&self) -> bool {
        matches!(
            self.status,
            GoalStatus::Active | GoalStatus::Paused | GoalStatus::Done
        ) && valid_ledger_text(&self.title, LEDGER_TITLE_MAX)
            && valid_ledger_text(&self.objective, GOAL_OBJECTIVE_MAX)
            && self
                .progress
                .as_deref()
                .is_none_or(|v| valid_ledger_text(v, LEDGER_LINE_MAX))
            && self
                .next_step
                .as_deref()
                .is_none_or(|v| valid_ledger_text(v, LEDGER_LINE_MAX))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum GoalSetTarget {
    Create {
        conversation_id: crate::ConversationId,
    },
    Edit {
        goal_id: LedgerGoalId,
        expected_revision: i64,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GoalSet {
    pub target: GoalSetTarget,
    pub fields: GoalFields,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub position: Option<u32>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub tell_thread: bool,
}

impl GoalSet {
    pub(super) fn is_valid(&self) -> bool {
        let target = match &self.target {
            GoalSetTarget::Create { conversation_id } => !conversation_id.0.is_nil(),
            GoalSetTarget::Edit {
                goal_id,
                expected_revision,
            } => !goal_id.0.is_nil() && *expected_revision > 0,
        };
        target
            && self.fields.is_valid()
            && self
                .position
                .is_none_or(|position| (1..=GOALS_PER_CONVERSATION as u32).contains(&position))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GoalRef {
    pub id: LedgerGoalId,
    pub revision: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GoalFailure {
    pub run_id: uuid::Uuid,
    pub tool_ref: Option<String>,
    pub reason_code: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct GoalPage {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub brief: Option<ThreadBrief>,
    pub goals_enabled: bool,
    pub goals: Vec<LedgerGoal>,
    pub total: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GoalUpdate {
    pub goal_id: LedgerGoalId,
    /// Required for the first update only. Identity stays stable thereafter.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status: Option<GoalStatus>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub owner: Option<GoalOwner>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub as_of_ms: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub progress: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next_step: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub evidence: Option<Vec<GoalEvidence>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub blockers: Option<Vec<GoalBlocker>>,
    /// Accepted for older clients. Task membership is edited by `task.set_goal`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub linked_task_ids: Option<Vec<LedgerTaskId>>,
}
impl GoalUpdate {
    pub(super) fn is_valid(&self) -> bool {
        !self.goal_id.0.is_nil()
            && self
                .title
                .as_deref()
                .is_none_or(|v| valid_ledger_text(v, LEDGER_TITLE_MAX))
            && self
                .progress
                .as_deref()
                .is_none_or(|v| valid_ledger_text(v, LEDGER_LINE_MAX))
            && self
                .next_step
                .as_deref()
                .is_none_or(|v| valid_ledger_text(v, LEDGER_LINE_MAX))
            && self.as_of_ms.is_none_or(|v| v > 0)
            && self.evidence.as_ref().is_none_or(|items| {
                items.len() <= GOAL_EVIDENCE_MAX && items.iter().all(GoalEvidence::is_valid)
            })
            && self.blockers.as_deref().is_none_or(GoalBlocker::valid_list)
            && self.linked_task_ids.as_ref().is_none_or(|items| {
                items.len() <= GOAL_TASKS_MAX && items.iter().all(|v| !v.0.is_nil())
            })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GoalPropose {
    pub goal_id: LedgerGoalId,
    pub objective: String,
    pub next_recommendation: String,
}
impl GoalPropose {
    pub(super) fn is_valid(&self) -> bool {
        !self.goal_id.0.is_nil()
            && valid_ledger_text(&self.objective, GOAL_OBJECTIVE_MAX)
            && valid_ledger_text(&self.next_recommendation, LEDGER_LINE_MAX)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GoalEventKind {
    Completed,
    Failed,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GoalEvent {
    pub goal_id: LedgerGoalId,
    pub event_kind: GoalEventKind,
    /// Without a tool reference, Core validates the referenced run's result.
    pub run_id: uuid::Uuid,
    /// Stable tool invocation or operation receipt in the authenticated run.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool_ref: Option<String>,
    pub reason_code: String,
}
impl GoalEvent {
    pub(super) fn is_valid(&self) -> bool {
        !self.goal_id.0.is_nil()
            && !self.run_id.is_nil()
            && self.tool_ref.as_deref().is_none_or(valid_ledger_key)
            && (1..=48).contains(&self.reason_code.len())
            && self
                .reason_code
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
    }
}
