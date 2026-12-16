//! Optional Task Center metadata over existing tasks and goals.
use super::*;
use uuid::Uuid;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum WorkSubject {
    Task { id: LedgerTaskId },
    Goal { id: LedgerGoalId },
}

impl WorkSubject {
    pub fn kind(self) -> &'static str {
        match self {
            Self::Task { .. } => "task",
            Self::Goal { .. } => "goal",
        }
    }

    pub fn id(self) -> Uuid {
        match self {
            Self::Task { id } => id.0,
            Self::Goal { id } => id.0,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum ResponsibleParty {
    #[default]
    Unknown,
    /// The subject's owner. No user-supplied identity is needed.
    Owner,
    Agent {
        conversation_id: crate::ConversationId,
    },
    Thread {
        conversation_id: crate::ConversationId,
    },
    External {
        label: String,
    },
}

impl ResponsibleParty {
    fn is_valid(&self) -> bool {
        match self {
            Self::External { label } => valid_ledger_text(label, LEDGER_TITLE_MAX),
            Self::Agent { conversation_id } | Self::Thread { conversation_id } => {
                !conversation_id.0.is_nil()
            }
            _ => true,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum AdvisoryCheck {
    #[default]
    Unknown,
    NoCheckNeeded,
    Date {
        date: String,
        timezone: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        note: Option<String>,
    },
}

impl AdvisoryCheck {
    fn is_valid(&self) -> bool {
        match self {
            Self::Date {
                date,
                timezone,
                note,
            } => {
                valid_date(date)
                    && timezone.len() <= 64
                    && timezone.split('/').all(|segment| {
                        !segment.is_empty()
                            && segment
                                .bytes()
                                .all(|b| b.is_ascii_alphanumeric() || b"_+-".contains(&b))
                    })
                    && note
                        .as_deref()
                        .is_none_or(|value| valid_ledger_text(value, LEDGER_LINE_MAX))
            }
            _ => true,
        }
    }
}

fn valid_date(value: &str) -> bool {
    let parts: Vec<_> = value.split('-').collect();
    let [year, month, day] = parts.as_slice() else {
        return false;
    };
    if [(*year, 4), (*month, 2), (*day, 2)]
        .iter()
        .any(|(part, len)| part.len() != *len || !part.bytes().all(|b| b.is_ascii_digit()))
    {
        return false;
    }
    let (Ok(year), Ok(month), Ok(day)) = (
        year.parse::<u32>(),
        month.parse::<u32>(),
        day.parse::<u32>(),
    ) else {
        return false;
    };
    let max = match month {
        2 if year.is_multiple_of(400) || (year.is_multiple_of(4) && !year.is_multiple_of(100)) => {
            29
        }
        2 => 28,
        4 | 6 | 9 | 11 => 30,
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        _ => return false,
    };
    year > 0 && (1..=max).contains(&day)
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum GoalLink {
    #[default]
    Unknown,
    Linked {
        goal_id: LedgerGoalId,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RecordedCondition {
    pub condition: String,
    pub actor: ResponsibleParty,
    pub reason: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub evidence_ids: Vec<Uuid>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum RecordedWait {
    #[default]
    Unknown,
    NoBlocker,
    Conditions {
        conditions: Vec<RecordedCondition>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NamedBlocker {
    pub text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub since_ms: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ActionGate {
    pub blocked_action: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failed_action: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner_policy: Option<String>,
    /// Optional canonical work whose completion resolves this failed-action gate.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub work_task_id: Option<LedgerTaskId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recorded_ms: Option<i64>,
}

impl ActionGate {
    pub fn blocks(&self, action: &str) -> bool {
        same_action(&self.blocked_action, action)
    }

    fn is_valid(&self) -> bool {
        let specific = |value: &str| {
            valid_ledger_text(value, LEDGER_LINE_MAX)
                && !value.contains(['\n', '\r'])
                && ![
                    "*",
                    "all",
                    "all actions",
                    "goal",
                    "whole goal",
                    "entire goal",
                    "unknown",
                ]
                .iter()
                .any(|broad| same_action(value, broad))
        };
        self.work_task_id.is_none_or(|id| !id.0.is_nil())
            && specific(&self.blocked_action)
            && (self.failed_action.is_some() || self.owner_policy.is_some())
            && self.failed_action.as_deref().is_none_or(specific)
            && self.owner_policy.as_deref().is_none_or(specific)
    }
}

pub fn same_action(left: &str, right: &str) -> bool {
    left.split_whitespace()
        .map(str::to_lowercase)
        .eq(right.split_whitespace().map(str::to_lowercase))
}

impl RecordedWait {
    fn is_valid(&self) -> bool {
        match self {
            Self::Conditions { conditions } => {
                (1..=8).contains(&conditions.len())
                    && conditions.iter().all(|condition| {
                        valid_ledger_text(&condition.condition, LEDGER_LINE_MAX)
                            && valid_ledger_text(&condition.reason, LEDGER_LINE_MAX)
                            && condition.actor.is_valid()
                            && condition.evidence_ids.len() <= 4
                            && condition.evidence_ids.iter().all(|id| !id.is_nil())
                    })
            }
            _ => true,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct WorkFields {
    pub responsible: ResponsibleParty,
    pub next_check: AdvisoryCheck,
    pub goal: GoalLink,
    pub wait: RecordedWait,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub blockers: Vec<GoalBlocker>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub gates: Vec<ActionGate>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub superseded_gates: Vec<ActionGate>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkFieldsUpdate {
    pub subject: WorkSubject,
    pub expected_revision: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub responsible: Option<ResponsibleParty>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_check: Option<AdvisoryCheck>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub goal: Option<GoalLink>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wait: Option<RecordedWait>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub blockers: Option<Vec<GoalBlocker>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gates: Option<Vec<ActionGate>>,
}

impl WorkFieldsUpdate {
    pub(super) fn is_valid(&self) -> bool {
        valid_subject(self.subject, self.expected_revision)
            && (self.responsible.is_some()
                || self.next_check.is_some()
                || self.goal.is_some()
                || self.wait.is_some()
                || self.blockers.is_some()
                || self.gates.is_some())
            && self
                .responsible
                .as_ref()
                .is_none_or(ResponsibleParty::is_valid)
            && self.next_check.as_ref().is_none_or(AdvisoryCheck::is_valid)
            && self.wait.as_ref().is_none_or(RecordedWait::is_valid)
            && self.blockers.as_deref().is_none_or(|items| {
                matches!(self.subject, WorkSubject::Task { .. }) && GoalBlocker::valid_list(items)
            })
            && self.gates.as_ref().is_none_or(|gates| {
                gates.len() <= GOAL_BLOCKERS_MAX && gates.iter().all(ActionGate::is_valid)
            })
            && self.goal.as_ref().is_none_or(|link| {
                matches!(self.subject, WorkSubject::Task { .. })
                    && match link {
                        GoalLink::Linked { goal_id } => !goal_id.0.is_nil(),
                        GoalLink::Unknown => true,
                    }
            })
    }
}

pub(super) fn valid_subject(subject: WorkSubject, revision: i64) -> bool {
    !subject.id().is_nil() && revision > 0
}
