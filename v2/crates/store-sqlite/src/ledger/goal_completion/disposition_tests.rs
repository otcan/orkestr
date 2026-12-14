use crate::ledger::{
    tests_fixture::{complete, env, Lab},
    tests_goal_completion::{setup, successor},
    *,
};
use orkestr_v2_contracts::task_center::{GoalThreadFilter, ThreadListQuery};

async fn visible(lab: &Lab, store: &Store) -> LedgerGoal {
    store
        .task_center_goals(lab.case.browser(), lab.case.owner(), &lab.c)
        .await
        .unwrap()
        .goals
        .into_iter()
        .next()
        .unwrap()
}

async fn visible_by_thread(lab: &Lab, store: &Store, id: LedgerGoalId) -> LedgerGoal {
    store
        .task_center_threads(
            lab.case.browser(),
            lab.case.owner(),
            &ThreadListQuery {
                goals: Some(GoalThreadFilter::WithGoals),
                ..Default::default()
            },
        )
        .await
        .unwrap()
        .rows
        .into_iter()
        .find(|row| row.conversation.id == lab.c)
        .unwrap()
        .goals
        .into_iter()
        .find(|goal| goal.id == id)
        .unwrap()
}

async fn unlink(lab: &Lab, target: LedgerTaskId) {
    lab.owner(
        "unlink-target",
        LedgerCommand::TaskSetGoal(TaskSetGoal {
            task_id: target,
            expected_revision: lab.detail(target).await.task.revision,
            goal_id: None,
        }),
    )
    .await
    .unwrap();
}

#[tokio::test]
async fn completion_check_records_no_matching_successor_and_reuses_the_original_claim() {
    let lab = Lab::new().await;
    let (_, source, target) = setup(&lab).await;
    unlink(&lab, target).await;
    let pilot = lab
        .store()
        .clone()
        .with_goal_completion_pilot(lab.c.clone());
    let command = env("complete-sample", complete(source));
    let completion = pilot
        .ledger_agent_command(&lab.grant, &lab.c, &command)
        .await
        .unwrap();
    let replay = pilot
        .ledger_agent_command(&lab.grant, &lab.c, &command)
        .await
        .unwrap();
    assert!(replay.duplicate);
    assert!(visible(&lab, lab.store()).await.completion_check.is_none());
    let goal = visible(&lab, &pilot).await;
    let check = goal.completion_check.unwrap();
    assert_eq!(check.finding, GoalCompletionFinding::NoMatchingSuccessor);
    assert_eq!(check.task_id, source);
    assert_eq!(check.task_revision, completion.task.unwrap().revision);
    assert_eq!(check.completion_event_sequence, completion.event_sequence);
    let rows = pilot
        .task_center_goals_all(
            lab.case.browser(),
            lab.case.owner(),
            &orkestr_v2_contracts::task_center::GoalListQuery::default(),
        )
        .await
        .unwrap()
        .rows;
    assert_eq!(rows[0].goal.completion_check.as_ref(), Some(&check));
    assert_eq!(
        visible_by_thread(&lab, &pilot, goal.id)
            .await
            .completion_check,
        Some(check)
    );
    let other_pilot = lab
        .store()
        .clone()
        .with_goal_completion_pilot(ConversationId(Uuid::new_v4()));
    for store in [lab.store(), &other_pilot] {
        assert!(visible_by_thread(&lab, store, goal.id)
            .await
            .completion_check
            .is_none());
    }
    assert_eq!(goal.revision, 1);
    assert_eq!(
        goal.state.objective.as_deref(),
        Some("Verify both steps of the sample review.")
    );
    assert_eq!(
        lab.count(
            "SELECT count(*) FROM ledger_events WHERE event='task.goal_completion_disposition'"
        )
        .await,
        1
    );
    assert!(lab.detail(target).await.system_continuations.is_empty());
    pilot
        .set_task_center_goals(lab.case.browser(), lab.case.owner(), &lab.c, false)
        .await
        .unwrap();
    assert!(visible_by_thread(&lab, &pilot, goal.id)
        .await
        .completion_check
        .is_none());
    lab.finish().await;
}

