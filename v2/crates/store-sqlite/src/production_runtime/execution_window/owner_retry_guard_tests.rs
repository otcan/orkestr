use super::*;
use orkestr_v2_contracts::{ExecutionAcceptanceRequest, InputDisposition};

async fn refused(w: &Window, token: &str, run: &RunId) {
    assert!(matches!(
        post(
            w,
            token,
            request("test-forbidden-retry", run, InputAuthor::Owner),
            None
        )
        .await,
        Err(StoreError::SourceSuperseded)
    ));
}

#[tokio::test]
async fn owner_retry_never_reexecutes_a_final_proposal() {
    let w = Window::open().await;
    let token = service_session(&w).await;
    let source = start(&w).await;
    let run = &source.run.run_id;
    observe(
        &w,
        &source,
        2,
        ProviderEvent::CompletedProposal { synthetic: false },
    )
    .await;
    // Reproduce a final-free lapse alongside an already persisted proposal.
    // Ordinarily the proposal sets awaiting_acceptance and follows its own settlement path.
    sqlx::query("UPDATE production_runs SET state='running' WHERE id=?")
        .bind(run.to_string())
        .execute(&w.f.store.pool)
        .await
        .unwrap();
    lapse(&w, &source).await;
    let facts: (String, String, String, i64, i64, i64) = sqlx::query_as(
        "SELECT r.state,t.terminal_kind,l.cause,b.generation-r.binding_generation,
                (SELECT count(*) FROM production_acceptances WHERE run_id=r.id),
                (SELECT count(*) FROM production_observations WHERE run_id=r.id AND kind='completed_proposal')
         FROM production_runs r JOIN production_terminal_evidence t ON t.run_id=r.id
         JOIN production_run_lapses l ON l.run_id=r.id JOIN session_bindings b ON b.id=r.session_id
         WHERE r.id=? AND b.state='ready'",
    ).bind(run.to_string()).fetch_one(&w.f.store.pool).await.unwrap();
    assert_eq!(
        facts,
        (
            "cancelled".into(),
            "failed".into(),
            "lease_expired_process_gone".into(),
            1,
            0,
            1
        )
    );
    refused(&w, &token, run).await;
    // Keep the terminal evidence identical and remove only the proposal marker.
    sqlx::query("UPDATE production_observations SET kind='progress',receipt_state='running' WHERE run_id=? AND kind='completed_proposal'")
        .bind(run.to_string())
        .execute(&w.f.store.pool)
        .await
        .unwrap();
    verify_single_retry(&w, &token, run, None).await;
}

#[tokio::test]
async fn owner_retry_refuses_an_accepted_run() {
    let w = Window::open().await;
    let token = service_session(&w).await;
    let source = start(&w).await;
    let run = &source.run.run_id;
    let done = observe(
        &w,
        &source,
        2,
        ProviderEvent::CompletedProposal { synthetic: false },
    )
    .await;
    let status =
        w.f.store
            .execution_status(&w.f.owner, &w.f.conversation)
            .await
            .unwrap()
            .unwrap();
    w.f.store
        .accept_execution_authenticated(
            &w.browser_credential,
            &w.f.conversation,
            &ExecutionAcceptanceRequest {
                run_id: run.clone(),
                completion_event_id: done,
                expected_revision: status.revision,
                request_key: "test-owner-accept".into(),
            },
        )
        .await
        .unwrap();
    refused(&w, &token, run).await;
}

#[tokio::test]
async fn owner_retry_refuses_a_lapse_after_the_owner_requested_stop() {
    let w = Window::open().await;
    let token = service_session(&w).await;
    let source = start(&w).await;
    let run = &source.run.run_id;
    let status =
        w.f.store
            .execution_status(&w.f.owner, &w.f.conversation)
            .await
            .unwrap()
            .unwrap();
    w.bound
        .stop_execution_control_authenticated_holding(
            &w.browser_credential,
            &w.f.conversation,
            &ExecutionControlRequest {
                run_id: run.clone(),
                expected_revision: status.revision,
                expected_control_revision: status.control_revision,
                request_key: Uuid::new_v4().to_string(),
            },
            true,
        )
        .await
        .unwrap();
    lapse(&w, &source).await;
    let proof: (String, String) =
        sqlx::query_as("SELECT cause,prior_state FROM production_run_lapses WHERE run_id=?")
            .bind(run.to_string())
            .fetch_one(&w.f.store.pool)
            .await
            .unwrap();
    assert_eq!(
        proof,
        (
            "lease_expired_process_gone".into(),
            "cancel_requested".into()
        )
    );
    refused(&w, &token, run).await;
}

