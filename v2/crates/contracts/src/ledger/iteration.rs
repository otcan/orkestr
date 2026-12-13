//! Public wire types for opt-in continuation of one linked task.
use super::*;

pub const GOAL_ITERATION_MAX_CHOICES: usize = 3;
pub const GOAL_ITERATION_MAX_BUDGET: u16 = 100;

/// Owner-only `goal.iteration.configure`. A zero budget turns iteration off.
/// The budget counts automatic dispatches and does not authorize spending.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GoalIterationConfigure {
    pub goal_id: LedgerGoalId,
    pub task_id: LedgerTaskId,
    pub expected_goal_revision: i64,
    pub expected_task_revision: i64,
    pub max_dispatches: u16,
}

impl GoalIterationConfigure {
    pub fn is_valid(&self) -> bool {
        !self.goal_id.0.is_nil()
            && !self.task_id.0.is_nil()
            && self.expected_goal_revision > 0
            && self.expected_task_revision > 0
            && self.max_dispatches <= GOAL_ITERATION_MAX_BUDGET
    }
}

/// Agent-only `goal.iteration.result`. Without a tool reference, the run
/// must have a matching terminal state and belong to this task. A tool
/// reference names a delivered worker result in the authenticated run.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GoalIterationResult {
    pub task_id: LedgerTaskId,
    pub expected_goal_revision: i64,
    pub expected_task_revision: i64,
    pub source: GoalEvent,
    pub summary: String,
}

impl GoalIterationResult {
    pub fn is_valid(&self) -> bool {
        !self.task_id.0.is_nil()
            && self.expected_goal_revision > 0
            && self.expected_task_revision > 0
            && self.source.is_valid()
            && valid_ledger_text(&self.summary, LEDGER_LINE_MAX)
    }
}

/// Agent-only `goal.iteration.decide`. An accepted decision closes the
/// pending iteration. Its chosen step is advisory to the admitted agent
/// and never confers authority beyond the linked task and existing grants.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GoalIterationDecide {
    pub goal_id: LedgerGoalId,
    pub iteration_id: uuid::Uuid,
    pub expected_goal_revision: i64,
    pub expected_task_revision: i64,
    pub choices: Vec<GoalIterationChoice>,
    pub decision: GoalIterationDecision,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GoalIterationChoice {
    pub key: String,
    pub action: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rejection: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum GoalIterationDecision {
    Continue { choice: String },
    Wait { until_ms: i64, timezone: String, reason: String },
    Hold {
        reason: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        request_id: Option<LedgerRequestId>,
    },
    Complete { reason: String },
}

impl GoalIterationDecide {
    pub fn is_valid(&self) -> bool {
        if self.goal_id.0.is_nil()
            || self.iteration_id.is_nil()
            || self.expected_goal_revision <= 0
            || self.expected_task_revision <= 0
            || !(1..=GOAL_ITERATION_MAX_CHOICES).contains(&self.choices.len())
        {
            return false;
        }
        let selected = match &self.decision {
            GoalIterationDecision::Continue { choice }
                if self.choices.iter().any(|option| &option.key == choice) => Some(choice),
            GoalIterationDecision::Wait { until_ms, timezone, reason }
                if *until_ms > 0
                    && (1..=64).contains(&timezone.len())
                    && valid_ledger_key(timezone)
                    && valid_ledger_text(reason, LEDGER_LINE_MAX) => None,
            GoalIterationDecision::Hold { reason, request_id }
                if request_id.is_none_or(|id| !id.0.is_nil())
                    && valid_ledger_text(reason, LEDGER_LINE_MAX) => None,
            GoalIterationDecision::Complete { reason }
                if valid_ledger_text(reason, LEDGER_LINE_MAX) => None,
            _ => return false,
        };
        self.choices.iter().enumerate().all(|(index, option)| {
            valid_ledger_key(&option.key)
                && valid_ledger_text(&option.action, LEDGER_LINE_MAX)
                && !self.choices[..index]
                    .iter()
                    .any(|previous| previous.key == option.key || previous.action == option.action)
                && if selected == Some(&option.key) {
                    option.rejection.is_none()
                } else {
                    option.rejection.as_deref().is_some_and(|reason| {
                        valid_ledger_text(reason, LEDGER_LINE_MAX)
                    })
                }
        })
    }
}

/// The durable evidence and decision shown in the ledger and Deep context.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GoalIteration {
    pub id: uuid::Uuid,
    pub result: GoalIterationResult,
    pub recorded_ms: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decision: Option<GoalIterationDecide>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub continuation: Option<SystemContinuationRef>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GoalIterationState {
    pub task_id: LedgerTaskId,
    pub max_dispatches: u16,
    pub dispatches: u16,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub latest: Option<GoalIteration>,
}
