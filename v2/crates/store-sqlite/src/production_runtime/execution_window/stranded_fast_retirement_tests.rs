//! Owner retirement of queued inputs with Fast run history.
use super::*;
use orkestr_v2_contracts::{
    ConversationProvider, OwnerInputRetirementRequest, OwnerInputRetirementState,
    ProviderHandoffRequest,
};

fn retirement() -> OwnerInputRetirementRequest {
    OwnerInputRetirementRequest {
        request_key: "retire-reconciled-fast-source".into(),
        reason: "Expired input after failed setup; preserve evidence without replay".into(),
    }
}

pub(super) async fn settle(w: &Window, consumed: bool, close: bool) -> (Store, RunId) {
    let admission = admitted_fast(w).await;
    if consumed {
        w.consume(&admission).await;
    } else {
        assert!(matches!(
            w.bound
                .claim_provider_dispatch(&admission, "retirement-reservation")
                .await
                .unwrap(),
            DispatchClaimResult::Reserved(_)
        ));
    }
    let fresh = restart(w, true).await;
    let run = admission.provider.run.run_id;
    sqlx::query("UPDATE production_runs SET lease_deadline_ms=lease_deadline_ms-120000 WHERE id=?")
        .bind(run.to_string())
        .execute(&fresh.pool)
        .await
        .unwrap();
    fresh
        .settle_lapsed_runs_authenticated(
            &w.browser_credential,
            &w.f.conversation,
            w.status.window_id,
            1,
            Actor::Owner,
        )
        .await
        .unwrap();
    if close {
        reconcile_window(&fresh, w, w.status.window_id, 1, Actor::Owner)
            .await
            .unwrap();
    }
    (fresh, run)
}

async fn retire(
    store: &Store,
    w: &Window,
) -> Result<orkestr_v2_contracts::OwnerInputRetirementReceipt> {
    store
        .retire_owner_input_for_browser(
            &w.browser_credential,
            &w.f.conversation,
            &w.source.input_message_id,
            &retirement(),
        )
        .await
}

