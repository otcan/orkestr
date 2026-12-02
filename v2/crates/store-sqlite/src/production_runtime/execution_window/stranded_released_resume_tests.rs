//! Reproduces a live shape: the Deep turn was accepted, the window's own
//! supervisor reserved the continuation setup for the next input, and server
//! reconciliation closed the window before that setup was confirmed. Every
//! successor opening of the conversation was then refused as fenced, so all of
//! its queued input waited behind a window that could never open.
use super::*;

async fn accept_both(store: &Store, p: &Pending) {
    let w = &p.w;
    for (run, done) in [(&p.fast, &p.fast_done), (&p.deep, &p.deep_done)] {
        let revision: i64 =
            sqlx::query_scalar("SELECT revision FROM execution_revisions WHERE conversation_id=?")
                .bind(w.f.conversation.to_string())
                .fetch_one(&store.pool)
                .await
                .unwrap();
        store
            .accept_execution_authenticated(
                &w.browser_credential,
                &w.f.conversation,
                &ExecutionAcceptanceRequest {
                    run_id: run.run.run_id.clone(),
                    completion_event_id: done.clone(),
                    expected_revision: revision,
                    request_key: format!("owner-accept-{}", run.run.run_id),
                },
            )
            .await
            .unwrap();
    }
}

/// The window's own supervisor reserves the accepted Deep turn's continuation
/// (the production writer, not a synthesized row) and never confirms it.
async fn reserve_continuation(p: &Pending) -> Binding {
    let w = &p.w;
    let row = sqlx::query("SELECT * FROM session_bindings WHERE id=?")
        .bind(p.deep.binding.session_id.to_string())
        .fetch_one(&w.f.store.pool)
        .await
        .unwrap();
    let deep = crate::runtime::binding(&row).unwrap();
    assert_eq!(deep.generation, p.deep.binding.generation + 1);
    w.bound
        .authorize_accepted_session_metadata(w.credential.credential(), &p.deep.run.run_id, &deep)
        .await
        .unwrap();
    assert_eq!(
        count(
            &w.f.store,
            "SELECT count(*) FROM production_resume_metadata WHERE state='issued'"
        )
        .await,
        1
    );
    deep
}

async fn recover(store: &Store, w: &Window) -> Result<RetiredExecutionWindowContext> {
    store
        .recover_retired_execution_window_authenticated(
            &w.browser_credential,
            &w.f.conversation,
            fixtures::config(ProductionTakeover::First),
        )
        .await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn server_close_releases_an_unused_continuation_setup_so_the_successor_opens() {
    let p = pending().await;
    let w = &p.w;
    accept_both(&w.f.store, &p).await;
    let deep = reserve_continuation(&p).await;
    let fresh = restart(w, false).await;
    let receipt = reconcile(&fresh, w, Decision::AbandonUnaccepted, Actor::Server)
        .await
        .unwrap();
    assert_eq!(receipt.outcome, Outcome::Accepted);
    assert!(receipt.abandoned_run_ids.is_empty());
    assert_eq!(window_state(&fresh, w.status.window_id).await, "closed");
    // Released, audited and tied to the reconciliation that closed the window.
    assert_eq!(
        count(&fresh, "SELECT count(*) FROM production_resume_metadata").await,
        0
    );
    let (prior, window, generation): (String, String, i64) = sqlx::query_as("SELECT a.prior_run_id,a.window_id,a.binding_generation FROM execution_window_released_resume_metadata a JOIN execution_window_reconciliations r ON r.id=a.reconciliation_id AND r.window_id=a.window_id")
        .fetch_one(&fresh.pool).await.unwrap();
    assert_eq!(prior, p.deep.run.run_id.to_string());
    assert_eq!(window, w.status.window_id.to_string());
    assert_eq!(generation, deep.generation as i64);
    // The successor continues the same native session and reserves its own
    // setup once, exactly like a window closed with nothing reserved.
    let retired = recover(&fresh, w).await.unwrap();
    assert_eq!(retired.prior_run_id(), &p.deep.run.run_id);
    let mut request = input(&w.f, "after-unconfirmed-setup").await;
    request.expected_generation = 1;
    request.predecessor_window_id = Some(w.status.window_id);
    let next = fresh
        .admit_execution_window_authenticated(&w.browser_credential, &w.f.conversation, &request)
        .await
        .unwrap();
    assert_eq!(next.status.generation, 2);
    let grant = retired
        .store()
        .issue_idle_execution_window_credential_authenticated(
            &w.browser_credential,
            next.status.window_id,
            2,
            "fresh-boot",
            next.status.expires_at_ms,
            &"c".repeat(64),
        )
        .await
        .unwrap();
    let (_, metadata) = fresh
        .reattach_terminal_supervisor(
            grant.credential(),
            fixtures::config(ProductionTakeover::ExpiredPredecessor {
                incarnation_id: retired.predecessor_incarnation().into(),
            }),
            &p.deep.run.run_id,
        )
        .await
        .unwrap();
    assert_eq!(
        metadata.binding().native_session_id,
        p.deep.binding.native_session_id
    );
    assert_eq!(metadata.binding().generation, deep.generation);
    assert_eq!(
        count(
            &fresh,
            "SELECT count(*) FROM production_resume_metadata WHERE state='issued'"
        )
        .await,
        1
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn unconfirmed_setup_that_reached_a_native_request_keeps_fencing() {
    let p = pending().await;
    let w = &p.w;
    accept_both(&w.f.store, &p).await;
    let deep = reserve_continuation(&p).await;
    // The setup got as far as requesting the native turn: uncertain, so it is
    // never released and the successor stays fenced, as before.
    sqlx::query("INSERT INTO production_requested_native(session_id,binding_generation,context_id,incarnation_id,requested_native_id,initialization_key) SELECT session_id,binding_generation,context_id,incarnation_id,?,'synthetic-requested-continuation' FROM production_resume_metadata WHERE state='issued'")
        .bind(deep.native_session_id.clone().unwrap_or_default())
        .execute(&w.f.store.pool).await.unwrap();
    let fresh = restart(w, false).await;
    let receipt = reconcile(&fresh, w, Decision::AbandonUnaccepted, Actor::Server)
        .await
        .unwrap();
    assert_eq!(receipt.outcome, Outcome::Accepted);
    assert_eq!(
        count(
            &fresh,
            "SELECT count(*) FROM production_resume_metadata WHERE state='issued'"
        )
        .await,
        1
    );
    assert_eq!(
        count(
            &fresh,
            "SELECT count(*) FROM execution_window_released_resume_metadata"
        )
        .await,
        0
    );
    assert!(matches!(
        recover(&fresh, w).await,
        Err(RuntimeStoreError::Fenced)
    ));
}
