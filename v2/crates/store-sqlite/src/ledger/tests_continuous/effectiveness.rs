use super::{
    outcomes::{follow_up, status, submit},
    *,
};

#[tokio::test]
async fn execution_result_credits_verified_evidence_once() {
    let lab = Lab::new().await;
    let (goal, task) = setup(&lab, 5).await;
    let initial = evidence(&lab, goal, task, "baseline").await;
    let initial = submit(&lab, "baseline-result", initial).await;
    let baseline = status(&lab).await;
    assert_eq!(baseline.status_line.as_deref(), Some("Outcome reported"));
    let latest = baseline.latest.unwrap();
    assert_eq!(latest.verified_outcome_change, Some(false));
    assert_eq!(latest.no_progress_passes, 1);
    assert_eq!(latest.source_continuation_id, None);

    let continuation = lab
        .agent("continue", next(&initial))
        .await
        .unwrap()
        .system_continuation
        .unwrap();
    follow_up(&lab, "execution").await;

    let result = verified_evidence(&lab, goal, task, "execution").await;
    let command = LedgerCommand::ContinuousGoalResult(result.clone());
    let receipt = lab
        .agent("execution-result", command.clone())
        .await
        .unwrap();
    assert!(receipt.applied);
    let current = status(&lab).await;
    let latest = current.latest.as_ref().unwrap();
    assert_eq!(latest.source_continuation_id, Some(continuation.id));
    assert_eq!(latest.evidence_id, result.evidence_id);
    assert_eq!(latest.verified_outcome_change, Some(true));
    assert_eq!(latest.no_progress_passes, 0);
    assert_eq!(current.status_line.as_deref(), Some("Outcome changed"));

    let duplicate = lab
        .agent("execution-result", command.clone())
        .await
        .unwrap();
    assert!(duplicate.duplicate);
    assert_eq!(duplicate.work, receipt.work);
    let replay = lab.agent("execution-replay", command).await.unwrap();
    assert!(!replay.applied);
    assert_eq!(
        replay.note.as_deref(),
        Some("continuous_result_already_recorded")
    );
    assert_eq!(replay.work, receipt.work);
    assert_eq!(status(&lab).await, current);
    assert_eq!(
        lab.count("SELECT count(*) FROM ledger_goal_iterations")
            .await,
        2
    );

    let repeat_wake = lab
        .agent("continue-after-outcome", next(&result))
        .await
        .unwrap()
        .system_continuation
        .unwrap();
    follow_up(&lab, "repeat").await;
    let mut repeated = result.clone();
    repeated.iteration.outcome_metric = Some("A new claim with the same evidence".into());
    let replay_command = LedgerCommand::ContinuousGoalResult(repeated.clone());
    let repeated = submit(&lab, "repeat-evidence", repeated).await;
    assert_ne!(repeated.evidence_id, result.evidence_id);

    let (input, stored_verification, stored_source): (String, bool, String) = sqlx::query_as(
        "SELECT i.result_input_id,json_extract(i.outcome,'$.verified_outcome_change'),previous.execution_id
         FROM ledger_goal_iterations i JOIN ledger_goal_iterations previous
           ON previous.owner_id=i.owner_id AND previous.goal_id=i.goal_id
         WHERE i.evidence_id=? AND previous.evidence_id=?",
    )
    .bind(repeated.evidence_id.to_string())
    .bind(result.evidence_id.to_string())
    .fetch_one(&lab.store().pool)
    .await
    .unwrap();
    assert_eq!(stored_source, repeat_wake.id.to_string());
    // Both historical continuations now point to the result input. The read
    // must use the execution recorded on the closest preceding iteration.
    sqlx::query("UPDATE ledger_system_continuations SET message_id=? WHERE id=?")
        .bind(input)
        .bind(continuation.id.to_string())
        .execute(&lab.store().pool)
        .await
        .unwrap();
    let replay = lab.agent("repeat-replay", replay_command).await.unwrap();
    assert!(!replay.applied);
    assert_eq!(replay.work.unwrap().evidence_id, Some(repeated.evidence_id));
    let latest = status(&lab).await.latest.unwrap();
    assert!(!stored_verification);
    assert_eq!(latest.verified_outcome_change, Some(stored_verification));
    assert_eq!(latest.source_continuation_id.unwrap().to_string(), stored_source);
    assert_eq!(latest.no_progress_passes, 1);
    assert_eq!(
        lab.count("SELECT count(*) FROM ledger_goal_iterations")
            .await,
        3
    );
    lab.finish().await;
}

