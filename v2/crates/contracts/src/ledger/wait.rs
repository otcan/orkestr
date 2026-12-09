//! Typed waits and dependencies, and the bounded system-originated
//! continuations they cause (ORK-896, architecture 15.3, migration 0110).
//!
//! A system continuation runs with the standing authority of the
//! conversation's durable timers: it is admitted by the timer supervisor as
//! a labelled system input, never as an owner message, and it approves
//! nothing that is reserved to the owner.
use super::*;

/// Default: system continuations admitted per conversation in any hour
/// (owner decision of 8 December 2026; the owner may override it).
pub const LEDGER_SYSTEM_HOURLY_MAX: u32 = 6;
/// Default: system continuations admitted per conversation in any 24 hours.
pub const LEDGER_SYSTEM_DAILY_MAX: u32 = 24;
/// Default: consecutive system continuations since the owner's last input
/// or answer; at the limit the owner is asked for direction instead.
pub const LEDGER_SYSTEM_HOP_MAX: u8 = 3;
/// Largest owner overrides of the three limits (0 disables).
pub const LEDGER_SYSTEM_HOURLY_CEILING: u32 = 12;
pub const LEDGER_SYSTEM_DAILY_CEILING: u32 = 48;
pub const LEDGER_SYSTEM_HOP_CEILING: u8 = 5;
/// Largest serialized evidence of one satisfied dependency (bytes).
pub const LEDGER_DEPENDENCY_EVIDENCE_MAX: usize = 16_384;
/// Continuations one agent run may cause through `dependency.satisfy`.
pub const LEDGER_SYSTEM_PER_RUN_MAX: u32 = 3;
/// Farthest a `task.wait` may look ahead (90 days).
pub const LEDGER_WAIT_MAX_MS: i64 = 90 * 86_400_000;

/// An IANA timezone name as given (display only, never interpreted here).
pub fn valid_ledger_timezone(value: &str) -> bool {
    (1..=64).contains(&value.len()) && value.bytes().all(|b| b.is_ascii_graphic())
}

/// `task.wait`: the task waits until a time, its next check. It replaces
/// the task's open wait; one system continuation is scheduled for it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TaskWait {
    pub task_id: LedgerTaskId,
    /// UTC ms; later than now and at most [`LEDGER_WAIT_MAX_MS`] ahead.
    pub until_ms: i64,
    /// IANA timezone the time was given in.
    pub timezone: String,
    /// What the task waits for (shown to the owner and in the next turn).
    pub reason: String,
}
impl TaskWait {
    pub fn is_valid(&self) -> bool {
        self.until_ms > 0
            && valid_ledger_timezone(&self.timezone)
            && valid_ledger_text(&self.reason, LEDGER_LINE_MAX)
    }
}

/// `dependency.record`: a typed condition the task waits on. A
/// `task_outcome` names another task of the same conversation; the store
/// refuses an edge that would close a cycle.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DependencyRecord {
    pub task_id: LedgerTaskId,
    /// Stable per task; an identical repeat is unchanged.
    pub dependency_key: String,
    /// `task_outcome` or `fact` (a time is `task.wait`).
    pub dependency_kind: DependencyKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub upstream_task_id: Option<LedgerTaskId>,
    pub description: String,
}
impl DependencyRecord {
    pub fn is_valid(&self) -> bool {
        valid_ledger_key(&self.dependency_key)
            && self.dependency_kind != DependencyKind::ScheduledTime
            && (self.dependency_kind == DependencyKind::TaskOutcome)
                == self.upstream_task_id.is_some()
            && self.upstream_task_id != Some(self.task_id)
            && valid_ledger_text(&self.description, LEDGER_LINE_MAX)
    }
}

/// `dependency.satisfy`: one recorded dependency is met, with evidence and
/// the reason. When nothing else blocks the task this schedules a system
/// continuation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DependencySatisfy {
    pub task_id: LedgerTaskId,
    pub dependency_key: String,
    pub evidence: Vec<Evidence>,
    pub reason: String,
}
impl DependencySatisfy {
    pub fn is_valid(&self) -> bool {
        valid_ledger_key(&self.dependency_key)
            && (1..=LEDGER_EVIDENCE_MAX).contains(&self.evidence.len())
            && self.evidence.iter().all(Evidence::is_valid)
            && evidence_json_bound(&self.evidence) <= LEDGER_DEPENDENCY_EVIDENCE_MAX
            && valid_ledger_text(&self.reason, LEDGER_LINE_MAX)
    }
}

