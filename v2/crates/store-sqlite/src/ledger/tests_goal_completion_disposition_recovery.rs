//! Completion recovery must distinguish accountable audit from changed work.
use super::*;

const COMPLETE: &str = "complete-before-pilot-with-disposition";
const DISPOSITION: &str = "account-for-completed-source";

async fn completed_and_accounted(lab: &Lab) -> (LedgerGoalId, LedgerTaskId, LedgerTaskId) {
    let (goal, source, target) = setup(lab).await;
    lab.agent(COMPLETE, complete(source)).await.unwrap();
    let source_revision = lab.detail(source).await.task.revision;
    let target_detail = lab.detail(target).await;
    let target_revision = target_detail.task.revision;
    assert!(target_detail.system_continuations.is_empty());
    assert_eq!(
        target_detail.dependencies[0].state,
        DependencyState::Waiting
    );
    let expected_revision: i64 = sqlx::query_scalar(
        "SELECT revision FROM ledger_turn_dispositions WHERE owner_id=? AND run_id=?",
    )
    .bind(lab.case.owner().to_string())
    .bind(lab.run.to_string())
    .fetch_one(&lab.store().pool)
    .await
    .unwrap();
    let goal_revision: i64 = sqlx::query_scalar("SELECT revision FROM ledger_goals WHERE id=?")
        .bind(goal.to_string())
        .fetch_one(&lab.store().pool)
        .await
        .unwrap();
    let responsible = ResponsibleParty::Agent {
        conversation_id: lab.c.clone(),
    };
    let receipt = lab.agent(DISPOSITION, LedgerCommand::TurnDisposition(TurnDispositionRecord {
        run_id: lab.run,
        input_message_id: lab.input,
        expected_revision,
        summary: "The source receipt is verified; the successor awaits Core's recorded dependency reconciliation.".into(),
        no_change: false,
        unreconciled_reason: None,
        tasks: vec![
            TaskTurnDisposition {
                task_id: source,
                expected_revision: source_revision,
                state: TaskWorkState::Completed,
                summary: "The source acceptance evidence is recorded.".into(),
                next_action: None,
                responsible: responsible.clone(),
                request_id: None,
                dependency_key: None,
                continuation_id: None,
                goal_next: Some(GoalAfterTask::Waiting {
                    goal_id: goal,
                    expected_goal_revision: goal_revision,
                    task_id: target,
                    expected_task_revision: target_revision,
                    request_id: None,
                    dependency_key: Some("source-complete".into()),
                }),
            },
            TaskTurnDisposition {
                task_id: target,
                expected_revision: target_revision,
                state: TaskWorkState::Waiting,
                summary: "The recorded source prerequisite is awaiting Core reconciliation.".into(),
                next_action: Some("Reconcile the source receipt and review the verified sample.".into()),
                responsible,
                request_id: None,
                dependency_key: Some("source-complete".into()),
                continuation_id: None,
                goal_next: None,
            },
        ],
        reconciles: vec![],
    })).await.unwrap();
    assert_eq!(receipt.turn_disposition.unwrap().status, "recorded");
    assert_eq!(lab.detail(source).await.task.revision, source_revision);
    assert_eq!(lab.detail(target).await.task.revision, target_revision);
    lab.case.finish_turn(&lab.c, "accounted-completion").await;
    let status: String =
        sqlx::query_scalar("SELECT status FROM ledger_turn_dispositions WHERE run_id=?")
            .bind(lab.run.to_string())
            .fetch_one(&lab.store().pool)
            .await
            .unwrap();
    assert_eq!(status, "recorded");
    (goal, source, target)
}

