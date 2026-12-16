//! Bounded changes to canonical work during an authenticated primary turn.
use super::*;
use uuid::Uuid;

pub const WORK_COMMIT_PART_PREFIX: &str = "work-part:";
const MAX_CHANGES: usize = 8;

/// The revision of the scoped reads that a work commit relies on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkSnapshotRevision {
    pub ledger: i64,
    pub goals: i64,
    pub turns: i64,
    pub run_disposition: i64,
    pub brief: i64,
    pub owner_input: i64,
    pub scope_message_id: Uuid,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkCommit {
    pub source_run_id: Uuid,
    pub expected_work_revision: WorkSnapshotRevision,
    #[serde(default)]
    pub changes: Vec<WorkChange>,
    /// Existing turn disposition, recorded after the changes in this transaction.
    /// Its own expected revision comes from the read. Task revisions refer to
    /// the task after the preceding changes, as in a standalone disposition.
    pub next: Option<TurnDispositionRecord>,
}

impl WorkCommit {
    pub(super) fn is_valid(&self) -> bool {
        !self.source_run_id.is_nil()
            && self.changes.len() <= MAX_CHANGES
            && (!self.changes.is_empty() || self.next.is_some())
            && self
                .next
                .as_ref()
                .is_none_or(|next| next.run_id == self.source_run_id && next.is_valid())
            && self.changes.iter().all(WorkChange::is_valid)
    }
}

/// The allowlist excludes responses, control changes, grants and dispatch.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum WorkChange {
    FollowOn(WorkFollowOn),
    Checkpoint(TaskCheckpoint),
    Complete(TaskComplete),
    Fields(WorkFieldsUpdate),
    Evidence(WorkEvidenceRecord),
    Progress(WorkProgressRecord),
    Dependency(DependencyRecord),
    Wait(TaskWait),
    OpenRequest(RequestOpen),
    Goal(GoalUpdate),
    Brief(WorkBriefUpdate),
    Attention(WorkAttentionUpdate),
}

impl WorkChange {
    fn is_valid(&self) -> bool {
        match self {
            Self::FollowOn(change) => change.is_valid(),
            Self::Checkpoint(change) => {
                change.expected_revision.is_some()
                    && LedgerCommand::TaskCheckpoint(change.clone()).is_valid()
            }
            Self::Complete(change) => {
                change.expected_revision.is_some()
                    && LedgerCommand::TaskComplete(change.clone()).is_valid()
            }
            Self::Fields(change) => change.is_valid(),
            Self::Evidence(change) => change.is_valid(),
            Self::Progress(change) => change.is_valid(),
            Self::Dependency(change) => LedgerCommand::DependencyRecord(change.clone()).is_valid(),
            Self::Wait(change) => LedgerCommand::TaskWait(change.clone()).is_valid(),
            Self::OpenRequest(change) => LedgerCommand::RequestOpen(change.clone()).is_valid(),
            Self::Goal(change) => {
                change.owner.is_none_or(|owner| owner == GoalOwner::Agent)
                    && change.linked_task_ids.is_none()
                    && change.is_valid()
            }
            Self::Brief(change) => change.is_valid(),
            Self::Attention(change) => change.is_valid(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkFollowOn {
    /// Use the same task key for subsequent commits about this deliverable.
    pub task: TaskCreate,
    pub goal_id: LedgerGoalId,
    pub source_message_id: Uuid,
    pub next_step: String,
}

impl WorkFollowOn {
    fn is_valid(&self) -> bool {
        !self.goal_id.0.is_nil()
            && !self.source_message_id.is_nil()
            && self.task.registration.is_none()
            && LedgerCommand::TaskCreate(self.task.clone()).is_valid()
            && short_line(&self.next_step)
    }
}

/// Checked owner-input provenance. This reference conveys no action grant.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkAuthoritySource {
    pub message_id: Uuid,
    pub goal_id: LedgerGoalId,
}

/// Recorded context for the current thread. Purpose, tasks, results and state
/// continue to come from the canonical records in the same projection.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkBrief {
    pub approach: Option<String>,
    pub lesson: Option<String>,
    pub constraints: Option<String>,
}

/// Missing fields retain their value. An empty string clears the field.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkBriefUpdate {
    pub approach: Option<String>,
    pub lesson: Option<String>,
    pub constraints: Option<String>,
}

impl WorkBriefUpdate {
    fn is_valid(&self) -> bool {
        let fields = [&self.approach, &self.lesson, &self.constraints];
        fields.iter().any(|field| field.is_some())
            && fields
                .into_iter()
                .flatten()
                .all(|text| text.is_empty() || short_line(text))
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkAttention {
    pub affected_action: Option<String>,
    pub resurface_when: Option<String>,
    /// Presentation only. This never approves, declines or closes the request.
    #[serde(default)]
    pub dormant: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub presentation: Option<WorkPresentation>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resurfaced_ms: Option<i64>,
}

/// The existing question source and conversation delivery journal. A recorded
/// source is not evidence that the owner read it or agreed with it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkPresentation {
    pub source: RequestSource,
    pub recorded_ms: i64,
    pub delivery_recorded_ms: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case", deny_unknown_fields)]
pub enum WorkAttentionChange {
    Dormant,
    Resurface {
        reason: String,
        basis: WorkAttentionBasis,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum WorkAttentionBasis {
    NewEvidence { receipt: EvidenceReceipt },
    ChangedCircumstance { receipt: EvidenceReceipt },
    OwnerRequest { message_id: Uuid },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkAttentionUpdate {
    pub request_id: LedgerRequestId,
    pub expected_request_revision: i64,
    pub affected_action: Option<String>,
    pub resurface_when: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub presentation: Option<WorkAttentionChange>,
}

impl WorkAttentionUpdate {
    fn is_valid(&self) -> bool {
        let fields = [&self.affected_action, &self.resurface_when];
        !self.request_id.0.is_nil()
            && self.expected_request_revision > 0
            && (fields.iter().any(|field| field.is_some()) || self.presentation.is_some())
            && fields
                .into_iter()
                .flatten()
                .all(|text| text.is_empty() || short_line(text))
            && self
                .presentation
                .as_ref()
                .is_none_or(|change| match change {
                    WorkAttentionChange::Dormant => true,
                    WorkAttentionChange::Resurface { reason, basis } => {
                        short_line(reason)
                            && match basis {
                                WorkAttentionBasis::NewEvidence { receipt }
                                | WorkAttentionBasis::ChangedCircumstance { receipt } => {
                                    match receipt {
                                        EvidenceReceipt::LedgerEvent { sequence }
                                        | EvidenceReceipt::GoalEvent { sequence } => *sequence > 0,
                                    }
                                }
                                WorkAttentionBasis::OwnerRequest { message_id } => {
                                    !message_id.is_nil()
                                }
                            }
                    }
                })
    }
}

fn short_line(value: &str) -> bool {
    valid_ledger_text(value, 240) && !value.contains(['\n', '\r'])
}
