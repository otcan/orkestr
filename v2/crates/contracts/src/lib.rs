//! Version 0 HTTP contracts. No storage or provider dependencies.
mod accepted_results;
pub use accepted_results::*;
mod run_updates;
pub use run_updates::*;
mod message_revisions;
pub use message_revisions::*;
mod source_receipts;
pub use source_receipts::*;
mod source_intake;
pub use source_intake::*;
mod fast_run_receipt;
pub use fast_run_receipt::*;
mod archived_history;
pub use archived_history::*;
mod conversations;
mod live_map;
pub use conversations::*;
pub use live_map::*;
mod fast_role_settings;
pub use fast_role_settings::*;
mod conversation_settings;
pub use conversation_settings::*;
mod claude_native_reset;
pub use claude_native_reset::*;
mod provider_handoff;
pub use provider_handoff::*;
mod provider_sign_in;
pub use provider_sign_in::*;
mod model_policy;
pub use model_policy::*;
mod calendar_rule;
pub use calendar_rule::*;
mod timer_results;
pub use timer_results::*;
mod desktop_leases;
mod thread_asks;
pub use desktop_leases::*;
pub use thread_asks::*;
mod agent_timer_discovery;
pub use agent_timer_discovery::*;
mod agent_timers;
pub use agent_timers::*;
mod local_files;
pub use local_files::*;
mod local_files_waiting;
pub use local_files_waiting::*;
mod workspace_files;
pub use workspace_files::*;
mod legacy_workers;
pub use legacy_workers::*;
mod sidebar;
pub use sidebar::*;
mod message_attachments;
pub use message_attachments::*;
mod agent_attachments;
pub use agent_attachments::*;
mod message_times;
pub use message_times::*;
mod conversation_posts;
pub use conversation_posts::*;
mod restricted;
pub use restricted::*;
mod tracker;
pub use tracker::*;
mod recipes;
pub mod tracker_actions;
pub mod tracker_automation;
pub use recipes::*;
mod whatsapp_chats;
pub use whatsapp_chats::*;
mod v1_manage;
pub use v1_manage::*;
mod v1_workers;
pub use v1_workers::*;
mod beta;
pub use beta::*;
mod intelligence;
pub use intelligence::*;
mod cancellation;
mod held_inputs;
pub use held_inputs::*;
mod retired_inputs;
pub use retired_inputs::*;
mod execution;
mod execution_models;
pub use execution_models::*;
mod worker_discovery;
mod worker_tasks;
pub use execution::*;
pub use worker_discovery::*;
pub use worker_tasks::*;
mod events;
mod production_events;
pub use production_events::*;
mod resource_health;
pub use resource_health::*;
mod host_metrics;
pub use host_metrics::*;
mod stopped;
pub use cancellation::*;
pub use stopped::*;
pub mod runtime;
pub use events::*;
use serde::{Deserialize, Serialize};
use std::fmt;

macro_rules! id {
    ($($name:ident),+ $(,)?) => {$(
        #[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
        #[serde(transparent)]
        pub struct $name(pub uuid::Uuid);
        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result { self.0.fmt(f) }
        }
    )+};
}
id!(
    OwnerId,
    ProjectId,
    ConversationId,
    MessageId,
    TaskId,
    RunId,
    SessionId,
    EventId,
    EffectId,
    ApprovalId,
    ResourceId,
    PayloadId
);

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Scope {
    Global,
    Project { project_id: ProjectId },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MessageInput {
    pub client_message_id: String,
    pub text: String,
}
/// The earlier chat message an owner input replied to (WhatsApp "reply"/quote),
/// kept with the input so the quoted context is never lost. `unavailable` marks a
/// quote that could not be resolved; nothing is guessed in that case.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReplyTo {
    #[serde(default)]
    pub message_id: Option<String>,
    #[serde(default)]
    pub author: Option<String>,
    #[serde(default)]
    pub sent_at: Option<String>,
    #[serde(default)]
    pub text: String,
    #[serde(default)]
    pub is_own_reply: bool,
    #[serde(default)]
    pub unavailable: bool,
}
impl ReplyTo {
    pub const TEXT_MAX: usize = 500;
    pub const SNIPPET_MAX: usize = 80;
    const FIELD_MAX: usize = 300;

