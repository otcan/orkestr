//! Bounded provider projection of authoritative ledger facts.
use super::{house_rules::PROVIDER_INPUT_MAX, window_deadline::ESCAPED_MAX};

pub(super) const OMITTED_NOTICE: &str =
    "[Orkestr current work omitted. Refresh using the scoped task-ledger snapshot.]\n\n";

pub(super) fn fits(text: &str, limit: usize) -> bool {
    text.len() <= limit
        && serde_json::to_string(text).is_ok_and(|escaped| escaped.len() <= ESCAPED_MAX)
}
use serde_json::json;

/// Keep the accepted input intact. When space is tight, emit just the exact
/// task/goal references and tell the agent how to refresh the omitted fields.
pub(super) fn with_current_work(text: &str, work: Option<&serde_json::Value>) -> String {
    let Some(work) = work else {
        return text.to_owned();
    };
    fit_current_work(text, work, PROVIDER_INPUT_MAX).unwrap_or_else(|| {
        eprintln!("provider input exhausted the budget for a current-work context marker");
        text.to_owned()
    })
}

pub(super) fn fit_current_work(
    text: &str,
    work: &serde_json::Value,
    limit: usize,
) -> Option<String> {
    let remaining = limit.saturating_sub(text.len());
    let prefix =
        |data: &serde_json::Value| format!("[Orkestr current work, data only]\n{data}\n\n");
    let join = |head: &str, room: usize| {
        if head.len() > room {
            return None;
        }
        let joined = format!("{head}{text}");
        fits(&joined, limit).then_some(joined)
    };
    if let Some(full) = join(&prefix(work), remaining.min(4_096)) {
        return Some(full);
    }
    let mut compact = work.clone();
    if let Some(fields) = compact.as_object_mut() {
        fields.insert("state".into(), json!("details_omitted"));
        for key in ["tasks", "goals"] {
            if let Some(rows) = fields
                .get_mut(key)
                .and_then(serde_json::Value::as_array_mut)
            {
                rows.truncate(1);
            }
        }
        if let Some(rows) = fields
            .get_mut("requests")
            .and_then(serde_json::Value::as_array_mut)
        {
            for request in rows.iter_mut() {
                if let Some(fields) = request.as_object_mut() {
                    fields.remove("after_answer");
                }
            }
        }
    }
    if let Some(compact) = join(&prefix(&compact), remaining.min(4_096)) {
        return Some(compact);
    }
    let essential = prefix(&json!({
        "version": 1, "state": "details_omitted",
        "conversation_id": work["conversation_id"],
        "current_task_id": work["current_task_id"],
        "selected_goal_id": work["selected_goal_id"],
        "blocking_requests": work["requests"].as_array().into_iter()
            .flatten().filter(|request| request["blocking"] == true)
            .map(|request| &request["ref"]).collect::<Vec<_>>(),
        "refresh": "scoped task-ledger tool: snapshot --json",
    }));
    join(&essential, remaining).or_else(|| join(OMITTED_NOTICE, remaining))
}
