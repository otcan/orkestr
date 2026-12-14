//! A request's question lives in its original conversation. These commands
//! record that source without turning navigation or discussion into an answer.
use super::*;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RequestSourceKind {
    Post,
    Result,
    Update,
}
impl RequestSourceKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Post => "post",
            Self::Result => "result",
            Self::Update => "update",
        }
    }
}

/// A conversation post, accepted answer's completion event, or visible update
/// payload. The server verifies its conversation and reads its actual text.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RequestSourceRef {
    pub kind: RequestSourceKind,
    pub id: uuid::Uuid,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RequestSource {
    pub reference: RequestSourceRef,
    pub request_revision: i64,
    pub text_sha256: String,
}

/// Publish a new question and its canonical request together. With a source,
/// adopt an existing question instead: no new post or delivery is created.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RequestPublish {
    pub request: RequestOpen,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<RequestSourceRef>,
}
impl RequestPublish {
    pub fn is_valid(&self) -> bool {
        self.request.is_valid() && self.source.as_ref().is_none_or(|s| !s.id.is_nil())
    }
}

/// Repair an unlinked request without reopening it or repeating its question.
/// An optional task may affirm the existing link. Task-link changes use the
/// owner's revision-fenced `request.link_task` operation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RequestAttachSource {
    pub request_id: LedgerRequestId,
    pub expected_request_revision: i64,
    pub source: RequestSourceRef,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task_id: Option<LedgerTaskId>,
}
impl RequestAttachSource {
    pub fn is_valid(&self) -> bool {
        !self.request_id.0.is_nil()
            && self.expected_request_revision > 0
            && !self.source.id.is_nil()
            && self.task_id.is_none_or(|id| !id.0.is_nil())
    }
}

/// Owner-authenticated, bounded read for opening a request inside its thread.
/// Missing/removed source text stays missing; it is never reconstructed from
/// the current question or from another conversation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RequestThreadContext {
    pub item: NeedsYouRequest,
    pub source: Option<RequestSource>,
    pub source_text: Option<String>,
}
