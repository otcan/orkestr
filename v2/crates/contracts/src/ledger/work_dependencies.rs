use super::*;
use uuid::Uuid;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BlockerKnowledge {
    #[default]
    Unknown,
    NoBlocker,
    Waiting,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "source", rename_all = "snake_case")]
pub enum WorkDependencySource {
    M2 {
        dependency: Box<LedgerDependency>,
    },
    Request {
        id: LedgerRequestId,
        blocking: bool,
        response_id: Option<LedgerResponseId>,
    },
    ThreadAsk {
        id: Uuid,
        returned: Option<String>,
        reply_message_id: Option<Uuid>,
        collected_run_id: Option<Uuid>,
    },
    ThreadHandoff {
        id: Uuid,
        revision: i64,
        receiver_task_id: Option<LedgerTaskId>,
        decision_run_id: Option<Uuid>,
    },
    Recorded,
    Continuation {
        id: LedgerContinuationId,
        system: bool,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum DependencySubject {
    Task { id: LedgerTaskId },
    Goal { id: LedgerGoalId },
    Thread { id: crate::ConversationId },
}

impl From<WorkSubject> for DependencySubject {
    fn from(value: WorkSubject) -> Self {
        match value {
            WorkSubject::Task { id } => Self::Task { id },
            WorkSubject::Goal { id } => Self::Goal { id },
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkDependency {
    pub subject: DependencySubject,
    pub condition: String,
    pub actor: ResponsibleParty,
    pub reason: Option<String>,
    pub state: String,
    pub inferred: bool,
    pub evidence: Vec<EvidenceRef>,
    #[serde(flatten)]
    pub source: WorkDependencySource,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkDependencies {
    pub blockers: BlockerKnowledge,
    pub rows: Vec<WorkDependency>,
    /// Exact count within the traversed graph. When traversal is capped, this
    /// is a lower bound for the full graph.
    pub total: u64,
    pub rows_truncated: bool,
    pub traversal_truncated: bool,
    pub cycle_detected: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkDetail {
    pub subject: WorkSubject,
    pub revision: i64,
    pub fields: WorkFields,
    pub evidence: Vec<EvidenceRef>,
    pub evidence_total: u64,
    pub last_reported_progress: Option<ProgressMark>,
    pub last_verified_progress: Option<ProgressMark>,
    pub dependencies: WorkDependencies,
}