#[tokio::test]
async fn outcome_delta_requires_a_changed_metric_and_fresh_verified_outcome() {
    for case in [
        "reported checkpoint",
        "verified checkpoint",
        "same metric",
        "missing metric",
        "priorities only",
        "stale outcome",
    ] {
        let lab = Lab::new().await;
        let (goal, task) = setup(&lab, 5).await;
        let priorities = vec!["Check sample A".into(), "Check sample B".into()];
        let mut baseline = evidence(&lab, goal, task, "baseline").await;
        baseline.iteration.priorities = Some(priorities.clone());
        let baseline = submit(&lab, "baseline-result", baseline).await;
        lab.agent("continue", next(&baseline)).await.unwrap();
        follow_up(&lab, "execution").await;

        let mut result = match case {
            "reported checkpoint" | "priorities only" => {
                evidence(&lab, goal, task, "execution").await
            }
            "verified checkpoint" => verified_checkpoint(&lab, goal, task).await,
            _ => verified_evidence(&lab, goal, task, "execution").await,
        };
        match case {
            "same metric" => {
                result.iteration.outcome_metric = baseline.iteration.outcome_metric.clone();
            }
            "missing metric" => result.iteration.outcome_metric = None,
            "priorities only" => {
                result.evidence_id = Uuid::nil();
                result.iteration.outcome_metric = None;
                result.iteration.priorities = Some(priorities.into_iter().rev().collect());
            }
            "stale outcome" => {
                // The mark is from the current run but is no newer than the last result.
                sqlx::query(
                    "UPDATE ledger_goal_iterations SET recorded_ms=(
                       SELECT occurred_ms FROM ledger_progress_marks WHERE evidence_id=?
                     ) WHERE evidence_id=?",
                )
                .bind(result.evidence_id.to_string())
                .bind(baseline.evidence_id.to_string())
                .execute(&lab.store().pool)
                .await
                .unwrap();
            }
            _ => {}
        }
        let result = submit(&lab, "execution-result", result).await;
        let current = status(&lab).await;
        let latest = current.latest.unwrap();
        assert_eq!(latest.evidence_id, result.evidence_id, "{case}");
        assert_eq!(latest.verified_outcome_change, Some(false), "{case}");
        assert_eq!(latest.no_progress_passes, 2, "{case}");
        assert_eq!(
            current.hold.as_deref(),
            Some(CONTINUOUS_NO_PROGRESS),
            "{case}"
        );
        lab.finish().await;
    }
}

async fn verified_checkpoint(
    lab: &Lab,
    goal: LedgerGoalId,
    task: LedgerTaskId,
) -> ContinuousGoalResult {
    let checkpoint = lab
        .agent(
            "verified-checkpoint",
            LedgerCommand::TaskCheckpoint(TaskCheckpoint {
                task_id: task,
                expected_revision: None,
                checkpoint: "The second synthetic sample was checked".into(),
                next_step: None,
            }),
        )
        .await
        .unwrap();
    let mark = lab
        .owner(
            "verify-checkpoint",
            LedgerCommand::WorkProgressRecord(WorkProgressRecord {
                subject: WorkSubject::Task { id: task },
                expected_revision: checkpoint.task.unwrap().revision,
                progress_kind: ProgressKind::Checkpoint,
                summary: "The check was performed".into(),
                evidence: EvidenceInput {
                    kind: WorkEvidenceKind::Receipt,
                    source_id: checkpoint.event_sequence.to_string(),
                    source_ms: now_ms(),
                    verification: Verification::Verified {
                        receipt: EvidenceReceipt::LedgerEvent {
                            sequence: checkpoint.event_sequence,
                        },
                    },
                    reason: "The receipt records a checkpoint".into(),
                },
            }),
        )
        .await
        .unwrap()
        .work
        .unwrap();
    ContinuousGoalResult {
        goal_id: goal,
        expected_goal_revision: 1,
        expected_task_revision: mark.revision,
        expected_policy_revision: 1,
        evidence_id: mark.evidence_id.unwrap(),
        outcome: IterationOutcome::Progress,
        iteration: IterationAudit {
            kind: IterationKind::OutcomeDelta,
            outcome_metric: Some("A second sample passed".into()),
            ..IterationAudit::default()
        },
    }
}

#[tokio::test]
async fn verified_outcome_from_another_task_or_conversation_is_rejected() {
    let lab = Lab::new().await;
    let (goal, task) = setup(&lab, 5).await;
    let other_task = lab.task("another-sample").await;
    let local_mark = outcome_mark(&lab, other_task, "another-sample").await;

    let elsewhere = lab.case.conversation("Other ledger thread").await;
    let grant = lab.case.grant(&elsewhere).await;
    lab.case.running_turn(&elsewhere, "other-thread").await;
    lab.store()
        .ledger_enroll(lab.case.browser(), lab.case.owner(), &elsewhere, true)
        .await
        .unwrap();
    let other_task = lab
        .store()
        .ledger_agent_command(
            &grant,
            &elsewhere,
            &env(
                "other-thread-task",
                LedgerCommand::TaskCreate(create("other-thread")),
            ),
        )
        .await
        .unwrap()
        .task
        .unwrap()
        .id;
    let request = lab
        .store()
        .ledger_agent_command(
            &grant,
            &elsewhere,
            &env(
                "other-thread-request",
                LedgerCommand::RequestOpen(RequestOpen {
                    blocking: false,
                    ..ask("other-thread", Some(other_task))
                }),
            ),
        )
        .await
        .unwrap()
        .request
        .unwrap();
    let remote_mark = resolved_request_mark(&lab, other_task, request, "other-thread").await;

    let result = evidence(&lab, goal, task, "local").await;
    for mark in [local_mark, remote_mark] {
        assert_eq!(
            lab.agent(
                &format!("foreign-result-{}", mark.evidence_id.unwrap()),
                LedgerCommand::ContinuousGoalResult(ContinuousGoalResult {
                    evidence_id: mark.evidence_id.unwrap(),
                    ..result.clone()
                }),
            )
            .await,
            Err(ResourceError::Conflict(
                "continuous_result_requires_checkpoint_evidence"
            ))
        );
    }
    assert!(status(&lab).await.latest.is_none());
    submit(&lab, "local-result", result).await;
    let latest = status(&lab).await.latest.unwrap();
    assert_eq!(latest.verified_outcome_change, Some(false));
    assert_eq!(latest.no_progress_passes, 1);
    lab.finish().await;
}
