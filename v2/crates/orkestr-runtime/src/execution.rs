//! By-value bridge from Core's committed dispatch to the owned transport.
//! This does not construct a supervisor, credentials, or a permissive fence.
pub(crate) mod cancellation_fence;
mod capacity;
mod claude_lifecycle;
mod claude_pump;
mod claude_session;
mod current_work;
mod desk_result;
mod fence;
pub mod house_rules;
use current_work::with_current_work;
mod lease_refresh;
mod model_evidence;
mod offline_pump;
mod offline_result;
mod provider_write;
mod pump;
mod renewal_refusal;
mod reuse;
mod session;
mod steering;
mod window_deadline;
mod workspace_pump;
mod workspace_result;
pub use claude_pump::{ClaudePump, StoppingClaude};
pub use claude_session::{PreparingClaude, ReadyClaude};
pub use pump::{CodexPump, StopFailure, StoppingCodex};
pub use renewal_refusal::{QuarantineOwned, RenewalRefusal};
pub use session::{PreparingCodex, ReadyCodex, SetupFailure};
pub use steering::{SteeringProgress, SteeringReadiness};
#[cfg(test)]
mod capacity_flow_tests;
#[cfg(test)]
mod native_model_tests;
#[cfg(test)]
mod session_tests;
#[cfg(test)]
mod tests;
use crate::{
    codex_rpc::CodexRpc,
    containment::{ConsumedTurn, ExecutionScope, OwnedChild},
    ports::Blocker,
};
use orkestr_v2_application::runtime::{AdmissionPurpose, ProviderKind};
use orkestr_v2_store_sqlite::ConsumedProviderDispatch;
use serde_json::json;

/// Failure after durable consumption is uncertain delivery, never a retry grant.
#[derive(Debug, PartialEq, Eq)]
pub enum SubmissionFailure {
    Protocol(Blocker),
    Transport(crate::containment::Error),
}

// No public constructor, Clone, Debug, serialized representation, or caller frame.
struct CodexTurn {
    capability: Box<ConsumedProviderDispatch>,
    scope: ExecutionScope,
    request_id: u64,
    broker: Option<crate::broker::channel::BrokerExecutionEnvelope>,
    /// Restores the native thread default after a capacity fallback override
    /// (Codex keeps a turn override for later turns). Only for a turn that
    /// carries no explicit owner model.
    restore_model: Option<String>,
}

fn execution_scope(
    cap: &ConsumedProviderDispatch,
) -> Result<ExecutionScope, crate::containment::Error> {
    let run = &cap.provider().run;
    ExecutionScope::new(
        cap.namespace(),
        cap.incarnation_id(),
        &run.owner_id.to_string(),
        &run.session_id.to_string(),
        &run.run_id.to_string(),
        run.dispatch_fence,
    )
}

/// Prefixed to every Fast turn (Codex and Claude). Fast gives a useful,
/// read-only answer from available context; it cannot infer execution status
/// merely because another role owns actions. The broker independently runs Fast with a
/// read-only sandbox and without side-effect tools; this note is the reply
/// contract, not the enforcement.
pub const FAST_TURN_NOTE: &str = "[Fast reply: give a useful, concise first answer from the available context. This role is read-only; task execution belongs to the execution role.
- Read-only: never send messages, emails or requests to other threads, never write files, logs, notes or ledgers, never run git, schedule, deploy or use browser or desktop tools. Writes and network are blocked here; do not try them or work around them. Use at most two quick read-only lookups, and none when the message, the history or the chat rules already answer it; no long-running commands, waits or polling loops.
- Answer the actual question directly when this message or the conversation history provides the answer. Otherwise explain the specific unknowns that matter to the task. Do not merely paraphrase the request or announce a handoff as a substitute for an answer.
- Never claim another role has started, is working or has completed an action without an observed status in this message or the conversation history. This role's read-only limits do not mean the assistant as a whole lacks permission or capability to perform the task.
- Do not claim that you performed actions from this read-only role. You may report confirmed results from this message or the conversation history, attributing them to the observed source. Do not invent completion, dates, numbers, statuses or an ETA.
- If the owner reports a problem or bug, do not call it a user error or tell them how they caused it. Explain what is known and what evidence is still needed without inventing a diagnosis.
- Keep internal tool JSON, receipt paths, hashes and permission boilerplate out of the reply unless the owner asks for them or they are needed to answer the question.
- If the input lists attachments, open each listed local file before answering (use your image viewing tool for images). Never say you cannot see an attachment that is listed unless opening it failed.
- Reply in the language of the owner's message: the language the current message itself is written in, not the language of the history, the chat rules, attachments, screenshots, quoted or pasted text, or the sender's name or phone number. Chat rules about the language of messages to other people apply to drafts for them, not to this reply. Use at most three short sentences.]";

