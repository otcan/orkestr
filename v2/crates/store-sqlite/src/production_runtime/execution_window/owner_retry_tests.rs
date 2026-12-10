//! Anonymized outage and release-cut shapes. Synthetic identities and text only.
use super::*;
use orkestr_v2_application::{Admission, StoreError};
use orkestr_v2_contracts::{
    ExecutionControlRequest, ExecutionWindowReconciliationActor as Actor,
    ExecutionWindowReconciliationDecision as Decision, InputAuthor, MessageRequest,
};
use serde_json::json;

async fn service_session(w: &Window) -> String {
    let service = format!("synthetic-service-{}", Uuid::new_v4());
    let credential = format!("browser:{}", "ab".repeat(32));
    let id =
        w.f.store
            .create_service_credential(
                &w.browser_credential,
                "synthetic-hash",
                "test adapter",
                &service,
            )
            .await
            .unwrap()
            .unwrap();
    w.f.store
        .exchange_service_session(&service, &credential)
        .await
        .unwrap()
        .unwrap();
    // The deployed adapter recorded the service session and owner author,
    // before Core also started writing the explicit owner_input_source.
    let message = w.source.input_message_id.to_string();
    sqlx::query("INSERT INTO message_request_sources(message_id,owner_id,session_kind,credential_hash,service_credential_id) VALUES(?,?,'service_browser',?,?)")
        .bind(&message).bind(w.f.owner.to_string()).bind(crate::digest(&credential)).bind(id)
        .execute(&w.f.store.pool).await.unwrap();
    sqlx::query("INSERT INTO message_authors(message_id,author) VALUES(?,'owner')")
        .bind(message)
        .execute(&w.f.store.pool)
        .await
        .unwrap();
    credential
}

async fn start(w: &Window) -> ProviderAdmission {
    w.activate().await;
    let deep = &w.roles.deep;
    let claim = w
        .bound
        .claim_next(
            &w.f.owner,
            &w.f.conversation,
            &deep.session_id,
            Duration::from_secs(30),
        )
        .await
        .unwrap()
        .unwrap();
    assert_eq!(claim.message_id, w.source.input_message_id);
    let admitted = w
        .bound
        .admit_run(&claim, &deep.session_id, deep.generation, "test-run")
        .await
        .unwrap();
    let source = w.consume(&admitted).await.provider().clone();
    observe(w, &source, 1, ProviderEvent::Started).await;
    source
}

async fn observe(w: &Window, run: &ProviderAdmission, sequence: u64, event: ProviderEvent) {
    w.bound
        .append_provider_event(&w.f.owner, run, &observation(run, sequence, event))
        .await
        .unwrap();
}

fn request(key: &str, run: &RunId, author: InputAuthor) -> MessageRequest {
    serde_json::from_value(json!({
        "client_message_id": key,
        "text": "Synthetic unfinished work",
        "expected_provider_generation": 0,
        "continuation_source_run_id": run,
        "author": author,
    }))
    .unwrap()
}

async fn post(
    w: &Window,
    token: &str,
    request: MessageRequest,
    release: Option<&crate::ReleasedContinuation>,
) -> std::result::Result<Admission, StoreError> {
    w.f.store
        .admit_message_request(token, &w.f.owner, &w.f.conversation, request, release)
        .await
}

async fn verify_dispatch(w: &Window, admission: &Admission) -> std::result::Result<(), StoreError> {
    let mut tx = w.f.store.pool.begin().await.unwrap();
    crate::source_continuation::validate(
        &mut tx,
        &w.f.owner,
        &w.f.conversation,
        &admission.receipt.message_id,
    )
    .await
}

