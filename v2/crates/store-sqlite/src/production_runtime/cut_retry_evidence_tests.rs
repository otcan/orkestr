use super::*;

#[tokio::test]
async fn run_proposal_final_and_timer_outcome_each_prevent_retry() {
    for evidence in ["run", "proposal", "final", "outcome"] {
        let incident = Incident::new().await;
        incident.resume().await;
        let case = &incident.case;
        if evidence == "outcome" {
            sqlx::query(
                "INSERT INTO timer_outcomes(claim_id,owner_id,namespace,kind,summary,recorded_ms)
                         VALUES(?,?,?,'delivered','Synthetic result',?)",
            )
            .bind(&incident.claim)
            .bind(case.owner().to_string())
            .bind(incident.namespace.to_string())
            .bind(now_ms())
            .execute(&case.store().pool)
            .await
            .unwrap();
        } else {
            let (run, _) = case.running_run(&incident.conversation).await;
            match evidence {
                "proposal" => case.propose_turn(&incident.conversation).await,
                "final" => {
                    case.finish_turn(&incident.conversation, "accepted-evidence")
                        .await
                }
                _ => {}
            }
            // Repoint real run evidence at the timer input to simulate a
            // contradictory inbox/archive snapshot that still looks queued.
            assert_eq!(
                sqlx::query("UPDATE production_runs SET event_id=?,message_id=? WHERE id=?")
                    .bind(incident.timer.input_event_id.to_string())
                    .bind(incident.timer.input_message_id.to_string())
                    .bind(run.to_string())
                    .execute(&case.store().pool)
                    .await
                    .unwrap()
                    .rows_affected(),
                1
            );
            assert_eq!(incident.run_count().await, 1);
        }
        let pass = incident.pass(false, true).await;
        assert!(pass.retry_queued.is_empty(), "{evidence}");
        assert_eq!(pass.skipped.len(), 1, "{evidence}");
        assert!(pass.skipped[0]
            .disposition
            .unwrap()
            .contains("does not prove"));
        assert!(held(case, incident.timer.input_message_id.0).await);
        assert_eq!(
            intent(case, incident.timer.input_message_id.0).await.1,
            "dispatched"
        );
    }
}

#[tokio::test]
async fn a_dispatched_timer_missing_an_exact_failed_open_archive_is_passed_over() {
    let incident = Incident::new().await;
    incident.resume().await;
    sqlx::query(
        "DELETE FROM execution_window_open_failure_inputs WHERE event_id=? AND window_id=?",
    )
    .bind(incident.timer.input_event_id.to_string())
    .bind(incident.last_window.to_string())
    .execute(&incident.case.store().pool)
    .await
    .unwrap();
    let pass = incident.pass(false, true).await;
    assert!(pass.retry_queued.is_empty());
    assert_eq!(pass.skipped.len(), 1);
    assert!(incident.disposition().await.contains("does not prove"));
}

#[tokio::test]
async fn cut_recovery_rechecks_pause_and_cancelled_claim_before_queuing() {
    for change in ["pause", "cancelled-claim"] {
        let incident = Incident::new().await;
        incident.resume().await;
        let case = &incident.case;
        if change == "pause" {
            case.store()
                .pause_conversation_timers(
                    case.browser(),
                    case.owner(),
                    &incident.conversation,
                    Some(now_ms() + 60_000),
                )
                .await
                .unwrap();
        } else {
            sqlx::query("UPDATE dormant_timer_claims SET cancelled=1 WHERE claim_id=?")
                .bind(&incident.claim)
                .execute(&case.store().pool)
                .await
                .unwrap();
        }
        let pass = incident.pass(false, true).await;
        assert!(pass.retry_queued.is_empty(), "{change}");
        assert_eq!(pass.skipped.len(), 1);
        assert!(incident
            .disposition()
            .await
            .contains("no longer authorized"));
        assert_eq!(incident.run_count().await, 0);
    }
}

