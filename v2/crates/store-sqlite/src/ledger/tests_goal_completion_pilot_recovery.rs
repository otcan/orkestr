use super::*;

#[tokio::test]
async fn goal_completion_supervisor_recovers_one_committed_missed_completion() {
    let lab = Lab::new().await;
    let (_, source, target) = setup(&lab).await;
    let completed = lab
        .agent("missed-completion", complete(source))
        .await
        .unwrap();
    assert!(lab.detail(target).await.system_continuations.is_empty());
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
            .admitted,
        0
    );
    supervisor.retire_timer_supervisor().await.unwrap();
    lab.case.finish_turn(&lab.c, "missed-completion").await;

    let reopened = crate::Store::open(&lab.case.database())
        .await
        .unwrap()
        .with_goal_completion_pilot(lab.c.clone());
    let supervisor = reopened
        .authorize_timer_supervisor(lab.case.token())
        .await
        .unwrap();
    let mut admitted = 0;
    for _ in 0..2 {
        admitted += supervisor
            .advance_ledger_system(true, &[])
            .await
            .unwrap()
            .admitted;
    }
    assert_eq!(admitted, 1);
    supervisor.retire_timer_supervisor().await.unwrap();
    let supervisor = reopened
        .authorize_timer_supervisor(lab.case.token())
        .await
        .unwrap();
    assert_eq!(
        supervisor
            .advance_ledger_system(true, &[])
            .await
            .unwrap()
            .admitted,
        0
    );
    supervisor.retire_timer_supervisor().await.unwrap();
    let detail = lab.detail(target).await;
    assert_eq!(detail.system_continuations.len(), 1);
    let continuation = &detail.system_continuations[0];
    assert_eq!(continuation.state, SystemContinuationState::Admitted);
    let origin: (String, Option<String>, String) = sqlx::query_as(
        "SELECT s.created_run_id,d.satisfied_run_id,d.evidence FROM ledger_system_continuations s
         JOIN ledger_dependencies d ON d.id=s.dependency_id WHERE s.id=?",
    )
    .bind(continuation.id.to_string())
    .fetch_one(&lab.store().pool)
    .await
    .unwrap();
    assert_eq!(origin.0, lab.run.to_string());
    // Recovery is a system observation. The source run remains causal metadata.
    assert_eq!(origin.1, None);
    assert!(origin
        .2
        .contains(&format!("ledger-event:{}", completed.event_sequence)));
    let queued: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM execution_window_queue WHERE message_id=? AND state='queued'",
    )
    .bind(continuation.message_id.unwrap().to_string())
    .fetch_one(&lab.store().pool)
    .await
    .unwrap();
    assert_eq!(queued, 1);
    lab.finish().await;
}

#[tokio::test]
async fn goal_completion_supervisor_does_not_authorize_a_successor_edited_after_completion() {
    let lab = Lab::new().await;
    let (goal, source, target) = setup(&lab).await;
    lab.agent("missed-completion", complete(source))
        .await
        .unwrap();
    let revision = lab.detail(target).await.task.revision;
    lab.owner(
        "unlink-target",
        LedgerCommand::TaskSetGoal(TaskSetGoal {
            task_id: target,
            expected_revision: revision,
            goal_id: None,
        }),
    )
    .await
    .unwrap();
    lab.owner(
        "relink-target",
        LedgerCommand::TaskSetGoal(TaskSetGoal {
            task_id: target,
            expected_revision: revision + 1,
            goal_id: Some(goal),
        }),
    )
    .await
    .unwrap();
    lab.case.finish_turn(&lab.c, "changed-successor").await;
    let supervisor = lab
        .store()
        .clone()
        .with_goal_completion_pilot(lab.c.clone())
        .authorize_timer_supervisor(lab.case.token())
        .await
        .unwrap();
    assert_eq!(
        supervisor
            .advance_ledger_system(true, &[])
            .await
            .unwrap()
            .admitted,
        0
    );
    supervisor.retire_timer_supervisor().await.unwrap();
    let detail = lab.detail(target).await;
    assert!(detail.system_continuations.is_empty());
    assert_eq!(detail.dependencies[0].state, DependencyState::Waiting);
    lab.finish().await;
}

