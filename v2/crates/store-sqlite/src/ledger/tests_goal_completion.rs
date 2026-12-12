use super::tests_fixture::*;
use super::*;

pub(super) async fn setup(lab: &Lab) -> (LedgerGoalId, LedgerTaskId, LedgerTaskId) {
    lab.store()
        .set_task_center_goals(lab.case.browser(), lab.case.owner(), &lab.c, true)
        .await
        .unwrap();
    let goal = lab
        .owner(
            "goal",
            LedgerCommand::GoalSet(GoalSet {
                target: GoalSetTarget::Create {
                    conversation_id: lab.c.clone(),
                },
                position: None,
                tell_thread: false,
                fields: GoalFields {
                    title: "Complete a sample review".into(),
                    objective: "Verify both steps of the sample review.".into(),
                    status: GoalStatus::Active,
                    progress: None,
                    next_step: None,
                },
            }),
        )
        .await
        .unwrap()
        .goal
        .unwrap()
        .id;
    let source = lab.task("source").await;
    let revision = lab.detail(source).await.task.revision;
    lab.owner(
        "link-source",
        LedgerCommand::TaskSetGoal(TaskSetGoal {
            task_id: source,
            expected_revision: revision,
            goal_id: Some(goal),
        }),
    )
    .await
    .unwrap();
    let target = successor(lab, goal, source, "next-task", "source-complete").await;
    (goal, source, target)
}

pub(super) async fn successor(
    lab: &Lab,
    goal: LedgerGoalId,
    source: LedgerTaskId,
    task_key: &str,
    dependency_key: &str,
) -> LedgerTaskId {
    let target = lab
        .owner(
            task_key,
            LedgerCommand::TaskOwnerCreate(TaskOwnerCreate {
                conversation_id: lab.c.clone(),
                title: "Review the verified sample".into(),
                done_when: "Check the sample receipt.".into(),
                due_ms: None,
                goal_id: Some(goal),
                source_message_ids: Vec::new(),
                origin: TaskLinkOrigin::Owner,
                start_now: true,
            }),
        )
        .await
        .unwrap()
        .task
        .unwrap()
        .id;
    lab.agent(dependency_key, record(target, dependency_key, Some(source)))
        .await
        .unwrap();
    target
}

