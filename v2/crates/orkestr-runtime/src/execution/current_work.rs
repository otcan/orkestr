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
        for key in ["tasks", "goals", "unassigned_work"] {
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
    let mut essential = json!({
        "version": 1, "state": "details_omitted",
        "conversation_id": work["conversation_id"],
        "current_task_id": work["current_task_id"],
        "selected_goal_id": work["selected_goal_id"],
        "blocking_requests": work["requests"].as_array().into_iter()
            .flatten().filter(|request| request["blocking"] == true)
            .map(|request| &request["ref"]).collect::<Vec<_>>(),
        "refresh": "scoped task-ledger tool: snapshot --json",
    });
    if let Some(source) = work["unassigned_work"][0]["source_message_id"].as_str() {
        essential["unassigned_work_source"] = json!(source);
        if let Some(with_source) = join(&prefix(&essential), remaining) {
            return Some(with_source);
        }
        essential.as_object_mut()?.remove("unassigned_work_source");
    }
    join(&prefix(&essential), remaining).or_else(|| join(OMITTED_NOTICE, remaining))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unassigned_projection_keeps_the_input_and_bounds_the_declaration() {
        let text = "Original synthetic turn input.";
        let declaration = json!({"source_message_id":"synthetic-owner-input",
                                 "next_action":"Check the sample association"});
        let small = json!({"conversation_id":"example", "unassigned_work":[declaration.clone()]});
        let full = fit_current_work(text, &small, 4096).unwrap();
        assert!(full.contains("Check the sample association"));
        assert!(full.ends_with(text));

        let oversized = json!({
            "conversation_id":"example",
            "tasks":[{"title":"short"}, {"title":"x".repeat(4_096)}],
            "unassigned_work":[declaration, {"source_message_id":"older-input"}],
        });
        let compact = fit_current_work(text, &oversized, 4096).unwrap();
        assert!(compact.contains("details_omitted"));
        assert!(compact.contains("Check the sample association"));
        assert!(!compact.contains("older-input"));
        assert!(compact.ends_with(text));

        let oversized_first = json!({
            "conversation_id":"example",
            "tasks":[{"title":"x".repeat(4_096)}],
            "unassigned_work":[{"source_message_id":"synthetic-owner-input"}]
        });
        let essential = fit_current_work(text, &oversized_first, 400).unwrap();
        assert!(essential.contains("\"unassigned_work_source\":\"synthetic-owner-input\""));
        assert!(essential.contains("snapshot --json"));
        assert!(essential.ends_with(text));
        let fallback = fit_current_work(text, &oversized_first, 170).unwrap();
        assert!(fallback.starts_with(OMITTED_NOTICE));
        assert!(fallback.ends_with(text));
    }
}
