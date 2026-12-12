//! One typed canonical projection inside the shared bounded native renderer.
//! This module never prepends a second prompt or performs a ledger read.
use orkestr_v2_contracts::ledger::CurrentWork;
use serde_json::{json, Value};

pub(super) fn projection(work: &CurrentWork, limit: usize) -> Value {
    let mut value = serde_json::to_value(work).expect("typed work facts are serializable");
    for key in ["tasks", "goals", "requests", "unpublished_questions"] {
        if let Some(rows) = value[key].as_array_mut() {
            rows.truncate(limit);
        }
    }
    value["scope"] = json!("current_conversation");
    value["observation_only"] = json!(true);
    value["text_fields_may_be_truncated"] = json!(true);
    value["current_task_selection"] = json!(if work.current_task_ambiguous {
        "ambiguous"
    } else if work.current_task_id.is_some() {
        "canonical_links"
    } else if work.state == orkestr_v2_contracts::ledger::CurrentWorkState::Unavailable {
        "unknown"
    } else {
        "unassigned"
    });
    value["current_task_ids"] = json!(work.current_task_id.into_iter().collect::<Vec<_>>());
    value["current_goal_ids"] = json!(work.selected_goal_id.into_iter().collect::<Vec<_>>());
    value["omitted"] = json!({
        "tasks_from_projection": work.tasks.len().saturating_sub(limit),
        "goals_from_projection": work.goals.len().saturating_sub(limit),
        "requests_from_projection": work.requests.len().saturating_sub(limit),
        "unpublished_questions": work.unpublished_questions.len().saturating_sub(limit),
        "snapshot_page_may_be_truncated": work.more_rows,
    });
    value
}
