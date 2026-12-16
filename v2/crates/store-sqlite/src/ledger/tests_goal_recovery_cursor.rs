use super::*;

#[tokio::test]
async fn blocked_page_does_not_starve_later_work_and_wrap_survives_restart() {
    let lab = Lab::new().await;
    let (goal, source, target) = setup(&lab).await;
    let mut pairs = vec![(source, target)];
    for i in 1..=8 {
        let source = lab.task(&format!("source-{i}")).await;
        lab.owner(
            &format!("link-source-{i}"),
            LedgerCommand::TaskSetGoal(TaskSetGoal {
                task_id: source,
                expected_revision: lab.detail(source).await.task.revision,
                goal_id: Some(goal),
            }),
        )
        .await
        .unwrap();
        let target = lab
            .owner(
                &format!("next-task-{i}"),
                LedgerCommand::TaskOwnerCreate(TaskOwnerCreate {
                    conversation_id: lab.c.clone(),
                    title: format!("Review synthetic sample {i}"),
                    done_when: "Verify the sample receipt.".into(),
                    due_ms: None,
                    goal_id: Some(goal),
                    source_message_ids: vec![],
                    origin: TaskLinkOrigin::Owner,
                    start_now: true,
                }),
            )
            .await
            .unwrap()
            .task
            .unwrap()
            .id;
        lab.agent(
            &format!("depends-{i}"),
            record(target, "source-complete", Some(source)),
        )
        .await
        .unwrap();
        pairs.push((source, target));
    }
    let mut first_request = None;
    for (i, (source, target)) in pairs.iter().enumerate() {
        if i < 8 {
            let request = lab
                .open(
                    &format!("ask-{i}"),
                    ask(&format!("sample-{i}"), Some(*target)),
                )
                .await;
            if i == 0 {
                first_request = Some(request.id);
            }
        }
        lab.agent(&format!("complete-{i}"), complete(*source))
            .await
            .unwrap();
    }
    lab.case.finish_turn(&lab.c, "all-source-completions").await;
    let pilot = lab
        .store()
        .clone()
        .with_goal_completion_pilot(lab.c.clone());
    let supervisor = pilot
        .authorize_timer_supervisor(lab.case.token())
        .await
        .unwrap();
    assert_eq!(
        supervisor
            .advance_ledger_system(true, &[])
            .await
            .unwrap()
            .recovered,
        0
    );
    let cursor: i64 = sqlx::query_scalar("SELECT last_sequence FROM ledger_goal_recovery_cursors")
        .fetch_one(&lab.store().pool)
        .await
        .unwrap();
    assert!(cursor > 0);
    supervisor.retire_timer_supervisor().await.unwrap();
    let reopened = crate::Store::open(&lab.case.database())
        .await
        .unwrap()
        .with_goal_completion_pilot(lab.c.clone());
    let supervisor = reopened
        .authorize_timer_supervisor(lab.case.token())
        .await
        .unwrap();
    let tick = supervisor.advance_ledger_system(true, &[]).await.unwrap();
    assert_eq!((tick.recovered, tick.admitted), (1, 1));
    assert_eq!(lab.detail(pairs[8].1).await.system_continuations.len(), 1);
    // Reach the end and durably wrap, then a formerly blocked first-page item
    // becomes eligible. The existing request is cancelled, not re-created.
    assert_eq!(
        supervisor
            .advance_ledger_system(true, &[])
            .await
            .unwrap()
            .recovered,
        0
    );
    // Finish the already scheduled same-goal work before another successor
    // becomes eligible. The sweep never creates two concurrent goal follow-ups.
    lab.owner("finish-scheduled-target", complete(pairs[8].1))
        .await
        .unwrap();
    lab.owner(
        "cancel-old-request",
        LedgerCommand::RequestCancel(RequestCancel {
            request_id: first_request.unwrap(),
            reason: Some("Synthetic prerequisite removed.".into()),
            expected_request_revision: None,
        }),
    )
    .await
    .unwrap();
    let tick = supervisor.advance_ledger_system(true, &[]).await.unwrap();
    assert_eq!((tick.recovered, tick.admitted), (1, 1));
    assert_eq!(lab.detail(pairs[0].1).await.system_continuations.len(), 1);
    supervisor.retire_timer_supervisor().await.unwrap();
    lab.finish().await;
}
