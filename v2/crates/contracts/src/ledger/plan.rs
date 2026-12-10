//! Owner-only, read-only plan metadata for a task's latest linked run.
use super::{Deserialize, Serialize};

pub const AGENT_PLAN_MAX_ITEMS: usize = 32;
pub const AGENT_PLAN_MAX_LABEL_BYTES: usize = 256;
pub const AGENT_PLAN_MAX_BYTES: usize = 8 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LedgerAgentPlanStatus {
    Pending,
    InProgress,
    Completed,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LedgerAgentPlanItem {
    pub text: String,
    pub status: LedgerAgentPlanStatus,
}

impl LedgerAgentPlanItem {
    pub fn is_bounded(&self) -> bool {
        self.text.len() <= AGENT_PLAN_MAX_LABEL_BYTES
            && !self.text.trim().is_empty()
            && !self.text.chars().any(char::is_control)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LedgerAgentPlanProvider {
    Codex,
    Claude,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LedgerAgentPlan {
    pub provider: LedgerAgentPlanProvider,
    pub items: Vec<LedgerAgentPlanItem>,
    pub updated_ms: i64,
}

impl std::fmt::Debug for LedgerAgentPlan {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LedgerAgentPlan")
            .field("provider", &self.provider)
            .field("updated_ms", &self.updated_ms)
            .finish_non_exhaustive()
    }
}
