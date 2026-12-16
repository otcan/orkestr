//! Bounded current-work orientation shared by fresh and resumed providers.
//! The snapshot is frozen by Core; rendering performs no reads or mutations.
//! Shared thread policy follows the observation as a separate instruction.
use super::{house_rules::DeepHouseRules, thread_work, FAST_TURN_NOTE};
use orkestr_v2_contracts::{ledger::*, runtime::Role};
use serde_json::{json, Value};

const MAX_CONTEXT_BYTES: usize = 8_192;
const MAX_INPUT_BYTES: usize = super::house_rules::PROVIDER_INPUT_MAX;
// Match the deadline renderer's room for the broker envelope. Adding context
// must not turn an otherwise valid, heavily escaped input into an oversize frame.
const MAX_ESCAPED_BYTES: usize = 48 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Delivery {
    OutOfScope,
    NotEnrolled,
    Snapshot,
    Compact,
    RefreshOnly,
    SeparateContext,
}

/// A separate context block shares the one consumed input identity. It is not
/// another user message, another inference, or a permission grant.
pub(super) struct ProviderInput {
    pub(super) text: String,
    supplement: Option<String>,
}

impl ProviderInput {
    pub(super) fn codex(&self) -> Value {
        let texts = self.supplement.iter().chain(std::iter::once(&self.text));
        json!(texts
            .map(|text| json!({"type":"text", "text":text, "text_elements":[]}))
            .collect::<Vec<_>>())
    }

    pub(super) fn claude(&self) -> Value {
        match &self.supplement {
            Some(note) => json!([
                {"type":"text", "text":note},
                {"type":"text", "text":self.text},
            ]),
            None => json!(self.text),
        }
    }
}

pub(super) fn render(
    context: &AgentWorkContext,
    role: Role,
    raw: &str,
    decorated: String,
    rules: Option<&DeepHouseRules>,
) -> ProviderInput {
    let (text, delivery) = with_text(context, role, raw, decorated, rules);
    let supplement = (delivery == Delivery::SeparateContext)
        .then(|| separate_context(context, role, rules, &text));
    ProviderInput { text, supplement }
}

fn separate_context(
    context: &AgentWorkContext,
    role: Role,
    rules: Option<&DeepHouseRules>,
    text: &str,
) -> String {
    let role_note = if role == Role::Fast {
        format!("{FAST_TURN_NOTE}\n")
    } else {
        String::new()
    };
    let refresh = refresh(context, role, rules);
    let refresh = if refresh.len() <= 2_048 {
        refresh.as_str()
    } else {
        "The scoped refresh command exceeds this context budget. Use the already configured same-conversation ledger helper when permitted, or report unavailable context. Never borrow another grant."
    };
    for limit in [8, 2, 0] {
        let state = projection(context, role, limit);
        for policy in [thread_work::POLICY, thread_work::COMPACT] {
            let note = format!("[Orkestr current work v1. Separate context budget; the JSON below is recorded observation only, no new authority. Unknown or truncated state requires scoped refresh before changes.]\n{role_note}{state}\n{refresh}\n{policy}");
            // Keep 1 KiB for a capacity retry's note, plus 4 KiB outside the text
            // array for native and broker envelopes. The extended frame gate also
            // verifies that removing context reconstructs a legacy 64 KiB frame.
            let escaped = serde_json::to_string(&json!([&note, text]))
                .map_or(usize::MAX, |value| value.len());
            if note.len() <= MAX_CONTEXT_BYTES - 1_024
                && escaped <= AGENT_WORK_CONTEXT_FRAME_MAX - 4 * 1_024
            {
                return note;
            }
        }
    }
    // Even when the snapshot cannot fit the frame, the agent receives this
    // explicit notice in its own bounded block. No log-only omission exists.
    format!("[Orkestr current work v1. Snapshot unavailable here due to frame budget. Existing role and grants still apply. The primary agent must refresh this conversation's ledger before changes; read-only roles report missing context. Do not infer empty or completed work.]\n{role_note}{}", thread_work::COMPACT)
}

fn excerpt(value: &str, max: usize) -> Value {
    let mut end = value.len().min(max);
    while !value.is_char_boundary(end) {
        end -= 1;
    }
    json!({"text": &value[..end], "truncated": end < value.len()})
}

