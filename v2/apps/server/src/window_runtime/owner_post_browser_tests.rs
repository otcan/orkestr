use super::*;

#[tokio::test]
async fn cold_controller_dispatches_an_acknowledged_post_without_a_session() {
    let f = fixture().await;
    let automatic = f.conversation("automatic-after-restart").await;
    let explicit = f.conversation("explicit-after-restart").await;
    let state = http_state(&f).await;
    let (status, receipt) = post(&state, &automatic, "restart-post").await;
    assert_eq!(status, 202);
    assert_eq!(receipt["window_queued"], true);
    let request = f.request(&explicit, "legacy-intent").await;
    f.store
        .enqueue_execution_window_authenticated(BROWSER, &explicit, &request)
        .await
        .unwrap();
    drop(state);
    f.store
        .revoke_session(&crate::browser::stored(COOKIE))
        .await
        .unwrap();
    let controller = f.controller(8);
    assert!(controller.queue.credential().await.is_none());
    assert_eq!(
        f.store
            .authenticate(&controller.dispatch_credential)
            .await
            .unwrap(),
        None
    );
    assert_eq!(
        controller
            .store
            .authenticate(&controller.dispatch_credential)
            .await
            .unwrap(),
        None
    );
    assert!(matches!(
        controller
            .store
            .admit_execution_window_authenticated(
                &controller.dispatch_credential,
                &explicit,
                &request
            )
            .await,
        Err(RuntimeStoreError::Fenced)
    ));
    controller.dispatch_once().await;
    assert_eq!(
        counts(&f, receipt["event_id"].as_str().unwrap()),
        serde_json::json!([[1, 1, 0]])
    );
    assert_eq!(f.windows(&explicit).await, 0);
    assert!(controller.queue.credential().await.is_none());
}

#[tokio::test]
async fn older_browser_posts_keep_their_explicit_window_path_after_upgrade() {
    let f = fixture().await;
    let c = f.conversation("mixed-browser-versions").await;
    let state = http_state(&f).await;
    let key = "older-bundle";
    let (status, legacy) = browser_post(&state, &c, key, false).await;
    assert_eq!(status, 202);
    assert!(legacy.get("window_queued").is_none());
    // An uncertain POST retried by a reloaded tab keeps the original mode.
    assert_eq!(post(&state, &c, key).await, (200, legacy.clone()));
    let receipt: Receipt = serde_json::from_value(legacy).unwrap();
    let request = ExecutionWindowRequest {
        request_key: "legacy-explicit-window".into(),
        input_message_id: receipt.message_id,
        input_event_id: receipt.event_id,
        input_request_key: key.into(),
        expected_generation: 0,
        window_id: None,
        predecessor_window_id: None,
    };
    let admitted = f
        .store
        .admit_execution_window_authenticated(BROWSER, &c, &request)
        .await
        .unwrap();
    assert!(!admitted.duplicate);
    assert!(
        f.store
            .admit_execution_window_authenticated(BROWSER, &c, &request)
            .await
            .unwrap()
            .duplicate
    );
    assert_eq!(
        counts(&f, &request.input_event_id.to_string()),
        serde_json::json!([[1, 0, 0]])
    );
}

#[tokio::test]
async fn a_blocked_conversation_cannot_spend_another_conversations_intake_capacity() {
    let f = fixture().await;
    let blocked = f.conversation("blocked-browser-posts").await;
    let idle = f.conversation("idle-browser-posts").await;
    let old = f.occupy(&blocked, "stalled").await;
    f.store
        .reconcile_execution_window_authenticated(BROWSER, &blocked, old.window_id, old.generation)
        .await
        .unwrap();
    let state = http_state(&f).await;
    let mut first = None;
    for n in 0..16 {
        let (code, receipt) = post(&state, &blocked, &format!("blocked-{n}")).await;
        assert_eq!(code, 202);
        assert_eq!(receipt["window_queued"], true);
        if n == 0 {
            first = Some(receipt);
        }
    }
    let (status, refused) = post(&state, &blocked, "overflow").await;
    assert_eq!(status, 429);
    assert_eq!(refused["code"], "window_queue_full");
    assert_eq!(refused["retryable"], true);
    assert!(refused.get("message_id").is_none());
    assert_eq!(
        sql(
            &f,
            "SELECT count(*) FROM messages WHERE conversation_id=? AND request_key='overflow'",
            serde_json::json!([blocked.to_string()])
        ),
        serde_json::json!([[0]])
    );
    assert_eq!(
        post(&state, &blocked, "blocked-0").await,
        (200, first.unwrap())
    );

    let (status, other) = post(&state, &idle, "idle-input").await;
    assert_eq!(status, 202);
    assert_eq!(other["window_queued"], true);
    state
        .window_controller
        .as_ref()
        .unwrap()
        .dispatch_once()
        .await;
    assert_eq!(
        counts(&f, other["event_id"].as_str().unwrap()),
        serde_json::json!([[1, 1, 0]])
    );
    assert_eq!(
        f.store
            .execution_window_queue_authenticated(BROWSER, Some(&blocked))
            .await
            .unwrap()
            .len(),
        16
    );
}