async fn lapse(w: &Window, source: &ProviderAdmission) {
    sqlx::query("UPDATE production_runs SET lease_deadline_ms=lease_deadline_ms-120000 WHERE id=?")
        .bind(source.run.run_id.to_string())
        .execute(&w.f.store.pool)
        .await
        .unwrap();
    let window = w.status.window_id;
    sqlx::query("UPDATE execution_windows SET opened_at_ms=opened_at_ms-900001,work_deadline_ms=work_deadline_ms-900001,expires_at_ms=expires_at_ms-900001 WHERE id=?")
        .bind(window.to_string()).execute(&w.f.store.pool).await.unwrap();
    let fresh = Store::open(&w.f.root.join("core.sqlite3")).await.unwrap();
    fresh
        .reconcile_execution_window_authenticated(
            &w.browser_credential,
            &w.f.conversation,
            window,
            1,
        )
        .await
        .unwrap();
    assert_eq!(
        fresh
            .settle_lapsed_runs_authenticated(
                &w.browser_credential,
                &w.f.conversation,
                window,
                1,
                Actor::Startup
            )
            .await
            .unwrap(),
        vec![source.run.run_id.clone()],
    );
    let decision = Decision::AbandonUnaccepted;
    let actor = Actor::Startup;
    let StrandedExecutionWindow::Pending(plan) = fresh
        .plan_stranded_execution_window_authenticated(
            &w.browser_credential,
            &w.f.conversation,
            window,
            1,
            decision,
            actor,
        )
        .await
        .unwrap()
    else {
        panic!("expected pending reconciliation")
    };
    fresh
        .reconcile_stranded_execution_window_authenticated(
            &w.browser_credential,
            &plan,
            decision,
            actor,
        )
        .await
        .unwrap();
}

async fn verify_single_retry(
    w: &Window,
    token: &str,
    run: &RunId,
    release: Option<&crate::ReleasedContinuation>,
) {
    let first = request("test-owner-retry", run, InputAuthor::Owner);
    let same = first.clone();
    let (a, b) = tokio::join!(
        post(w, token, first, release),
        post(w, token, same, release)
    );
    let (a, b) = (a.unwrap(), b.unwrap());
    assert_ne!(a.duplicate, b.duplicate);
    assert_eq!(a.receipt, b.receipt);
    verify_dispatch(w, &a).await.unwrap();
    let other = request("test-second-attempt", run, InputAuthor::Owner);
    assert!(matches!(
        post(w, token, other, release).await,
        Err(StoreError::SourceSuperseded)
    ));
    let forged_replay = request(
        "test-owner-retry",
        &RunId(Uuid::new_v4()),
        InputAuthor::Owner,
    );
    assert!(matches!(
        post(w, token, forged_replay, release).await,
        Err(StoreError::SourceSuperseded)
    ));
    let fences: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM source_admission_fences f
         JOIN message_authors a ON a.message_id=f.message_id AND a.author='owner' WHERE f.source_run_id=?",
    ).bind(run.to_string()).fetch_one(&w.f.store.pool).await.unwrap();
    assert_eq!(fences, 1);
    let windows: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM execution_window_queue WHERE message_id=? AND state='queued'",
    )
    .bind(a.receipt.message_id.to_string())
    .fetch_one(&w.f.store.pool)
    .await
    .unwrap();
    assert_eq!(windows, 1);
}

async fn progress(w: &Window, source: &ProviderAdmission, sequence: u64) {
    observe(
        w,
        source,
        sequence,
        ProviderEvent::Progress("Synthetic progress".into()),
    )
    .await;
}

#[tokio::test]
async fn owner_retry_outage_single_progress() {
    let w = Window::open().await;
    let token = service_session(&w).await;
    let source = start(&w).await;
    progress(&w, &source, 2).await;
    let run = &source.run.run_id;
    assert!(matches!(
        post(
            &w,
            &token,
            request("too-early", run, InputAuthor::Owner),
            None
        )
        .await,
        Err(StoreError::SourceSuperseded),
    ));
    lapse(&w, &source).await;
    verify_single_retry(&w, &token, run, None).await;
    let (queue, _) =
        w.f.store
            .execution_window_dispatch_queue_authenticated(&w.browser_credential)
            .await
            .unwrap();
    let row = queue
        .into_iter()
        .find(|row| row.input_request_key == "test-owner-retry")
        .unwrap();
    let next =
        w.f.store
            .admit_execution_window_authenticated(
                &w.browser_credential,
                &w.f.conversation,
                &ExecutionWindowRequest {
                    request_key: row.request_key,
                    input_message_id: row.input_message_id.clone(),
                    input_event_id: row.input_event_id.clone(),
                    input_request_key: row.input_request_key,
                    expected_generation: w.status.generation,
                    window_id: None,
                    predecessor_window_id: Some(w.status.window_id),
                },
            )
            .await
            .unwrap();
    assert_eq!(next.status.input_message_id, row.input_message_id);
    assert_eq!(next.status.input_event_id, row.input_event_id);
}