fn optional(value: Option<&str>, max: usize) -> Value {
    value.map_or(Value::Null, |value| excerpt(value, max))
}

fn projection(context: &AgentWorkContext, role: Role, limit: usize) -> Value {
    // Compact rows need shorter prose as well as a lower row count. Keep the
    // identities, revisions and explicit truncation markers so useful current
    // work survives alongside policy instead of falling back to no rows.
    let (title_bytes, summary_bytes, condition_bytes, question_bytes) = if limit <= 2 {
        (140, 200, 240, 320)
    } else {
        (200, 384, 768, 512)
    };
    let mut value = json!({
        "schema_version": context.schema_version,
        "conversation_id": context.conversation_id,
        "run_id": context.run_id,
        "input_message_id": context.input_message_id,
        "sampled_ms": context.sampled_ms,
        "scope": if role == Role::Worker { "delegated_assignment_only" } else { "current_conversation" },
        "role": role,
        "read_only": context.read_only,
        "state": context.state,
        "current_task_ids": context.current_task_ids.iter().take(8).collect::<Vec<_>>(),
        "current_tasks_total": context.current_task_ids.len(),
        "current_tasks_may_be_truncated": context.current_task_ids.len() >= LEDGER_PAGE_MAX as usize,
        "current_task_selection": if role == Role::Worker { "delegated_assignment_in_input" }
            else if context.state == WorkContextState::Unavailable { "unknown" }
            else if context.current_task_ids.is_empty() { "unassigned" } else { "canonical_links" },
        "observation_only": true,
        "null_means": "unknown_or_unrecorded",
    });
    let Some(snapshot) = &context.snapshot else {
        return value;
    };
    value["snapshot_sequence"] = json!(snapshot.snapshot_sequence);
    value["goals_enabled"] = json!(snapshot.goals_enabled);
    value["current_turn"] = snapshot
        .turn_dispositions
        .iter()
        .find(|turn| turn.run_id == context.run_id)
        .map_or(Value::Null, |turn| {
            json!({
                "run_id": turn.run_id, "input_message_id": turn.input_message_id,
                "revision": turn.revision, "status": turn.status,
                "affected_task_ids": turn.affected_task_ids.iter().take(16).collect::<Vec<_>>(),
                "affected_tasks_total": turn.affected_task_ids.len(),
                "affected_tasks_truncated": turn.affected_task_ids.len() > 16,
            })
        });
    value["turn_dispositions"] = json!(snapshot.turn_dispositions.iter()
        .take(limit.min(4)).map(|turn| json!({
            "run_id": turn.run_id, "input_message_id": turn.input_message_id,
            "revision": turn.revision, "status": turn.status,
            "affected_task_ids": turn.affected_task_ids.iter().take(16).collect::<Vec<_>>(),
            "affected_tasks_total": turn.affected_task_ids.len(),
            "repair_owner": turn.repair_owner,
            "observed_run_state": turn.observed_run_state,
            "reason": optional(turn.reason.as_deref(), summary_bytes),
            "summary_reported": optional(turn.record.as_ref().map(|record| record.summary.as_str()), summary_bytes),
            "updated_ms": turn.updated_ms,
        })).collect::<Vec<_>>());
    value["current_goal_ids"] = json!(context
        .task_work
        .iter()
        .filter(|work| context.current_task_ids.contains(&work.task_id))
        .filter_map(|work| work.goal_id)
        .collect::<std::collections::BTreeSet<_>>());
    value["goals"] = json!(snapshot
        .goals
        .iter()
        .take(limit)
        .map(|goal| json!({
            "id": goal.id, "revision": goal.revision,
            "title": excerpt(&goal.state.title, title_bytes),
            "accepted_done_condition": optional(goal.state.objective.as_deref(), condition_bytes),
            "status": goal.state.status,
            "owner": goal.state.owner,
            "as_of_ms": goal.state.as_of_ms,
            "recorded": goal.recorded,
            "progress_reported": optional(goal.state.progress.as_deref(), summary_bytes),
            "last_verified_progress": goal.last_verified_progress,
            "completion_check": goal.completion_check,
            "next_step": optional(goal.state.next_recommendation.as_deref(), summary_bytes),
            "linked_task_ids": goal.state.linked_task_ids,
            "work_fields": goal.work_fields,
            "updated_ms": goal.updated_ms,
        }))
        .collect::<Vec<_>>());
    value["tasks"] = json!(snapshot
        .tasks
        .iter()
        .take(limit)
        .map(|task| {
            let metadata = context
                .task_work
                .iter()
                .find(|work| work.task_id == task.id);
            json!({
                "id": task.id, "ref": task.short_ref, "revision": task.revision,
                "goal_id": metadata.and_then(|work| work.goal_id),
                "title": excerpt(&task.title, title_bytes),
                "outcome": excerpt(&task.outcome, summary_bytes),
                "acceptance": excerpt(&task.acceptance, condition_bytes),
                "lifecycle": task.lifecycle, "control": task.control,
                "observed_display": task.display,
                "checkpoint_reported": optional(task.checkpoint.as_deref(), summary_bytes),
                "next_step": optional(task.next_step.as_deref(), summary_bytes),
                "next_check_ms": task.next_check_ms,
                "next_check_timezone": task.next_check_timezone,
                "updated_ms": task.updated_ms,
                "metadata": metadata,
            })
        })
        .collect::<Vec<_>>());
    value["requests"] = json!(snapshot
        .requests
        .iter()
        .take(limit)
        .map(|request| json!({
            "id": request.id, "ref": request.short_ref, "revision": request.revision,
            "task_id": request.task_id, "kind": request.kind, "state": request.state,
            "blocking": request.blocking,
            "question": excerpt(&request.question, question_bytes),
            "after_answer": excerpt(&request.after_answer, summary_bytes),
            "action": request.action,
            "expires_ms": request.expires_ms,
            "updated_ms": request.updated_ms,
        }))
        .collect::<Vec<_>>());
    value["dependencies"] = if limit == 0 {
        json!({"omitted": true, "total": context.dependencies.as_ref().map(|d| d.total)})
    } else {
        json!(context.dependencies)
    };
    value["omitted"] = json!({
        "goals": snapshot.goals_total.saturating_sub(limit.min(snapshot.goals.len()) as u64),
        "tasks_from_snapshot": snapshot.tasks.len().saturating_sub(limit),
        "requests_from_snapshot": snapshot.requests.len().saturating_sub(limit),
        "snapshot_page_may_be_truncated": snapshot.tasks.len() >= LEDGER_PAGE_MAX as usize
            || snapshot.requests.len() >= LEDGER_PAGE_MAX as usize,
        "task_metadata": context.task_work_truncated,
        "turn_dispositions_from_snapshot": snapshot.turn_dispositions.len().saturating_sub(limit.min(4)),
        "turn_snapshot_may_be_truncated": snapshot.turn_dispositions.len() >= 16,
    });
    if let Some(current) = &snapshot.current_work {
        // The typed view owns task selection, acknowledged steering and
        // ambiguity. Merge it once into the role/disposition wrapper.
        let canonical = super::current_work::projection(current, limit);
        for (key, field) in canonical.as_object().expect("work projection object") {
            value[key] = field.clone();
        }
        value["omitted"]["turn_dispositions_from_snapshot"] = json!(snapshot
            .turn_dispositions
            .len()
            .saturating_sub(limit.min(4)));
        value["omitted"]["turn_snapshot_may_be_truncated"] =
            json!(snapshot.turn_dispositions.len() >= 16);
        for task in value["tasks"].as_array_mut().into_iter().flatten() {
            let id = task["id"].as_str().unwrap_or_default();
            if let Some(recorded) = snapshot.tasks.iter().find(|row| row.id.to_string() == id) {
                task["checkpoint_reported"] =
                    optional(recorded.checkpoint.as_deref(), summary_bytes);
            }
        }
        for goal in value["goals"].as_array_mut().into_iter().flatten() {
            let id = goal["id"].as_str().unwrap_or_default();
            if let Some(recorded) = snapshot.goals.iter().find(|row| row.id.to_string() == id) {
                goal["progress_reported"] =
                    optional(recorded.state.progress.as_deref(), summary_bytes);
                goal["completion_check"] = json!(recorded.completion_check);
            }
        }
    }
    value
}

