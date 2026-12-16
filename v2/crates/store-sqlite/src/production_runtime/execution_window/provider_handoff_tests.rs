//! Isolated native-lineage fixtures; no provider process or external transport.
use super::*;
use orkestr_v2_contracts::{ConversationProvider, ProviderHandoffRequest};
#[path = "provider_handoff_dispatch_tests.rs"]
mod dispatch_tests;
#[path = "provider_handoff_intake_tests.rs"]
mod intake_tests;
#[path = "operator_policy_successor_tests.rs"]
mod operator_successor_tests;
#[path = "operator_policy_tests.rs"]
mod operator_tests;
#[path = "provider_handoff_policy_tests.rs"]
mod policy_tests;

fn request(w: &Window) -> ProviderHandoffRequest {
    ProviderHandoffRequest {
        request_key: "synthetic:provider-handoff".into(),
        window_id: w.status.window_id,
        generation: w.status.generation,
        expected_settings_revision: 0,
        target_provider: ConversationProvider::Claude,
        model: Some("opus".into()),
        reasoning_effort: Some("high".into()),
        acknowledge_new_native_session: true,
        history_summary:
            "Synthetic prior decisions. Historical context only; no actions to replay.".into(),
    }
}

async fn retire_old(store: &Store, w: &Window) {
    store
        .retire_owner_input_for_browser(
            &w.browser_credential,
            &w.f.conversation,
            &w.old.input_message_id,
            &orkestr_v2_contracts::OwnerInputRetirementRequest {
                request_key: "synthetic:retire-old-input".into(),
                reason: "Synthetic old input must never replay".into(),
            },
        )
        .await
        .unwrap();
}

#[tokio::test]
async fn provider_handoff_database_failure_rolls_back_settings_and_binding_retirement() {
    let p = pending().await;
    let w = &p.w;
    let fresh = restart(w, true).await;
    reconcile(&fresh, w, Decision::AbandonUnaccepted, Actor::Owner)
        .await
        .unwrap();
    retire_old(&fresh, w).await;
    let before = fixtures::snapshot(&fresh).await;
    sqlx::query("CREATE TRIGGER synthetic_handoff_fail BEFORE INSERT ON conversation_provider_handoffs BEGIN SELECT RAISE(ABORT,'synthetic_handoff_failure'); END")
        .execute(&fresh.pool).await.unwrap();
    assert!(fresh
        .handoff_provider_authenticated(&w.browser_credential, &w.f.conversation, &request(w))
        .await
        .is_err());
    assert_eq!(before, fixtures::snapshot(&fresh).await);
    assert_eq!(
        count(&fresh, "SELECT count(*) FROM conversation_settings").await,
        0
    );
    assert_eq!(
        count(
            &fresh,
            "SELECT count(*) FROM conversation_provider_handoffs"
        )
        .await,
        0
    );
}

#[tokio::test]
async fn provider_handoff_concurrent_decisions_commit_one_and_settings_cannot_bypass_history() {
    let p = pending().await;
    let w = &p.w;
    let fresh = restart(w, true).await;
    reconcile(&fresh, w, Decision::AbandonUnaccepted, Actor::Owner)
        .await
        .unwrap();
    retire_old(&fresh, w).await;
    let update = orkestr_v2_contracts::ConversationSettingsUpdate {
        expected_revision: 0,
        provider: ConversationProvider::Claude,
        model: Some("opus".into()),
        reasoning_effort: Some("high".into()),
        honor_no_reply: true,
        reply_prefix: None,
        reply_footer: None,
        review_before_accepting: false,
        deep_grouping: None,
        parallel_deep: None,
        goal_footer: None,
    };
    assert!(matches!(
        fresh
            .update_conversation_settings(
                &w.browser_credential,
                &w.f.owner,
                &w.f.conversation,
                &update
            )
            .await,
        Err(crate::conversation_resources::ResourceError::Conflict(
            "provider_handoff_required"
        ))
    ));
    let first = request(w);
    let mut second = first.clone();
    second.request_key.push_str(":other");
    let (a, b) = tokio::join!(
        fresh.handoff_provider_authenticated(&w.browser_credential, &w.f.conversation, &first),
        fresh.handoff_provider_authenticated(&w.browser_credential, &w.f.conversation, &second)
    );
    assert_eq!(usize::from(a.is_ok()) + usize::from(b.is_ok()), 1);
    assert_eq!(
        count(
            &fresh,
            "SELECT count(*) FROM conversation_provider_handoffs"
        )
        .await,
        1
    );
    assert!(sqlx::query("DELETE FROM conversation_provider_handoffs")
        .execute(&fresh.pool)
        .await
        .is_err());
}

