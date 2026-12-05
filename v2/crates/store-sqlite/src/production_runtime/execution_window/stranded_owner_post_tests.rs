use super::*;
use orkestr_v2_contracts::{InputAuthor, MessageInput, QueuedWindowState};

async fn post(f: &fixtures::Case, browser: &str) -> ExecutionWindowRequest {
    let (posted, queued) = f
        .store
        .admit_owner_post(
            browser,
            &f.owner,
            &f.conversation,
            &MessageInput {
                client_message_id: "owner-post-for-recovery".into(),
                text: "Synthetic note".into(),
            },
            None,
            Some(InputAuthor::Owner),
        )
        .await
        .unwrap();
    assert!(queued);
    ExecutionWindowRequest {
        request_key: format!("owner-post:{}", posted.receipt.event_id),
        input_message_id: posted.receipt.message_id,
        input_event_id: posted.receipt.event_id,
        input_request_key: "owner-post-for-recovery".into(),
        expected_generation: 0,
        window_id: None,
        predecessor_window_id: None,
    }
}

#[tokio::test]
async fn an_owner_post_released_by_a_failed_open_retries_once_under_the_same_receipt() {
    let f = fixtures::setup().await;
    let browser = crate::production_runtime::execution_window::tests::browser(&f).await;
    let store = &f.store;
    let original = post(&f, &browser).await;
    let mut request = original.clone();
    for generation in 1..=2 {
        let (admitted, broker_key) = store
            .admit_execution_window_with_broker_key_authenticated(
                &browser,
                &f.conversation,
                &request,
                1,
            )
            .await
            .unwrap();
        assert_eq!(admitted.status.generation, generation);
        assert_eq!(admitted.request_key, original.request_key);
        if generation == 2 {
            assert_eq!(broker_key, Some(format!("{}:retry1", original.request_key)));
        }
        let window = admitted.status.window_id;
        store
            .reconcile_execution_window_authenticated(&browser, &f.conversation, window, generation)
            .await
            .unwrap();
        let decision = Decision::AbandonUnaccepted;
        let actor = Actor::Owner;
        let StrandedExecutionWindow::Pending(plan) = store
            .plan_stranded_execution_window_authenticated(
                &browser,
                &f.conversation,
                window,
                generation,
                decision,
                actor,
            )
            .await
            .unwrap()
        else {
            panic!("expected failed opening plan")
        };
        let closed = store
            .reconcile_stranded_execution_window_authenticated(&browser, &plan, decision, actor)
            .await
            .unwrap();
        assert_eq!(closed.outcome, Outcome::Failed);
        assert_eq!(
            closed.released_input_event_ids.as_slice(),
            std::slice::from_ref(&original.input_event_id)
        );
        let receipt = store
            .queued_execution_window_authenticated(&browser, &f.conversation, &original)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(receipt.request_key, original.request_key);
        assert_eq!(receipt.window_id, None);
        let state = if generation == 1 {
            QueuedWindowState::Queued
        } else {
            QueuedWindowState::Withdrawn
        };
        assert_eq!(receipt.state, state);
        request.expected_generation = generation;
        request.predecessor_window_id = Some(window);
    }
    assert!(matches!(
        store
            .admit_execution_window_authenticated(&browser, &f.conversation, &request)
            .await,
        Err(RuntimeStoreError::Fenced)
    ));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_unrun_owner_join_released_by_turn_reconciliation_returns_to_dispatch() {
    let p = pending().await;
    let w = &p.w;
    let original = ExecutionWindowRequest {
        window_id: Some(w.status.window_id),
        expected_generation: w.status.generation,
        ..post(&w.f, &w.browser_credential).await
    };
    w.f.store
        .admit_execution_window_authenticated(&w.browser_credential, &w.f.conversation, &original)
        .await
        .unwrap();
    // Model a crash after the bound Deep claimed the join but before a run
    // transaction committed. Reconciliation fences the old claim.
    sqlx::query("UPDATE reasoning_inbox SET state='claimed',claimant_session_id=?,claim_generation=1,claim_deadline_ms=? WHERE event_id=?")
        .bind(p.deep.binding.session_id.to_string()).bind(w.status.expires_at_ms)
        .bind(original.input_event_id.to_string()).execute(&w.f.store.pool).await.unwrap();
    let fresh = restart(w, true).await;
    let closed = reconcile(&fresh, w, Decision::AbandonUnaccepted, Actor::Startup)
        .await
        .unwrap();
    assert_eq!(
        closed.released_input_event_ids.as_slice(),
        std::slice::from_ref(&original.input_event_id)
    );
    let inbox: (String, Option<String>) =
        sqlx::query_as("SELECT state,claimant_session_id FROM reasoning_inbox WHERE event_id=?")
            .bind(original.input_event_id.to_string())
            .fetch_one(&fresh.pool)
            .await
            .unwrap();
    assert_eq!(inbox, ("queued".into(), None));
    let rows = fresh
        .execution_window_dispatch_queue_authenticated(&w.browser_credential)
        .await
        .unwrap();
    assert_eq!(rows.len(), 1);
    let (row, attempt) = &rows[0];
    assert_eq!(row.request_key, original.request_key);
    assert_eq!(row.state, QueuedWindowState::Queued);
    assert_eq!(*attempt, Some(OwnerPostAttempt::Retry));
}