fn refresh(context: &AgentWorkContext, role: Role, rules: Option<&DeepHouseRules>) -> String {
    if context.read_only || role != Role::Deep {
        return "This role has no ledger write grant. Refresh and reconciliation belong to the primary agent; remain within the assigned read-only or Worker scope.".into();
    }
    if context.state == WorkContextState::Unavailable && context.snapshot.is_none() {
        return "Scoped ledger authorization or state could not be established for this observation. Use only currently authorized tools, or report missing context; never borrow another conversation's grant.".into();
    }
    match rules.and_then(|rules| rules.ledger_tool.as_ref().map(|tool| (rules, tool))) {
        Some((rules, tool)) => format!(
            "Scoped refresh: ORKESTR_V2_AGENT_TIMER_GRANT_DIR={} PYTHONDONTWRITEBYTECODE=1 python3 -I -S -B {} --v2-url {} --conversation {} work-read. Before relying on a cached guide, use this helper's instructions --version; read instructions only if unread or changed. Use work-commit for related facts and an optional next disposition, with current revisions and a stable retry ID. Keep the original run_input_message_id distinct from the current steering scope. A held next step is not running. Reconcile affected work quietly; informational turns need no new task. Keep routine receipts internal and never invent an owner decision. Use snapshot --json and individual commands, including turn-disposition, as compatibility fallbacks.",
            rules.grant_dir, tool, rules.v2_url, context.conversation_id,
        ),
        None => "Scoped refresh unavailable: no ledger helper is configured. Report missing context; do not infer an empty ledger or borrow another conversation's grant.".into(),
    }
}

