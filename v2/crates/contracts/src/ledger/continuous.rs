//! Owner-authorized bounded continuation of one standing task.
use super::*;

pub const CONTINUOUS_MAX_WAKES: u8 = 24;
pub const CONTINUOUS_NO_PROGRESS: &str = "continuous_no_progress";
pub const CONTINUOUS_NO_PROGRESS_LINE: &str =
    "No progress: 2 passes, same priorities, outcome unchanged";
pub const CONTINUOUS_NO_PROGRESS_REQUEST: &str = "continuous-no-progress:";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ContinuousGoalPolicy {
    pub goal_id: LedgerGoalId,
    pub task_id: LedgerTaskId,
    pub expected_goal_revision: i64,
    pub expected_policy_revision: i64,
    /// Lifetime allowance for this goal. Zero disables it; edits never reset usage.
    pub max_wakes: u8,
}

impl ContinuousGoalPolicy {
    pub fn is_valid(&self) -> bool {
        !self.goal_id.0.is_nil()
            && !self.task_id.0.is_nil()
            && self.expected_goal_revision > 0
            && self.expected_policy_revision >= 0
            && self.max_wakes <= CONTINUOUS_MAX_WAKES
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IterationOutcome {
    Progress,
    Negative,
    Inconclusive,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IterationKind {
    #[default]
    Unknown,
    Measurement,
    OutcomeDelta,
    ActionChanged,
}

impl IterationKind {
    pub fn label(self) -> &'static str {
        match self {
            Self::Unknown => "Unknown",
            Self::Measurement => "Measurement only",
            Self::OutcomeDelta => "Outcome delta",
            Self::ActionChanged => "Action change",
        }
    }
}

/// A recommendation's scope within the current standing task. A continuation
/// never grants new permissions or substitutes for an existing approval.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ActionAuthority {
    InScope,
    Money,
    NewOutreach,
    Credentials,
    Irreversible,
    Policy,
}

impl ActionAuthority {
    pub fn decision(self) -> Option<&'static str> {
        match self {
            Self::InScope => None,
            Self::Money => Some("spending"),
            Self::NewOutreach => Some("outreach to a new party"),
            Self::Credentials => Some("credential use"),
            Self::Irreversible => Some("an irreversible action"),
            Self::Policy => Some("an owner policy decision"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RankedActionAuthority {
    pub action: String,
    pub authority: ActionAuthority,
}

/// Comparable facts and ordered concrete next actions for one pass.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct IterationAudit {
    pub kind: IterationKind,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub outcome_metric: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub priorities: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub attempted_action: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub action_authority: Vec<RankedActionAuthority>,
}

impl IterationAudit {
    pub fn authority(&self, action: &str) -> Option<ActionAuthority> {
        self.action_authority
            .iter()
            .find(|item| same_action(&item.action, action))
            .map(|item| item.authority)
    }

    fn is_valid(&self) -> bool {
        let line =
            |text: &str| valid_ledger_text(text, LEDGER_LINE_MAX) && !text.contains(['\n', '\r']);
        self.outcome_metric.as_deref().is_none_or(line)
            && self.attempted_action.as_deref().is_none_or(line)
            && self
                .priorities
                .as_ref()
                .is_none_or(|items| items.len() <= 8 && items.iter().all(|text| line(text)))
            && self.action_authority.len() <= 8
            && self
                .action_authority
                .iter()
                .enumerate()
                .all(|(index, item)| {
                    line(&item.action)
                        && self.priorities.as_ref().is_some_and(|items| {
                            items.iter().any(|action| same_action(action, &item.action))
                        })
                        && !self.action_authority[..index]
                            .iter()
                            .any(|other| same_action(&item.action, &other.action))
                })
            && (self.kind != IterationKind::ActionChanged || self.priorities.is_some())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ContinuousGoalResult {
    pub goal_id: LedgerGoalId,
    pub expected_goal_revision: i64,
    pub expected_task_revision: i64,
    pub expected_policy_revision: i64,
    /// Scoped task evidence. Omit it when the run produced no new evidence.
    /// The result receipt supplies the evidence ID to use for the decision.
    #[serde(default)]
    pub evidence_id: uuid::Uuid,
    pub outcome: IterationOutcome,
    /// Nested because the command's own "kind" identifies the ledger operation.
    #[serde(default)]
    pub iteration: IterationAudit,
}

impl ContinuousGoalResult {
    pub fn is_valid(&self) -> bool {
        !self.goal_id.0.is_nil()
            && self.expected_goal_revision > 0
            && self.expected_task_revision > 0
            && self.expected_policy_revision > 0
            && self.iteration.is_valid()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case", deny_unknown_fields)]
pub enum IterationDecision {
    Continue {
        action: String,
        reason: String,
        alternatives: Vec<RejectedAlternative>,
    },
    Wait {
        actor: String,
        condition: String,
        reason: String,
        /// A live task dependency. Without a key, use the task's scheduled check.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        dependency_key: Option<String>,
    },
    OwnerRequest {
        request_id: LedgerRequestId,
    },
    Stop {
        reason: String,
    },
    Complete {
        expected_goal_revision: i64,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RejectedAlternative {
    pub action: String,
    pub reason: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ContinuousGoalDecide {
    pub goal_id: LedgerGoalId,
    pub evidence_id: uuid::Uuid,
    pub decision: IterationDecision,
}

impl ContinuousGoalDecide {
    pub fn is_valid(&self) -> bool {
        !self.goal_id.0.is_nil() && !self.evidence_id.is_nil() && self.decision.is_valid()
    }
}

impl IterationDecision {
    fn is_valid(&self) -> bool {
        let line = |value: &str| {
            valid_ledger_text(value, LEDGER_LINE_MAX) && !value.contains(['\n', '\r'])
        };
        match self {
            Self::Continue {
                action,
                reason,
                alternatives,
            } => {
                let mut actions = std::collections::BTreeSet::from([action.trim().to_lowercase()]);
                line(action)
                    && line(reason)
                    && alternatives.len() <= 2
                    && alternatives.iter().all(|other| {
                        line(&other.action)
                            && line(&other.reason)
                            && actions.insert(other.action.trim().to_lowercase())
                    })
            }
            Self::Wait {
                actor,
                condition,
                reason,
                dependency_key,
            } => {
                line(actor)
                    && line(condition)
                    && line(reason)
                    && dependency_key.as_deref().is_none_or(valid_ledger_key)
            }
            Self::OwnerRequest { request_id } => !request_id.0.is_nil(),
            Self::Stop { reason } => line(reason),
            Self::Complete {
                expected_goal_revision,
            } => *expected_goal_revision > 0,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContinuousGoalStatus {
    pub task_id: LedgerTaskId,
    pub policy_revision: i64,
    pub max_wakes: u8,
    pub wakes_used: u32,
    pub hold: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status_line: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner_question: Option<String>,
    pub latest: Option<ContinuousIteration>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContinuousIteration {
    pub evidence_id: uuid::Uuid,
    pub result: String,
    pub outcome: IterationOutcome,
    #[serde(default)]
    pub kind: IterationKind,
    /// True when a fresh verified outcome mark supports the change. Absent for
    /// unknown results and older iterations that did not record verification.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verified_outcome_change: Option<bool>,
    /// The execution continuation whose run produced this result, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_continuation_id: Option<LedgerContinuationId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub outcome_metric: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub priorities: Option<Vec<String>>,
    #[serde(default)]
    pub no_progress_passes: u8,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub alternate_action: Option<String>,
    pub recorded_ms: i64,
    pub decision: Option<IterationDecision>,
    pub continuation_id: Option<LedgerContinuationId>,
    pub continuation_state: Option<String>,
    pub run_id: Option<uuid::Uuid>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_state: Option<String>,
    #[serde(default)]
    pub request_unpublished: bool,
}
