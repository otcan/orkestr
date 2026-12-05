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
    controller.queue.remember(BROWSER);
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
async fn posts_during_a_window_can_dispatch_past_its_successor() {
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
    let (_, explicit) = post(&state, &c, "legacy-explicit", true).await;
    assert_eq!(automatic["window_queued"], true);
    assert!(explicit.get("window_queued").is_none());
    let explicit: Receipt = serde_json::from_value(explicit).unwrap();
    let request = ExecutionWindowRequest {
        request_key: "legacy-frozen-intent".into(),
        input_message_id: explicit.message_id,
        input_event_id: explicit.event_id,
        input_request_key: "legacy-explicit".into(),
        expected_generation: old.generation,
        window_id: Some(old.window_id),
        predecessor_window_id: None,
    };

    let rows = f
        .store
        .execution_window_queue_authenticated(BROWSER, Some(&c))
        .await
        .unwrap();
    assert_eq!(rows.len(), 1);
    let Plan::Admit(stale_join) = plan(
        &rows[0],
        Some(&ExecutionWindowStatus {
            state: ExecutionWindowState::Active,
            ..old.clone()
        }),
        now_ms(),
        900_000,
    ) else {
        panic!("live window should allow planning a join")
    };
    assert_eq!(stale_join.window_id, Some(old.window_id));
    expire(&f, &old.window_id.to_string());
    assert!(matches!(
        f.store
            .inspect_execution_window_request_authenticated(BROWSER, &c, &stale_join)
            .await,
        Err(RuntimeStoreError::Fenced)
    ));
    f.store
        .check_execution_window_source_authenticated(BROWSER, &c, &stale_join)
        .await
        .unwrap();
    let mut new = f.request(&c, "another-opener").await;
    new.expected_generation = old.generation;
    new.predecessor_window_id = Some(old.window_id);
    let successor = f
        .store
        .admit_execution_window_capped_authenticated(BROWSER, &c, &new, 8)
        .await
        .unwrap()
        .status;
    for _ in 0..2 {
        assert_eq!(call(&state, &c, request.clone()).await.status(), 202);
    }
    let rows = f
        .store
        .execution_window_queue_authenticated(BROWSER, Some(&c))
        .await
        .unwrap();
    assert_eq!(rows.len(), 2);
    assert_eq!(
        rows[0].input_event_id.to_string(),
        automatic["event_id"].as_str().unwrap()
    );
    assert_eq!(
        (rows[1].input_event_id.clone(), &rows[1].request_key),
        (request.input_event_id, &request.request_key)
    );
    let mut latest = successor;
    for row in rows {
        expire(&f, &latest.window_id.to_string());
        latest.state = ExecutionWindowState::Closed;
        let Plan::Admit(next) = plan(&row, Some(&latest), now_ms(), 900_000) else {
            panic!("queued post must target the latest closed window")
        };
        let admitted = f
            .store
            .admit_execution_window_capped_authenticated(BROWSER, &c, &next, 8)
            .await
            .unwrap();
        assert_eq!(admitted.status.generation, latest.generation + 1);
        assert_eq!(
            admitted.status.predecessor_window_id,
            Some(latest.window_id)
        );
        assert_eq!(admitted.input_event_id, row.input_event_id);
        assert_eq!(admitted.request_key, row.request_key);
        latest = admitted.status;
    }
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
