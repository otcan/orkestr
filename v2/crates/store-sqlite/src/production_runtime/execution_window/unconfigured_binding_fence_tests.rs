//! Native continuity guards for handoff and reset, including unconfigured and lost Fast.
use super::*;
use orkestr_v2_contracts::{
    ClaudeNativeResetRequest, ConversationProvider, ProviderHandoffRequest, SessionId,
};

/// Replace the conversation's Fast binding with one that never got a native
/// session, in `state`.
async fn unconfigured_fast(store: &Store, w: &Window, state: &str) {
    sqlx::query(
        "UPDATE session_bindings SET state='retired' WHERE role='fast' AND state!='retired'",
    )
    .execute(&store.pool)
    .await
    .unwrap();
    sqlx::query("INSERT INTO session_bindings(id,owner_id,conversation_id,role,state) VALUES(?,?,?,'fast',?)")
        .bind(Uuid::new_v4().to_string())
        .bind(w.f.owner.to_string())
        .bind(w.f.conversation.to_string())
        .bind(state)
        .execute(&store.pool)
        .await
        .unwrap();
}

async fn set_binding_state(store: &Store, session: &SessionId, state: &str) {
    let changed = sqlx::query(
        "UPDATE session_bindings SET state=? WHERE id=? AND native_session_id IS NOT NULL",
    )
    .bind(state)
    .bind(session.to_string())
    .execute(&store.pool)
    .await
    .unwrap()
    .rows_affected();
    assert_eq!(changed, 1, "the fixture has a native binding");
}

fn reset(w: &Window) -> ClaudeNativeResetRequest {
    ClaudeNativeResetRequest {
        request_key: "reset-beside-unconfigured-fast".into(),
        window_id: w.status.window_id,
        generation: 1,
        acknowledge_native_history_loss: true,
    }
}

fn handoff(w: &Window) -> ProviderHandoffRequest {
    ProviderHandoffRequest {
        request_key: "synthetic:handoff-beside-unconfigured-fast".into(),
        window_id: w.status.window_id,
        generation: w.status.generation,
        expected_settings_revision: 0,
        target_provider: ConversationProvider::Claude,
        model: Some("opus".into()),
        reasoning_effort: Some("high".into()),
        acknowledge_new_native_session: true,
        history_summary: "Synthetic prior decisions; no actions to replay.".into(),
    }
}

/// The window closed and its proposals abandoned: what a reset or handoff
/// needs, apart from the binding fence under test.
async fn closed(w: &Window) -> Store {
    let fresh = restart(w, true).await;
    reconcile(&fresh, w, Decision::AbandonUnaccepted, Actor::Owner)
        .await
        .unwrap();
    fresh
}

