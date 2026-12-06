use super::*;
use orkestr_v2_application::runtime::RuntimeStore;

async fn start_deep(w: &Window) -> ProviderAdmission {
    w.activate().await;
    let deep = deep_dispatch(w, "stalled-deep").await.provider().clone();
    w.bound
        .append_provider_event(
            &w.f.owner,
            &deep,
            &observation(&deep, 1, ProviderEvent::Started),
        )
        .await
        .unwrap();
    deep
}

async fn stalled(w: &Window) -> ProviderAdmission {
    let deep = start_deep(w).await;
    w.bound
        .record_deep_manager_stall(w.credential.credential(), w.status.window_id)
        .await
        .unwrap();
    attest_fixture(w).await;
    deep
}

// In-process fake provider has no tool or process boundary at all. Production
// builds never consult this fixture evidence.
async fn attest_fixture(w: &Window) {
    sqlx::query(
        "UPDATE execution_window_inputs
        SET receipt_json=json_set(receipt_json,'$.manager_stall_fixture',1)
        WHERE window_id=? AND event_id=?",
    )
    .bind(w.status.window_id.to_string())
    .bind(w.source.input_event_id.to_string())
    .execute(&w.f.store.pool)
    .await
    .unwrap();
}

async fn recovery(
    w: &Window,
    store: &Store,
    run: &RunId,
) -> orkestr_v2_contracts::ExecutionStallResume {
    store
        .deep_stall_resume_authenticated(&w.browser_credential, &w.f.conversation, run, false)
        .await
        .unwrap()
        .expect("marked run has recovery status")
        .0
}

async fn finish_lapse(w: &Window, deep: &ProviderAdmission) -> Store {
    let store = restart_window(w, w.status.window_id, 1).await;
    expire(&store, deep).await;
    assert_eq!(
        settle(&store, w, w.status.window_id, 1).await,
        vec![deep.run.run_id.clone()]
    );
    let receipt = reconcile(&store, w, Decision::AbandonUnaccepted, Actor::Startup)
        .await
        .unwrap();
    assert_eq!(receipt.outcome, Outcome::Failed);
    store
}

