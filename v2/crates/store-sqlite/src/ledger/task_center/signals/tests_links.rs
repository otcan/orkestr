use super::*;

async fn assign(lab: &Lab, key: &str, task: LedgerTaskId, goal: Option<LedgerGoalId>) {
    lab.owner(
        key,
        LedgerCommand::TaskSetGoal(TaskSetGoal {
            task_id: task,
            goal_id: goal,
            expected_revision: lab.detail(task).await.task.revision,
        }),
    )
    .await
    .unwrap();
}

async fn finished_goals(lab: &Lab, now: i64) -> Vec<LedgerGoalId> {
    at(lab, now, &[])
        .await
        .into_iter()
        .filter_map(|row| match row.scope {
            SignalScope::Goal { id } if row.kind == AgentFinishedObjectiveOpen => Some(id),
            _ => None,
        })
        .collect()
}

#[tokio::test]
async fn finished_goal_signal_follows_canonical_links_after_owner_moves_or_unlinks_task() {
    let lab = Lab::new().await;
    lab.store()
        .set_task_center_goals(lab.case.browser(), lab.case.owner(), &lab.c, true)
        .await
        .unwrap();
    let task = lab.task("finished-goal-step").await;
    let old = LedgerGoalId(Uuid::new_v4());
    let new = LedgerGoalId(Uuid::new_v4());
    let approved = lab_now() - HOUR;
    let owner = lab.case.owner().to_string();
    let pool = &lab.store().pool;
    sqlx::query("UPDATE ledger_enrollments SET enrolled_ms=?2 WHERE conversation_id=?1")
        .bind(lab.c.to_string())
        .bind(approved)
        .execute(pool)
        .await
        .unwrap();
    for (id, reported) in [(old, vec![task]), (new, vec![])] {
        let state = GoalState {
            title: "Synthetic open objective".into(),
            objective: Some("Verify the completed synthetic report.".into()),
            status: GoalStatus::Active,
            linked_task_ids: reported,
            ..Default::default()
        };
        // Historical reports are deliberately retained. This accepted run
        // is associated only through the task, not last_agent_run_id.
        sqlx::query(
            "INSERT INTO ledger_goals(id,owner_id,conversation_id,state,revision,last_actor)
            VALUES(?,?,?,?,1,'owner')",
        )
        .bind(id.to_string())
        .bind(&owner)
        .bind(lab.c.to_string())
        .bind(serde_json::to_string(&state).unwrap())
        .execute(pool)
        .await
        .unwrap();
        sqlx::query("INSERT INTO ledger_goal_events(owner_id,conversation_id,goal_id,goal_revision,event,actor,occurred_ms)
            VALUES(?,?,?,1,'goal.approved','owner',?)")
            .bind(&owner).bind(lab.c.to_string()).bind(id.to_string()).bind(approved)
            .execute(pool).await.unwrap();
    }
    fields(
        &lab,
        task,
        lab.detail(task).await.task.revision,
        json!({"goal":{"kind":"linked","goal_id":old}}),
    )
    .await;
    lab.agent("complete-linked-task", complete(task))
        .await
        .unwrap();
    assert!(finished_goals(&lab, lab_now() + HOUR).await.is_empty());
    lab.case.finish_turn(&lab.c, "finish-linked-turn").await;
    let accepted: i64 = sqlx::query_scalar(&format!(
        "SELECT {} FROM production_acceptances a JOIN events e ON e.id=a.event_id
         WHERE a.run_id=?",
        occurred_ms("e")
    ))
    .bind(lab.run.to_string())
    .fetch_one(pool)
    .await
    .unwrap();
    let due = accepted + OCCURRENCE_GRACE_MS;
    assert_eq!(finished_goals(&lab, due).await, [old]);
    assign(&lab, "owner-moves-completed-step", task, Some(new)).await;
    assert_eq!(finished_goals(&lab, due).await, [new]);
    assign(&lab, "owner-unlinks-completed-step", task, None).await;
    assert!(finished_goals(&lab, due).await.is_empty());
    let legacy: String =
        sqlx::query_scalar("SELECT linked_goal_id FROM ledger_work_fields WHERE task_id=?")
            .bind(task.to_string())
            .fetch_one(pool)
            .await
            .unwrap();
    assert_eq!(legacy, old.to_string());
    let state: String = sqlx::query_scalar("SELECT state FROM ledger_goals WHERE id=?")
        .bind(old.to_string())
        .fetch_one(pool)
        .await
        .unwrap();
    assert_eq!(
        serde_json::from_str::<GoalState>(&state)
            .unwrap()
            .linked_task_ids,
        [task]
    );
    lab.finish().await;
}