#[tokio::test]
async fn goal_completion_pilot_admits_one_owned_successor() {
    let mut lab = Lab::new().await;
    let (_, source, target) = setup(&lab).await;
    let pilot = lab
        .store()
        .clone()
        .with_goal_completion_pilot(lab.c.clone());
    let command = env("complete-source", complete(source));
    let completed = pilot
        .ledger_agent_command(&lab.grant, &lab.c, &command)
        .await
        .unwrap();
    assert!(completed.applied);
    let source_event: String =
        sqlx::query_scalar("SELECT event FROM ledger_events WHERE sequence=?")
            .bind(completed.event_sequence)
            .fetch_one(&lab.store().pool)
            .await
            .unwrap();
    assert_eq!(source_event, "task.completed");
    let detail = lab.detail(target).await;
    assert_eq!(detail.system_continuations.len(), 1);
    let id = detail.system_continuations[0].id;
    assert_eq!(detail.dependencies[0].state, DependencyState::Satisfied);
    let disabled = lab
        .store()
        .authorize_timer_supervisor(lab.case.token())
        .await
        .unwrap();
    assert_eq!(
        disabled
            .advance_ledger_system(true, &[])
            .await
            .unwrap()
            .admitted,
        0
    );
    disabled.retire_timer_supervisor().await.unwrap();
    sqlx::query("UPDATE ledger_system_continuations SET retry_ms=NULL WHERE id=?")
        .bind(id.to_string())
        .execute(&lab.store().pool)
        .await
        .unwrap();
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
        1
    );
    supervisor.retire_timer_supervisor().await.unwrap();
    let reopened = crate::Store::open(&lab.case.database())
        .await
        .unwrap()
        .with_goal_completion_pilot(lab.c.clone());
    // The caller lost the completion response and retries after a reopen.
    // Core returns the original receipt instead of scheduling more work.
    let replayed = reopened
        .ledger_agent_command(&lab.grant, &lab.c, &command)
        .await
        .unwrap();
    assert!(replayed.duplicate);
    assert_eq!(replayed.event_sequence, completed.event_sequence);
    let restarted = reopened
        .authorize_timer_supervisor(lab.case.token())
        .await
        .unwrap();
    assert_eq!(
        restarted
            .advance_ledger_system(true, &[])
            .await
            .unwrap()
            .admitted,
        0
    );
    restarted.retire_timer_supervisor().await.unwrap();
    let detail = lab.detail(target).await;
    assert_eq!(
        detail.system_continuations[0].state,
        SystemContinuationState::Admitted
    );
    let input = detail.system_continuations[0].message_id.unwrap();
    let queued: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM execution_window_queue WHERE message_id=? AND state='queued'",
    )
    .bind(input.to_string())
    .fetch_one(&lab.store().pool)
    .await
    .unwrap();
    assert_eq!(queued, 1);
    lab.next_turn("goal-follow-up").await;
    assert_eq!(lab.input, input);
    lab.case.observe_turn_started(&lab.c).await;
    let next = lab
        .agent(
            "record-follow-up",
            LedgerCommand::TaskCheckpoint(TaskCheckpoint {
                task_id: target,
                expected_revision: None,
                checkpoint: "Opened the recorded sample receipt.".into(),
                next_step: Some("Review the sample against the acceptance criteria.".into()),
            }),
        )
        .await
        .unwrap();
    assert!(next.applied);
    let receipt: (String, String) = sqlx::query_as(
        "SELECT r.state,r.message_id FROM ledger_task_runs tr
         JOIN production_runs r ON r.id=tr.run_id AND r.owner_id=tr.owner_id
         WHERE tr.task_id=? AND tr.run_id=?",
    )
    .bind(target.to_string())
    .bind(lab.run.to_string())
    .fetch_one(&lab.store().pool)
    .await
    .unwrap();
    assert_eq!(receipt, ("running".into(), input.to_string()));
    eprintln!(
        "goal completion fixture source_event={} target={} continuation={} input={} run={}",
        completed.event_sequence, target, id, lab.input, lab.run
    );
    lab.finish().await;
}

#[tokio::test]
async fn goal_completion_pilot_rechecks_goal_revision_before_admission() {
    let lab = Lab::new().await;
    let (goal, source, target) = setup(&lab).await;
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
    let supervisor = pilot
        .authorize_timer_supervisor(lab.case.token())
        .await
        .unwrap();
    let tick = supervisor.advance_ledger_system(true, &[]).await.unwrap();
    assert_eq!((tick.admitted, tick.closed), (0, 1));
    assert!(lab.detail(target).await.system_continuations[0]
        .message_id
        .is_none());
    lab.finish().await;
}

#[tokio::test]
async fn goal_completion_pilot_preserves_an_explicit_dependency_wait() {
    let lab = Lab::new().await;
    let (_, source, target) = setup(&lab).await;
    lab.agent("wait", record(target, "external-response", None))
        .await
        .unwrap();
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
    let detail = lab.detail(target).await;
    assert!(detail.system_continuations.is_empty());
    assert!(detail
        .dependencies
        .iter()
        .all(|d| d.state == DependencyState::Waiting));
    lab.finish().await;
}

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
    assert_eq!(
        supervisor
            .advance_ledger_system(true, &[])
            .await
            .unwrap()
            .admitted,
        1
    );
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
    let origin: (String, String, String) = sqlx::query_as(
        "SELECT s.created_run_id,d.satisfied_run_id,d.evidence FROM ledger_system_continuations s
         JOIN ledger_dependencies d ON d.id=s.dependency_id WHERE s.id=?",
    )
    .bind(continuation.id.to_string())
    .fetch_one(&lab.store().pool)
    .await
    .unwrap();
    assert_eq!(origin.0, lab.run.to_string());
    assert_eq!(origin.1, lab.run.to_string());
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
    goal_completion::recover(&mut tx, lab.case.owner(), &lab.c, now_ms() + 300_001)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    assert_eq!(
        supervisor
            .advance_ledger_system(true, &[])
            .await
            .unwrap()
            .admitted,
        1
    );
    supervisor.retire_timer_supervisor().await.unwrap();
    assert_eq!(lab.detail(target).await.system_continuations.len(), 1);
    lab.finish().await;
}
