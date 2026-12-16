//! Typed ledger commands and their durable receipts.
use super::*;

/// `POST` body of every ledger mutation (owner, agent and adapter surfaces).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LedgerCommandEnvelope {
    /// Stable client key. Same key + same command = the original receipt.
    pub command_id: String,
    pub command: LedgerCommand,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", deny_unknown_fields)]
pub enum LedgerCommand {
    #[serde(rename = "turn.disposition")]
    TurnDisposition(TurnDispositionRecord),
    #[serde(rename = "task.create")]
    TaskCreate(TaskCreate),
    #[serde(rename = "task.checkpoint")]
    TaskCheckpoint(TaskCheckpoint),
    #[serde(rename = "task.complete")]
    TaskComplete(TaskComplete),
    #[serde(rename = "task.control")]
    TaskControl(TaskControlCommand),
    #[serde(rename = "request.open")]
    RequestOpen(RequestOpen),
    #[serde(rename = "request.publish")]
    RequestPublish(RequestPublish),
    #[serde(rename = "request.attach_source")]
    RequestAttachSource(RequestAttachSource),
    /// Agent-only information request, published with its accepted thread reply.
    #[serde(rename = "request.stage")]
    RequestStage(RequestOpen),
    /// Agent-only recovery of a previously published information question.
    #[serde(rename = "request.adopt_question")]
    RequestAdoptQuestion(RequestAdoptQuestion),
    #[serde(rename = "request.cancel")]
    RequestCancel(RequestCancel),
    /// Owner browser only: link one unlinked request and advance its revision.
    #[serde(rename = "request.link_task")]
    RequestLinkTask(RequestLinkTask),
    #[serde(rename = "request.respond")]
    RequestRespond(RequestRespond),
    /// Agent only: bind the owner's own message to a request. The server
    /// verifies the message author is the owner; the agent's interpretation
    /// never creates authority of its own.
    #[serde(rename = "request.bind_message")]
    RequestBindMessage(RequestBindMessage),
    /// Agent only (ORK-896): the task waits until a time (its next check).
    #[serde(rename = "task.wait")]
    TaskWait(TaskWait),
    /// Agent only: a typed dependency of a task in its own conversation.
    #[serde(rename = "dependency.record")]
    DependencyRecord(DependencyRecord),
    /// Agent only: a recorded dependency is met (with evidence and reason).
    #[serde(rename = "dependency.satisfy")]
    DependencySatisfy(DependencySatisfy),
    #[serde(rename = "task.owner_create")]
    TaskOwnerCreate(TaskOwnerCreate),
    #[serde(rename = "task.owner_edit")]
    TaskOwnerEdit(TaskOwnerEdit),
    #[serde(rename = "task.set_goal")]
    TaskSetGoal(TaskSetGoal),
    #[serde(rename = "task.link_message")]
    TaskLinkMessage(TaskMessageLink),
    #[serde(rename = "task.unlink_message")]
    TaskUnlinkMessage(TaskMessageLink),
    #[serde(rename = "task.not_a_task")]
    TaskNotATask(TaskNotATask),
    #[serde(rename = "goal.continuous_policy")]
    ContinuousGoalPolicy(ContinuousGoalPolicy),
    #[serde(rename = "goal.iteration_result")]
    ContinuousGoalResult(ContinuousGoalResult),
    #[serde(rename = "goal.iteration_decide")]
    ContinuousGoalDecide(ContinuousGoalDecide),
    #[serde(rename = "goal.set")]
    GoalSet(GoalSet),
    #[serde(rename = "goal.update")]
    GoalUpdate(GoalUpdate),
    #[serde(rename = "goal.propose")]
    GoalPropose(GoalPropose),
    #[serde(rename = "goal.event")]
    GoalEvent(GoalEvent),
    #[serde(rename = "work.fields.update")]
    WorkFieldsUpdate(WorkFieldsUpdate),
    #[serde(rename = "work.evidence.record")]
    WorkEvidenceRecord(WorkEvidenceRecord),
    #[serde(rename = "work.progress.record")]
    WorkProgressRecord(WorkProgressRecord),
    #[serde(rename = "work.unassigned")]
    WorkUnassigned(WorkUnassigned),
    #[serde(rename = "work.commit")]
    WorkCommit(Box<WorkCommit>),
}
impl LedgerCommand {
    pub fn kind(&self) -> &'static str {
        match self {
            Self::TurnDisposition(_) => "turn.disposition",
            Self::TaskCreate(_) => "task.create",
            Self::TaskCheckpoint(_) => "task.checkpoint",
            Self::TaskComplete(_) => "task.complete",
            Self::TaskControl(_) => "task.control",
            Self::RequestOpen(_) => "request.open",
            Self::RequestPublish(_) => "request.publish",
            Self::RequestAttachSource(_) => "request.attach_source",
            Self::RequestStage(_) => "request.stage",
            Self::RequestAdoptQuestion(_) => "request.adopt_question",
            Self::RequestCancel(_) => "request.cancel",
            Self::RequestLinkTask(_) => "request.link_task",
            Self::RequestRespond(_) => "request.respond",
            Self::RequestBindMessage(_) => "request.bind_message",
            Self::TaskWait(_) => "task.wait",
            Self::DependencyRecord(_) => "dependency.record",
            Self::DependencySatisfy(_) => "dependency.satisfy",
            Self::TaskOwnerCreate(_) => "task.owner_create",
            Self::TaskOwnerEdit(_) => "task.owner_edit",
            Self::TaskSetGoal(_) => "task.set_goal",
            Self::TaskLinkMessage(_) => "task.link_message",
            Self::TaskUnlinkMessage(_) => "task.unlink_message",
            Self::TaskNotATask(_) => "task.not_a_task",
            Self::ContinuousGoalPolicy(_) => "goal.continuous_policy",
            Self::ContinuousGoalResult(_) => "goal.iteration_result",
            Self::ContinuousGoalDecide(_) => "goal.iteration_decide",
            Self::GoalSet(_) => "goal.set",
            Self::GoalUpdate(_) => "goal.update",
            Self::GoalPropose(_) => "goal.propose",
            Self::GoalEvent(_) => "goal.event",
            Self::WorkProgressRecord(_) => "work.progress.record",
            Self::WorkEvidenceRecord(_) => "work.evidence.record",
            Self::WorkFieldsUpdate(_) => "work.fields.update",
            Self::WorkUnassigned(_) => "work.unassigned",
            Self::WorkCommit(_) => "work.commit",
        }
    }
    /// Shape validation only; state rules are the store's.
    pub fn is_valid(&self) -> bool {
        match self {
            Self::TurnDisposition(c) => c.is_valid(),
            Self::TaskCreate(c) => c.is_valid(),
            Self::TaskCheckpoint(c) => c.is_valid(),
            Self::TaskComplete(c) => c.is_valid(),
            Self::TaskControl(c) => c.is_valid(),
            Self::RequestOpen(c) => c.is_valid(),
            Self::RequestPublish(c) => c.is_valid(),
            Self::RequestAttachSource(c) => c.is_valid(),
            Self::RequestStage(c) => {
                c.is_valid()
                    && c.task_id.is_some()
                    && c.blocking
                    && matches!(
                        c.request_kind,
                        RequestKind::Information | RequestKind::Choice
                    )
                    && c.context.is_some()
                    && !c.question.contains(['\r', '\n'])
            }
            Self::RequestAdoptQuestion(c) => c.is_valid(),
            Self::RequestCancel(c) => {
                c.reason.as_deref().is_none_or(line)
                    && c.expected_request_revision
                        .is_none_or(|revision| revision > 0)
            }
            Self::RequestLinkTask(c) => c.is_valid(),
            Self::RequestRespond(c) => {
                c.expected_request_revision > 0
                    && c.response.is_valid()
                    && c.source.as_ref().is_none_or(valid_question_anchor)
            }
            Self::RequestBindMessage(c) => {
                c.expected_request_revision > 0
                    && c.response.is_valid()
                    && !c.source_message_id.is_nil()
            }
            Self::TaskWait(c) => c.is_valid(),
            Self::DependencyRecord(c) => c.is_valid(),
            Self::DependencySatisfy(c) => c.is_valid(),
            Self::TaskOwnerCreate(c) => c.is_valid(),
            Self::TaskOwnerEdit(c) => c.is_valid(),
            Self::TaskSetGoal(c) => c.is_valid(),
            Self::TaskLinkMessage(c) => c.is_valid(),
            Self::TaskUnlinkMessage(c) => c.is_valid(),
            Self::TaskNotATask(c) => c.is_valid(),
            Self::ContinuousGoalPolicy(c) => c.is_valid(),
            Self::ContinuousGoalResult(c) => c.is_valid(),
            Self::ContinuousGoalDecide(c) => c.is_valid(),
            Self::GoalSet(c) => c.is_valid(),
            Self::GoalUpdate(c) => c.is_valid(),
            Self::GoalPropose(c) => c.is_valid(),
            Self::GoalEvent(c) => c.is_valid(),
            Self::WorkProgressRecord(c) => c.is_valid(),
            Self::WorkEvidenceRecord(c) => c.is_valid(),
            Self::WorkFieldsUpdate(c) => c.is_valid(),
            Self::WorkUnassigned(c) => c.is_valid(),
            Self::WorkCommit(c) => c.is_valid(),
        }
    }
}
impl LedgerCommandEnvelope {
    pub fn is_valid(&self) -> bool {
        valid_ledger_key(&self.command_id)
            && !self.command_id.starts_with(WORK_COMMIT_PART_PREFIX)
            && self.command.is_valid()
            && match &self.command {
                LedgerCommand::WorkUnassigned(command) => self.command_id == command.command_id(),
                _ => !self.command_id.starts_with(UNASSIGNED_KEY_PREFIX),
            }
    }
}

