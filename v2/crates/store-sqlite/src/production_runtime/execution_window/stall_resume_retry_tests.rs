use super::*;

pub(super) async fn consume_successor(
    w: &Window,
    store: &Store,
    deep: &ProviderAdmission,
    failed_open: bool,
) -> (Store, ConsumedProviderDispatch) {
    let mut queued = store
        .execution_window_queue_authenticated(&w.browser_credential, Some(&w.f.conversation))
        .await
        .unwrap();
    let row = queued.pop().unwrap();
    let mut request = ExecutionWindowRequest {
        request_key: row.request_key,
        input_message_id: row.input_message_id,
        input_event_id: row.input_event_id,
        input_request_key: row.input_request_key,
        expected_generation: 1,
        window_id: None,
        predecessor_window_id: Some(w.status.window_id),
    };
    if failed_open {
        let abandoned = store
            .admit_execution_window_authenticated(
                &w.browser_credential,
                &w.f.conversation,
                &request,
            )
            .await
            .unwrap()
            .status;
        let restarting = restart_window(w, abandoned.window_id, abandoned.generation).await;
        assert!(recovery(w, &restarting, &deep.run.run_id).await.pending);
        let receipt = reconcile_window(
            &restarting,
            w,
            abandoned.window_id,
            abandoned.generation,
            Actor::Startup,
        )
        .await
        .unwrap();
        assert_eq!(receipt.open_failure_cause, Some(Cause::CredentialUnissued));
        assert_eq!(
            receipt.released_input_event_ids,
            [request.input_event_id.clone()]
        );
        let retry = restarting
            .execution_window_queue_authenticated(&w.browser_credential, Some(&w.f.conversation))
            .await
            .unwrap()
            .pop()
            .expect("one durable retry of the original successor input");
        assert_eq!(retry.input_message_id, request.input_message_id);
        assert_eq!(retry.input_event_id, request.input_event_id);
        assert_eq!(retry.input_request_key, request.input_request_key);
        assert_eq!(
            retry.request_key,
            format!("source-continuation:{}:retry1", request.input_event_id)
        );
        assert!(recovery(w, &restarting, &deep.run.run_id).await.pending);
        request.request_key = retry.request_key;
        request.expected_generation = abandoned.generation;
        request.predecessor_window_id = Some(abandoned.window_id);
    }
    let retired = store
        .recover_retired_execution_window_authenticated(
            &w.browser_credential,
            &w.f.conversation,
            fixtures::config(ProductionTakeover::First),
        )
        .await
        .unwrap();
    let next = store
        .admit_execution_window_authenticated(&w.browser_credential, &w.f.conversation, &request)
        .await
        .unwrap()
        .status;
    // The restart dispatcher must still reconcile this opening even though
    // the queue row already moved out of the queued state.
    let restarting = Store::open(&w.f.root.join("core.sqlite3")).await.unwrap();
    assert_eq!(attempts(w, &restarting).await, 0);
    assert!(restarting
        .pending_deep_stall_authenticated(&w.browser_credential)
        .await
        .unwrap());
    let credential = retired
        .store()
        .issue_idle_execution_window_credential_authenticated(
            &w.browser_credential,
            next.window_id,
            next.generation,
            "stall-resume-boot",
            next.expires_at_ms,
            &"e".repeat(64),
        )
        .await
        .unwrap();
    let (bound, metadata) = store
        .reattach_terminal_supervisor(
            credential.credential(),
            fixtures::config(ProductionTakeover::ExpiredPredecessor {
                incarnation_id: retired.predecessor_incarnation().into(),
            }),
            &deep.run.run_id,
        )
        .await
        .unwrap();
    let binding = metadata.binding().clone();
    assert_eq!(binding.native_session_id, deep.binding.native_session_id);
    bound
        .confirm_metadata_session(
            metadata,
            NativeSessionConfirmation {
                session_id: binding.session_id.clone(),
                expected_generation: binding.generation,
                native_session_id: binding.native_session_id.clone().unwrap(),
                protocol_version: "codex-rpc-1".into(),
                source_event_key: "stall-resume-ready".into(),
            },
        )
        .await
        .unwrap();
    bound
        .activate_execution_window(
            credential.credential(),
            next.window_id,
            next.generation,
            "stall-resume-boot",
        )
        .await
        .unwrap();
    assert!(bound
        .next_fast_source(credential.credential(), &w.f.conversation, 0)
        .await
        .unwrap()
        .is_none());

    let claim = bound
        .claim_next(
            &w.f.owner,
            &w.f.conversation,
            &binding.session_id,
            Duration::from_secs(30),
        )
        .await
        .unwrap()
        .unwrap();
    let admitted = bound
        .admit_run(
            &claim,
            &binding.session_id,
            binding.generation,
            "resume-run",
        )
        .await
        .unwrap();
    let DispatchClaimResult::Reserved(grant) = bound
        .claim_provider_dispatch(&admitted, "resume-dispatch")
        .await
        .unwrap()
    else {
        panic!("fresh continuation dispatch")
    };
    let ExecutionConsumption::Dispatch(resume) = bound.consume_execution(&grant).await.unwrap()
    else {
        panic!("consume continuation")
    };
    assert!(resume.is_stall_resume());
    assert!(resume
        .text()
        .contains("Continue the interrupted owner turn"));
    assert_eq!(resume.source_event_id(), &request.input_event_id);
    (bound, *resume)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn stall_resume_crash_after_dispatch_retries_the_same_unstarted_input() {
    let w = Window::open().await;
    let deep = stalled(&w).await;
    let store = finish_lapse(&w, &deep).await;
    let (bound, resume) = consume_successor(&w, &store, &deep, true).await;
    let status = recovery(&w, &store, &deep.run.run_id).await;
    assert_eq!(status.run_id, Some(resume.provider().run.run_id.clone()));
    assert_eq!(
        count(
            &store,
            "SELECT count(*) FROM production_runs WHERE role='deep'"
        )
        .await,
        2
    );
    assert_eq!(
        count(&store, "SELECT count(*) FROM message_retries").await,
        1
    );
    assert_eq!(
        bound
            .with_execution_fence(resume.provider(), || Ok::<_, ()>(()))
            .unwrap(),
        Ok(())
    );
}

#[tokio::test]
async fn stall_resume_accepted_fast_reply_does_not_answer_deep() {
    let w = Window::open().await;
    let fast = w.ready_fast().await;
    let deep = stalled(&w).await;
    let other = w
        .bound
        .admit_fast(
            w.credential.credential(),
            &FastAdmissionInput {
                source_event_id: w.source.input_event_id.clone(),
                source_message_id: w.source.input_message_id.clone(),
                fast_binding_id: fast.session_id.clone(),
                expected_binding_generation: fast.generation,
                request_key: "synthetic-accepted-fast".into(),
            },
        )
        .await
        .unwrap();
    let fast = w.consume(&other).await;
    let done = propose(&w, fast.provider()).await;
    accept(&w.f.store, &w, fast.provider(), &done).await;
    let store = finish_lapse(&w, &deep).await;
    assert_eq!(attempts(&w, &store).await, 1);
}

#[tokio::test]
async fn stall_resume_unverified_native_profile_declines_even_without_managed_effects() {
    for sent in [true, false] {
        let w = Window::open().await;
        let deep = start_deep(&w).await;
        // Stand-in for a reply sent by a native tool outside Core's ledger.
        // The eligibility decision sees identical Core evidence in both cases.
        let direct = w.f.root.join("synthetic-external-delivery");
        if sent {
            std::fs::write(&direct, b"one synthetic reply").unwrap();
        }
        w.bound
            .record_deep_manager_stall(w.credential.credential(), w.status.window_id)
            .await
            .unwrap();
        let store = finish_lapse(&w, &deep).await;
        assert_eq!(attempts(&w, &store).await, 0);
        let status = recovery(&w, &store, &deep.run.run_id).await;
        assert_eq!(
            status.state,
            Some(orkestr_v2_contracts::StallRecoveryState::Blocked)
        );
        assert_eq!(
            status.reason,
            Some(orkestr_v2_contracts::StallRecoveryReason::NativeProfileUnverified)
        );
        assert!(!status.pending && status.run_id.is_none());
        assert_eq!(direct.exists(), sent);
        if sent {
            assert_eq!(std::fs::read(&direct).unwrap(), b"one synthetic reply");
        }
    }
}

#[tokio::test]
async fn stall_resume_declines_after_a_reply_payload_was_observed() {
    let w = Window::open().await;
    let deep = stalled(&w).await;
    w.bound
        .append_provider_event(
            &w.f.owner,
            &deep,
            &observation(
                &deep,
                2,
                ProviderEvent::Progress("synthetic visible answer".into()),
            ),
        )
        .await
        .unwrap();
    let store = finish_lapse(&w, &deep).await;
    assert_eq!(attempts(&w, &store).await, 0);
    assert_eq!(
        recovery(&w, &store, &deep.run.run_id).await.reason,
        Some(orkestr_v2_contracts::StallRecoveryReason::EffectOrReply)
    );
}