#[tokio::test]
async fn provider_handoff_is_atomic_idempotent_and_creates_only_fresh_unconfigured_bindings() {
    let p = pending().await;
    let w = &p.w;
    let fresh = restart(w, true).await;
    reconcile(&fresh, w, Decision::AbandonUnaccepted, Actor::Owner)
        .await
        .unwrap();
    retire_old(&fresh, w).await;
    let messages: Vec<(String, String)> =
        sqlx::query_as("SELECT id,text FROM messages ORDER BY id")
            .fetch_all(&fresh.pool)
            .await
            .unwrap();
    let runs = count(&fresh, "SELECT count(*) FROM production_runs").await;
    let req = request(w);
    let receipt = fresh
        .handoff_provider_authenticated(&w.browser_credential, &w.f.conversation, &req)
        .await
        .unwrap();
    assert_eq!(receipt.from_provider, ConversationProvider::Codex);
    assert_eq!(receipt.to_provider, ConversationProvider::Claude);
    assert_eq!(receipt.settings_revision, 1);
    assert_eq!(
        fresh
            .handoff_provider_authenticated(&w.browser_credential, &w.f.conversation, &req)
            .await
            .unwrap(),
        receipt
    );
    assert_eq!(
        fresh
            .provider_handoff_receipt_authenticated(
                &w.browser_credential,
                &w.f.conversation,
                &req.request_key
            )
            .await
            .unwrap(),
        Some(receipt)
    );
    let mut changed = req.clone();
    changed.history_summary.push_str("Changed");
    assert!(fresh
        .handoff_provider_authenticated(&w.browser_credential, &w.f.conversation, &changed)
        .await
        .is_err());
    assert_eq!(
        runs,
        count(&fresh, "SELECT count(*) FROM production_runs").await
    );
    assert_eq!(
        messages,
        sqlx::query_as::<_, (String, String)>("SELECT id,text FROM messages ORDER BY id")
            .fetch_all(&fresh.pool)
            .await
            .unwrap()
    );
    assert_eq!(
        count(
            &fresh,
            "SELECT count(*) FROM session_bindings WHERE state!='retired'"
        )
        .await,
        0
    );
    assert!(fresh
        .execution_window_failed_first_open_authenticated(&w.browser_credential, &w.f.conversation)
        .await
        .unwrap());
    let mut config = fixtures::config(ProductionTakeover::First);
    config.provider = ProviderKind::Claude;
    let initial = fresh
        .rebootstrap_execution_window_authenticated(
            &w.browser_credential,
            &w.f.conversation,
            config,
        )
        .await
        .unwrap();
    assert_eq!(initial.binding().provider_kind, ProviderKind::Unconfigured);
    assert!(initial.binding().native_session_id.is_none());
    assert_ne!(initial.binding().session_id, p.deep.binding.session_id);
    assert_eq!(
        count(&fresh, "SELECT count(*) FROM conversation_handoff_sessions").await,
        2
    );
    assert_eq!(
        count(
            &fresh,
            "SELECT count(*) FROM conversation_handoff_context_delivery"
        )
        .await,
        0
    );
    assert_eq!(
        runs,
        count(&fresh, "SELECT count(*) FROM production_runs").await
    );
}

#[tokio::test]
async fn provider_handoff_refuses_active_stale_foreign_and_queued_input() {
    let p = pending().await;
    let w = &p.w;
    let req = request(w);
    assert!(w
        .f
        .store
        .handoff_provider_authenticated(&w.browser_credential, &w.f.conversation, &req)
        .await
        .is_err());
    let fresh = restart(w, true).await;
    reconcile(&fresh, w, Decision::AbandonUnaccepted, Actor::Owner)
        .await
        .unwrap();
    retire_old(&fresh, w).await;
    for variant in 0..5 {
        let mut altered = req.clone();
        match variant {
            0 => altered.generation += 1,
            1 => altered.expected_settings_revision += 1,
            2 => altered.acknowledge_new_native_session = false,
            3 => altered.model = Some("fable".into()),
            _ => altered.window_id = Uuid::new_v4(),
        }
        assert!(fresh
            .handoff_provider_authenticated(&w.browser_credential, &w.f.conversation, &altered)
            .await
            .is_err());
    }
    assert!(fresh
        .handoff_provider_authenticated("foreign-browser", &w.f.conversation, &req)
        .await
        .is_err());
    assert!(
        matches!(
            fresh
                .handoff_provider_authenticated(&w.f.token, &w.f.conversation, &req)
                .await,
            Err(RuntimeStoreError::Unauthorized)
        ),
        "a machine credential of the same owner is not a browser decision"
    );
    let _queued = input(&w.f, "synthetic-new-queued-input").await;
    assert!(fresh
        .handoff_provider_authenticated(&w.browser_credential, &w.f.conversation, &req)
        .await
        .is_err());
    assert_eq!(
        count(
            &fresh,
            "SELECT count(*) FROM conversation_provider_handoffs"
        )
        .await,
        0
    );
}