#[tokio::test]
async fn goal_completion_supervisor_respects_a_new_owner_stop() {
    let mut lab = Lab::new().await;
    let (_, source, target) = setup(&lab).await;
    lab.agent("missed-completion", complete(source))
        .await
        .unwrap();
    lab.message(
        "later-input",
        "Review the other sample",
        Some(orkestr_v2_contracts::InputAuthor::Owner),
    )
    .await;
    lab.next_turn("later-turn").await;
    lab.case
        .stop_turn(
            &lab.c,
            &Uuid::new_v4().to_string(),
            crate::production_runtime::ledger_fixture::Cut::Owner { hold: true },
        )
        .await;
    let supervisor = lab
        .store()
        .clone()
        .with_goal_completion_pilot(lab.c.clone())
        .authorize_timer_supervisor(lab.case.token())
        .await
        .unwrap();
    assert_eq!(
        supervisor
            .advance_ledger_system(true, &[])
            .await
            .unwrap()
            .admitted,
        0
    );
    supervisor.retire_timer_supervisor().await.unwrap();
    let detail = lab.detail(target).await;
    assert!(detail.system_continuations.is_empty());
    assert_eq!(detail.dependencies[0].state, DependencyState::Waiting);
    assert_eq!(
        lab.count(
            "SELECT count(*) FROM ledger_events WHERE event='task.goal_completion_reconciled'"
        )
        .await,
        1
    );
    lab.finish().await;
}

#[tokio::test]
async fn goal_completion_defers_a_blocked_successor_until_the_recorded_blocker_resolves() {
    let lab = Lab::new().await;
    let (_, source, target) = setup(&lab).await;
    let request = lab
        .open("sample-blocker", ask("sample-blocker", Some(target)))
        .await;
    let pilot = lab
        .store()
        .clone()
        .with_goal_completion_pilot(lab.c.clone());
    pilot
        .ledger_agent_command(
            &lab.grant,
            &lab.c,
            &env("complete-source", complete(source)),
        )
        .await
        .unwrap();
    assert_eq!(
        lab.count("SELECT count(*) FROM ledger_events WHERE event='task.goal_completion_deferred'")
            .await,
        1
    );
    lab.owner(
        "remove-sample-blocker",
        LedgerCommand::RequestCancel(RequestCancel {
            request_id: request.id,
            reason: Some("The synthetic acceptance was already recorded.".into()),
            expected_request_revision: None,
        }),
    )
    .await
    .unwrap();
    lab.case.finish_turn(&lab.c, "sample-blocker").await;

    let supervisor = pilot
        .authorize_timer_supervisor(lab.case.token())
        .await
        .unwrap();
    assert_eq!(
        supervisor
            .advance_ledger_system(true, &[])
            .await
            .unwrap()
            .admitted,
        0
    );

    // Authoritative reconciliation accepts a pass timestamp, so exercise
    // the retry after its cooldown without sleeping for five minutes.
    let mut tx = lab
        .store()
        .pool
        .begin_with("BEGIN IMMEDIATE")
        .await
        .unwrap();
    // The durable scanner may first wrap its bounded cursor before revisiting
    // this now-eligible completion. No sleep or process-wide clock change.
    let future = now_ms() + 300_001;
    let mut recovered = 0;
    for _ in 0..2 {
        recovered += goal_recovery::recover(
            &mut tx,
            &lab.case.owner().to_string(),
            &lab.c.to_string(),
            future,
        )
        .await
        .unwrap();
    }
    assert_eq!(recovered, 1);
    tx.commit().await.unwrap();
    assert_eq!(
        supervisor
            .advance_ledger_system(true, &[])
            .await
            .unwrap()
            .admitted,
        0
    );
    supervisor.retire_timer_supervisor().await.unwrap();
    assert_eq!(lab.detail(target).await.system_continuations.len(), 1);
    lab.finish().await;
}
