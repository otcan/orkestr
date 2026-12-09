//! Commands and the answer feed exposed to the coordinator service.
use super::*;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CoordinatorCommandEnvelope {
    pub command_id: String,
    pub command: CoordinatorCommand,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", deny_unknown_fields)]
pub enum CoordinatorCommand {
    #[serde(rename = "request.open")]
    Open(RequestOpen),
    #[serde(rename = "request.cancel")]
    Cancel(CoordinatorCancel),
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CoordinatorCancel {
    pub request_key: Option<String>,
    pub request_id: Option<LedgerRequestId>,
    pub reason: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CoordinatorAnswer {
    pub request_key: String,
    pub number: i64,
    pub revision: i64,
    pub event: String,
    pub response: Option<ResponseValue>,
    pub sequence: i64,
}