/// An upper bound of the evidence's JSON size: every byte that JSON escapes
/// counts as its longest escape, plus the field names and punctuation.
fn evidence_json_bound(evidence: &[Evidence]) -> usize {
    fn text(value: &str) -> usize {
        value
            .bytes()
            .map(|b| {
                if b < 0x20 || b == b'"' || b == b'\\' {
                    6
                } else {
                    1
                }
            })
            .sum::<usize>()
            + 2
    }
    evidence
        .iter()
        .map(|e| {
            64 + text(&e.reference) + text(&e.validation) + e.sha256.as_deref().map_or(0, text)
        })
        .sum::<usize>()
        + 2
}

/// The system continuation limits of one conversation: the defaults, or the
/// owner's override (`GET|PUT /api/v2/conversations/{id}/ledger/system-limits`,
/// owner browser session only). A 0 disables system continuations there.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LedgerSystemLimits {
    pub per_hour: u32,
    pub per_day: u32,
    pub max_hops: u8,
}
impl LedgerSystemLimits {
    pub const DEFAULT: Self = Self {
        per_hour: LEDGER_SYSTEM_HOURLY_MAX,
        per_day: LEDGER_SYSTEM_DAILY_MAX,
        max_hops: LEDGER_SYSTEM_HOP_MAX,
    };
    pub fn is_valid(&self) -> bool {
        self.per_hour <= LEDGER_SYSTEM_HOURLY_CEILING
            && self.per_day <= LEDGER_SYSTEM_DAILY_CEILING
            && self.max_hops <= LEDGER_SYSTEM_HOP_CEILING
    }
    /// Any limit of 0 disables system continuations in the conversation.
    pub fn disabled(&self) -> bool {
        self.per_hour == 0 || self.per_day == 0 || self.max_hops == 0
    }
}

/// The limits in force and whether they are the owner's override.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct LedgerSystemLimitsView {
    pub limits: LedgerSystemLimits,
    pub overridden: bool,
    pub defaults: LedgerSystemLimits,
}

/// One typed dependency of a task, as recorded and satisfied.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LedgerDependency {
    pub id: uuid::Uuid,
    pub task_id: LedgerTaskId,
    pub dependency_key: String,
    pub kind: DependencyKind,
    pub description: String,
    /// `scheduled_time`: when, and in which timezone it was given.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub until_ms: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timezone: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub upstream_task_id: Option<LedgerTaskId>,
    pub state: DependencyState,
    /// Who satisfied it: an agent run, or the system (a time reached).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub satisfied_by: Option<LedgerActor>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub satisfied_run_id: Option<uuid::Uuid>,
    /// The system continuation whose run satisfied it (a chain hop).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub satisfied_system_id: Option<LedgerContinuationId>,
    /// The upstream task revision a `task_outcome` was satisfied at.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub satisfied_version: Option<i64>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub evidence: Vec<Evidence>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub satisfied_reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub satisfied_ms: Option<i64>,
    pub created_ms: i64,
    pub updated_ms: i64,
}

/// One system-originated continuation of a task: its cause, chain hop and
/// admission. Once admitted it is also an ordinary continuation (same id).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LedgerSystemContinuation {
    pub id: LedgerContinuationId,
    pub task_id: LedgerTaskId,
    pub cause: SystemCause,
    pub dependency_id: uuid::Uuid,
    /// The system continuation whose run caused this one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_id: Option<LedgerContinuationId>,
    pub hop: u8,
    pub due_ms: i64,
    pub state: SystemContinuationState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deferral: Option<SystemDeferral>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retry_ms: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub closed: Option<SystemClosed>,
    /// The system input it was admitted with.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message_id: Option<uuid::Uuid>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub admitted_ms: Option<i64>,
    pub created_by: LedgerActor,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub created_run_id: Option<uuid::Uuid>,
    pub created_ms: i64,
    pub updated_ms: i64,
}

/// The system continuation a command scheduled (receipt).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SystemContinuationRef {
    pub id: LedgerContinuationId,
    pub state: SystemContinuationState,
    pub due_ms: i64,
    pub hop: u8,
}
