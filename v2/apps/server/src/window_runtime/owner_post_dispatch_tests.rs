use super::*;
use orkestr_v2_contracts::{MessageRequest, Receipt};

async fn post(
    state: &crate::AppState,
    conversation: &ConversationId,
    key: &str,
    explicit: bool,
) -> (u16, serde_json::Value) {
    let mut headers = post_headers();
    if explicit {
        headers.insert("x-orkestr-window-intent", "explicit".parse().unwrap());
    }
    let body: MessageRequest = serde_json::from_value(serde_json::json!({
        "client_message_id": key, "text": "Synthetic operator note", "author": "owner"
    }))
    .unwrap();
    let reply = match crate::routes::message(
        State(state.clone()),
        headers,
        Path(conversation.to_string()),
        Ok(Json(body)),
    )
    .await
    {
        Ok(reply) => reply.into_response(),
        Err(error) => error.into_response(),
    };
    let status = reply.status().as_u16();
    let bytes = axum::body::to_bytes(reply.into_body(), 8192).await.unwrap();
    (status, serde_json::from_slice(&bytes).unwrap())
}

#[tokio::test]
async fn owner_post_dispatches_without_manual_admit_and_replays_once() {
    let f = fixture().await;
    let c = f.conversation("owner-post").await;
    let state = http_state(&f).await;
    let (status, first) = post(&state, &c, "owner-post", false).await;
    assert_eq!(status, 202);
    assert_eq!(first["window_queued"], true);
    let event = first["event_id"].as_str().unwrap().to_owned();
    assert_eq!(counts(&f, &event), serde_json::json!([[0, 1, 0]]));
    let controller = state.window_controller.as_ref().unwrap();
    controller.dispatch_once().await;
    // The test has no manager. It verifies the durable Core admission.
    assert_eq!(counts(&f, &event), serde_json::json!([[1, 1, 0]]));
    let (status, replay) = post(&state, &c, "owner-post", false).await;
    assert_eq!((status, replay), (200, first));
    controller.dispatch_once().await;
    assert_eq!(counts(&f, &event), serde_json::json!([[1, 1, 0]]));
}

#[tokio::test]
async fn dispatcher_notices_a_queue_write_outside_the_controller() {
    let f = fixture().await;
    let c = f.conversation("owner-post-store-wake").await;
    let request = f.request(&c, "owner-post-store-wake").await;
    let state = http_state(&f).await;
    let controller = state.window_controller.as_ref().unwrap();
    controller.remember_authenticated(BROWSER).await;
    controller.dispatch_once().await;
    assert!(!controller.queue.pending.load(Ordering::Acquire));
    controller.start_dispatcher();
    // Like a window's retirement transaction, this commits intent without a
    // notification from a controller request.
    f.store
        .enqueue_execution_window_authenticated(BROWSER, &c, &request)
        .await
        .unwrap();
    let dispatched = tokio::time::timeout(Duration::from_secs(8), async {
        while f.windows(&c).await == 0 {
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    })
    .await;
    controller.queue.close().await;
    dispatched.expect("dispatcher missed the store commit");
}

#[tokio::test]
async fn dispatcher_keeps_a_post_if_the_window_closes_after_planning() {
    let f = fixture().await;
    let c = f.conversation("owner-post-successor").await;
    let old = f.occupy(&c, "older").await;
    sql(
        &f,
        "UPDATE execution_windows SET state='active' WHERE id=?",
        serde_json::json!([old.window_id.to_string()]),
    );
    let state = http_state(&f).await;
    let (_, automatic) = post(&state, &c, "automatic", false).await;
    assert_eq!(automatic["window_queued"], true);
    let event = automatic["event_id"].as_str().unwrap();
    let controller = state.window_controller.as_ref().unwrap();
    let id = old.window_id.to_string();
    let close = f.root.join("core.sqlite3");
    *controller.queue.before_inspection.lock().unwrap() = Some(Box::new(move || {
        sql_at(
            &close,
            "UPDATE execution_windows SET state='closed' WHERE id=?",
            serde_json::json!([id]),
        );
    }));
    controller.drain_locked(BROWSER).await;
    assert!(controller.queue.before_inspection.lock().unwrap().is_none());
    let rows = f
        .store
        .execution_window_queue_authenticated(BROWSER, Some(&c))
        .await
        .unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].input_event_id.to_string(), event);
    assert_eq!(counts(&f, event), serde_json::json!([[0, 1, 0]]));
}

