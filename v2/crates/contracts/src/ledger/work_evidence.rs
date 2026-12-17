//! Typed source pointers and append-only meaningful progress.
use super::*;
use uuid::Uuid;

str_enum!(
    WorkEvidenceKind {
        Message = "message",
        Run = "run",
        PullRequest = "pull_request",
        Task = "task",
        Request = "request",
        Dependency = "dependency",
        ThreadAsk = "thread_ask",
        Receipt = "receipt",
    }
);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum EvidenceReceipt {
    LedgerEvent { sequence: i64 },
    GoalEvent { sequence: i64 },
}

impl EvidenceReceipt {
    pub fn from_source_id(value: &str) -> Option<Self> {
        let (goal, value) = match value.strip_prefix("goal:") {
            Some(sequence) => (true, sequence),
            None => (false, value),
        };
        let sequence: i64 = value.parse().ok()?;
        if sequence <= 0 || sequence.to_string() != value {
            return None;
        }
        Some(if goal {
            Self::GoalEvent { sequence }
        } else {
            Self::LedgerEvent { sequence }
        })
    }

    fn is_valid(self) -> bool {
        match self {
            Self::LedgerEvent { sequence } | Self::GoalEvent { sequence } => sequence > 0,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Verification {
    Reported,
    /// Exact persisted command receipt in the subject's conversation.
    Verified {
        receipt: EvidenceReceipt,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EvidenceInput {
    pub kind: WorkEvidenceKind,
    /// Canonical UUID, HTTPS pull request reference, or receipt sequence (prefix goal sequences with `goal:`).
    pub source_id: String,
    pub source_ms: i64,
    pub reason: String,
    pub verification: Verification,
}

impl EvidenceInput {
    fn is_valid(&self) -> bool {
        self.source_ms > 0
            && valid_ledger_text(&self.reason, LEDGER_LINE_MAX)
            && match self.verification {
                Verification::Reported => true,
                Verification::Verified { receipt } => receipt.is_valid(),
            }
            && match self.kind {
                WorkEvidenceKind::PullRequest => {
                    self.source_id.starts_with("https://") && valid_ledger_key(&self.source_id)
                }
                WorkEvidenceKind::Receipt => {
                    EvidenceReceipt::from_source_id(&self.source_id).is_some()
                }
                _ => Uuid::parse_str(&self.source_id)
                    .is_ok_and(|id| !id.is_nil() && id.to_string() == self.source_id),
            }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EvidenceRef {
    pub id: Uuid,
    pub recorded_by: LedgerActor,
    pub recorded_ms: i64,
    pub evidence: EvidenceInput,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkEvidenceRecord {
    pub subject: WorkSubject,
    pub expected_revision: i64,
    pub evidence: EvidenceInput,
}

impl WorkEvidenceRecord {
    pub(super) fn is_valid(&self) -> bool {
        super::work::valid_subject(self.subject, self.expected_revision) && self.evidence.is_valid()
    }
}

str_enum!(
    ProgressKind {
        Checkpoint = "checkpoint",
        Deliverable = "deliverable",
        BlockerResolution = "blocker_resolution",
    }
);

pub const VERIFIED_OUTCOME_WINDOW_MS: i64 = 24 * 60 * 60 * 1000;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkProgressRecord {
    pub subject: WorkSubject,
    pub expected_revision: i64,
    pub progress_kind: ProgressKind,
    pub summary: String,
    pub evidence: EvidenceInput,
}

impl WorkProgressRecord {
    pub(super) fn is_valid(&self) -> bool {
        super::work::valid_subject(self.subject, self.expected_revision)
            && valid_ledger_text(&self.summary, LEDGER_LINE_MAX)
            && self.evidence.is_valid()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProgressMark {
    pub subject: WorkSubject,
    pub progress_kind: ProgressKind,
    /// Receipt event time for verified progress, claimed source time for a report.
    pub occurred_ms: i64,
    pub summary: String,
    pub evidence: EvidenceRef,
    /// Present only when message evidence resolves in the subject's conversation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message_sequence: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkRevision {
    pub subject: WorkSubject,
    pub revision: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub evidence_id: Option<Uuid>,
}