async fn assert_recovery(lab: &Lab, target: LedgerTaskId, expected: u32) {
    let pilot = lab
        .store()
        .clone()
        .with_goal_completion_pilot(lab.c.clone());
    let supervisor = pilot
        .authorize_timer_supervisor(lab.case.token())
        .await
        .unwrap();
    let first = supervisor.advance_ledger_system(true, &[]).await.unwrap();
    assert_eq!((first.recovered, first.admitted), (expected, expected));
    for _ in 0..2 {
        let again = supervisor.advance_ledger_system(true, &[]).await.unwrap();
        assert_eq!((again.recovered, again.admitted), (0, 0));
    }
    supervisor.retire_timer_supervisor().await.unwrap();
    let detail = lab.detail(target).await;
    assert_eq!(detail.system_continuations.len(), expected as usize);
    assert_eq!(
        detail.dependencies[0].state,
        if expected == 1 {
            DependencyState::Satisfied
        } else {
            DependencyState::Waiting
        }
    );
    if let Some(continuation) = detail.system_continuations.first() {
        assert_eq!(continuation.state, SystemContinuationState::Admitted);
        let queued: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM execution_window_queue WHERE message_id=? AND state='queued'",
        )
        .bind(continuation.message_id.unwrap().to_string())
        .fetch_one(&lab.store().pool)
        .await
        .unwrap();
        assert_eq!(queued, 1);
    }
}

#[tokio::test]
async fn valid_completion_disposition_does_not_prevent_later_pilot_recovery() {
    let lab = Lab::new().await;
    let (_, _, target) = completed_and_accounted(&lab).await;
    assert_recovery(&lab, target, 1).await;
    lab.finish().await;
}

#[tokio::test]
async fn disposition_audit_exemption_does_not_hide_later_source_or_successor_changes() {
    for change_source in [true, false] {
        let lab = Lab::new().await;
        let (goal, source, target) = completed_and_accounted(&lab).await;
        let task = if change_source { source } else { target };
        let revision = lab.detail(task).await.task.revision;
        for (id, expected_revision, goal_id) in [
            ("unlink-after-accounting", revision, None),
            ("relink-after-accounting", revision + 1, Some(goal)),
        ] {
            lab.owner(
                id,
                LedgerCommand::TaskSetGoal(TaskSetGoal {
                    task_id: task,
                    expected_revision,
                    goal_id,
                }),
            )
            .await
            .unwrap();
        }
        assert_recovery(&lab, target, 0).await;
        lab.finish().await;
    }
}

#[tokio::test]
async fn disposition_audit_exemption_requires_its_receipt_and_agent_identity() {
    for (actor, channel, command_id) in [
        (
            LedgerActor::Agent,
            LedgerChannel::Agent,
            "missing-disposition-receipt",
        ),
        (LedgerActor::Owner, LedgerChannel::Web, DISPOSITION),
        (LedgerActor::Agent, LedgerChannel::Agent, COMPLETE),
    ] {
        let lab = Lab::new().await;
        let (_, _, target) = completed_and_accounted(&lab).await;
        // A same-looking event must not inherit authority from its name, a
        // different command kind, or an agent receipt with a different actor.
        let occurred_ms: Option<i64> = sqlx::query_scalar(
            "SELECT created_ms FROM ledger_command_receipts WHERE owner_id=? AND scope=? AND command_id=?",
        ).bind(lab.case.owner().to_string()).bind(format!("agent:{}", lab.c)).bind(command_id)
            .fetch_optional(&lab.store().pool).await.unwrap();
        let owner = lab.case.owner().to_string();
        let target_revision = lab.detail(target).await.task.revision;
        let mut tx = lab.store().pool.begin().await.unwrap();
        Log {
            owner: &owner,
            actor,
            channel,
            command_id,
            now: occurred_ms.unwrap_or_else(now_ms),
        }
        .append(
            &mut tx,
            &lab.c.to_string(),
            "task",
            &target.to_string(),
            target_revision,
            "task.turn_disposition",
        )
        .await
        .unwrap();
        tx.commit().await.unwrap();
        assert_recovery(&lab, target, 0).await;
        lab.finish().await;
    }
}