fn line(value: &str) -> bool {
    valid_ledger_text(value, LEDGER_LINE_MAX)
}

const UNASSIGNED_KEY_PREFIX: &str = "unassigned-work:";

/// A report from the current primary agent that substantial work on the
/// original owner input still lacks a task association. This grants no authority.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkUnassigned {
    pub run_id: uuid::Uuid,
    pub source_message_id: uuid::Uuid,
    pub next_action: String,
}

impl WorkUnassigned {
    pub fn command_id(&self) -> String {
        format!("{UNASSIGNED_KEY_PREFIX}{}", self.source_message_id)
    }

    fn is_valid(&self) -> bool {
        !self.run_id.is_nil()
            && !self.source_message_id.is_nil()
            && valid_ledger_text(&self.next_action, 200)
            && !self.next_action.contains(['\n', '\r'])
    }
}

/// Create a task in the caller's conversation. The same `task_key` in the
/// same conversation always names the same task (a later run that creates it
/// again gets the existing one back when the content is identical).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TaskCreate {
    pub task_key: String,
    pub title: String,
    pub outcome: String,
    /// Concrete acceptance criteria, evaluated at completion.
    pub acceptance: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub priority: Option<u8>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deadline_ms: Option<i64>,
    /// IANA timezone the deadline was given in.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deadline_timezone: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_task_id: Option<LedgerTaskId>,
    /// `planned` or `active` (default `active`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lifecycle: Option<TaskLifecycle>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub registration: Option<TaskAutoRegistration>,
}
impl TaskCreate {
    pub fn is_valid(&self) -> bool {
        valid_ledger_key(&self.task_key)
            && valid_ledger_text(&self.title, LEDGER_TITLE_MAX)
            && valid_ledger_text(&self.outcome, LEDGER_TEXT_MAX)
            && valid_ledger_text(&self.acceptance, LEDGER_TEXT_MAX)
            && self.priority.is_none_or(|p| p <= LEDGER_PRIORITY_MAX)
            && self
                .registration
                .as_ref()
                .is_none_or(TaskAutoRegistration::is_valid)
            && self.deadline_ms.is_none_or(|d| d > 0)
            && self.deadline_timezone.as_deref().is_none_or(|z| {
                (1..=64).contains(&z.len()) && z.bytes().all(|b| b.is_ascii_graphic())
            })
            && self
                .lifecycle
                .is_none_or(|l| matches!(l, TaskLifecycle::Planned | TaskLifecycle::Active))
    }
}