/// Fast gets its role note; a Deep turn without chat rules gets the house
/// rules once configured, and a Deep turn of a conversation enrolled in the
/// task ledger its ledger note (`house_rules`); Worker input is sent unchanged.
pub(crate) fn turn_text(
    role: orkestr_v2_contracts::runtime::Role,
    conversation: &str,
    text: &str,
    ledger_enrolled: bool,
    goals_enabled: bool,
    goal_notice: bool,
) -> String {
    match role {
        orkestr_v2_contracts::runtime::Role::Fast => format!("{FAST_TURN_NOTE}\n\n{text}"),
        orkestr_v2_contracts::runtime::Role::Deep => house_rules::deep_text(
            house_rules::configured(),
            conversation,
            text,
            ledger_enrolled,
            goals_enabled,
            goal_notice,
        ),
        orkestr_v2_contracts::runtime::Role::Worker => text.to_owned(),
    }
}

/// The provider input of a consumed dispatch: `turn_text`, and for a Deep turn
/// inside a window its work deadline as the last line (ORK-860).
pub(crate) fn dispatch_turn_text(capability: &ConsumedProviderDispatch) -> String {
    let binding = &capability.provider().binding;
    let conversation = binding.conversation_id.to_string();
    let with_rules = |input: &str| {
        turn_text(
            binding.role,
            &conversation,
            input,
            capability.ledger_enrolled(),
            capability.goals_enabled(),
            capability.goal_notice(),
        )
    };
    let with_deadline = |text| match (binding.role, capability.work_deadline_ms()) {
        (orkestr_v2_contracts::runtime::Role::Deep, Some((deadline, dispatched))) => {
            window_deadline::with_line(
                text,
                window_deadline::Deadline {
                    current_ms: deadline,
                    ceiling_ms: capability.extension_ceiling_ms(),
                },
                dispatched,
                house_rules::PROVIDER_INPUT_MAX,
            )
        }
        _ => text,
    };
    let original = capability.text();
    let text = with_deadline(with_rules(original));
    let Some(work) = capability.current_work() else {
        return text;
    };
    let limit = house_rules::PROVIDER_INPUT_MAX - window_deadline::RETRY_RESERVE;
    if let Some(projected) = current_work::fit_current_work(&text, work, limit) {
        return projected;
    }
    // Reserve room for a refresh marker before adding optional annotations.
    // The existing provider and retry bounds still apply to the accepted input.
    let marked = format!("{}{original}", current_work::OMITTED_NOTICE);
    if current_work::fits(&marked, limit) {
        let marked = with_deadline(marked);
        let ruled = with_rules(&marked);
        return if current_work::fits(&ruled, limit) {
            ruled
        } else {
            marked
        };
    }
    eprintln!("provider input exhausted the budget for a current-work context marker");
    text
}

fn turn_frame(capability: &ConsumedProviderDispatch, request_id: u64) -> serde_json::Value {
    let provider = capability.provider();
    let text = dispatch_turn_text(capability);
    let mut frame = json!({"id":request_id,"method":"turn/start","params":{
        "threadId":provider.binding.native_session_id,
        "clientUserMessageId":capability.message_id().to_string(),
        "input":[{"type":"text","text":text,"text_elements":[]}]}});
    // Owner conversation settings (V1 `turnStartParams`): per-turn overrides,
    // so a change applies from the next turn and never to a running one.
    if let Some((model, effort)) = capability.launch().and_then(|l| l.codex_overrides()) {
        if let Some(model) = model {
            frame["params"]["model"] = json!(model);
        }
        if let Some(effort) = effort {
            frame["params"]["effort"] = json!(effort);
        }
    }
    frame
}

/// Adds `model` only to a turn without an explicit owner model.
fn with_restored_model(mut frame: serde_json::Value, model: Option<&str>) -> serde_json::Value {
    if let Some(model) = model.filter(|m| orkestr_v2_contracts::launch_model_valid(m)) {
        if frame.pointer("/params/model").is_none() {
            frame["params"]["model"] = json!(model);
        }
    }
    frame
}