#[tokio::test]
async fn completion_check_exposes_ambiguity_without_selecting_work_and_clears_after_goal_change() {
    let lab = Lab::new().await;
    let (goal, source, target) = setup(&lab).await;
    let alternative = successor(&lab, goal, source, "another-task", "another-dependency").await;
    let pilot = lab
        .store()
        .clone()
        .with_goal_completion_pilot(lab.c.clone());
    pilot
        .ledger_agent_command(
            &lab.grant,
            &lab.c,
            &env("complete-sample", complete(source)),
        )
        .await
        .unwrap();
    let before = visible(&lab, &pilot).await;
    assert_eq!(
        before.completion_check.unwrap().finding,
        GoalCompletionFinding::MultipleMatchingSuccessors
    );
    for candidate in [target, alternative] {
        let detail = lab.detail(candidate).await;
        assert_eq!(detail.dependencies[0].state, DependencyState::Waiting);
        assert!(detail.system_continuations.is_empty());
    }
    lab.owner(
        "update-goal",
        LedgerCommand::GoalSet(GoalSet {
            target: GoalSetTarget::Edit {
                goal_id: goal,
                expected_revision: before.revision,
            },
            position: None,
            tell_thread: false,
            fields: GoalFields {
                title: "Complete a revised sample review".into(),
                objective: before.state.objective.unwrap(),
                status: GoalStatus::Active,
                progress: None,
                next_step: None,
            },
        }),
    )
    .await
    .unwrap();
    assert!(visible(&lab, &pilot).await.completion_check.is_none());
    lab.finish().await;
}

#[tokio::test]
async fn completion_check_write_failure_keeps_the_original_completion_and_claim() {
    let lab = Lab::new().await;
    let (_, source, target) = setup(&lab).await;
    unlink(&lab, target).await;
    sqlx::query(
        "CREATE TRIGGER test_disposition_refusal BEFORE INSERT ON ledger_events
         WHEN NEW.event='task.goal_completion_disposition'
         BEGIN SELECT RAISE(ABORT,'synthetic disposition refusal'); END",
    )
    .execute(&lab.store().pool)
    .await
    .unwrap();
    let pilot = lab
        .store()
        .clone()
        .with_goal_completion_pilot(lab.c.clone());
    let receipt = pilot
        .ledger_agent_command(
            &lab.grant,
            &lab.c,
            &env("complete-sample", complete(source)),
        )
        .await
        .unwrap();
    assert!(receipt.applied);
    assert_eq!(
        lab.detail(source).await.task.lifecycle,
        TaskLifecycle::Completed
    );
    assert_eq!(
        lab.count(
            "SELECT count(*) FROM ledger_events WHERE event='task.goal_completion_reconciled'"
        )
        .await,
        1
    );
    assert!(visible(&lab, &pilot).await.completion_check.is_none());
    lab.finish().await;
}

#[tokio::test]
async fn completion_check_recovery_uses_the_canonical_scanner_once_without_selecting_work() {
    for ambiguous in [false, true] {
        let lab = Lab::new().await;
        let (goal, source, target) = setup(&lab).await;
        if ambiguous {
            successor(&lab, goal, source, "another-task", "another-dependency").await;
        } else {
            unlink(&lab, target).await;
        }
        let completion = lab
            .agent("missed-completion", complete(source))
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
        assert_eq!(
            supervisor
                .advance_ledger_system(true, &[])
                .await
                .unwrap()
                .admitted,
            0
        );
        assert!(visible(&lab, &pilot).await.completion_check.is_none());
        supervisor.retire_timer_supervisor().await.unwrap();
        lab.case.finish_turn(&lab.c, "missed-completion").await;
        let supervisor = pilot
            .authorize_timer_supervisor(lab.case.token())
            .await
            .unwrap();
        for _ in 0..3 {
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
        let check = visible(&lab, &pilot).await.completion_check.unwrap();
        assert_eq!(check.task_id, source);
        assert_eq!(check.completion_event_sequence, completion.event_sequence);
        assert_eq!(
            check.finding,
            if ambiguous {
                GoalCompletionFinding::MultipleMatchingSuccessors
            } else {
                GoalCompletionFinding::NoMatchingSuccessor
            }
        );
        assert_eq!(
            lab.count(
                "SELECT count(*) FROM ledger_events WHERE event='task.goal_completion_disposition'"
            )
            .await,
            1
        );
        assert_eq!(
            lab.count(
                "SELECT count(*) FROM ledger_events WHERE event='task.goal_completion_reconciled'"
            )
            .await,
            1
        );
        assert!(lab.detail(target).await.system_continuations.is_empty());
        lab.finish().await;
    }
}

#[tokio::test]
async fn completion_check_recovery_respects_a_new_owner_stop_without_successor() {
    let mut lab = Lab::new().await;
    let (_, source, target) = setup(&lab).await;
    unlink(&lab, target).await;
    lab.agent("missed-completion", complete(source))
        .await
        .unwrap();
    lab.message(
        "later-input",
        "Review the next sample",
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
    assert!(visible(&lab, &pilot).await.completion_check.is_none());
    assert_eq!(
        lab.count(
            "SELECT count(*) FROM ledger_events WHERE event='task.goal_completion_disposition'"
        )
        .await,
        0
    );
    assert_eq!(
        lab.count(
            "SELECT count(*) FROM ledger_events WHERE event='task.goal_completion_reconciled'"
        )
        .await,
        1
    );
    lab.finish().await;
}
