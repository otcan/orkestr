//! Conversation goal projections and owner commands for the WhatsApp adapter.
use super::*;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WhatsappGoals {
    pub goals: Vec<WhatsappGoal>,
    pub footer: WhatsappGoalsFooter,
    pub goals_enabled: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WhatsappGoal {
    pub n: u32,
    pub id: LedgerGoalId,
    pub title: String,
    pub done_when: Option<String>,
    pub status: WhatsappGoalStatus,
    pub progress: Option<String>,
    pub progress_text: Option<String>,
    pub next_step: Option<String>,
    pub decision_needed: bool,
    pub decision_ref: Option<String>,
    pub owner_set: bool,
    pub updated_ms: Option<i64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WhatsappGoalStatus {
    Active,
    Paused,
    Done,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WhatsappGoalsFooter {
    pub main_goal: Option<WhatsappMainGoal>,
    pub extra_goals: usize,
    pub open_decisions: usize,
    pub decision_refs: Vec<String>,
    pub open_tasks: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WhatsappMainGoal {
    pub n: u32,
    pub title: String,
    pub progress_text: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WhatsappGoalCommandEnvelope {
    pub command_id: String,
    pub source_message_id: uuid::Uuid,
    pub command: WhatsappGoalCommand,
}

impl WhatsappGoalCommandEnvelope {
    pub fn is_valid(&self) -> bool {
        valid_ledger_key(&self.command_id)
            && !self.source_message_id.is_nil()
            && self.command.is_valid()
    }
}

/// Accept the adapter's flat command shape alongside the original envelope.
#[derive(Debug, Deserialize)]
#[serde(untagged)]
pub enum WhatsappGoalCommandRequest {
    Nested(WhatsappGoalCommandEnvelope),
    Flat(WhatsappGoalFlatCommand),
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WhatsappGoalFlatCommand {
    command_id: String,
    source_message_id: uuid::Uuid,
    kind: WhatsappGoalCommandKind,
    goal_n: Option<u32>,
    goal_id: Option<LedgerGoalId>,
    #[serde(default)]
    fields: WhatsappGoalCommandFields,
    order: Option<Vec<WhatsappGoalSelector>>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct WhatsappGoalCommandFields {
    title: Option<String>,
    done_when: Option<String>,
}

impl From<WhatsappGoalCommandRequest> for WhatsappGoalCommandEnvelope {
    fn from(request: WhatsappGoalCommandRequest) -> Self {
        match request {
            WhatsappGoalCommandRequest::Nested(envelope) => envelope,
            WhatsappGoalCommandRequest::Flat(flat) => Self {
                command_id: flat.command_id,
                source_message_id: flat.source_message_id,
                command: WhatsappGoalCommand {
                    kind: flat.kind,
                    goal_n: flat.goal_n,
                    goal_id: flat.goal_id,
                    title: flat.fields.title,
                    done_when: flat.fields.done_when,
                    order: flat.order,
                },
            },
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WhatsappGoalCommandKind {
    Add,
    Edit,
    Pause,
    Done,
    MakeMain,
    Reorder,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum WhatsappGoalSelector {
    Number(u32),
    Id(LedgerGoalId),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WhatsappGoalCommand {
    pub kind: WhatsappGoalCommandKind,
    pub goal_n: Option<u32>,
    pub goal_id: Option<LedgerGoalId>,
    pub title: Option<String>,
    pub done_when: Option<String>,
    pub order: Option<Vec<WhatsappGoalSelector>>,
}

impl WhatsappGoalCommand {
    fn is_valid(&self) -> bool {
        let has_target = self.goal_n.is_some() || self.goal_id.is_some();
        let one_target = self.goal_n.is_some() ^ self.goal_id.is_some();
        let has_fields = self.title.is_some() || self.done_when.is_some();
        if self.goal_id.is_some_and(|id| id.0.is_nil())
            || self
                .title
                .as_deref()
                .is_some_and(|v| !valid_ledger_text(v, LEDGER_TITLE_MAX))
            || self
                .done_when
                .as_deref()
                .is_some_and(|v| !valid_ledger_text(v, GOAL_OBJECTIVE_MAX))
        {
            return false;
        }
        use WhatsappGoalCommandKind::*;
        match self.kind {
            Add => {
                !has_target
                    && self.title.is_some()
                    && self.done_when.is_some()
                    && self.order.is_none()
            }
            Edit => one_target && has_fields && self.order.is_none(),
            Pause | Done | MakeMain => one_target && !has_fields && self.order.is_none(),
            Reorder => {
                !has_target
                    && !has_fields
                    && self.order.as_ref().is_some_and(|order| {
                        (1..=GOALS_PER_CONVERSATION).contains(&order.len())
                            && order.iter().all(|target| match target {
                                WhatsappGoalSelector::Id(id) => !id.0.is_nil(),
                                WhatsappGoalSelector::Number(_) => true,
                            })
                    })
            }
        }
    }
}

/// A frozen result so a replay still identifies the goal(s) originally hit.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WhatsappGoalReceipt {
    pub command_id: String,
    pub kind: String,
    pub applied: bool,
    pub duplicate: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub n: Option<u32>,
    pub goal: Option<WhatsappGoalHit>,
    pub order: Option<Vec<WhatsappGoalHit>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WhatsappGoalHit {
    pub n: u32,
    pub id: LedgerGoalId,
    pub title: String,
    pub revision: i64,
}
