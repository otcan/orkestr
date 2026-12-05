use super::*;
use axum::extract::{Path, Query, State};
use axum::{http::StatusCode, response::IntoResponse};
use orkestr_v2_application::runtime::{
    DispatchClaimResult, NativeSessionConfirmation, ProviderEvent, ProviderEventInput, RuntimeStore,
};
use orkestr_v2_contracts::{
    ExecutionPhase, ExecutionStatus, StallRecoveryReason, StallRecoveryState,
};
use orkestr_v2_store_sqlite::ExecutionConsumption;

#[tokio::test]
async fn restarted_dispatcher_only_needs_the_authenticated_original_run_watch() {
    original_watch_after_restart(false, false).await;
}

#[tokio::test]
async fn original_watch_reconciles_after_restart_even_when_stop_already_vetoed() {
    original_watch_after_restart(true, false).await;
}

#[tokio::test]
async fn original_watch_reconciles_after_lease_settled_before_restart() {
    original_watch_after_restart(false, true).await;
}

async fn original_watch_after_restart(owner_stopped: bool, already_settled: bool) {
    use crate::held_inputs::tests::fixture::{headers, state, AUTHORITY, COOKIE};
    let f = fixture().await;
    let browser = crate::browser::stored(COOKIE);
    f.store.save_session(&browser, &f.owner).await.unwrap();
    let machine = "d".repeat(64);
    f.store.save_session(&machine, &f.owner).await.unwrap();
    let handle = f
        .store
        .authorize_supervisor(
            &machine,
            ProductionSupervisorConfig {
                provider: ProviderKind::Codex,
                namespace: "synthetic-native".into(),
                supervisor_key: "synthetic-supervisor".into(),
                takeover: ProductionTakeover::First,
            },
        )
        .await
        .unwrap();
    let binding = handle
        .ensure_role_bindings(&f.owner, &f.home)
        .await
        .unwrap()
        .deep;
    let binding = handle
        .confirm_native_session(NativeSessionConfirmation {
            session_id: binding.session_id,
            expected_generation: binding.generation,
            native_session_id: "synthetic-stall-checkpoint".into(),
            protocol_version: "codex-rpc-1".into(),
            source_event_key: "synthetic-deep-ready".into(),
        })
        .await
        .unwrap();
    let input = f.request(&f.home, "stall-watch-source").await;
    let window = f
        .store
        .admit_execution_window_authenticated(&browser, &f.home, &input)
        .await
        .unwrap()
        .status;
    let token = handle
        .issue_execution_window_credential(
            &machine,
            window.window_id,
            window.generation,
            "synthetic-boot",
            window.expires_at_ms,
            &"a".repeat(64),
        )
        .await
        .unwrap();
    let bound = handle
        .bind_execution_window(&machine, &token)
        .await
        .unwrap();
    bound
        .activate_execution_window(
            token.credential(),
            window.window_id,
            window.generation,
            "synthetic-boot",
        )
        .await
        .unwrap();
    let claim = bound
        .claim_next(
            &f.owner,
            &f.home,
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
            "synthetic-stall-run",
        )
        .await
        .unwrap();
    let DispatchClaimResult::Reserved(grant) = bound
        .claim_provider_dispatch(&admitted, "synthetic-dispatch")
        .await
        .unwrap()
    else {
        panic!("dispatch reservation")
    };
    let ExecutionConsumption::Dispatch(consumed) = bound.consume_execution(&grant).await.unwrap()
    else {
        panic!("consume dispatch")
    };
    let provider = consumed.provider();
    let run = provider.run.run_id.clone();
    bound
        .append_provider_event(
            &f.owner,
            provider,
            &ProviderEventInput {
                run_id: run.clone(),
                session_id: binding.session_id,
                sequence: 1,
                lease_generation: provider.run.lease_generation,
                dispatch_fence: provider.run.dispatch_fence,
                event: ProviderEvent::Started,
            },
        )
        .await
        .unwrap();
    bound
        .record_deep_manager_stall(token.credential(), window.window_id)
        .await
        .unwrap();
    if owner_stopped {
        let status = f
            .store
            .execution_status(&f.owner, &f.home)
            .await
            .unwrap()
            .unwrap();
        f.store
            .veto_owner_stall_resume_authenticated(
                &browser,
                &f.home,
                &orkestr_v2_contracts::ExecutionControlRequest {
                    run_id: run.clone(),
                    expected_revision: status.revision,
                    expected_control_revision: status.control_revision,
                    request_key: Uuid::new_v4().to_string(),
                },
            )
            .await
            .unwrap();
    }
    // Simulate process loss after recording the marker and before the lease settled.
    let pool = sqlx::SqlitePool::connect_with(
        sqlx::sqlite::SqliteConnectOptions::new().filename(f.root.join("core.sqlite3")),
    )
    .await
    .unwrap();
    sqlx::query("UPDATE production_runs SET lease_deadline_ms=0 WHERE id=?")
        .bind(run.to_string())
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query(
        "UPDATE execution_windows SET expires_at_ms=expires_at_ms-1000000,
        work_deadline_ms=work_deadline_ms-1000000, opened_at_ms=opened_at_ms-1000000 WHERE id=?",
    )
    .bind(window.window_id.to_string())
    .execute(&pool)
    .await
    .unwrap();

    if already_settled {
        f.store
            .reconcile_execution_window_authenticated(
                &browser,
                &f.home,
                window.window_id,
                window.generation,
            )
            .await
            .unwrap();
        f.store
            .settle_lapsed_runs_authenticated(
                &browser,
                &f.home,
                window.window_id,
                window.generation,
                orkestr_v2_contracts::ExecutionWindowReconciliationActor::Startup,
            )
            .await
            .unwrap();
    }

    let controller = Arc::new(f.controller(8));
    let mut app = state(Store::open(&f.root.join("core.sqlite3")).await.unwrap());
    app.window_controller = Some(controller.clone());
    controller.queue.pending.store(false, Ordering::Release);
    assert!(controller.queue.credential().is_none());
    let read = || {
        let uri = format!("/execution?run_id={run}").parse().unwrap();
        crate::execution::status(
            State(app.clone()),
            headers(Some(COOKIE), AUTHORITY),
            Path(f.home.to_string()),
            Query::try_from_uri(&uri),
        )
    };
    let before = read().await.unwrap_or_else(IntoResponse::into_response);
    assert_eq!(before.status(), StatusCode::OK);
    let status: ExecutionStatus = serde_json::from_slice(
        &axum::body::to_bytes(before.into_body(), 16_384)
            .await
            .unwrap(),
    )
    .unwrap();
    assert_eq!(
        status.phase,
        if already_settled {
            ExecutionPhase::Cancelled
        } else {
            ExecutionPhase::Running
        }
    );
    assert_eq!(
        status.stall_resume.unwrap().state,
        Some(StallRecoveryState::Blocked)
    );
    assert_eq!(
        controller.queue.credential().as_deref(),
        Some(browser.as_str())
    );

    // Exercise the real dispatch tick. The test only mocks the protected
    // manager's custody read. It needs no admission or second browser action.
    crate::window_runtime::controller::TEST_MANAGER_RELEASED
        .scope(Box::new(|| true), controller.dispatch_once())
        .await;
    let after = read().await.unwrap_or_else(IntoResponse::into_response);
    assert_eq!(after.status(), StatusCode::OK);
    let status: ExecutionStatus = serde_json::from_slice(
        &axum::body::to_bytes(after.into_body(), 16_384)
            .await
            .unwrap(),
    )
    .unwrap();
    assert_eq!(status.phase, ExecutionPhase::Cancelled);
    let cause: String =
        sqlx::query_scalar("SELECT cause FROM production_run_lapses WHERE run_id=?")
            .bind(run.to_string())
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(cause, "lease_expired_process_gone");
    assert_eq!(
        status.stall_resume.unwrap().reason,
        Some(if owner_stopped {
            StallRecoveryReason::OwnerStopped
        } else {
            StallRecoveryReason::NativeProfileUnverified
        })
    );
    // The owner UI's current status shows the same durable decline.
    let uri = "/execution".parse().unwrap();
    let current = crate::execution::status(
        State(app.clone()),
        headers(Some(COOKIE), AUTHORITY),
        Path(f.home.to_string()),
        Query::try_from_uri(&uri),
    )
    .await
    .unwrap_or_else(IntoResponse::into_response);
    assert_eq!(current.status(), StatusCode::OK);
    let status: ExecutionStatus = serde_json::from_slice(
        &axum::body::to_bytes(current.into_body(), 16_384)
            .await
            .unwrap(),
    )
    .unwrap();
    assert_eq!(
        status.stall_resume.unwrap().state,
        Some(StallRecoveryState::Blocked)
    );
    let reader = "e".repeat(64);
    f.store.save_session(&reader, &f.owner).await.unwrap();
    let mut machine_headers = axum::http::HeaderMap::new();
    machine_headers.insert("authorization", format!("Bearer {reader}").parse().unwrap());
    let machine_read = crate::execution::status(
        State(app.clone()),
        machine_headers,
        Path(f.home.to_string()),
        Query::try_from_uri(&"/execution".parse().unwrap()),
    )
    .await
    .unwrap_or_else(IntoResponse::into_response);
    assert_eq!(machine_read.status(), StatusCode::OK);

    controller.queue.close().await;
}

#[tokio::test]
async fn stall_wake_survives_an_empty_ordinary_queue() {
    for deferred in [false, true] {
        let f = fixture().await;
        let opening = f.occupy(&f.home, "orphan-recovery-opening").await;
        let controller = f.controller(8);
        controller.queue.remember(BROWSER);
        controller.queue.pending.store(false, Ordering::Release);
        controller.stall_dispatch.store(true, Ordering::Release);
        if deferred {
            controller.reconcile_while_dispatch_deferred().await;
        } else {
            controller.dispatch_once().await;
        }
        let swept = f
            .store
            .execution_window_status_authenticated(BROWSER, &f.home)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(swept.window_id, opening.window_id);
        assert_eq!(swept.state, ExecutionWindowState::ReconciliationRequired);
        controller.queue.close().await;
    }
}
