//! Advisory signals derived from owner-scoped Core evidence.
use crate::{
    ledger::{EvidenceInput, LedgerGoalId, LedgerTaskId},
    ConversationId,
};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SignalKind {
    AgentFinishedObjectiveOpen,
    OwnerRequestWithoutCard,
    WaitingOnAgent,
    ExternalResponseOverdue,
    RunningWithoutVerifiedProgress,
    NoActiveTaskObjectiveOpen,
    ExecutionFailed,
    StateUnverifiable,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SignalState {
    Raised,
    Suppressed,
    Recovered,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum SignalScope {
    Task { id: LedgerTaskId },
    Goal { id: LedgerGoalId },
    Conversation { id: ConversationId },
}

/// Sources outside the ledger's work-evidence command vocabulary.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CoreSignalSource {
    InboxEvent,
    AcceptanceEvent,
    GoalRecord,
    WindowOpenFailure,
    CutRetryDisposition,
    TimerClaim,
    ArchiveSource,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum SignalEvidence {
    Work {
        evidence: EvidenceInput,
    },
    Core {
        kind: CoreSignalSource,
        source_id: String,
        source_ms: i64,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NeglectSignal {
    pub key: String,
    pub conversation_id: ConversationId,
    pub scope: SignalScope,
    pub kind: SignalKind,
    pub state: SignalState,
    pub reason: String,
    pub rationale: String,
    pub evidence: Vec<SignalEvidence>,
    pub suggested_next_action: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SignalPreview {
    pub raised_total: u64,
    pub rows: Vec<NeglectSignal>,
}

impl SignalPreview {
    pub fn is_empty(&self) -> bool {
        self.rows.is_empty()
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SignalListQuery {
    pub conversation: Option<ConversationId>,
    pub limit: Option<u32>,
    pub cursor: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SignalListPage {
    pub rows: Vec<NeglectSignal>,
    pub total: u64,
    pub next_cursor: Option<String>,
    pub truncated: bool,
}