#[tokio::test]
async fn recovered_explicit_post_survives_reconciliation_and_dispatches_once() {
    use orkestr_v2_contracts::{
        ExecutionWindowReconciliationActor as Actor,
        ExecutionWindowReconciliationDecision as Decision,
    };
    use orkestr_v2_store_sqlite::StrandedExecutionWindow;

    let f = fixture().await;
    let c = f.conversation("stale-owner-post").await;
    let state = http_state(&f).await;
    let (_, explicit) = post(&state, &c, "legacy-explicit", true).await;
    assert!(explicit.get("window_queued").is_none());
    let explicit: Receipt = serde_json::from_value(explicit).unwrap();
    let old = f
        .store
        .admit_execution_window_authenticated(BROWSER, &c, &f.request(&c, "failed-opener").await)
        .await
        .unwrap()
        .status;
    f.store
        .reconcile_execution_window_authenticated(BROWSER, &c, old.window_id, old.generation)
        .await
        .unwrap();
    let request = ExecutionWindowRequest {
        request_key: "legacy-frozen-intent".into(),
        input_message_id: explicit.message_id,
        input_event_id: explicit.event_id,
        input_request_key: "legacy-explicit".into(),
        // The post preceded the first window. Its original request is stale.
        expected_generation: 0,
        window_id: None,
        predecessor_window_id: None,
    };
    let event = request.input_event_id.to_string();
    assert_eq!(call(&state, &c, request.clone()).await.status(), 202);
    // A replacement controller must discover the recovery origin in Core.
    let controller = f.controller(8);
    controller.drain_locked(BROWSER).await;
    let replay = || {
        f.store
            .queued_execution_window_authenticated(BROWSER, &c, &request)
    };
    let queued = replay().await.unwrap().unwrap();
    assert_eq!(queued.state, QueuedWindowState::Queued);
    assert_eq!(queued.request_key, request.request_key);

    let decision = Decision::AbandonUnaccepted;
    let actor = Actor::Owner;
    let StrandedExecutionWindow::Pending(plan) = f
        .store
        .plan_stranded_execution_window_authenticated(
            BROWSER,
            &c,
            old.window_id,
            old.generation,
            decision,
            actor,
        )
        .await
        .unwrap()
    else {
        panic!("failed opener must have a reconciliation plan")
    };
    f.store
        .reconcile_stranded_execution_window_authenticated(BROWSER, &plan, decision, actor)
        .await
        .unwrap();

    controller.drain_locked(BROWSER).await;
    let dispatched = replay().await.unwrap().unwrap();
    assert_eq!(dispatched.state, QueuedWindowState::Dispatched);
    assert_eq!(dispatched.request_key, request.request_key);
    assert_ne!(dispatched.window_id, Some(old.window_id));
    controller.drain_locked(BROWSER).await;
    assert_eq!(call(&state, &c, request.clone()).await.status(), 202);
    assert_eq!(replay().await.unwrap().unwrap(), dispatched);
    assert_eq!(f.windows(&c).await, 2);
    assert_eq!(counts(&f, &event), serde_json::json!([[1, 1, 0]]));
}

