use super::*;

#[tokio::test]
async fn unenrollment_clears_opt_in_and_keeps_goal_history_and_decisions() {
    let lab = Lab::named("Synthetic-Goal-Enrollment").await;
    enabled(&lab, true).await.unwrap();
    let id = LedgerGoalId(Uuid::new_v4());
    lab.agent("create", update(id, json!({"title":"Review enrollment"})))
        .await
        .unwrap();
    let objective = "Record the enrollment review";
    let opened = lab
        .agent("propose", proposal(id, objective))
        .await
        .unwrap()
        .request
        .unwrap();
    let before = page(&lab).await;
    let events = lab.count("SELECT count(*) FROM ledger_goal_events").await;
    let browser = lab.case.browser();
    let owner = lab.case.owner();
    assert!(lab
        .store()
        .ledger_enroll(browser, owner, &lab.c, false)
        .await
        .unwrap());
    let inactive = page(&lab).await;
    assert!(!inactive.goals_enabled);
    assert!(inactive.brief.is_none());
    assert_eq!(inactive.goals, before.goals);
    assert_eq!(
        lab.count("SELECT count(*) FROM ledger_goal_settings").await,
        0
    );
    assert_eq!(
        lab.count("SELECT count(*) FROM ledger_goal_events").await,
        events
    );
    let answer = lab
        .owner("approve", respond(opened.id, 1, choose("approve")))
        .await
        .unwrap();
    assert!(answer.applied && answer.continuation.is_none());
    let answered = page(&lab).await;
    assert!(!answered.goals_enabled);
    assert!(answered.brief.is_none());
    let goal = &answered.goals[0];
    assert_eq!(goal.state.objective.as_deref(), Some(objective));
    assert!(goal.pending_decision.is_none());

    assert!(lab
        .store()
        .ledger_enroll(browser, owner, &lab.c, true)
        .await
        .unwrap());
    let reenrolled = page(&lab).await;
    assert!(!reenrolled.goals_enabled);
    assert!(reenrolled.brief.is_some());
    assert_eq!(reenrolled.goals, answered.goals);
    assert_eq!(reenrolled.total, answered.total);
    assert!(enabled(&lab, true).await.unwrap());
    assert!(page(&lab).await.goals_enabled);
    lab.finish().await;
}

#[tokio::test]
async fn repeated_retry_failure_stays_quiet_until_the_failure_is_resolved() {
    let lab = Lab::named("Synthetic-Goal-Retry").await;
    enabled(&lab, true).await.unwrap();
    let id = LedgerGoalId(Uuid::new_v4());
    lab.agent("create", update(id, json!({"title":"Recover input"})))
        .await
        .unwrap();
    let observation = |run_id, event_kind, reason_code: &str| {
        LedgerCommand::GoalEvent(GoalEvent {
            goal_id: id,
            run_id,
            event_kind,
            tool_ref: None,
            reason_code: reason_code.into(),
        })
    };
    let failed = |run_id, reason| observation(run_id, GoalEventKind::Failed, reason);
    lab.case.fail_turn(&lab.c).await;
    lab.case.running_turn(&lab.c, "turn-2").await;
    let (retry, _) = lab.case.running_run(&lab.c).await;
    let recorded = lab
        .agent("failure", failed(lab.run, "input_unavailable"))
        .await
        .unwrap();
    assert!(recorded.applied);
    let first = page(&lab).await;
    let events = lab.count("SELECT count(*) FROM ledger_goal_events").await;

    lab.case.fail_turn(&lab.c).await;
    lab.case.running_turn(&lab.c, "turn-3").await;
    let (different, _) = lab.case.running_run(&lab.c).await;
    let duplicate = lab
        .agent("retry-failure", failed(retry, "input_unavailable"))
        .await
        .unwrap();
    assert!(!duplicate.applied);
    assert_eq!(duplicate.note.as_deref(), Some("unchanged"));
    assert_eq!(page(&lab).await, first);
    assert_eq!(
        lab.count("SELECT count(*) FROM ledger_goal_events").await,
        events
    );

    lab.case.fail_turn(&lab.c).await;
    lab.case.running_turn(&lab.c, "turn-4").await;
    let (recovery, _) = lab.case.running_run(&lab.c).await;
    let recorded = lab
        .agent("different-failure", failed(different, "access_denied"))
        .await
        .unwrap();
    assert!(recorded.applied);
    let changed = page(&lab).await.goals.remove(0);
    assert_eq!(changed.source_failure.unwrap().reason_code, "access_denied");
    assert_eq!(changed.revision, first.goals[0].revision + 1);

    lab.case.finish_turn(&lab.c, "recovery").await;
    lab.case.running_turn(&lab.c, "turn-5").await;
    let recorded = lab
        .agent(
            "recovered",
            observation(recovery, GoalEventKind::Completed, "input_ready"),
        )
        .await
        .unwrap();
    assert!(recorded.applied);
    let recovered = page(&lab).await.goals.remove(0);
    assert!(recovered.source_failure.is_none());
    assert_eq!(recovered.state.status, GoalStatus::Unknown);
    let (later, _) = lab.case.running_run(&lab.c).await;
    lab.case.fail_turn(&lab.c).await;
    lab.case.running_turn(&lab.c, "turn-6").await;
    let recorded = lab
        .agent("new-failure", failed(later, "access_denied"))
        .await
        .unwrap();
    assert!(recorded.applied);
    lab.finish().await;
}

#[tokio::test]
async fn message_and_run_evidence_must_belong_to_the_goal_conversation() {
    let lab = Lab::named("Synthetic-Goal-Evidence").await;
    enabled(&lab, true).await.unwrap();
    let other = lab.case.conversation("Synthetic-Other-Evidence").await;
    lab.case.running_turn(&other, "other-turn").await;
    let (foreign_run, foreign_message) = lab.case.running_run(&other).await;
    let id = LedgerGoalId(Uuid::new_v4());
    lab.agent(
        "create",
        update(
            id,
            json!({
                "title": "Collect scoped evidence",
                "evidence": [
                    {"kind": "message", "id": lab.input},
                    {"kind": "run", "id": lab.run}
                ]
            }),
        ),
    )
    .await
    .unwrap();
    let before = page(&lab).await;
    assert_eq!(before.goals[0].state.evidence.len(), 2);
    let events = lab.count("SELECT count(*) FROM ledger_goal_events").await;
    for (key, kind, foreign_id) in [
        ("foreign-message", "message", foreign_message),
        ("foreign-run", "run", foreign_run),
    ] {
        let changed = update(
            id,
            json!({
                "progress": "This update must be atomic",
                "evidence": [{"kind": "message", "id": lab.input},
                             {"kind": kind, "id": foreign_id}]
            }),
        );
        assert!(matches!(
            lab.agent(key, changed).await,
            Err(ResourceError::Conflict("ledger_goal_evidence_out_of_scope"))
        ));
    }
    assert_eq!(page(&lab).await, before);
    assert_eq!(
        lab.count("SELECT count(*) FROM ledger_goal_events").await,
        events
    );
    lab.finish().await;
}