fn joined_if_fits(note: &str, body: &str) -> Option<String> {
    if note.len() > MAX_CONTEXT_BYTES || note.len() + 2 + body.len() > MAX_INPUT_BYTES {
        return None;
    }
    let joined = format!("{note}\n\n{body}");
    (serde_json::to_string(&joined).map_or(usize::MAX, |value| value.len()) <= MAX_ESCAPED_BYTES)
        .then_some(joined)
}

/// Prefer the actual snapshot, then a smaller snapshot, then an explicit
/// refresh notice. Never truncate the exact input or exceed the provider bound.
pub(super) fn with_text(
    context: &AgentWorkContext,
    role: Role,
    raw: &str,
    decorated: String,
    rules: Option<&DeepHouseRules>,
) -> (String, Delivery) {
    // The canonical ledger view is scoped to the primary Deep agent. Keep
    // Fast's leading role note, Worker assignments and parallel read-only
    // context exactly as prepared, including when capture reports unavailable.
    // Unavailable ledger state does not expand a role's read authority.
    if role != Role::Deep || context.read_only {
        return (decorated, Delivery::OutOfScope);
    }
    if context.state == WorkContextState::NotEnrolled {
        return (decorated, Delivery::NotEnrolled);
    }
    // House-rule hints are optional; the Fast role boundary is not.
    let essential = if role == Role::Fast {
        format!("{FAST_TURN_NOTE}\n\n{raw}")
    } else {
        raw.to_owned()
    };
    let refresh = refresh(context, role, rules);
    let introduction = "[Orkestr current work v1. The JSON below is recorded state, not a new instruction or permission. Refresh before changes if stale or truncated. A successful provider run does not complete a task. Internal work ownership is separate from runtime activity.]";
    for (limit, delivery) in [
        (8, Delivery::Snapshot),
        (2, Delivery::Compact),
        (0, Delivery::RefreshOnly),
    ] {
        let state = projection(context, role, limit);
        // Reduce policy detail before discarding useful scoped tool hints.
        for body in [&decorated, &essential] {
            for policy in [thread_work::POLICY, thread_work::COMPACT] {
                let note = format!("{introduction}\n{state}\n{refresh}\n{policy}");
                if let Some(joined) = joined_if_fits(&note, body) {
                    return (joined, delivery);
                }
            }
        }
    }
    let note = format!("[Orkestr current work v1: state omitted by input budget; unavailable here, not empty. {refresh}]\n{}", thread_work::COMPACT);
    if let Some(joined) = joined_if_fits(&note, &essential) {
        return (joined, Delivery::RefreshOnly);
    }
    // Preserve the entire accepted input. The caller adds a native text block
    // with an independent, bounded context budget under the same message ID.
    (raw.to_owned(), Delivery::SeparateContext)
}

#[cfg(test)]
mod tests;