async fn attempts(w: &Window, store: &Store) -> usize {
    store
        .execution_window_queue_authenticated(&w.browser_credential, Some(&w.f.conversation))
        .await
        .unwrap()
        .iter()
        .filter(|row| row.request_key.starts_with("stall-resume:"))
        .count()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn stall_resume_uses_the_same_session_and_accepts_one_answer_after_restart() {
    let w = Window::open().await;
    let deep = stalled(&w).await;
    let replay = w
        .f
        .store
        .admit_execution_window_authenticated(&w.browser_credential, &w.f.conversation, &w.source)
        .await
        .unwrap();
    assert!(replay.duplicate);
    assert_eq!(replay.input_event_id, w.source.input_event_id);
    let store = finish_lapse(&w, &deep).await;
    assert_eq!(attempts(&w, &store).await, 1);
    // Reopening Core and replaying the committed reconciliation cannot enqueue
    // again, even before the continuation has ever opened.
    drop(store);
    let store = Store::open(&w.f.root.join("core.sqlite3")).await.unwrap();
    assert!(
        reconcile(&store, &w, Decision::AbandonUnaccepted, Actor::Startup)
            .await
            .unwrap()
            .duplicate
    );
    assert_eq!(attempts(&w, &store).await, 1);
    let status = recovery(&w, &store, &deep.run.run_id).await;
    assert!(status.pending);
    assert_eq!(
        status.state,
        Some(orkestr_v2_contracts::StallRecoveryState::Queued)
    );

    let (bound, resume) = consume_successor(&w, &store, &deep, false).await;
    let run = resume.provider();

    let status = recovery(&w, &store, &deep.run.run_id).await;
    assert!(!status.pending);
    assert_eq!(status.run_id, Some(run.run.run_id.clone()));
    assert_eq!(
        status.state,
        Some(orkestr_v2_contracts::StallRecoveryState::Running)
    );
    assert_eq!(
        bound.with_execution_fence(run, || Ok::<_, ()>(())).unwrap(),
        Ok(())
    );
    for (offset, kind) in [
        ProviderEvent::Started,
        ProviderEvent::CompletedProposal { synthetic: false },
    ]
    .into_iter()
    .enumerate()
    {
        let observed = bound
            .append_provider_event(&w.f.owner, run, &observation(run, offset as u64 + 1, kind))
            .await
            .unwrap();
        if offset == 1 {
            accept(&store, &w, run, &observed.event_id).await;
        }
    }
    assert_eq!(
        count(&store, "SELECT count(*) FROM production_acceptances").await,
        1
    );
    assert_eq!(
        count(&store, "SELECT count(*) FROM message_retries").await,
        1
    );
    let release = crate::ReleasedContinuation {
        source_run_id: deep.run.run_id.clone(),
        provider_generation: 0,
    };
    assert!(store
        .veto_released_stall_resume_authenticated(
            &w.browser_credential,
            &w.f.conversation,
            &release
        )
        .await
        .unwrap());
    let completed = recovery(&w, &store, &deep.run.run_id).await;
    assert_eq!(
        completed.state,
        Some(orkestr_v2_contracts::StallRecoveryState::Completed)
    );
    assert_eq!(completed.run_id.as_ref(), Some(&run.run.run_id));
    assert!(bound
        .append_provider_event(
            &w.f.owner,
            &deep,
            &observation(
                &deep,
                2,
                ProviderEvent::CompletedProposal { synthetic: false }
            )
        )
        .await
        .is_err());
}

#[tokio::test]
async fn stall_resume_with_unresolved_managed_effect_records_skip() {
    let w = Window::open().await;
    let deep = stalled(&w).await;
    sqlx::query("INSERT INTO managed_operations(id,owner_id,conversation_id,window_id,run_id,session_id,context_id,incarnation_id,binding_generation,lease_generation,dispatch_fence,evidence_sha256,operation,request_json,expires_at_ms,state,created_at_ms)
        SELECT 'synthetic-effect',owner_id,conversation_id,?,id,session_id,context_id,incarnation_id,binding_generation,lease_generation,dispatch_fence,'synthetic', 'root_request_submit','{}',lease_deadline_ms,'delivery_unknown',0 FROM production_runs WHERE id=?")
        .bind(w.status.window_id.to_string()).bind(deep.run.run_id.to_string())
        .execute(&w.f.store.pool).await.unwrap();
    let store = finish_lapse(&w, &deep).await;
    assert_eq!(attempts(&w, &store).await, 0);
    assert_eq!(scalar(&store, "SELECT json_extract(receipt_json,'$.manager_stall_skip') FROM execution_window_inputs WHERE event_id=?", &w.source.input_event_id.to_string()).await, "effect_or_reply");
}

#[tokio::test]
async fn stall_resume_respects_held_input() {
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
                request_key: "synthetic-hold-origin".into(),
            },
        )
        .await
        .unwrap();
    let mut other = w.consume(&other).await.provider().clone();
    w.bound
        .append_provider_event(
            &w.f.owner,
            &other,
            &observation(&other, 1, ProviderEvent::Started),
        )
        .await
        .unwrap();
    other.run = w
        .bound
        .request_cancel(&w.f.owner, &other.run.run_id, "synthetic-hold-origin")
        .await
        .unwrap()
        .new_fenced_admission;
    w.bound
        .append_provider_event(
            &w.f.owner,
            &other,
            &observation(&other, 2, ProviderEvent::Stopped),
        )
        .await
        .unwrap();
    let other = other.run.run_id;
    // Establish a hold from separate cancellation evidence. The target Deep
    // remains Running so its own Stop cannot account for this refusal.
    let boundary: String =
        sqlx::query_scalar("SELECT event_id FROM production_cancellations WHERE run_id=?")
            .bind(other.to_string())
            .fetch_one(&w.f.store.pool)
            .await
            .unwrap();
    // The FK needs a boundary, but put it strictly before the target.
    // Only the input's own hold can veto the target at this sequence.
    sqlx::query("INSERT INTO production_stop_boundaries(event_id,owner_id,conversation_id,run_id,through_scope_sequence)
        SELECT ?1,owner_id,conversation_id,?2,scope_sequence-1 FROM production_runs WHERE id=?3")
        .bind(&boundary).bind(other.to_string()).bind(deep.run.run_id.to_string())
        .execute(&w.f.store.pool).await.unwrap();
    sqlx::query("INSERT INTO production_held_inputs(event_id,conversation_id,scope_sequence,message_id,boundary_event_id,reason)
        SELECT event_id,conversation_id,scope_sequence,message_id,?,'stop_boundary' FROM production_runs WHERE id=?")
        .bind(boundary).bind(deep.run.run_id.to_string()).execute(&w.f.store.pool).await.unwrap();
    let store = finish_lapse(&w, &deep).await;
    assert_eq!(attempts(&w, &store).await, 0);
}

#[tokio::test]
async fn stall_resume_respects_owner_stop_and_platform_release_cut() {
    for release in [false, true] {
        let w = Window::open().await;
        let deep = stalled(&w).await;
        let request = orkestr_v2_contracts::ExecutionControlRequest {
            run_id: deep.run.run_id.clone(),
            expected_revision: w
                .f
                .store
                .execution_status(&w.f.owner, &w.f.conversation)
                .await
                .unwrap()
                .unwrap()
                .revision,
            expected_control_revision: None,
            request_key: "synthetic-stop".into(),
        };
        let (_, cancellation) = if release {
            w.bound
                .stop_execution_for_release_train_authenticated(
                    &w.browser_credential,
                    &w.f.conversation,
                    &request,
                )
                .await
                .unwrap()
        } else {
            w.bound
                .stop_execution_control_authenticated(
                    &w.browser_credential,
                    &w.f.conversation,
                    &request,
                )
                .await
                .unwrap()
        };

        if release {
            // The acknowledged release cut still retires as Stopped.
            let mut stopped = deep.clone();
            stopped.run = cancellation.new_fenced_admission;
            w.bound
                .append_provider_event(
                    &w.f.owner,
                    &stopped,
                    &observation(&stopped, 2, ProviderEvent::Stopped),
                )
                .await
                .unwrap();
            let store = restart_window(&w, w.status.window_id, 1).await;
            let receipt = reconcile(&store, &w, Decision::AbandonUnaccepted, Actor::Startup)
                .await
                .unwrap();
            assert_eq!(receipt.outcome, Outcome::Stopped);
            assert_eq!(attempts(&w, &store).await, 0);
            assert_eq!(
                recovery(&w, &store, &deep.run.run_id).await.reason,
                Some(orkestr_v2_contracts::StallRecoveryReason::PlatformRelease)
            );
        } else {
            let store = finish_lapse(&w, &deep).await;
            assert_eq!(attempts(&w, &store).await, 0);
        }
    }
}

#[tokio::test]
async fn stall_resume_respects_terminal_retirement() {
    let w = Window::open().await;
    let deep = stalled(&w).await;
    sqlx::query("INSERT INTO owner_input_retirements(id,owner_id,conversation_id,message_id,event_id,scope_sequence,request_key,reason,retired_at_ms,receipt_json)
        SELECT 'synthetic-retirement',owner_id,conversation_id,message_id,event_id,scope_sequence,'synthetic-retirement','withdrawn',0,'{}' FROM production_runs WHERE id=?")
        .bind(deep.run.run_id.to_string()).execute(&w.f.store.pool).await.unwrap();
    sqlx::query("UPDATE reasoning_inbox SET state='retired' WHERE event_id=?")
        .bind(w.source.input_event_id.to_string())
        .execute(&w.f.store.pool)
        .await
        .unwrap();
    let store = finish_lapse(&w, &deep).await;
    assert_eq!(attempts(&w, &store).await, 0);
}

#[tokio::test]
async fn stall_resume_queue_key_collision_does_not_block_retirement() {
    let w = Window::open().await;
    let deep = stalled(&w).await;
    let ordinary = ExecutionWindowRequest {
        request_key: format!("stall-resume:{}", deep.run.run_id),
        ..w.old.clone()
    };
    w.f.store
        .enqueue_execution_window_authenticated(&w.browser_credential, &w.f.conversation, &ordinary)
        .await
        .unwrap();
    let store = finish_lapse(&w, &deep).await;
    assert_eq!(
        count(&store, "SELECT count(*) FROM message_retries").await,
        0
    );
    assert_eq!(
        attempts(&w, &store).await,
        1,
        "only the ordinary intent exists"
    );
}

#[path = "stall_resume_retry_tests.rs"]
mod retry_tests;
use retry_tests::consume_successor;

#[path = "stall_resume_veto_tests.rs"]
mod veto_tests;