#[tokio::test]
async fn owner_retry_refuses_to_chain_after_a_second_lapse() {
    let mut w = Window::open().await;
    let token = service_session(&w).await;
    let source = start(&w).await;
    lapse(&w, &source).await;
    verify_single_retry(&w, &token, &source.run.run_id, None).await;

    let retired =
        w.f.store
            .recover_retired_execution_window_authenticated(
                &w.browser_credential,
                &w.f.conversation,
                fixtures::config(ProductionTakeover::First),
            )
            .await
            .unwrap();
    (w.source, w.status) = open_retry_window(&w).await;
    w.credential = retired
        .store()
        .issue_idle_execution_window_credential_authenticated(
            &w.browser_credential,
            w.status.window_id,
            w.status.generation,
            "role-test-boot",
            w.status.expires_at_ms,
            &"b".repeat(64),
        )
        .await
        .unwrap();
    let (bound, metadata) =
        w.f.store
            .reattach_terminal_supervisor(
                w.credential.credential(),
                fixtures::config(ProductionTakeover::ExpiredPredecessor {
                    incarnation_id: retired.predecessor_incarnation().into(),
                }),
                &source.run.run_id,
            )
            .await
            .unwrap();
    let binding = metadata.binding().clone();
    assert_eq!(binding.native_session_id, source.binding.native_session_id);
    bound
        .confirm_metadata_session(
            metadata,
            NativeSessionConfirmation {
                session_id: binding.session_id,
                expected_generation: binding.generation,
                native_session_id: binding.native_session_id.unwrap(),
                protocol_version: "codex-rpc-1".into(),
                source_event_key: "test-owner-retry-resumed".into(),
            },
        )
        .await
        .unwrap();
    w.bound = bound;
    w.roles = w
        .bound
        .ensure_role_bindings(&w.f.owner, &w.f.conversation)
        .await
        .unwrap();
    let retry = start(&w).await;
    assert_ne!(retry.run.run_id, source.run.run_id);
    lapse(&w, &retry).await;
    refused(&w, &token, &retry.run.run_id).await;
}

#[tokio::test]
async fn owner_retry_refuses_another_service_credential() {
    let w = Window::open().await;
    let token = service_session(&w).await;
    let (other, _) = new_service_session(&w).await;
    let source = start(&w).await;
    lapse(&w, &source).await;
    let run = &source.run.run_id;
    refused(&w, &other, run).await;
    verify_single_retry(&w, &token, run, None).await;
    assert!(matches!(
        post(
            &w,
            &other,
            request("test-owner-retry", run, InputAuthor::Owner),
            None
        )
        .await,
        Err(StoreError::SourceSuperseded)
    ));
}

#[cfg(unix)]
#[tokio::test]
async fn owner_retry_retires_at_a_live_coordinator_pin() {
    use std::{
        fs,
        os::unix::fs::{MetadataExt, PermissionsExt},
        time::UNIX_EPOCH,
    };

    let mut w = Window::open().await;
    let token = service_session(&w).await;
    let source = start(&w).await;
    lapse(&w, &source).await;
    let session = Uuid::new_v4();
    let uid = fs::metadata(&w.f.root).unwrap().uid();
    let now = UNIX_EPOCH.elapsed().unwrap().as_secs();
    let pin = w.f.root.join("coordinator-pin.json");
    let heartbeat = w.f.root.join("coordinator-attached.json");
    fs::write(&pin, json!({
        "conversation_id": w.f.conversation, "session": session, "display": "Synthetic coordinator", "heartbeat_uid": uid,
    }).to_string()).unwrap();
    fs::set_permissions(&pin, fs::Permissions::from_mode(0o640)).unwrap();
    fs::write(
        &heartbeat,
        json!({
            "session": session, "refreshed_at": now, "live_until": now + 120,
        })
        .to_string(),
    )
    .unwrap();
    fs::set_permissions(&heartbeat, fs::Permissions::from_mode(0o644)).unwrap();
    w.f.store = w.f.store.with_coordinator_fixture(pin, uid);
    let input = request("test-owner-retry", &source.run.run_id, InputAuthor::Owner);
    let retired = post(&w, &token, input.clone(), None).await.unwrap();
    assert_eq!(
        retired.receipt.disposition,
        Some(InputDisposition::CoordinatorAttached)
    );
    fs::remove_file(heartbeat).unwrap();
    let replay = post(&w, &token, input, None).await.unwrap();
    assert!(replay.duplicate);
    assert_eq!(replay.receipt, retired.receipt);
    let state: (String, String, bool) = sqlx::query_as(
        "SELECT i.state,r.reason,EXISTS(SELECT 1 FROM execution_window_queue q WHERE q.event_id=i.event_id)
         FROM reasoning_inbox i JOIN owner_input_retirements r ON r.event_id=i.event_id WHERE i.event_id=?",
    ).bind(retired.receipt.event_id.to_string()).fetch_one(&w.f.store.pool).await.unwrap();
    assert_eq!(
        state,
        ("retired".into(), "coordinator_attached".into(), false)
    );
    refused(&w, &token, &source.run.run_id).await;
}