#[tokio::test]
async fn an_exhausted_one_shot_keeps_its_claim_and_stays_exhausted() {
    let incident = Incident::with_schedule(TimerSchedule::Once {
        due_ms: now_ms() + 100_000,
    })
    .await;
    assert_eq!(incident.next_due, None);
    incident.resume().await;
    assert_eq!(incident.pass(false, true).await.retry_queued.len(), 1);
    let (state, next_due, claims): (String, Option<i64>, i64) = sqlx::query_as(
        "SELECT state,next_due_ms,(SELECT count(*) FROM dormant_timer_claims WHERE namespace=t.namespace)
         FROM dormant_timers t WHERE namespace=?",
    ).bind(incident.namespace.to_string()).fetch_one(&incident.case.store().pool).await.unwrap();
    assert_eq!((state.as_str(), next_due, claims), ("exhausted", None, 1));
}

#[tokio::test]
async fn a_pause_after_reservation_still_fences_provider_dispatch() {
    let incident = Incident::new().await;
    incident.resume().await;
    assert_eq!(incident.pass(false, true).await.retry_queued.len(), 1);
    let case = &incident.case;
    case.finish_turn(&incident.conversation, "finish-resume")
        .await;
    let bound = incident.bind_retry().await;
    let binding = bound
        .ensure_role_bindings(case.owner(), &incident.conversation)
        .await
        .unwrap()
        .deep;
    let claim = bound
        .claim_next(
            case.owner(),
            &incident.conversation,
            &binding.session_id,
            Duration::from_secs(30),
        )
        .await
        .unwrap()
        .unwrap();
    let admission = bound
        .admit_run(
            &claim,
            &binding.session_id,
            binding.generation,
            "reserve-cut-retry",
        )
        .await
        .unwrap();
    let orkestr_v2_application::runtime::DispatchClaimResult::Reserved(reserved) = bound
        .claim_provider_dispatch(&admission, "late-pause")
        .await
        .unwrap()
    else {
        panic!("new provider reservation")
    };
    case.store()
        .pause_timer(
            case.browser(),
            case.owner(),
            incident.namespace,
            Some(now_ms() + 60_000),
        )
        .await
        .unwrap();
    assert!(matches!(
        bound.consume_execution(&reserved).await,
        Err(RuntimeStoreError::Fenced)
    ));
    let state: String =
        sqlx::query_scalar("SELECT dispatch_state FROM production_runs WHERE event_id=?")
            .bind(incident.timer.input_event_id.to_string())
            .fetch_one(&case.store().pool)
            .await
            .unwrap();
    assert_eq!(state, "reserved");
}

#[tokio::test]
async fn a_pause_after_window_admission_still_prevents_run_admission() {
    let incident = Incident::new().await;
    incident.resume().await;
    assert_eq!(incident.pass(false, true).await.retry_queued.len(), 1);
    incident
        .case
        .finish_turn(&incident.conversation, "finish-resume")
        .await;
    let bound = incident.bind_retry().await;
    let binding = bound
        .ensure_role_bindings(incident.case.owner(), &incident.conversation)
        .await
        .unwrap()
        .deep;
    let claim = bound
        .claim_next(
            incident.case.owner(),
            &incident.conversation,
            &binding.session_id,
            Duration::from_secs(30),
        )
        .await
        .unwrap()
        .unwrap();
    incident
        .case
        .store()
        .pause_timer(
            incident.case.browser(),
            incident.case.owner(),
            incident.namespace,
            Some(now_ms() + 60_000),
        )
        .await
        .unwrap();
    assert_eq!(
        bound
            .admit_run(
                &claim,
                &binding.session_id,
                binding.generation,
                "paused-cut-retry"
            )
            .await
            .unwrap_err(),
        RuntimeStoreError::Fenced
    );
    assert_eq!(incident.run_count().await, 0);
}
