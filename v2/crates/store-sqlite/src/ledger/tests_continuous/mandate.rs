use super::{
    outcomes::{follow_up, owner_text, status, submit},
    *,
};

#[tokio::test]
async fn bounded_follow_up_accepts_an_agent_task_with_a_current_owner_mandate() {
    let mut lab = Lab::new().await;
    let (goal, _) = setup(&lab, 5).await;
    owner_text(&lab, "Compare the second synthetic dataset locally.", true).await;
    lab.next_turn("owner-mandate").await;
    let mandate = lab.input;
    let work = lab
        .store()
        .ledger_agent_work(&lab.grant, &lab.c, None)
        .await
        .unwrap();
    let follow = lab
        .agent(
            "organize-owner-mandate",
            LedgerCommand::WorkCommit(Box::new(WorkCommit {
                source_run_id: work.run_id,
                expected_work_revision: work.work_revision.unwrap(),
                changes: vec![WorkChange::FollowOn(WorkFollowOn {
                    task: TaskCreate {
                        lifecycle: Some(TaskLifecycle::Active),
                        ..create("compare-second-sample")
                    },
                    goal_id: goal,
                    source_message_id: mandate,
                    next_step: "Validate the sample manifest locally.".into(),
                })],
                next: None,
            })),
        )
        .await
        .unwrap();
    let task = follow.changes[0].task.as_ref().unwrap().id;
    let authors: (String, String) = sqlx::query_as(
        "SELECT t.created_by,l.set_by FROM ledger_tasks t
         JOIN ledger_task_goal_links l ON l.owner_id=t.owner_id AND l.task_id=t.id WHERE t.id=?",
    )
    .bind(task.to_string())
    .fetch_one(&lab.store().pool)
    .await
    .unwrap();
    assert_eq!(authors, ("agent".into(), "agent".into()));

    let rule = policy(goal, task, 1, 5);
    assert_eq!(
        lab.agent("agent-cannot-enable", rule.clone()).await,
        Err(ResourceError::Unauthorized)
    );
    lab.owner("apply-bounded-policy", rule).await.unwrap();
    let mut result = evidence(&lab, goal, task, "local-comparison").await;
    result.expected_policy_revision = 2;
    let result = submit(&lab, "local-result", result).await;
    assert!(lab
        .agent("next-local-check", next(&result))
        .await
        .unwrap()
        .system_continuation
        .is_some());
    follow_up(&lab, "bounded-follow-up").await;
    assert_eq!(status(&lab).await.wakes_used, 1);
    lab.case.owner_stop(&lab.c).await;

    owner_text(&lab, "What was the last sample size?", true).await;
    lab.case.run_queued_turn(&lab.c, "unrelated-question").await;
    assert_eq!(
        status(&lab).await.hold.as_deref(),
        Some("standing_work_ineligible")
    );
    assert_eq!(
        lab.owner("old-mandate-cannot-be-reused", policy(goal, task, 2, 6))
            .await,
        Err(ResourceError::Conflict(
            "continuous_goal_requires_standing_task"
        ))
    );
    let work = lab
        .store()
        .ledger_agent_work(&lab.grant, &lab.c, None)
        .await
        .unwrap();
    assert_eq!(
        lab.agent(
            "replacement-with-old-mandate",
            LedgerCommand::WorkCommit(Box::new(WorkCommit {
                source_run_id: work.run_id,
                expected_work_revision: work.work_revision.unwrap(),
                changes: vec![WorkChange::FollowOn(WorkFollowOn {
                    task: TaskCreate {
                        outcome: "A second sample comparison.".into(),
                        ..create("replacement-sample-check")
                    },
                    goal_id: goal,
                    source_message_id: mandate,
                    next_step: "Validate the sample manifest locally.".into(),
                })],
                next: None,
            })),
        )
        .await,
        Err(ResourceError::Conflict("ledger_source_not_current"))
    );
    lab.finish().await;
}