impl ConsumedTurn for CodexTurn {
    fn broker_lineage(&self) -> Option<std::sync::Arc<()>> {
        self.broker.as_ref().map(|b| b.lineage.clone())
    }
    fn into_submission(self) -> (ExecutionScope, Vec<u8>) {
        let frame = with_restored_model(
            turn_frame(&self.capability, self.request_id),
            self.restore_model.as_deref(),
        );
        let bytes = match self.broker {
            Some(broker) => broker.wrap(frame),
            None => frame.to_string().into_bytes(),
        };
        (self.scope, bytes)
    }
}

/// Takes the issuer capability by value on every path. An enqueue success means
/// queued bytes only, never provider acknowledgement or verified completion.
/// Caller must reconcile any failure; this function cannot return the grant.
/// The child's injected durable fence must also be current at enqueue/flush.
pub fn submit_codex(
    capability: Box<ConsumedProviderDispatch>,
    rpc: &mut CodexRpc,
    child: &OwnedChild,
) -> Result<(), SubmissionFailure> {
    let provider = capability.provider();
    let run = &provider.run;
    let binding = &provider.binding;
    if binding.provider_kind != ProviderKind::Codex
        || run.purpose != AdmissionPurpose::Execution
        || run.owner_id != binding.owner_id
        || run.conversation_id != binding.conversation_id
        || run.session_id != binding.session_id
        || run.role != binding.role
        || run.native_session_id != binding.native_session_id
    {
        return Err(SubmissionFailure::Protocol(Blocker::Protocol));
    }
    let native = binding
        .native_session_id
        .as_deref()
        .ok_or(SubmissionFailure::Protocol(Blocker::UnknownSession))?;
    let scope = execution_scope(&capability).map_err(SubmissionFailure::Transport)?;
    let request_id = rpc
        .claim_turn_request(native)
        .map_err(SubmissionFailure::Protocol)?;
    child
        .enqueue_turn(CodexTurn {
            capability,
            scope,
            request_id,
            broker: None,
            restore_model: None,
        })
        .map_err(|failure| SubmissionFailure::Transport(failure.cause))
}

#[cfg(test)]
mod claude_tests;

#[cfg(test)]
mod fast_contract_tests {
    use super::{turn_text, FAST_TURN_NOTE};
    use orkestr_v2_contracts::runtime::Role;

    // No house rules are configured in this test binary: Deep is unchanged.
    const C: &str = "00000000-0000-4000-8000-00000000000a";

    #[test]
    fn largest_fast_input_still_fits_after_role_note_injection() {
        // Structural transport checks, not an English prompt-quality oracle.
        // Actual answer quality needs Native scenario acceptance.
        assert!(FAST_TURN_NOTE.starts_with('[') && FAST_TURN_NOTE.ends_with(']'));
        assert!(FAST_TURN_NOTE.len() + 2 <= orkestr_v2_store_sqlite::FAST_NOTE_RESERVE);
        let input = "x".repeat(orkestr_v2_store_sqlite::FAST_INPUT_BUDGET);
        let fast = turn_text(Role::Fast, C, &input, false, false, false);
        assert!(fast.len() <= 32_768);
        let prefix = format!("{FAST_TURN_NOTE}\n\n");
        assert_eq!(fast.strip_prefix(&prefix), Some(input.as_str()));
        assert_eq!(turn_text(Role::Deep, C, &input, false, false, false), input);
        assert_eq!(
            turn_text(Role::Worker, C, &input, false, false, false),
            input
        );
    }

    #[test]
    fn fast_receives_the_exact_input_and_attachments_deep_receives() {
        let input = "[WhatsApp: synthetic-chat]\n\nthe colour field cannot be edited\n\n\
[WhatsApp attachments imported into this conversation's attachment store, manifest 00000000-0000-4000-8000-000000000001:\n\
- image.jpg (image/jpeg, 1024 bytes, reference 00000000-0000-4000-8000-000000000002, local file /synthetic/media/0000.jpg)\n\
Open the local file to see an attachment (for an image use your image viewing tool).]";
        let deep = turn_text(Role::Deep, C, input, false, false, false);
        let fast = turn_text(Role::Fast, C, input, false, false, false);
        assert_eq!(deep, input);
        assert_eq!(fast, format!("{FAST_TURN_NOTE}\n\n{input}"));
        // The whole input, including every attachment reference, follows the
        // note unchanged: Fast sees exactly what Deep sees.
        assert_eq!(
            fast.strip_prefix(FAST_TURN_NOTE).unwrap().trim_start(),
            deep
        );
        assert!(fast.contains("local file /synthetic/media/0000.jpg"));
        assert_eq!(
            turn_text(Role::Worker, C, input, false, false, false),
            input
        );
    }
}