    /// The one-line excerpt interpolated into a textual reply header.
    /// Keep the header's quote and bracket delimiters outside the excerpt.
    pub fn header_snippet(&self) -> String {
        let collapsed = self.text.split_whitespace().collect::<Vec<_>>().join(" ");
        let mut chars = collapsed.chars();
        let mut snippet: String = chars
            .by_ref()
            .take(Self::SNIPPET_MAX)
            .map(|ch| match ch {
                '"' => '\'',
                '[' => '(',
                ']' => ')',
                _ => ch,
            })
            .collect();
        if chars.next().is_some() {
            snippet.pop();
            snippet.truncate(snippet.trim_end().len());
            snippet.push('…');
        }
        snippet
    }

    /// Bounded and non-empty: an empty or oversized quote is refused, not trimmed silently.
    pub fn valid(&self) -> bool {
        let field = |v: &Option<String>| {
            v.as_ref()
                .is_none_or(|s| !s.is_empty() && s.len() <= Self::FIELD_MAX)
        };
        field(&self.message_id)
            && field(&self.author)
            && field(&self.sent_at)
            && self.text.len() <= Self::TEXT_MAX * 4
            && (self.message_id.is_some() || !self.text.is_empty() || self.unavailable)
    }
}
/// `POST /messages` body: the input plus its optional quoted context.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MessageRequest {
    pub client_message_id: String,
    pub text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reply_to: Option<ReplyTo>,
    /// Optional fence for an automatic continuation. Checked atomically with
    /// fresh admission; an exact-key receipt retry creates no new input.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_provider_generation: Option<i64>,
    /// Exact prior run whose session must still belong to this provider epoch.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub continuation_source_run_id: Option<RunId>,
    /// Who authored the input, as stated by the caller that verified it (the
    /// web composer: `owner`; the delivery adapter: the sender it checked).
    /// Absent: unattributed. A session never implies an author. Servers that
    /// accept it advertise `message_author` in `/api/v2/health` `features`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub author: Option<InputAuthor>,
    /// Composer intent. Core verifies the interactive session, owner author
    /// and composer key before recording web provenance. The adapter marker
    /// is derived from the authenticated service session, independent of this
    /// field.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner_input_source: Option<OwnerInputSource>,
    /// The earlier attempt of this same input that Core retired for
    /// re-admission (ORK-780). Message lists then show this message only.
    /// Servers that accept it advertise `message_retries_v1`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retry_of: Option<MessageId>,
    /// Adapter-only evidence for the WhatsApp numbered answer forms.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub whatsapp_ledger_reply: Option<ledger::WhatsappLedgerReply>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OwnerInputSource {
    WebComposer,
    WhatsappAdapter,
}
/// Verified author of an admitted input. Only `Owner` may command a thread ask.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InputAuthor {
    Owner,
    Member,
    V1Owner,
    V1Agent,
    V1External,
}
impl InputAuthor {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Owner => "owner",
            Self::Member => "member",
            Self::V1Owner => "v1_owner",
            Self::V1Agent => "v1_agent",
            Self::V1External => "v1_external",
        }
    }
}
impl MessageRequest {
    pub fn into_parts(self) -> (MessageInput, Option<ReplyTo>) {
        (
            MessageInput {
                client_message_id: self.client_message_id,
                text: self.text,
            },
            self.reply_to,
        )
    }
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AcceptanceStatus {
    Accepted,
}
/// Terminal disposition of an accepted input which starts no work.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InputDisposition {
    CoordinatorAttached,
}
impl InputDisposition {
    pub const COORDINATOR_ATTACHED: &'static str = "coordinator_attached";
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Receipt {
    pub message_id: MessageId,
    pub event_id: EventId,
    pub sequence: i64,
    pub status: AcceptanceStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub disposition: Option<InputDisposition>,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProjectInput {
    pub client_request_id: String,
    pub name: String,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ResourceReadiness {
    pub local_git: String,
    pub local_oxrm: String,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Project {
    pub project_id: ProjectId,
    pub conversation_id: ConversationId,
    pub name: String,
    pub resources: ResourceReadiness,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProjectPage {
    pub projects: Vec<Project>,
    pub next_cursor: Option<i64>,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Message {
    pub message_id: MessageId,
    pub sequence: i64,
    pub actor_kind: String,
    pub text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reply_to: Option<ReplyTo>,
    /// Where an owner message is routed, normally derived from its idempotency key:
    /// `web` (the web composer's bare UUID), `api` (any other owner-API key),
    /// or the system path (`timer`, `steering`, `thread_ask`). A coordinator
    /// retirement is `coordinator_attached` and stays in this chat. Absent in
    /// exports and history imports, so their canonical bytes are unchanged.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin: Option<String>,
    /// Edit and removal state. `text` above is always the immutable original.
    /// Absent in exports and history imports, like `origin`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revisions: Option<MessageRevisionState>,
    /// The earlier attempt this re-admitted input replaces (ORK-780). A list
    /// that shows the earlier attempt drops it; one message stays. Absent in
    /// exports and history imports, like `origin`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retry_of: Option<MessageId>,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ConversationSnapshot {
    pub conversation_id: ConversationId,
    pub scope: Scope,
    pub messages: Vec<Message>,
    pub last_sequence: i64,
    pub next_cursor: Option<i64>,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EventEnvelope {
    pub event_id: EventId,
    pub schema_version: u32,
    pub owner_id: OwnerId,
    pub scope: Scope,
    pub aggregate_id: ConversationId,
    pub aggregate_version: i64,
    pub sequence: i64,
    pub correlation_id: MessageId,
    pub causation_id: MessageId,
    pub actor_kind: String,
    pub source: String,
    pub occurred_at: String,
    pub payload_ref_or_safe_payload: MessageAccepted,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MessageAccepted {
    pub kind: String,
    pub message_id: MessageId,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ApiError {
    pub code: String,
    pub message: String,
    pub request_id: String,
    pub retryable: bool,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Credentials {
    pub username: String,
    pub password: String,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionResponse {
    pub token: String,
    pub token_type: String,
    pub expires_in: u64,
    pub global_conversation_id: ConversationId,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SetupResponse {
    pub global_conversation_id: ConversationId,
}

mod production_cancellation;
pub use production_cancellation::*;
mod production_stopped;
pub use production_stopped::*;

mod execution_control;
pub use execution_control::*;

mod execution_stop;
pub use execution_stop::*;

mod provider_payload;
pub use provider_payload::*;

mod execution_acceptance;
pub use execution_acceptance::*;

mod history;
pub use history::*;

mod steering;
pub use steering::*;

mod attachments;
pub use attachments::*;

mod encrypted_upload;
pub use encrypted_upload::*;

mod attachment_transfer;
pub use attachment_transfer::*;

mod attachment_keys;
pub use attachment_keys::*;

mod browser_session;
pub use browser_session::BrowserSessionProjection;

mod automatic_reply;
pub use automatic_reply::*;

mod memory;
pub use memory::*;

mod execution_window;
pub use execution_window::*;
mod execution_window_queue;
pub use execution_window_queue::*;

mod execution_window_reconciliation;
pub use execution_window_reconciliation::*;

mod desktop_inventory;
pub use desktop_inventory::*;

mod desktop_sharing;
pub use desktop_sharing::*;

mod desktop_reservations;
pub use desktop_reservations::*;

pub mod build_times;

/// Task Ledger (docs/v2/task-ledger-architecture.md).
pub mod ledger;
pub mod operator_alerts;

/// Task Center read models and enrollment controls.
pub mod task_center;
