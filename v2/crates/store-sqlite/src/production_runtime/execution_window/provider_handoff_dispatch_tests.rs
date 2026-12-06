//! Synthetic dispatch on fresh provider lineage, including interrupted bootstrap.
use super::*;

#[tokio::test]
async fn provider_handoff_context_reaches_each_fresh_role_once_and_never_replays_an_old_input() {
    dispatch_after_handoff(false).await;
}

#[tokio::test]
async fn policy_supersedes_unused_claude_handoff_and_dispatches_the_same_input_once() {
    dispatch_after_handoff(true).await;
}

async fn dispatch_after_handoff(policy_supersedes: bool) {
    let p = pending().await;
    let old = &p.w;
    let fresh = restart(old, true).await;
    reconcile(&fresh, old, Decision::AbandonUnaccepted, Actor::Owner)
        .await
        .unwrap();
    retire_old(&fresh, old).await;
    let mut req = request(old);
    req.target_provider = ConversationProvider::Codex;
    req.expected_settings_revision = 1;
    req.model = Some("gpt-6.1-sol".into());
    let mut next;
    let cut = if policy_supersedes {
        let first = request(old);
        let receipt = fresh
            .handoff_provider_authenticated(&old.browser_credential, &old.f.conversation, &first)
            .await
            .unwrap();
        assert_eq!(receipt.to_provider, ConversationProvider::Claude);
        assert_eq!(receipt.provider_generation, 1);
        req.request_key.push_str(":policy");
        next = input(&old.f, "synthetic-domain-excluded").await;
        next.expected_generation = old.status.generation;
        next.predecessor_window_id = Some(old.status.window_id);
        fresh
            .enqueue_execution_window_authenticated(
                &old.browser_credential,
                &old.f.conversation,
                &next,
            )
            .await
            .unwrap();
        let proof = crate::OperatorProviderPolicy {
            source_message_id: next.input_message_id.clone(),
            policy_sha256: "b".repeat(64),
            source_commit: "c".repeat(40),
            rule_ids: vec!["synthetic-claude-exclusion".into()],
        };
        let (second, superseded) = fresh
            .handoff_provider_for_operator_policy(
                &old.browser_credential,
                &old.f.conversation,
                &req,
                &proof,
            )
            .await
            .unwrap();
        assert!(superseded.is_empty());
        assert_eq!(second.from_provider, ConversationProvider::Claude);
        assert_eq!(second.to_provider, ConversationProvider::Codex);
        assert_eq!(second.provider_generation, 2);
        assert_eq!(second.generation, old.status.generation + 1);
        assert_ne!(second.window_id, receipt.window_id);
        assert_eq!(
            fresh
                .handoff_provider_for_operator_policy(
                    &old.browser_credential,
                    &old.f.conversation,
                    &req,
                    &proof,
                )
                .await
                .unwrap(),
            (second.clone(), Vec::new()),
        );
        assert_eq!(
            fresh
                .provider_handoff_receipt_authenticated(
                    &old.browser_credential,
                    &old.f.conversation,
                    &first.request_key,
                )
                .await
                .unwrap(),
            Some(receipt),
        );
        let physical = fresh
            .execution_window_handoff_custody_authenticated(
                &old.browser_credential,
                &old.f.conversation,
                second.window_id,
            )
            .await
            .unwrap();
        assert_eq!(physical.window_id, old.status.window_id);
        assert!(fresh
            .execution_window_provider_handoff_pending_authenticated(
                &old.browser_credential,
                &old.f.conversation,
            )
            .await
            .unwrap());
        second
    } else {
        super::native_reset_tests::select_claude(&fresh, old).await;
        let receipt = fresh
            .handoff_provider_authenticated(&old.browser_credential, &old.f.conversation, &req)
            .await
            .unwrap();
        next = input(&old.f, "synthetic-new-after-handoff").await;
        receipt
    };
    let abandoned = if policy_supersedes {
        let abandoned = fresh
            .rebootstrap_execution_window_authenticated(
                &old.browser_credential,
                &old.f.conversation,
                fixtures::config(ProductionTakeover::First),
            )
            .await
            .unwrap();
        assert!(matches!(
            fresh
                .rebootstrap_execution_window_authenticated(
                    &old.browser_credential,
                    &old.f.conversation,
                    fixtures::config(ProductionTakeover::First),
                )
                .await,
            Err(RuntimeStoreError::Busy)
        ));
        let context = abandoned.store().context().unwrap();
        sqlx::query("UPDATE production_supervisors SET lease_deadline_ms=1 WHERE context_id=? AND incarnation_id=?")
            .bind(&context.id).bind(&context.incarnation)
            .execute(&fresh.pool).await.unwrap();
        Some(abandoned)
    } else {
        None
    };
    let fresh = Store::open(&old.f.root.join("core.sqlite3")).await.unwrap();
    let initial = fresh
        .rebootstrap_execution_window_authenticated(
            &old.browser_credential,
            &old.f.conversation,
            fixtures::config(ProductionTakeover::First),
        )
        .await
        .unwrap();
    next.expected_generation = cut.generation;
    next.predecessor_window_id = Some(cut.window_id);
    let admitted = fresh
        .admit_execution_window_authenticated(&old.browser_credential, &old.f.conversation, &next)
        .await
        .unwrap();
    if let Some(abandoned) = abandoned {
        assert_ne!(abandoned.binding().session_id, initial.binding().session_id);
        assert!(matches!(
            abandoned
                .store()
                .issue_execution_window_credential(
                    abandoned.credential(),
                    admitted.status.window_id,
                    admitted.status.generation,
                    "synthetic-handoff-boot",
                    admitted.status.expires_at_ms,
                    &"e".repeat(64),
                )
                .await,
            Err(RuntimeStoreError::Fenced)
        ));
    }
    let grant = initial
        .store()
        .issue_execution_window_credential(
            initial.credential(),
            admitted.status.window_id,
            admitted.status.generation,
            "synthetic-handoff-boot",
            admitted.status.expires_at_ms,
            &"e".repeat(64),
        )
        .await
        .unwrap();
    let bound = initial
        .store()
        .bind_execution_window(initial.credential(), &grant)
        .await
        .unwrap();
    let mut roles = bound
        .ensure_role_bindings(&old.f.owner, &old.f.conversation)
        .await
        .unwrap();
    let metadata = bound.authorize_session_metadata(&roles.deep).await.unwrap();
    roles.deep = bound
        .confirm_metadata_session(
            metadata,
            NativeSessionConfirmation {
                session_id: roles.deep.session_id.clone(),
                expected_generation: roles.deep.generation,
                native_session_id: "synthetic-handoff-deep".into(),
                protocol_version: "codex-rpc-1".into(),
                source_event_key: "synthetic-handoff-ready".into(),
            },
        )
        .await
        .unwrap()
        .binding()
        .clone();
    let f = fixtures::Case {
        store: fresh.clone(),
        handle: initial.store().clone(),
        root: old.f.root.clone(),
        owner: old.f.owner.clone(),
        conversation: old.f.conversation.clone(),
        token: initial.credential().into(),
    };
    let mut w = Window {
        f,
        browser_credential: old.browser_credential.clone(),
        bound,
        credential: grant,
        status: admitted.status,
        roles,
        old: old.old.clone(),
        source: next,
    };
    w.roles.fast = w.ready_fast_named("synthetic-handoff-fast").await;
    w.bound
        .activate_execution_window(
            w.credential.credential(),
            w.status.window_id,
            w.status.generation,
            "synthetic-handoff-boot",
        )
        .await
        .unwrap();
    let claim = w
        .bound
        .claim_next(
            &w.f.owner,
            &w.f.conversation,
            &w.roles.deep.session_id,
            Duration::from_secs(30),
        )
        .await
        .unwrap()
        .unwrap();
    assert_eq!(claim.message_id, w.source.input_message_id);
    let admission = w
        .bound
        .admit_run(
            &claim,
            &w.roles.deep.session_id,
            w.roles.deep.generation,
            "synthetic-handoff-deep-turn",
        )
        .await
        .unwrap();
    let deep = w.consume(&admission).await;
    if policy_supersedes {
        assert!(deep.text().contains("a standing operator provider policy"));
        assert_eq!(deep.provider().binding.provider_kind, ProviderKind::Codex);
        let deep_runs: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM production_runs WHERE message_id=? AND role='deep'",
        )
        .bind(w.source.input_message_id.to_string())
        .fetch_one(&fresh.pool)
        .await
        .unwrap();
        assert_eq!(deep_runs, 1);
        assert!(w
            .bound
            .claim_next(
                &w.f.owner,
                &w.f.conversation,
                &w.roles.deep.session_id,
                Duration::from_secs(30),
            )
            .await
            .unwrap()
            .is_none());
    }
    assert!(deep.text().contains(&req.history_summary));
    assert!(deep.text().contains("Current input:"));
    let fast = w
        .bound
        .admit_fast(
            w.credential.credential(),
            &FastAdmissionInput {
                source_message_id: w.source.input_message_id.clone(),
                source_event_id: w.source.input_event_id.clone(),
                fast_binding_id: w.roles.fast.session_id.clone(),
                expected_binding_generation: w.roles.fast.generation,
                request_key: "synthetic-handoff-fast-turn".into(),
            },
        )
        .await
        .unwrap();
    let fast = w.consume(&fast).await;
    assert!(fast.text().contains(&req.history_summary));
    assert_eq!(
        count(
            &fresh,
            "SELECT count(*) FROM conversation_handoff_context_delivery"
        )
        .await,
        2
    );
    // The exact first envelopes and once markers survive a Store restart.
    let reopened = Store::open(&old.f.root.join("core.sqlite3")).await.unwrap();
    let envelopes: Vec<String> = sqlx::query_scalar(
        "SELECT turn_text FROM conversation_handoff_context_delivery ORDER BY session_id",
    )
    .fetch_all(&reopened.pool)
    .await
    .unwrap();
    assert_eq!(envelopes.len(), 2);
    assert!(envelopes.iter().any(|text| text == deep.text()));
    assert!(envelopes.iter().any(|text| text == fast.text()));
    let mut tx = reopened.pool.begin().await.unwrap();
    let later = crate::production_runtime::execution_window::handoff_context::attach(
        &mut tx,
        deep.provider(),
        "Second new input".into(),
    )
    .await
    .unwrap();
    assert_eq!(later, "Second new input");
    tx.commit().await.unwrap();
    let old_state: String =
        sqlx::query_scalar("SELECT state FROM reasoning_inbox WHERE message_id=?")
            .bind(old.old.input_message_id.to_string())
            .fetch_one(&fresh.pool)
            .await
            .unwrap();
    assert_eq!(old_state, "retired");
}
