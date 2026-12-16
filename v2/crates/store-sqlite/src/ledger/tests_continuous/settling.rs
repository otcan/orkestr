use super::{
    audit::pass,
    outcomes::{finish, follow_up, status, submit},
    *,
};

#[derive(Clone, Copy)]
enum Proof {
    Missing,
    Repeated,
    Fresh,
}

#[tokio::test]
async fn continuous_action_change_requires_a_new_action_and_fresh_admitted_progress() {
    for (key, changed_action, proof, expected) in [
        ("priorities-only", false, Proof::Missing, 2),
        ("claimed-action-only", true, Proof::Missing, 2),
        ("same-action-new-checkpoint", false, Proof::Fresh, 2),
        ("changed-action-old-evidence", true, Proof::Repeated, 2),
        ("performed-action", true, Proof::Fresh, 0),
    ] {
        let lab = Lab::new().await;
        let (goal, task) = setup(&lab, 24).await;
        let first_action = "Inspect the sample manifest";
        let second_action = "Compare the local reference";
        let priorities = &[first_action, second_action];
        let mut first = pass(
            &lab,
            goal,
            task,
            "baseline",
            IterationKind::Measurement,
            "Same observed outcome",
            priorities,
        )
        .await;
        first.iteration.attempted_action = Some(first_action.into());
        let first = submit(&lab, "baseline", first).await;
        assert_eq!(status(&lab).await.latest.unwrap().no_progress_passes, 1);
        lab.agent("first-next", next(&first)).await.unwrap();
        follow_up(&lab, "second-pass").await;

        // A performed action can change without changing its ranked plan.
        // Every negative case edits that plan, which must remain advisory.
        let reordered = &[second_action, first_action];
        let mut second = pass(
            &lab,
            goal,
            task,
            key,
            IterationKind::ActionChanged,
            "Same observed outcome",
            if expected == 0 { priorities } else { reordered },
        )
        .await;
        second.iteration.attempted_action = Some(
            if changed_action {
                second_action
            } else {
                first_action
            }
            .into(),
        );
        match proof {
            Proof::Missing => second.evidence_id = Uuid::nil(),
            Proof::Repeated => second.evidence_id = first.evidence_id,
            Proof::Fresh => {
                // This is an agent-recorded current-run checkpoint receipt.
                // It needs no owner certification to prove its scoped source.
                let verified: bool = sqlx::query_scalar(
                    "SELECT verified FROM ledger_progress_marks WHERE owner_id=? AND evidence_id=?",
                )
                .bind(lab.case.owner().to_string())
                .bind(second.evidence_id.to_string())
                .fetch_one(&lab.store().pool)
                .await
                .unwrap();
                assert!(!verified);
            }
        }
        submit(&lab, key, second).await;
        let current = status(&lab).await;
        assert_eq!(
            current.latest.unwrap().no_progress_passes,
            expected,
            "{key}"
        );
        if expected == 0 {
            assert_eq!(current.status_line.as_deref(), Some("Action changed"));
        } else {
            assert_eq!(current.hold.as_deref(), Some(CONTINUOUS_NO_PROGRESS));
        }
        assert!(current.owner_question.is_none());
        assert!(lab.detail(task).await.requests.is_empty());
        assert_eq!(
            lab.count("SELECT count(*) FROM ledger_system_continuations")
                .await,
            1
        );
        lab.finish().await;
    }
}

async fn activity_counts(lab: &Lab) -> Vec<i64> {
    let mut counts = Vec::new();
    for query in [
        "SELECT count(*) FROM ledger_system_continuations",
        "SELECT count(*) FROM ledger_requests",
        "SELECT count(*) FROM ledger_continuations",
        "SELECT count(*) FROM ledger_goal_iterations",
        "SELECT count(*) FROM messages",
        "SELECT count(*) FROM production_runs",
    ] {
        counts.push(lab.count(query).await);
    }
    counts
}

#[tokio::test]
async fn continuous_stop_settles_current_and_no_progress_iterations_without_recovery() {
    for after_no_progress in [false, true] {
        let lab = Lab::new().await;
        let (goal, task) = setup(&lab, 24).await;
        let first = pass(
            &lab,
            goal,
            task,
            "first",
            IterationKind::Measurement,
            "Unchanged",
            &["Inspect the sample manifest"],
        )
        .await;
        let mut result = submit(&lab, "first-result", first).await;
        if after_no_progress {
            lab.agent("first-next", next(&result)).await.unwrap();
            follow_up(&lab, "second-pass").await;
            let second = pass(
                &lab,
                goal,
                task,
                "second",
                IterationKind::Measurement,
                "Unchanged",
                &["Inspect the sample manifest"],
            )
            .await;
            result = submit(&lab, "second-result", second).await;
            assert_eq!(
                status(&lab).await.hold.as_deref(),
                Some(CONTINUOUS_NO_PROGRESS)
            );
        }
        let counts = activity_counts(&lab).await;
        let reason = "No further useful action is available within the current scope.";
        let decision = IterationDecision::Stop {
            reason: reason.into(),
        };
        let command = LedgerCommand::ContinuousGoalDecide(ContinuousGoalDecide {
            goal_id: goal,
            evidence_id: result.evidence_id,
            decision: decision.clone(),
        });
        let stopped = lab.agent("stop-iteration", command.clone()).await.unwrap();
        assert!(stopped.applied);
        assert_eq!(stopped.note.as_deref(), Some("continuous_stopped"));
        assert!(stopped.system_continuation.is_none());
        assert!(stopped.request.is_none());
        let current = status(&lab).await;
        assert_eq!(current.hold.as_deref(), Some("continuous_stopped"));
        assert_eq!(
            current.status_line.as_deref(),
            Some(format!("Stopped: {reason}").as_str())
        );
        assert_eq!(current.latest.unwrap().decision, Some(decision));
        assert!(current.owner_question.is_none());
        assert_eq!(activity_counts(&lab).await, counts);
        let task_state = lab.detail(task).await.task;
        assert_eq!(task_state.lifecycle, TaskLifecycle::Active);
        assert_eq!(task_state.control, TaskControl::Enabled);

        let replay = lab.agent("stop-iteration", command.clone()).await.unwrap();
        assert!(replay.duplicate);
        assert_eq!(
            LedgerReceipt {
                duplicate: false,
                ..replay
            },
            stopped
        );
        let same = lab.agent("same-stop-new-id", command).await.unwrap();
        assert!(!same.applied);
        assert_eq!(
            same.note.as_deref(),
            Some("continuous_decision_already_recorded")
        );
        assert_eq!(activity_counts(&lab).await, counts);

        finish(&lab, "stopped-turn").await;
        let counts = activity_counts(&lab).await;
        let supervisor = lab
            .store()
            .authorize_timer_supervisor(lab.case.token())
            .await
            .unwrap();
        for _ in 0..3 {
            let tick = supervisor.advance_ledger_system(true, &[]).await.unwrap();
            assert_eq!((tick.admitted, tick.deferred, tick.closed), (0, 0, 0));
            assert_eq!(activity_counts(&lab).await, counts);
        }
        supervisor.retire_timer_supervisor().await.unwrap();
        assert!(lab.detail(task).await.requests.is_empty());
        assert_eq!(
            status(&lab).await.hold.as_deref(),
            Some("continuous_stopped")
        );
        lab.finish().await;
    }
}