async fn evidence(store: &Store) -> String {
    sqlx::query_scalar("SELECT json_array((SELECT json_group_array(json_array(id,state,dispatch_state,event_id)) FROM production_runs),(SELECT json_group_array(json_array(run_id,window_id,cause,prior_state,evidence_event_id)) FROM production_run_lapses),(SELECT json_group_array(json_array(id,window_id,actor,decision,cause,restored_window_id)) FROM execution_window_open_failures))")
        .fetch_one(&store.pool).await.unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn failed_fast_input_retirement_is_durable_idempotent_and_never_replays() {
    let w = Window::open().await;
    let (fresh, _) = settle(&w, false, true).await;
    let before = evidence(&fresh).await;
    let receipt = retire(&fresh, &w).await.unwrap();
    assert_eq!(receipt.state, OwnerInputRetirementState::Retired);
    assert_eq!(receipt.message_id, w.source.input_message_id);
    assert_eq!(receipt.event_id, w.source.input_event_id);
    assert!(!receipt.duplicate);
    assert_eq!(before, evidence(&fresh).await);
    assert_eq!(
        scalar(
            &fresh,
            "SELECT state FROM reasoning_inbox WHERE event_id=?",
            &w.source.input_event_id.to_string()
        )
        .await,
        "retired"
    );
    // The unrelated unadmitted input remains available, with its history intact.
    assert_eq!(
        scalar(
            &fresh,
            "SELECT state FROM reasoning_inbox WHERE event_id=?",
            &w.old.input_event_id.to_string()
        )
        .await,
        "queued"
    );
    let reopened = Store::open(&w.f.root.join("core.sqlite3")).await.unwrap();
    let duplicate = retire(&reopened, &w).await.unwrap();
    assert!(duplicate.duplicate);
    assert_eq!(duplicate.retirement_id, receipt.retirement_id);
    let mut changed = retirement();
    changed.reason = "different decision".into();
    assert!(matches!(
        reopened
            .retire_owner_input_for_browser(
                &w.browser_credential,
                &w.f.conversation,
                &w.source.input_message_id,
                &changed
            )
            .await,
        Err(RuntimeStoreError::Conflict)
    ));
    let mut retry = w.source.clone();
    retry.request_key = "forbidden-retired-source-window".into();
    retry.expected_generation = 1;
    retry.predecessor_window_id = Some(w.status.window_id);
    assert!(reopened
        .admit_execution_window_authenticated(&w.browser_credential, &w.f.conversation, &retry)
        .await
        .is_err());
    assert_eq!(before, evidence(&reopened).await);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn failed_fast_retirement_refuses_consumed_unreconciled_and_foreign_inputs() {
    for consumed in [false, true] {
        let w = Window::open().await;
        let (fresh, _) = settle(&w, consumed, false).await;
        let before = fixtures::snapshot(&fresh).await;
        assert!(matches!(
            retire(&fresh, &w).await,
            Err(RuntimeStoreError::Conflict)
        ));
        assert_eq!(before, fixtures::snapshot(&fresh).await);
    }
    let w = Window::open().await;
    let (fresh, _) = settle(&w, false, true).await;
    let before = fixtures::snapshot(&fresh).await;
    assert!(matches!(
        fresh
            .retire_owner_input_for_browser(
                "invalid",
                &w.f.conversation,
                &w.source.input_message_id,
                &retirement()
            )
            .await,
        Err(RuntimeStoreError::Unauthorized)
    ));
    assert!(matches!(
        fresh
            .retire_owner_input_for_browser(
                &w.browser_credential,
                &ConversationId(Uuid::new_v4()),
                &w.source.input_message_id,
                &retirement()
            )
            .await,
        Err(RuntimeStoreError::NotFound)
    ));
    assert!(fresh
        .retire_owner_input_for_browser(
            &w.browser_credential,
            &w.f.conversation,
            &MessageId(Uuid::new_v4()),
            &retirement()
        )
        .await
        .is_err());
    assert_eq!(before, fixtures::snapshot(&fresh).await);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn failed_fast_retirement_refuses_new_active_window_or_queued_intent() {
    for queued in [false, true] {
        let w = Window::open().await;
        let (fresh, _) = settle(&w, false, true).await;
        let mut next = input(
            &w.f,
            if queued {
                "queued-other-input"
            } else {
                "active-other-input"
            },
        )
        .await;
        next.expected_generation = 1;
        next.predecessor_window_id = Some(w.status.window_id);
        if queued {
            fresh
                .enqueue_execution_window_authenticated(
                    &w.browser_credential,
                    &w.f.conversation,
                    &next,
                )
                .await
                .unwrap();
        } else {
            fresh
                .admit_execution_window_authenticated(
                    &w.browser_credential,
                    &w.f.conversation,
                    &next,
                )
                .await
                .unwrap();
        }
        let before = fixtures::snapshot(&fresh).await;
        assert!(matches!(
            retire(&fresh, &w).await,
            Err(RuntimeStoreError::Conflict)
        ));
        assert_eq!(before, fixtures::snapshot(&fresh).await);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn failed_fast_retirement_never_covers_a_deep_turn() {
    let p = pending().await;
    let w = &p.w;
    let fresh = restart(w, true).await;
    reconcile(&fresh, w, Decision::AbandonUnaccepted, Actor::Startup)
        .await
        .unwrap();
    let before = fixtures::snapshot(&fresh).await;
    assert!(matches!(
        retire(&fresh, w).await,
        Err(RuntimeStoreError::Conflict)
    ));
    assert_eq!(before, fixtures::snapshot(&fresh).await);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn failed_fast_retirement_refuses_stale_lapse_authority() {
    let w = Window::open().await;
    let (fresh, run) = settle(&w, false, true).await;
    // A different generation is not the exact attempt the immutable lapse
    // settled, even when its state still says cancelled/reserved.
    sqlx::query("UPDATE production_runs SET lease_generation=lease_generation+1 WHERE id=?")
        .bind(run.to_string())
        .execute(&fresh.pool)
        .await
        .unwrap();
    let before = fixtures::snapshot(&fresh).await;
    assert!(matches!(
        retire(&fresh, &w).await,
        Err(RuntimeStoreError::Conflict)
    ));
    assert_eq!(before, fixtures::snapshot(&fresh).await);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn terminal_fast_input_retirement_settles_a_stop_hold_and_unblocks_handoff() {
    let w = Window::open().await;
    let binding = w.ready_fast().await;
    w.activate().await;
    let mut deep = deep_dispatch(&w, "synthetic-deep-before-stop")
        .await
        .provider()
        .clone();
    w.bound
        .append_provider_event(
            &w.f.owner,
            &deep,
            &observation(&deep, 1, ProviderEvent::Started),
        )
        .await
        .unwrap();
    let answered = ExecutionWindowRequest {
        expected_generation: 1,
        window_id: Some(w.status.window_id),
        ..input(&w.f, "synthetic-fast-answered-input").await
    };
    let browser = &w.browser_credential;
    let conversation = &w.f.conversation;
    let store = &w.f.store;
    store
        .enqueue_execution_window_authenticated(browser, conversation, &answered)
        .await
        .unwrap();
    store
        .admit_execution_window_authenticated(browser, conversation, &answered)
        .await
        .unwrap();
    let fast = w
        .bound
        .admit_fast(
            w.credential.credential(),
            &FastAdmissionInput {
                source_message_id: answered.input_message_id.clone(),
                source_event_id: answered.input_event_id.clone(),
                fast_binding_id: binding.session_id,
                expected_binding_generation: binding.generation,
                request_key: "synthetic-fast-answered-run".into(),
            },
        )
        .await
        .unwrap();
    let fast = w.consume(&fast).await;
    let completion = propose(&w, fast.provider()).await;
    let revision = store
        .execution_status(&w.f.owner, conversation)
        .await
        .unwrap()
        .unwrap()
        .revision;
    store
        .accept_execution_authenticated(
            browser,
            conversation,
            &ExecutionAcceptanceRequest {
                run_id: fast.provider().run.run_id.clone(),
                completion_event_id: completion,
                expected_revision: revision,
                request_key: "synthetic-accept-fast-answer".into(),
            },
        )
        .await
        .unwrap();
    let retirement = OwnerInputRetirementRequest {
        request_key: "synthetic-retire-fast-answered".into(),
        reason: "Synthetic answer already received".into(),
    };
    let retire = |store: &Store| {
        let store = store.clone();
        let message = &answered.input_message_id;
        let retirement = &retirement;
        async move {
            store
                .retire_owner_input_for_browser(browser, conversation, message, retirement)
                .await
        }
    };
    assert!(matches!(
        retire(store).await,
        Err(RuntimeStoreError::Conflict)
    ));

    deep.run = w
        .bound
        .request_cancel(&w.f.owner, &deep.run.run_id, "synthetic-owner-stop")
        .await
        .unwrap()
        .new_fenced_admission;
    w.bound
        .append_provider_event(
            &w.f.owner,
            &deep,
            &observation(&deep, 2, ProviderEvent::Stopped),
        )
        .await
        .unwrap();
    let fresh = restart(&w, true).await;
    let closed = reconcile(&fresh, &w, Decision::RetireResolved, Actor::Owner)
        .await
        .unwrap();
    assert!(closed
        .released_input_event_ids
        .contains(&answered.input_event_id));
    let event = answered.input_event_id.to_string();
    let hold = || {
        scalar(
            &fresh,
            "SELECT reason FROM production_held_inputs WHERE event_id=?",
            &event,
        )
    };
    assert_eq!(hold().await, "stop_boundary");
    assert_eq!(
        scalar(
            &fresh,
            "SELECT state FROM execution_window_queue WHERE event_id=?",
            &event
        )
        .await,
        "dispatched"
    );

    // Introduce each conflicting record independently into the closed history.
    let fast_id = fast.provider().run.run_id.to_string();
    let deep_id = deep.run.run_id.to_string();
    let fast_state = |state| {
        sqlx::query("UPDATE production_runs SET state=? WHERE id=?")
            .bind(state)
            .bind(&fast_id)
    };
    let deep_message = |message: &MessageId| {
        sqlx::query("UPDATE production_runs SET message_id=? WHERE id=?")
            .bind(message.to_string())
            .bind(&deep_id)
    };
    let queue_state = |state, window: Option<Uuid>| {
        sqlx::query("UPDATE execution_window_queue SET state=?,window_id=? WHERE event_id=?")
            .bind(state)
            .bind(window.map(|id| id.to_string()))
            .bind(&event)
    };
    let claimant = |session: Option<&orkestr_v2_contracts::SessionId>| {
        sqlx::query("UPDATE reasoning_inbox SET claimant_session_id=? WHERE event_id=?")
            .bind(session.map(ToString::to_string))
            .bind(&event)
    };
    for (why, change, restore) in [
        (
            "running Fast",
            fast_state("running"),
            fast_state("succeeded"),
        ),
        (
            "Deep run matching only the message",
            deep_message(&answered.input_message_id),
            deep_message(&w.source.input_message_id),
        ),
        (
            "active queue intent",
            queue_state("queued", None),
            queue_state("dispatched", Some(w.status.window_id)),
        ),
        (
            "queued with a claimant",
            claimant(Some(&w.roles.deep.session_id)),
            claimant(None),
        ),
    ] {
        assert_eq!(
            change.execute(&fresh.pool).await.unwrap().rows_affected(),
            1
        );
        assert!(
            matches!(retire(&fresh).await, Err(RuntimeStoreError::Conflict)),
            "{why}"
        );
        restore.execute(&fresh.pool).await.unwrap();
    }
    assert_eq!(
        count(&fresh, "SELECT count(*) FROM owner_input_retirements").await,
        0
    );

    fresh
        .retire_owner_input_for_browser(
            browser,
            conversation,
            &w.old.input_message_id,
            &OwnerInputRetirementRequest {
                request_key: "synthetic-retire-old-input".into(),
                reason: "Synthetic obsolete input".into(),
            },
        )
        .await
        .unwrap();
    let handoff = ProviderHandoffRequest {
        request_key: "synthetic-handoff-after-fast".into(),
        window_id: w.status.window_id,
        generation: w.status.generation,
        expected_settings_revision: 0,
        target_provider: ConversationProvider::Claude,
        model: Some("opus".into()),
        reasoning_effort: Some("high".into()),
        acknowledge_new_native_session: true,
        history_summary: "Synthetic history for the new provider".into(),
    };
    assert!(matches!(
        fresh
            .handoff_provider_authenticated(browser, conversation, &handoff)
            .await,
        Err(RuntimeStoreError::Fenced)
    ));
    let before = evidence(&fresh).await;
    let receipt = retire(&fresh).await.unwrap();
    assert_eq!(receipt.state, OwnerInputRetirementState::Retired);
    assert_eq!(receipt.message_id, answered.input_message_id);
    assert_eq!(receipt.event_id, answered.input_event_id);
    assert_eq!(receipt.reason, retirement.reason);
    assert!(!receipt.duplicate);
    assert_eq!(hold().await, "stop_boundary");
    assert_eq!(before, evidence(&fresh).await);
    let mut replay = retire(&fresh).await.unwrap();
    assert!(replay.duplicate);
    replay.duplicate = false;
    assert_eq!(replay, receipt);
    let switched = fresh
        .handoff_provider_authenticated(browser, conversation, &handoff)
        .await
        .unwrap();
    assert_eq!(switched.to_provider, ConversationProvider::Claude);
}
