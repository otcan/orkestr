use super::*;
use orkestr_v2_contracts::{MessageRequest, Receipt};

async fn post(
    state: &crate::AppState,
    conversation: &ConversationId,
    key: &str,
) -> (u16, serde_json::Value) {
    let headers = post_headers();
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
    let (status, first) = post(&state, &c, "owner-post").await;
    assert_eq!(status, 202);
    assert_eq!(first["window_queued"], true);
    let event = first["event_id"].as_str().unwrap().to_owned();
    assert_eq!(counts(&f, &event), serde_json::json!([[0, 1, 0]]));
    let controller = state.window_controller.as_ref().unwrap();
    controller.dispatch_once().await;
    // The test has no manager. It verifies the durable Core admission.
    assert_eq!(counts(&f, &event), serde_json::json!([[1, 1, 0]]));
    let (status, replay) = post(&state, &c, "owner-post").await;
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
async fn an_automatic_post_cannot_join_or_be_admitted_under_another_key() {
    let f = fixture().await;
    let c = f.conversation("owner-post-active-window").await;
    let old = f.occupy(&c, "older").await;
    sql(
        &f,
        "UPDATE execution_windows SET state='active' WHERE id=?",
        serde_json::json!([old.window_id.to_string()]),
    );
    let state = http_state(&f).await;
    let (_, posted) = post(&state, &c, "new-owner-post").await;
    let receipt: Receipt = serde_json::from_value(posted).unwrap();
    let mut join = ExecutionWindowRequest {
        request_key: format!("owner-post:{}", receipt.event_id),
        input_message_id: receipt.message_id,
        input_event_id: receipt.event_id,
        input_request_key: "new-owner-post".into(),
        expected_generation: old.generation,
        window_id: Some(old.window_id),
        predecessor_window_id: None,
    };
    let controller = state.window_controller.as_ref().unwrap();
    controller.drain_locked(BROWSER).await;
    assert_eq!(
        counts(&f, &join.input_event_id.to_string()),
        serde_json::json!([[0, 1, 0]])
    );
    assert!(matches!(
        f.store
            .admit_execution_window_authenticated(BROWSER, &c, &join)
            .await,
        Err(RuntimeStoreError::Fenced)
    ));
    sql(
        &f,
        "UPDATE execution_windows SET state='closed' WHERE id=?",
        serde_json::json!([old.window_id.to_string()]),
    );
    join.request_key = "another-key".into();
    join.window_id = None;
    join.predecessor_window_id = Some(old.window_id);
    assert_eq!(call(&state, &c, join).await.status(), 409);
    assert_eq!(f.windows(&c).await, 1);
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
    let (_, first) = post(&state, &c, "retired-post").await;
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
    let (status, replay) = post(&state, &c, "retired-post").await;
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