/// Record accepted progress and the expected next action.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TaskCheckpoint {
    pub task_id: LedgerTaskId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_revision: Option<i64>,
    pub checkpoint: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_step: Option<String>,
}
impl TaskCheckpoint {
    pub fn is_valid(&self) -> bool {
        self.expected_revision.is_none_or(|r| r > 0)
            && valid_ledger_text(&self.checkpoint, LEDGER_CHECKPOINT_MAX)
            && self.next_step.as_deref().is_none_or(line)
    }
}

/// One piece of completion evidence.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Evidence {
    pub kind: EvidenceKind,
    /// Artifact path/manifest id, receipt id, test name, URL, ...
    pub reference: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sha256: Option<String>,
    /// How it was validated.
    pub validation: String,
}
impl Evidence {
    pub fn is_valid(&self) -> bool {
        valid_ledger_text(&self.reference, LEDGER_LINE_MAX)
            && self.sha256.as_deref().is_none_or(valid_ledger_digest)
            && line(&self.validation)
    }
}

/// The acceptance condition was met; evidence is required.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TaskComplete {
    pub task_id: LedgerTaskId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_revision: Option<i64>,
    pub summary: String,
    pub evidence: Vec<Evidence>,
}
impl TaskComplete {
    pub fn is_valid(&self) -> bool {
        self.expected_revision.is_none_or(|r| r > 0)
            && valid_ledger_text(&self.summary, LEDGER_TEXT_MAX)
            && (1..=LEDGER_EVIDENCE_MAX).contains(&self.evidence.len())
            && self.evidence.iter().all(Evidence::is_valid)
    }
}

