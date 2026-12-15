use super::*;
use orkestr_v2_contracts::task_center::{TaskCenterState, TaskListQuery};
use serde_json::json;

async fn goal_page(lab: &Lab) -> LedgerGoal {
    lab.store()
        .task_center_goals(lab.case.browser(), lab.case.owner(), &lab.c)
        .await
        .unwrap()
        .goals
        .remove(0)
}

#[tokio::test]
async fn newer_scoped_research_outcome_supersedes_the_old_wait_in_task_labels_and_footer() {
    let lab = Lab::new().await;
    let (goal, task) = setup(&lab, 24).await;
    lab.agent("older-wait", record(task, "old-source", None))
        .await
        .unwrap();
    outcomes::finish(&lab, "older-wait").await;
    let before = lab
        .store()
        .ledger_whatsapp_status(lab.case.adapter(), lab.case.owner(), &lab.c)
        .await
        .unwrap()
        .unwrap();
    assert!(before.contains("old-source"));
    lab.case.running_turn(&lab.c, "research-turn").await;
    let result = evidence(&lab, goal, task, "fresh-research").await;
    let result = ContinuousGoalResult {
        outcome: IterationOutcome::Progress,
        ..result
    };
    tokio::time::sleep(std::time::Duration::from_millis(2)).await;
    outcomes::submit(&lab, "new-outcome", result).await;
    outcomes::finish(&lab, "research").await;
    let page = lab
        .store()
        .task_center_tasks(
            lab.case.browser(),
            lab.case.owner(),
            &TaskListQuery::default(),
        )
        .await
        .unwrap();
    let row = page.rows.iter().find(|row| row.task_id == task).unwrap();
    assert_eq!(row.state, TaskCenterState::Idle);
    assert!(row.waiting_for.is_none());
    let footer = lab
        .store()
        .ledger_whatsapp_tasks(lab.case.adapter(), lab.case.owner(), &lab.c)
        .await
        .unwrap();
    assert_eq!(footer.waiting_count, 0);
    let status = lab
        .store()
        .ledger_whatsapp_status(lab.case.adapter(), lab.case.owner(), &lab.c)
        .await
        .unwrap()
        .unwrap();
    assert!(!status.contains("old-source"));
    assert_eq!(
        lab.detail(task).await.dependencies[0].state,
        DependencyState::Superseded
    );
    assert_eq!(
        lab.count("SELECT count(*) FROM ledger_dependencies WHERE state='waiting'")
            .await,
        1
    );
    lab.finish().await;
}

#[tokio::test]
async fn a_fresh_review_supersedes_a_failed_action_gate_until_it_is_reasserted() {
    let lab = Lab::new().await;
    let (goal, task) = setup(&lab, 24).await;
    let gate = |revision| {
        serde_json::from_value(json!({
        "kind":"work.fields.update", "subject":{"kind":"goal","id":goal},
        "expected_revision":revision,
        "gates":[{"blocked_action":"Use the sample", "failed_action":"Validate the qualification data"},
                 {"blocked_action":"Publish the sample", "owner_policy":"Require review before publishing"}]
    })).unwrap()
    };
    lab.agent("record-gates", gate(goal_page(&lab).await.revision))
        .await
        .unwrap();
    sqlx::query("UPDATE ledger_work_fields SET fields=json_remove(fields,'$.gates[0].recorded_ms') WHERE goal_id=?")
        .bind(goal.to_string()).execute(&lab.store().pool).await.unwrap();
    let result = evidence(&lab, goal, task, "new-qualification").await;
    let mut result = ContinuousGoalResult {
        expected_goal_revision: goal_page(&lab).await.revision,
        outcome: IterationOutcome::Progress,
        ..result
    };
    result.iteration.outcome_metric = Some("Qualification checks passed".into());
    tokio::time::sleep(std::time::Duration::from_millis(2)).await;
    outcomes::submit(&lab, "new-review", result).await;
    let after = goal_page(&lab).await;
    assert_eq!(
        after.work_fields.gates[0].blocked_action,
        "Publish the sample"
    );
    assert_eq!(
        after.work_fields.superseded_gates[0].blocked_action,
        "Use the sample"
    );
    lab.agent("reassert", gate(after.revision)).await.unwrap();
    let reasserted = goal_page(&lab).await;
    assert_eq!(reasserted.work_fields.gates.len(), 2);
    assert!(reasserted.work_fields.superseded_gates.is_empty());
    lab.finish().await;
}

#[tokio::test]
async fn a_gate_linked_to_completed_work_is_superseded() {
    let lab = Lab::new().await;
    let (goal, _) = setup(&lab, 24).await;
    let work = lab.task("publish-sample").await;
    let command = serde_json::from_value(json!({
        "kind":"work.fields.update", "subject":{"kind":"goal","id":goal},
        "expected_revision":goal_page(&lab).await.revision,
        "gates":[{"blocked_action":"Read the published report", "failed_action":"Publish the report", "work_task_id":work}]
    })).unwrap();
    lab.agent("older-gate", command).await.unwrap();
    assert_eq!(goal_page(&lab).await.work_fields.gates.len(), 1);
    lab.agent("complete-work", complete(work)).await.unwrap();
    let after = goal_page(&lab).await;
    assert!(after.work_fields.gates.is_empty());
    assert_eq!(
        after.work_fields.superseded_gates[0].work_task_id,
        Some(work)
    );
    lab.finish().await;
}
