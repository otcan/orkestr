use super::*;
use crate::window_runtime::{closed_idle_process_tests::retirement, HandoffError};
use orkestr_v2_application::runtime::NativeSessionConfirmation;
use orkestr_v2_contracts::{ConversationProvider, ProviderHandoffRequest};

#[tokio::test]
async fn codex_refresh_ignores_routing_to_unconfigured_claude() {
    qualified(async {
        let f = fixture().await;
        let conversation = f.conversation("policy-refresh").await;
        let owner_browser = "browser:synthetic-policy-refresh";
        f.store.save_session(owner_browser, &f.owner).await.unwrap();
        let mut controller = f.controller(8);
        controller.config.provider_routing = Some(away_from_codex(true));
        let scope =
            crate::window_runtime::controller::selected_config(&controller.config, &conversation)
                .unwrap();
        let initial = f
            .store
            .bootstrap_execution_window_authenticated(
                BROWSER,
                &conversation,
                ProductionSupervisorConfig {
                    provider: ProviderKind::Codex,
                    namespace: scope.namespace,
                    supervisor_key: scope.supervisor_key,
                    takeover: ProductionTakeover::First,
                },
            )
            .await
            .unwrap();
        let opening = f.request(&conversation, "policy-refresh-opening").await;
        let window = f
            .store
            .admit_execution_window_capped_authenticated(BROWSER, &conversation, &opening, 8)
            .await
            .unwrap()
            .status;
        let cap = initial
            .store()
            .issue_execution_window_credential(
                initial.credential(),
                window.window_id,
                window.generation,
                "seed-boot",
                window.expires_at_ms,
                &"a".repeat(64),
            )
            .await
            .unwrap();
        let bound = initial
            .store()
            .bind_execution_window(initial.credential(), &cap)
            .await
            .unwrap();
        let binding = initial.binding();
        let metadata = bound.authorize_session_metadata(binding).await.unwrap();
        let ready = bound
            .confirm_metadata_session(
                metadata,
                NativeSessionConfirmation {
                    session_id: binding.session_id.clone(),
                    expected_generation: binding.generation,
                    native_session_id: "synthetic-policy-refresh-native".into(),
                    protocol_version: "codex-rpc-1".into(),
                    source_event_key: "synthetic-policy-refresh-ready".into(),
                },
            )
            .await
            .unwrap();
        bound
            .activate_execution_window(
                cap.credential(),
                window.window_id,
                window.generation,
                "seed-boot",
            )
            .await
            .unwrap();
        retirement::close(
            &bound,
            &f.store,
            BROWSER,
            &f.owner,
            &conversation,
            ready.binding(),
            cap.credential(),
            &window,
        )
        .await;

        let request = ProviderHandoffRequest {
            request_key: "synthetic-policy-refresh".into(),
            window_id: window.window_id,
            generation: window.generation,
            expected_settings_revision: 0,
            target_provider: ConversationProvider::Codex,
            model: None,
            reasoning_effort: None,
            acknowledge_new_native_session: true,
            history_summary: "Synthetic historical context".into(),
        };
        controller.config.claude = Some(synthetic_claude());
        assert!(matches!(
            controller
                .handoff_provider(owner_browser, &conversation, &request)
                .await,
            Err(HandoffError::OperatorPolicy)
        ));

        controller.config.claude = None;
        let result = controller
            .handoff_provider(owner_browser, &conversation, &request)
            .await;
        assert!(matches!(
            result,
            Ok(receipt) if receipt.from_provider == ConversationProvider::Codex
                && receipt.to_provider == ConversationProvider::Codex
                && receipt.provider_generation == 1
        ));
        controller.queue.close().await;
    })
    .await;
}