/// Pause, resume, cancel or reopen a task.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TaskControlCommand {
    pub task_id: LedgerTaskId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_revision: Option<i64>,
    pub operation: TaskControlOp,
    /// Pause only: resume after this instant (UTC ms).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub until_ms: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// Agent relaying an owner instruction: the owner's own message (its
    /// author must be the verified owner, in the same conversation).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_message_id: Option<uuid::Uuid>,
}
impl TaskControlCommand {
    pub fn is_valid(&self) -> bool {
        self.expected_revision.is_none_or(|r| r > 0)
            && self.reason.as_deref().is_none_or(line)
            && match self.operation {
                TaskControlOp::Pause => self.until_ms.is_none_or(|u| u > 0),
                _ => self.until_ms.is_none(),
            }
    }
}

/// One option of a choice request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RequestOption {
    /// Short stable key, e.g. `a`, `robustness`.
    pub key: String,
    pub label: String,
}

/// The exact material action an approval request covers. Any change of the
/// action (document version, recipient, price, scope) changes the digest and
/// invalidates an approval given for the old one.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ApprovalAction {
    pub digest: String,
    pub summary: String,
}

/// Open (or revise) a request. The stable `request_key` (unique per
/// conversation) makes another run update the same outstanding need: an
/// identical repeat is a duplicate; changed content is a new revision.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RequestOpen {
    pub request_key: String,
    /// None: a thread-scoped request (e.g. direction).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task_id: Option<LedgerTaskId>,
    /// The request kind (`kind` itself names the command).
    pub request_kind: RequestKind,
    /// The exact missing information, decision, access or approval.
    pub question: String,
    /// Why existing information and authority do not settle it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub options: Vec<RequestOption>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recommended: Option<String>,
    /// What the agent will do after the answer.
    pub after_answer: String,
    /// Blocking requests gate their task's continuation (default true).
    #[serde(default = "yes")]
    pub blocking: bool,
    /// Required for (and only for) approval requests.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub action: Option<ApprovalAction>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_ms: Option<i64>,
}
fn yes() -> bool {
    true
}
impl RequestOpen {
    pub fn is_valid(&self) -> bool {
        let options = match self.request_kind {
            RequestKind::Choice => (2..=LEDGER_OPTIONS_MAX).contains(&self.options.len()),
            _ => self.options.is_empty(),
        };
        let mut keys: Vec<&str> = self.options.iter().map(|o| o.key.as_str()).collect();
        keys.sort_unstable();
        keys.dedup();
        let action = match (&self.action, self.request_kind) {
            (Some(a), RequestKind::Approval) => {
                valid_ledger_digest(&a.digest) && valid_ledger_text(&a.summary, LEDGER_TEXT_MAX)
            }
            (None, RequestKind::Approval) => false,
            (Some(_), _) => false,
            (None, _) => true,
        };
        valid_ledger_key(&self.request_key)
            && valid_ledger_text(&self.question, LEDGER_TEXT_MAX)
            && self
                .context
                .as_deref()
                .is_none_or(|c| valid_ledger_text(c, LEDGER_TEXT_MAX))
            && options
            && keys.len() == self.options.len()
            && self.options.iter().all(|o| {
                o.key.len() <= 32
                    && valid_ledger_key(&o.key)
                    && valid_ledger_text(&o.label, LEDGER_TITLE_MAX)
            })
            && self.recommended.as_deref().is_none_or(line)
            && line(&self.after_answer)
            && action
            && self.expires_ms.is_none_or(|e| e > 0)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RequestCancel {
    pub request_id: LedgerRequestId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_request_revision: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RequestLinkTask {
    pub request_id: LedgerRequestId,
    pub expected_request_revision: i64,
    pub task_id: LedgerTaskId,
    pub expected_task_revision: i64,
    /// Required for an approval, absent for other request kinds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_action_digest: Option<String>,
    /// Required for a canonical accepted result or a legacy in-reply request.
    /// Absent for a verified canonical post/update or legacy web-only request.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<QuestionAnchor>,
}

impl RequestLinkTask {
    fn is_valid(&self) -> bool {
        !self.request_id.0.is_nil()
            && !self.task_id.0.is_nil()
            && self.expected_request_revision > 0
            && self.expected_task_revision > 0
            && self
                .expected_action_digest
                .as_deref()
                .is_none_or(valid_ledger_digest)
            && self.source.as_ref().is_none_or(valid_question_anchor)
    }
}

fn valid_question_anchor(source: &QuestionAnchor) -> bool {
    !source.completion_event_id.0.is_nil() && source.acceptance_sequence > 0
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RequestAdoptQuestion {
    pub source: QuestionAnchor,
    pub task_id: LedgerTaskId,
    pub expected_task_revision: i64,
    pub goal_id: LedgerGoalId,
    pub expected_goal_revision: i64,
    pub question: String,
    pub context: String,
    pub after_answer: String,
}

impl RequestAdoptQuestion {
    fn is_valid(&self) -> bool {
        valid_question_anchor(&self.source)
            && !self.task_id.0.is_nil()
            && !self.goal_id.0.is_nil()
            && self.expected_task_revision > 0
            && self.expected_goal_revision > 0
            && valid_ledger_text(&self.question, LEDGER_TEXT_MAX)
            && valid_ledger_text(&self.context, LEDGER_TEXT_MAX)
            && line(&self.after_answer)
    }
}

/// The owner's answer to one revision of a request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RequestRespond {
    pub request_id: LedgerRequestId,
    pub expected_request_revision: i64,
    pub response: ResponseValue,
    /// The original accepted reply for a form opened at that reply.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<QuestionAnchor>,
}

/// The agent's reading of an owner message as the answer to one request
/// revision. Accepted only when the message is owner-authored, in the same
/// conversation and newer than the request revision; an approval also needs
/// the request reference in the message or a single unresolved request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RequestBindMessage {
    pub request_id: LedgerRequestId,
    pub expected_request_revision: i64,
    pub response: ResponseValue,
    pub source_message_id: uuid::Uuid,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ApprovalDecision {
    Approve,
    Decline,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum ResponseValue {
    /// Information, review, access or direction.
    Text { text: String },
    /// One option key of a choice request (optional note).
    Choice {
        option: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        note: Option<String>,
    },
    /// Approve or decline the exact action digest shown.
    Approval {
        decision: ApprovalDecision,
        action_digest: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        note: Option<String>,
    },
}
impl ResponseValue {
    pub fn is_valid(&self) -> bool {
        match self {
            Self::Text { text } => valid_ledger_text(text, LEDGER_TEXT_MAX),
            Self::Choice { option, note } => {
                valid_ledger_key(option) && note.as_deref().is_none_or(line)
            }
            Self::Approval {
                action_digest,
                note,
                ..
            } => valid_ledger_digest(action_digest) && note.as_deref().is_none_or(line),
        }
    }
    /// Which request kinds this value answers.
    pub fn fits(&self, kind: RequestKind) -> bool {
        match self {
            Self::Text { .. } => !matches!(kind, RequestKind::Choice | RequestKind::Approval),
            Self::Choice { .. } => kind == RequestKind::Choice,
            Self::Approval { .. } => kind == RequestKind::Approval,
        }
    }
}

/// Durable result of one command; replayed verbatim for a repeated command.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LedgerReceipt {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub changes: Vec<LedgerReceipt>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub turn_disposition: Option<LedgerTurnDisposition>,
    pub command_id: String,
    pub kind: String,
    /// A state change was applied by this command.
    pub applied: bool,
    /// This answer is a replay of an earlier command id.
    pub duplicate: bool,
    /// Ledger event sequence after the command (snapshot point).
    pub event_sequence: i64,
    /// Exact event for a goal command that changed goal state.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub goal_event_sequence: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task: Option<TaskRef>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub work: Option<WorkRevision>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub goal: Option<GoalRef>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request: Option<RequestRef>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub staged_question: Option<Box<StagedQuestion>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unassigned_work: Option<UnassignedWork>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub response: Option<ResponseRef>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub continuation: Option<ContinuationRef>,
    /// The system continuation this command scheduled (ORK-896).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub system_continuation: Option<SystemContinuationRef>,
    /// Short refs (`R-n`) of open blocking requests still gating the task.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub remaining_blockers: Vec<String>,
    /// Stable machine code explaining the outcome, e.g.
    /// `request_revised`, `task_cancelled`, `waiting_on_dependency`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    /// Server-rendered confirmation for an automatic registration.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub registration_confirmation: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskRef {
    pub id: LedgerTaskId,
    pub short_ref: String,
    pub revision: i64,
    pub lifecycle: TaskLifecycle,
    pub control: TaskControl,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RequestRef {
    pub id: LedgerRequestId,
    pub short_ref: String,
    pub revision: i64,
    pub state: RequestState,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StagedQuestion {
    pub id: LedgerRequestId,
    pub number: i64,
    pub run_id: uuid::Uuid,
    pub goal_id: LedgerGoalId,
    pub goal_revision: i64,
    pub task_revision: i64,
    pub draft: RequestOpen,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResponseRef {
    pub id: LedgerResponseId,
    pub validation: ResponseValidation,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContinuationRef {
    pub id: LedgerContinuationId,
    pub state: ContinuationState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hold: Option<ContinuationHold>,
    /// The owner input that carries it (queued or carried).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message_id: Option<uuid::Uuid>,
}
