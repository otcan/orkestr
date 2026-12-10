//! Owner-facing operator alerts and the scoped producer's write format.
use serde::{Deserialize, Serialize};

pub const PATH: &str = "/api/v2/operator-alerts";
pub const BATCH_MAX: usize = 50;
pub const LIST_MAX: usize = 300;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Severity {
    Info,
    Warn,
    Crit,
    Ok,
}

impl Severity {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Info => "info",
            Self::Warn => "warn",
            Self::Crit => "crit",
            Self::Ok => "ok",
        }
    }
}

fn action_flag<'de, D: serde::Deserializer<'de>>(input: D) -> Result<bool, D::Error> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Flag {
        Boolean(bool),
        Integer(u8),
    }

    match Flag::deserialize(input)? {
        Flag::Boolean(value) => Ok(value),
        Flag::Integer(0) => Ok(false),
        Flag::Integer(1) => Ok(true),
        Flag::Integer(_) => Err(serde::de::Error::custom("expected 0 or 1")),
    }
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct AlertEvent {
    pub source: String,
    pub name: String,
    pub event_id: String,
    pub severity: Severity,
    #[serde(deserialize_with = "action_flag")]
    pub action_item: bool,
    pub case_id: Option<String>,
    pub title: String,
    pub what: Option<String>,
    pub impact: Option<String>,
    pub action: Option<String>,
    pub link: Option<String>,
    /// Original event time in epoch milliseconds, or the server receipt time.
    pub occurred_at: Option<i64>,
    /// Historical first sighting for an imported incident, in epoch milliseconds.
    pub first_seen: Option<i64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum AlertState {
    Firing,
    Resolved,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct OperatorAlert {
    pub id: String,
    pub source: String,
    pub name: String,
    pub severity: Severity,
    pub state: AlertState,
    pub action_item: bool,
    pub case_id: Option<String>,
    pub title: String,
    pub what: Option<String>,
    pub impact: Option<String>,
    pub action: Option<String>,
    pub link: Option<String>,
    pub first_seen: i64,
    pub last_seen: i64,
    pub count: u64,
    pub resolved_at: Option<i64>,
    pub updated_ms: i64,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
pub struct AlertTotals {
    pub firing_action: u32,
    pub firing: u32,
    pub resolved: u32,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct AlertSnapshot {
    pub alerts: Vec<OperatorAlert>,
    pub totals: AlertTotals,
    pub truncated: bool,
}
