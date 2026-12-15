//! One typed canonical projection inside the shared bounded native renderer.
//! This module never prepends a second prompt or performs a ledger read.
use orkestr_v2_contracts::ledger::CurrentWork;
use serde_json::{json, Value};

pub(super) fn projection(work: &CurrentWork, limit: usize) -> Value {
    let mut value = serde_json::to_value(work).expect("typed work facts are serializable");
    for key in [
        "tasks",
        "goals",
        "requests",
        "unpublished_questions",
        "unassigned_work",
    ] {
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
    if let Some(goal) = work
        .goals
        .iter()
        .find(|goal| Some(goal.id) == work.selected_goal_id)
    {
        if let Some(continuous) = &goal.continuous {
            value["continuous_goal"] = json!({
                "goal_id": goal.id,
                "task_id": continuous.task_id,
                "policy_revision": continuous.policy_revision,
                "goal_revision": goal.revision,
                "hold": continuous.hold,
                "status_line": continuous.status_line,
                "pending_evidence_id": continuous.latest.as_ref()
                    .filter(|result| result.decision.is_none()).map(|result| result.evidence_id),
                "proposed_alternate": continuous.latest.as_ref()
                    .and_then(|result| result.alternate_action.as_deref()),
                "guidance": (continuous.max_wakes > 0).then_some("Record each standing-task pass with goal-iteration-result. Use measurement for repeat checks, outcome_delta for a changed metric with new scoped evidence, or action_changed for a different ordered priority list. Record the action attempted and ranked concrete next actions. Take the authorized step most likely to change the outcome. If it fails, try a useful authorized alternative. Record a wait only for an observable condition. The owner can reply 'continue' in this thread after a pause. If the card proposed an alternate, take that step when authorized.")
            });
        }
    }
    if limit == 0 {
        if let Some(declaration) = work.unassigned_work.first() {
            // Keep the exact owner-input bookmark even when the reported
            // reconciliation action needs a scoped refresh to fit the budget.
            value["unassigned_work_source"] = json!(declaration.source_message_id);
        }
    }
    value["omitted"] = json!({
        "tasks_from_projection": work.tasks.len().saturating_sub(limit),
        "goals_from_projection": work.goals.len().saturating_sub(limit),
        "requests_from_projection": work.requests.len().saturating_sub(limit),
        "unpublished_questions": work.unpublished_questions.len().saturating_sub(limit),
        "unassigned_work": work.unassigned_work.len().saturating_sub(limit),
        "snapshot_page_may_be_truncated": work.more_rows,
    });
    value
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unassigned_projection_bounds_reports_and_keeps_the_source_bookmark() {
        let run = uuid::Uuid::from_u128(1);
        let source = uuid::Uuid::from_u128(2);
        let older = uuid::Uuid::from_u128(3);
        let work: CurrentWork = serde_json::from_value(json!({
            "version":1,"state":"available","conversation_id":uuid::Uuid::from_u128(4),
            "run_id":run,"input_message_id":source,"observed_ms":10,
            "snapshot_sequence":12,"current_task_id":null,"current_task_ambiguous":false,
            "selected_goal_id":null,"goals_enabled":true,"tasks":[],"goals":[],
            "requests":[],"unpublished_questions":[],"more_rows":true,
            "unassigned_work":[
                {"run_id":run,"source_message_id":source,"source_sequence":9,
                 "declared_ms":10,"next_action":"Link the current synthetic owner input"},
                {"run_id":run,"source_message_id":older,"source_sequence":8,
                 "declared_ms":9,"next_action":"Review the older synthetic owner input"}
            ]
        }))
        .unwrap();
        let full = projection(&work, 8);
        assert_eq!(full["unassigned_work"].as_array().unwrap().len(), 2);
        assert_eq!(full["current_task_selection"], "unassigned");
        assert!(full["observation_only"].as_bool().unwrap());

        let compact = projection(&work, 1);
        assert_eq!(compact["unassigned_work"].as_array().unwrap().len(), 1);
        assert_eq!(
            compact["unassigned_work"][0]["source_message_id"],
            json!(source)
        );
        assert_eq!(compact["omitted"]["unassigned_work"], 1);

        let minimal = projection(&work, 0);
        assert!(minimal["unassigned_work"].as_array().unwrap().is_empty());
        assert_eq!(minimal["unassigned_work_source"], json!(source));
        assert_eq!(minimal["omitted"]["unassigned_work"], 2);
        assert_eq!(minimal["omitted"]["snapshot_page_may_be_truncated"], true);
    }
}
