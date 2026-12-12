use crate::ledger::{
    tests_fixture::{complete, control, Lab},
    tests_goal_completion::setup,
    *,
};

#[tokio::test]
async fn goal_completion_disabled_settings_preserve_recovery_after_reenable() {
    let lab = Lab::new().await;
    let (_, source, target) = setup(&lab).await;
    lab.agent("missed-completion", complete(source))
        .await
        .unwrap();
    lab.case.finish_turn(&lab.c, "missed-completion").await;
    lab.store()
        .set_task_center_goals(lab.case.browser(), lab.case.owner(), &lab.c, false)
        .await
        .unwrap();
    let pilot = lab
        .store()
        .clone()
        .with_goal_completion_pilot(lab.c.clone());
    let supervisor = pilot
        .authorize_timer_supervisor(lab.case.token())
        .await
        .unwrap();
    for _ in 0..2 {
        assert_eq!(
            supervisor
                .advance_ledger_system(true, &[])
                .await
                .unwrap()
                .admitted,
            0
        );
    }
    supervisor.retire_timer_supervisor().await.unwrap();
    assert_eq!(
        lab.count(
            "SELECT count(*) FROM ledger_events WHERE event='task.goal_completion_reconciled'"
        )
        .await,
        0
    );
    assert_eq!(
        lab.count(
            "SELECT count(*) FROM ledger_events WHERE event='task.goal_completion_disposition'"
        )
        .await,
        0
    );
    assert!(lab.detail(target).await.system_continuations.is_empty());

    lab.store()
        .set_task_center_goals(lab.case.browser(), lab.case.owner(), &lab.c, true)
        .await
        .unwrap();
    let supervisor = pilot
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
    supervisor.retire_timer_supervisor().await.unwrap();
    assert_eq!(admitted, 1);
    assert_eq!(lab.detail(target).await.system_continuations.len(), 1);
    assert_eq!(
        lab.count(
            "SELECT count(*) FROM ledger_events WHERE event='task.goal_completion_reconciled'"
        )
        .await,
        1
    );
    assert_eq!(
        lab.count(
            "SELECT count(*) FROM ledger_events WHERE event='task.goal_completion_disposition'"
        )
        .await,
        0
    );
    lab.finish().await;
}

#[tokio::test]
async fn goal_completion_paused_goal_or_successor_is_deferred_not_missing() {
    for pause_goal in [false, true] {
        let lab = Lab::new().await;
        let (goal, source, target) = setup(&lab).await;
        if pause_goal {
            lab.owner(
                "pause-goal",
                LedgerCommand::GoalSet(GoalSet {
                    target: GoalSetTarget::Edit {
                        goal_id: goal,
                        expected_revision: 1,
                    },
                    position: None,
                    tell_thread: false,
                    fields: GoalFields {
                        title: "Complete a sample review".into(),
                        objective: "Verify both steps of the sample review.".into(),
                        status: GoalStatus::Paused,
                        progress: None,
                        next_step: None,
                    },
                }),
            )
            .await
            .unwrap();
        } else {
            lab.owner("pause-target", control(target, TaskControlOp::Pause, None))
                .await
                .unwrap();
        }
        lab.agent("missed-completion", complete(source))
            .await
            .unwrap();
        lab.case.finish_turn(&lab.c, "missed-completion").await;
        let supervisor = lab
            .store()
            .clone()
            .with_goal_completion_pilot(lab.c.clone())
            .authorize_timer_supervisor(lab.case.token())
            .await
            .unwrap();
        for _ in 0..2 {
            assert_eq!(
                supervisor
                    .advance_ledger_system(true, &[])
                    .await
                    .unwrap()
                    .admitted,
                0
            );
        }
        supervisor.retire_timer_supervisor().await.unwrap();
        assert_eq!(
            lab.count(
                "SELECT count(*) FROM ledger_events WHERE event='task.goal_completion_reconciled'"
            )
            .await,
            0
        );
        assert_eq!(
            lab.count(
                "SELECT count(*) FROM ledger_events WHERE event='task.goal_completion_disposition'"
            )
            .await,
            0
        );
        assert!(lab.detail(target).await.system_continuations.is_empty());
        lab.finish().await;
    }
}
