use super::*;
use crate::window_runtime::{controller::TEST_MANAGER_RELEASED, HandoffError, NativeResetError};
use orkestr_v2_contracts::{
    ClaudeNativeResetReceipt, ClaudeNativeResetRequest, ConversationProvider,
    ProviderHandoffReceipt, ProviderHandoffRequest,
};
use sha2::{Digest, Sha256};

const OWNER_BROWSER: &str = "browser:synthetic-native-attach";

async fn closed_window(f: &Fixture, chat: &ConversationId) -> ProviderHandoffRequest {
    f.store.save_session(OWNER_BROWSER, &f.owner).await.unwrap();
    let window = f.occupy(chat, "continuity").await;
    sql(
        f,
        "UPDATE execution_windows SET state='closed' WHERE id=?",
        serde_json::json!([window.window_id]),
    );
    ProviderHandoffRequest {
        request_key: "synthetic-handoff".into(),
        window_id: window.window_id,
        generation: window.generation,
        expected_settings_revision: 0,
        target_provider: ConversationProvider::Claude,
        model: None,
        reasoning_effort: None,
        acknowledge_new_native_session: true,
        history_summary: "Synthetic historical context".into(),
    }
}

#[tokio::test]
async fn a_hold_allows_only_the_authenticated_exact_reset_replay() {
    let f = fixture().await;
    let chat = f.conversation("reset-replay").await;
    let window = closed_window(&f, &chat).await;
    let mut request = ClaudeNativeResetRequest {
        request_key: "synthetic-reset".into(),
        window_id: window.window_id,
        generation: window.generation,
        acknowledge_native_history_loss: true,
    };
    let receipt = ClaudeNativeResetReceipt {
        reset_id: Uuid::new_v4(),
        conversation_id: chat.clone(),
        window_id: request.window_id,
        generation: request.generation,
        reset_at_ms: 1,
    };
    sql(
        &f,
        "INSERT INTO conversation_native_resets VALUES(?,?,?,?,?,?,?,?,?)",
        serde_json::json!([
            receipt.reset_id,
            f.owner,
            chat,
            request.request_key,
            format!(
                "{:x}",
                Sha256::digest(serde_json::to_vec(&request).unwrap())
            ),
            request.window_id,
            request.generation,
            receipt.reset_at_ms,
            serde_json::to_string(&receipt).unwrap()
        ]),
    );
    let holds = Holds::new();
    holds.hold(&chat);
    let controller = held(&f, &holds, 8);
    assert!(matches!(
        controller.reset_claude_native(OWNER_BROWSER, &chat, &request).await,
        Ok(replay) if replay == receipt
    ));
    request.generation += 1;
    assert!(matches!(
        controller
            .reset_claude_native(OWNER_BROWSER, &chat, &request)
            .await,
        Err(NativeResetError::Refused)
    ));
    request.request_key.push_str("-new");
    assert!(matches!(
        controller
            .reset_claude_native(OWNER_BROWSER, &chat, &request)
            .await,
        Err(NativeResetError::AttachHeld)
    ));
    controller.queue.close().await;
}

#[tokio::test]
async fn a_hold_appearing_at_manager_release_fences_handoff_and_reset() {
    let f = fixture().await;
    let chat = f.conversation("continuity-hold").await;
    let request = closed_window(&f, &chat).await;
    let reset = ClaudeNativeResetRequest {
        request_key: "synthetic-reset".into(),
        window_id: request.window_id,
        generation: request.generation,
        acknowledge_native_history_loss: true,
    };
    let holds = Arc::new(Holds::new());
    let controller = held(&f, &holds, 8);
    let on_release = {
        let holds = holds.clone();
        let chat = chat.clone();
        Box::new(move || {
            holds.hold(&chat);
            true
        })
    };
    TEST_MANAGER_RELEASED
        .scope(on_release, async {
            assert!(matches!(
                controller
                    .handoff_provider(OWNER_BROWSER, &chat, &request)
                    .await,
                Err(HandoffError::AttachHeld)
            ));
            holds.release(&chat);
            assert!(matches!(
                controller
                    .reset_claude_native(OWNER_BROWSER, &chat, &reset)
                    .await,
                Err(NativeResetError::AttachHeld)
            ));
        })
        .await;
    controller.queue.close().await;
}

#[tokio::test]
async fn a_hold_allows_only_the_authenticated_exact_handoff_replay() {
    let f = fixture().await;
    let chat = f.conversation("continuity-replay").await;
    let mut request = closed_window(&f, &chat).await;
    let receipt = ProviderHandoffReceipt {
        handoff_id: Uuid::new_v4(),
        conversation_id: chat.clone(),
        window_id: request.window_id,
        generation: request.generation,
        from_provider: ConversationProvider::Codex,
        to_provider: request.target_provider,
        settings_revision: 1,
        provider_generation: 1,
        history_sha256: format!("{:x}", Sha256::digest(request.history_summary.as_bytes())),
        created_at_ms: 1,
    };
    // Seed an existing immutable audit row. It needs no current manager.
    sql(
        &f,
        "INSERT INTO conversation_provider_handoffs VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?,?,?)",
        serde_json::json!([
            receipt.handoff_id,
            f.owner,
            chat,
            request.request_key,
            format!(
                "{:x}",
                Sha256::digest(serde_json::to_vec(&request).unwrap())
            ),
            request.window_id,
            request.generation,
            receipt.from_provider,
            receipt.to_provider,
            receipt.settings_revision,
            receipt.provider_generation,
            request.history_summary,
            receipt.history_sha256,
            receipt.created_at_ms,
            serde_json::to_string(&receipt).unwrap()
        ]),
    );
    let holds = Holds::new();
    holds.hold(&chat);
    let controller = held(&f, &holds, 8);
    assert!(matches!(
        controller.handoff_provider(OWNER_BROWSER, &chat, &request).await,
        Ok(replay) if replay == receipt
    ));
    assert!(matches!(
        controller.handoff_provider(BROWSER, &chat, &request).await,
        Err(HandoffError::Refused)
    ));
    request.history_summary.push_str(" changed");
    assert!(matches!(
        controller
            .handoff_provider(OWNER_BROWSER, &chat, &request)
            .await,
        Err(HandoffError::Refused)
    ));
    request.request_key.push_str("-new");
    assert!(matches!(
        controller
            .handoff_provider(OWNER_BROWSER, &chat, &request)
            .await,
        Err(HandoffError::AttachHeld)
    ));
    controller.queue.close().await;
}