#[tokio::test]
async fn a_core_close_wake_cannot_spend_the_retry_during_broker_retirement() {
    use orkestr_v2_contracts::{
        ExecutionWindowReconciliationActor as Actor,
        ExecutionWindowReconciliationDecision as Decision,
    };
    use orkestr_v2_store_sqlite::{OwnerPostAttempt, StrandedExecutionWindow};

    let f = fixture().await;
    let c = f.conversation("owner-post-local-retirement").await;
    let state = http_state(&f).await;
    let (_, posted) = post(&state, &c, "retry-waits-for-broker", false).await;
    let event = posted["event_id"].as_str().unwrap();
    let rows = f
        .store
        .execution_window_queue_authenticated(BROWSER, Some(&c))
        .await
        .unwrap();
    let Plan::Admit(first) = plan(&rows[0], None, now_ms(), 900_000) else {
        panic!("expected first admission")
    };
    let old = f
        .store
        .admit_execution_window_authenticated(BROWSER, &c, &first)
        .await
        .unwrap()
        .status;
    f.store
        .reconcile_execution_window_authenticated(BROWSER, &c, old.window_id, 1)
        .await
        .unwrap();
    let decision = Decision::AbandonUnaccepted;
    let actor = Actor::Owner;
    let StrandedExecutionWindow::Pending(plan) = f
        .store
        .plan_stranded_execution_window_authenticated(
            BROWSER,
            &c,
            old.window_id,
            1,
            decision,
            actor,
        )
        .await
        .unwrap()
    else {
        panic!("failed opener must have a reconciliation plan")
    };
    let controller = state.window_controller.as_ref().unwrap();
    let entry = controller.entry(&c).unwrap();
    entry.model_retiring_task().await;
    f.store
        .reconcile_stranded_execution_window_authenticated(BROWSER, &plan, decision, actor)
        .await
        .unwrap();

    controller.drain_locked(BROWSER).await;
    assert_eq!(f.windows(&c).await, 1);
    let queued = f
        .store
        .execution_window_dispatch_queue_authenticated(BROWSER)
        .await
        .unwrap();
    assert_eq!(queued.len(), 1);
    assert_eq!(queued[0].0.request_key, first.request_key);
    assert_eq!(queued[0].1, Some(OwnerPostAttempt::Retry));

    entry.finish_model_retirement().await;
    controller.queue.settled(event);
    controller.drain_locked(BROWSER).await;
    assert_eq!(f.windows(&c).await, 2);
    assert_eq!(counts(&f, event), serde_json::json!([[1, 1, 0]]));
}

#[tokio::test]
async fn a_delayed_post_wake_keeps_the_rotated_session() {
    use orkestr_v2_contracts::{InputAuthor, MessageInput};

    let f = fixture().await;
    let c = f.conversation("rotated-session").await;
    let state = http_state(&f).await;
    let controller = state.window_controller.as_ref().unwrap();
    let old = crate::browser::stored(COOKIE);
    let new = crate::browser::stored("synthetic-rotated-cookie");
    let (posted, queued) = f
        .store
        .admit_owner_post(
            &old,
            &f.owner,
            &c,
            &MessageInput {
                client_message_id: "delayed-post".into(),
                text: "Synthetic note".into(),
            },
            None,
            Some(InputAuthor::Owner),
        )
        .await
        .unwrap();
    assert!(queued);
    // Login rotates the credential while the committed post is preparing its grant.
    f.store.save_session(&new, &f.owner).await.unwrap();
    f.store.revoke_session(&old).await.unwrap();
    controller.wake_authenticated_dispatcher(&new).await;
    controller.wake_authenticated_dispatcher(&old).await;
    controller.dispatch_once().await;
    assert_eq!(
        controller.queue.credential().await.as_deref(),
        Some(new.as_str())
    );
    assert_eq!(
        counts(&f, &posted.receipt.event_id.to_string()),
        serde_json::json!([[1, 1, 0]])
    );
}

#[tokio::test]
async fn replay_cannot_revive_a_withdrawn_and_retired_owner_post() {
    let f = fixture().await;
    let c = f.conversation("owner-post-retired").await;
    let state = http_state(&f).await;
    let (_, first) = post(&state, &c, "retired-post", false).await;
    let receipt: Receipt = serde_json::from_value(first.clone()).unwrap();
    // Core permits retirement after the pending intent is withdrawn.
    f.store
        .withdraw_queued_execution_window_authenticated(
            BROWSER,
            &c,
            &format!("owner-post:{}", receipt.event_id),
            QueuedWindowWithdrawal::AdmissionRefused,
        )
        .await
        .unwrap();
    f.store
        .retire_owner_input_for_browser(
            BROWSER,
            &c,
            &receipt.message_id,
            &orkestr_v2_contracts::OwnerInputRetirementRequest {
                request_key: "retire-post".into(),
                reason: "Synthetic retirement".into(),
            },
        )
        .await
        .unwrap();
    let controller = state.window_controller.as_ref().unwrap();
    controller.dispatch_once().await;
    let (status, replay) = post(&state, &c, "retired-post", false).await;
    assert_eq!((status, replay), (200, first));
    controller.dispatch_once().await;
    assert_eq!(
        counts(&f, &receipt.event_id.to_string()),
        serde_json::json!([[0, 1, 0]])
    );
    assert!(f
        .store
        .execution_window_queue_authenticated(BROWSER, Some(&c))
        .await
        .unwrap()
        .is_empty());
}