#[tokio::test]
async fn owner_retry_outage_with_advanced_binding_requires_review() {
    let w = Window::open().await;
    let token = service_session(&w).await;
    let source = start(&w).await;
    progress(&w, &source, 2).await;
    lapse(&w, &source).await;
    let run = &source.run.run_id;
    verify_single_retry(&w, &token, run, None).await;
    let retry = post(
        &w,
        &token,
        request("test-owner-retry", run, InputAuthor::Owner),
        None,
    )
    .await
    .unwrap();
    // A newer claimant moved the native binding before the retry dispatched.
    sqlx::query("UPDATE session_bindings SET generation=generation+1 WHERE id=?")
        .bind(source.run.session_id.to_string())
        .execute(&w.f.store.pool)
        .await
        .unwrap();
    assert!(matches!(
        verify_dispatch(&w, &retry).await,
        Err(StoreError::ProviderGenerationMismatch)
    ));
}

async fn host_result(w: &Window, token: &str, run: &RunId, key: &str) -> Admission {
    post(w, token, request(key, run, InputAuthor::V1Agent), None)
        .await
        .unwrap()
}

#[tokio::test]
async fn owner_retry_outage_with_host_results_on_both_sides_of_last_progress() {
    let w = Window::open().await;
    let token = service_session(&w).await;
    let source = start(&w).await;
    let run = &source.run.run_id;
    let before = host_result(&w, &token, run, "host-before-progress").await;
    progress(&w, &source, 2).await;
    let after = host_result(&w, &token, run, "host-after-progress").await;
    lapse(&w, &source).await;
    for result in [&before, &after] {
        assert!(matches!(
            verify_dispatch(&w, result).await,
            Err(StoreError::ProviderGenerationMismatch)
        ));
        let retired =
            w.f.store
                .withdraw_queued_execution_window_authenticated(
                    &w.browser_credential,
                    &w.f.conversation,
                    &format!("source-continuation:{}", result.receipt.event_id.0),
                    orkestr_v2_contracts::QueuedWindowWithdrawal::InputUnavailable,
                )
                .await
                .unwrap();
        assert_eq!(
            retired.state,
            orkestr_v2_contracts::QueuedWindowState::Withdrawn
        );
        let reason: String =
            sqlx::query_scalar("SELECT reason FROM owner_input_retirements WHERE event_id=?")
                .bind(result.receipt.event_id.to_string())
                .fetch_one(&w.f.store.pool)
                .await
                .unwrap();
        assert_eq!(reason, "source_superseded");
    }
    verify_single_retry(&w, &token, run, None).await;
}

#[tokio::test]
async fn owner_retry_recorded_release_cut_reserves_the_slot_from_a_racing_host_result() {
    let w = Window::open().await;
    let token = service_session(&w).await;
    let source = start(&w).await;
    let run = &source.run.run_id;
    let _ = host_result(&w, &token, run, "host-before-stop").await;
    let status =
        w.f.store
            .execution_status(&w.f.owner, &w.f.conversation)
            .await
            .unwrap()
            .unwrap();
    let (_, cancel) = w
        .bound
        .stop_execution_for_release_train_authenticated(
            &w.browser_credential,
            &w.f.conversation,
            &ExecutionControlRequest {
                run_id: run.clone(),
                expected_revision: status.revision,
                expected_control_revision: status.control_revision,
                request_key: "release-synthetic-head".into(),
            },
        )
        .await
        .unwrap();
    let mut stopped = source.clone();
    stopped.run = cancel.new_fenced_admission;
    observe(&w, &stopped, 2, ProviderEvent::Stopped).await;
    let grant = crate::ReleasedContinuation {
        source_run_id: run.clone(),
        provider_generation: 0,
    };
    assert!(matches!(
        post(
            &w,
            &token,
            request("no-release-record", run, InputAuthor::Owner),
            None
        )
        .await,
        Err(StoreError::SourceSuperseded),
    ));
    assert!(matches!(
        post(
            &w,
            &token,
            request("host-races-after-stop", run, InputAuthor::V1Agent),
            Some(&grant)
        )
        .await,
        Err(StoreError::SourceSuperseded),
    ));
    verify_single_retry(&w, &token, run, Some(&grant)).await;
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
    let grant = crate::ReleasedContinuation {
        source_run_id: run.clone(),
        provider_generation: 0,
    };
    assert!(matches!(
        post(
            &w,
            &token,
            request("already-produced-final", run, InputAuthor::Owner),
            Some(&grant)
        )
        .await,
        Err(StoreError::SourceSuperseded),
    ));
}