#[tokio::test]
async fn a_never_configured_fast_binding_does_not_fence_a_claude_native_reset() {
    let p = pending().await;
    let w = &p.w;
    let fresh = closed(w).await;
    super::native_reset_tests::select_claude(&fresh, w).await;
    unconfigured_fast(&fresh, w, "starting").await;
    fresh
        .reset_claude_native_authenticated(&w.browser_credential, &w.f.conversation, &reset(w))
        .await
        .unwrap();
    // The reset retired it with every other role binding.
    assert_eq!(
        count(
            &fresh,
            "SELECT count(*) FROM session_bindings WHERE state!='retired'"
        )
        .await,
        0
    );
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
async fn a_lost_binding_without_a_native_session_does_not_fence_a_provider_handoff() {
    let p = pending().await;
    let w = &p.w;
    let fresh = closed(w).await;
    retire_old(&fresh, w).await;
    unconfigured_fast(&fresh, w, "lost").await;
    fresh
        .handoff_provider_authenticated(&w.browser_credential, &w.f.conversation, &handoff(w))
        .await
        .unwrap();
}

#[tokio::test]
async fn lost_native_fast_allows_same_provider_handoff_and_fresh_deep_bootstrap() {
    let p = pending().await;
    let w = &p.w;
    let fresh = closed(w).await;
    retire_old(&fresh, w).await;
    let fast = &p.fast.binding;
    set_binding_state(&fresh, &fast.session_id, "lost").await;
    let request = ProviderHandoffRequest {
        target_provider: ConversationProvider::Codex,
        model: None,
        reasoning_effort: None,
        ..handoff(w)
    };
    let receipt = fresh
        .handoff_provider_authenticated(&w.browser_credential, &w.f.conversation, &request)
        .await
        .unwrap();
    assert_eq!(receipt.from_provider, ConversationProvider::Codex);
    assert_eq!(receipt.to_provider, ConversationProvider::Codex);
    assert_eq!(receipt.provider_generation, 1);
    assert_retired(
        &fresh,
        &fast.session_id,
        fast.native_session_id.as_deref().unwrap(),
    )
    .await;
    let initial = fresh
        .rebootstrap_execution_window_authenticated(
            &w.browser_credential,
            &w.f.conversation,
            fixtures::config(ProductionTakeover::First),
        )
        .await
        .unwrap();
    assert_ne!(initial.binding().session_id, p.deep.binding.session_id);
    assert!(initial.binding().native_session_id.is_none());
}

async fn assert_retired(store: &Store, id: &SessionId, native_id: &str) {
    let row: (String, String) =
        sqlx::query_as("SELECT state,native_session_id FROM session_bindings WHERE id=?")
            .bind(id.to_string())
            .fetch_one(&store.pool)
            .await
            .unwrap();
    assert_eq!(row, ("retired".into(), native_id.into()));
}

#[tokio::test]
async fn lost_native_fast_from_codex_allows_claude_native_reset() {
    let p = pending().await;
    let w = &p.w;
    let fresh = closed(w).await;
    super::native_reset_tests::select_claude(&fresh, w).await;
    let fast = &p.fast.binding.session_id;
    set_binding_state(&fresh, fast, "retired").await;
    let legacy_fast = SessionId(Uuid::new_v4());
    let native_id = Uuid::new_v4().to_string();
    sqlx::query("INSERT INTO session_bindings(id,owner_id,conversation_id,role,provider_kind,provider_namespace,native_session_id,state) SELECT ?,owner_id,conversation_id,'fast','codex',provider_namespace,?,'ready' FROM session_bindings WHERE id=?")
        .bind(legacy_fast.to_string())
        .bind(&native_id)
        .bind(fast.to_string())
        .execute(&fresh.pool).await.unwrap();
    assert!(matches!(
        fresh
            .reset_claude_native_authenticated(&w.browser_credential, &w.f.conversation, &reset(w))
            .await,
        Err(RuntimeStoreError::Fenced)
    ));
    set_binding_state(&fresh, &legacy_fast, "lost").await;
    fresh
        .reset_claude_native_authenticated(&w.browser_credential, &w.f.conversation, &reset(w))
        .await
        .unwrap();
    assert_retired(&fresh, &legacy_fast, &native_id).await;
}

async fn worker_binding(store: &Store, parent: &SessionId, state: &str) -> SessionId {
    let worker = SessionId(Uuid::new_v4());
    sqlx::query("INSERT INTO session_bindings(id,owner_id,conversation_id,role,provider_kind,provider_namespace,native_session_id,parent_session_id,state,request_key,request_digest) SELECT ?,owner_id,conversation_id,'worker',provider_kind,provider_namespace,?,id,?,'synthetic-worker',? FROM session_bindings WHERE id=?")
        .bind(worker.to_string())
        .bind(Uuid::new_v4().to_string())
        .bind(state)
        .bind("d".repeat(64))
        .bind(parent.to_string())
        .execute(&store.pool).await.unwrap();
    worker
}

async fn assert_continuity_change_fenced(store: &Store, w: &Window) {
    let request = ProviderHandoffRequest {
        target_provider: ConversationProvider::Codex,
        expected_settings_revision: 1,
        model: None,
        ..handoff(w)
    };
    assert!(matches!(
        store
            .handoff_provider_authenticated(&w.browser_credential, &w.f.conversation, &request)
            .await,
        Err(RuntimeStoreError::Fenced)
    ));
    assert!(matches!(
        store
            .reset_claude_native_authenticated(&w.browser_credential, &w.f.conversation, &reset(w))
            .await,
        Err(RuntimeStoreError::Fenced)
    ));
}

#[tokio::test]
async fn native_reset_and_provider_handoff_fence_busy_blocked_and_non_fast_lost_bindings() {
    let p = pending().await;
    let w = &p.w;
    let fresh = closed(w).await;
    retire_old(&fresh, w).await;
    super::native_reset_tests::select_claude(&fresh, w).await;
    let fast = &p.fast.binding.session_id;
    let deep = &p.deep.binding.session_id;
    for session in [fast, deep] {
        for state in ["busy", "blocked"] {
            set_binding_state(&fresh, session, state).await;
            assert_continuity_change_fenced(&fresh, w).await;
        }
        set_binding_state(&fresh, session, "ready").await;
    }
    set_binding_state(&fresh, fast, "lost").await;
    set_binding_state(&fresh, deep, "lost").await;
    assert_continuity_change_fenced(&fresh, w).await;
    set_binding_state(&fresh, deep, "ready").await;
    let worker = worker_binding(&fresh, deep, "ready").await;
    for state in ["busy", "blocked", "lost"] {
        set_binding_state(&fresh, &worker, state).await;
        assert_continuity_change_fenced(&fresh, w).await;
    }
}

#[tokio::test]
async fn lost_fast_does_not_bypass_queued_input_for_native_reset_or_provider_handoff() {
    let p = pending().await;
    let w = &p.w;
    let fresh = closed(w).await;
    retire_old(&fresh, w).await;
    super::native_reset_tests::select_claude(&fresh, w).await;
    set_binding_state(&fresh, &p.fast.binding.session_id, "lost").await;
    let queued = input(&w.f, "synthetic-queued-after-close").await;
    fresh
        .enqueue_execution_window_authenticated(&w.browser_credential, &w.f.conversation, &queued)
        .await
        .unwrap();
    assert_continuity_change_fenced(&fresh, w).await;
}

#[tokio::test]
async fn lost_fast_does_not_bypass_open_child_for_native_reset_or_provider_handoff() {
    let p = pending().await;
    let w = &p.w;
    let fresh = closed(w).await;
    retire_old(&fresh, w).await;
    super::native_reset_tests::select_claude(&fresh, w).await;
    set_binding_state(&fresh, &p.fast.binding.session_id, "lost").await;
    let worker = worker_binding(&fresh, &p.deep.binding.session_id, "ready").await;
    // Inject an unconsumed grant in an otherwise retired scope.
    sqlx::query("INSERT INTO worker_provider_delegations(id,owner_id,conversation_id,parent_run_id,parent_session_id,context_id,incarnation_id,parent_binding_generation,parent_lease_generation,parent_dispatch_fence,parent_deadline_ms,worker_session_id,worker_binding_generation,source_message_id,source_event_id,request_key,input_digest,requested_lifetime_ms,expires_at_ms,state,grant_hash) SELECT ?,owner_id,conversation_id,id,session_id,context_id,incarnation_id,binding_generation,lease_generation,dispatch_fence,lease_deadline_ms,?,1,message_id,event_id,'synthetic-child',?,1,lease_deadline_ms,'delegated',? FROM production_runs WHERE id=?")
        .bind(Uuid::new_v4().to_string())
        .bind(worker.to_string())
        .bind("a".repeat(64))
        .bind("b".repeat(64))
        .bind(p.deep.run.run_id.to_string())
        .execute(&fresh.pool).await.unwrap();
    assert_continuity_change_fenced(&fresh, w).await;
}

#[tokio::test]
async fn a_lost_worker_allows_handoff_only_with_its_exact_settled_generation() {
    let b = super::failures::workbench_with(super::failures::WorkerEnd::Running).await;
    let w = &b.p.w;
    w.bound
        .append_provider_event(
            &w.f.owner,
            &b.worker,
            &observation(
                &b.worker,
                2,
                ProviderEvent::CompletedProposal { synthetic: false },
            ),
        )
        .await
        .unwrap();
    assert_eq!(
        w.bound
            .auto_accept_window_proposals(&w.f.conversation)
            .await
            .unwrap()
            .len(),
        3
    );
    let store = restart(w, true).await;
    reconcile(&store, w, Decision::RetireResolved, Actor::Owner)
        .await
        .unwrap();
    retire_old(&store, w).await;

    // Ordinary terminal restart can relabel a settled Worker without
    // changing its generation. Its historical native ID stays reserved.
    let worker = &b.worker.binding.session_id;
    let generation = b.worker.binding.generation as i64 + 1;
    set_binding_state(&store, worker, "lost").await;
    let set_generation = async |generation| {
        sqlx::query("UPDATE session_bindings SET generation=? WHERE id=?")
            .bind(generation)
            .bind(worker.to_string())
            .execute(&store.pool)
            .await
            .unwrap();
    };
    set_generation(generation + 1).await;
    let request = handoff(w);
    assert!(matches!(
        store
            .handoff_provider_authenticated(&w.browser_credential, &w.f.conversation, &request)
            .await,
        Err(RuntimeStoreError::Fenced)
    ));
    set_generation(generation).await;
    store
        .handoff_provider_authenticated(&w.browser_credential, &w.f.conversation, &request)
        .await
        .unwrap();
    let row: (String, String, i64) = sqlx::query_as(
        "SELECT state,native_session_id,generation FROM session_bindings WHERE id=?",
    )
    .bind(worker.to_string())
    .fetch_one(&store.pool)
    .await
    .unwrap();
    assert_eq!(
        row,
        (
            "lost".into(),
            b.worker.binding.native_session_id.unwrap(),
            generation
        )
    );
}
