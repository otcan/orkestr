//! ORK-783: host results handed back to a window's Deep turn joined that
//! window and were still waiting when it ended in a reconciliation. Core
//! claims only inputs of the current window and nothing re-admits a result,
//! so they stayed queued for good (about 860 on 2026-11-12). Each is queued
//! again exactly once; the next window takes it only while its source fence
//! holds, and one whose fence fails is retired with a receipt.
use super::*;
use orkestr_v2_contracts::{EventId, InputAuthor, MessageInput, QueuedWindowWithdrawal};

/// A result for `source`, admitted while it runs and joined to its window,
/// as the queue dispatcher does.
async fn handed_back(w: &Window, source: &ProviderAdmission, key: &str) -> ExecutionWindowRequest {
    let request = ExecutionWindowRequest {
        window_id: Some(w.status.window_id),
        ..queued_source(w, source, key, InputAuthor::V1Agent).await
    };
    w.f.store
        .admit_execution_window_authenticated(&w.browser_credential, &w.f.conversation, &request)
        .await
        .unwrap();
    request
}

async fn queued_source(
    w: &Window,
    source: &ProviderAdmission,
    key: &str,
    author: InputAuthor,
) -> ExecutionWindowRequest {
    let receipt =
        w.f.store
            .admit_authenticated_attributed(
                &w.browser_credential,
                &w.f.owner,
                &w.f.conversation,
                &MessageInput {
                    client_message_id: key.into(),
                    text: format!("Synthetic host result {key}"),
                },
                None,
                Some(0),
                Some(&source.run.run_id),
                Some(author),
                None,
            )
            .await
            .unwrap()
            .receipt;
    ExecutionWindowRequest {
        request_key: format!("source-continuation:{}", receipt.event_id.0),
        input_message_id: receipt.message_id,
        input_event_id: receipt.event_id,
        input_request_key: key.into(),
        expected_generation: 1,
        window_id: None,
        predecessor_window_id: None,
    }
}

async fn queue(store: &Store, event: &EventId) -> (String, String, Option<String>) {
    sqlx::query_as(
        "SELECT state,request_key,window_id FROM execution_window_queue WHERE event_id=?",
    )
    .bind(event.to_string())
    .fetch_one(&store.pool)
    .await
    .unwrap()
}

/// The dispatcher's next round for a requeued result: the same input under
/// its retry key, after the closed window.
fn retried(result: &ExecutionWindowRequest, w: &Window) -> ExecutionWindowRequest {
    ExecutionWindowRequest {
        request_key: format!("source-continuation:{}:retry1", result.input_event_id.0),
        window_id: None,
        predecessor_window_id: Some(w.status.window_id),
        ..result.clone()
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_result_released_by_a_window_reconciliation_gets_one_more_window() {
    let p = pending().await;
    let w = &p.w;
    let result = handed_back(w, &p.deep, "automatic-host-result-synthetic-released").await;
    let event = result.input_event_id.clone();
    let fresh = restart(w, true).await;
    // The owner accepts both turns; the window then retires and releases the
    // result, which never ran.
    for (run, done) in [(&p.fast, &p.fast_done), (&p.deep, &p.deep_done)] {
        let revision: i64 =
            sqlx::query_scalar("SELECT revision FROM execution_revisions WHERE conversation_id=?")
                .bind(w.f.conversation.to_string())
                .fetch_one(&fresh.pool)
                .await
                .unwrap();
        fresh
            .accept_execution_authenticated(
                &w.browser_credential,
                &w.f.conversation,
                &ExecutionAcceptanceRequest {
                    run_id: run.run.run_id.clone(),
                    completion_event_id: done.clone(),
                    expected_revision: revision,
                    request_key: format!("owner-accept-{}", run.run.run_id),
                },
            )
            .await
            .unwrap();
    }
    let receipt = reconcile(&fresh, w, Decision::RetireResolved, Actor::Owner)
        .await
        .unwrap();
    assert_eq!(receipt.outcome, Outcome::Accepted);
    assert_eq!(receipt.released_input_event_ids, vec![event.clone()]);
    // Queued again under its first retry key, no longer tied to that window.
    let next = retried(&result, w);
    assert_eq!(
        queue(&fresh, &event).await,
        ("queued".into(), next.request_key.clone(), None)
    );
    // Its source turn was accepted and nothing used the session since: the
    // fence holds and the successor window takes it, once.
    fresh
        .recover_retired_execution_window_authenticated(
            &w.browser_credential,
            &w.f.conversation,
            fixtures::config(ProductionTakeover::First),
        )
        .await
        .unwrap();
    let admitted = fresh
        .admit_execution_window_authenticated(&w.browser_credential, &w.f.conversation, &next)
        .await
        .unwrap();
    assert_eq!(admitted.status.generation, 2);
    assert_eq!(admitted.input_event_id, event);
    assert_eq!(
        queue(&fresh, &event).await,
        (
            "dispatched".into(),
            next.request_key.clone(),
            Some(admitted.status.window_id.to_string())
        )
    );
    assert_eq!(
        count(
            &fresh,
            &format!(
                "SELECT count(*) FROM execution_window_queue WHERE event_id='{}'",
                event.0
            )
        )
        .await,
        1
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn released_results_of_an_abandoned_turn_are_retired_not_stranded() {
    let p = pending().await;
    let w = &p.w;
    let first = handed_back(w, &p.deep, "automatic-host-result-synthetic-a").await;
    let second = handed_back(w, &p.deep, "automatic-host-result-synthetic-b").await;
    let fresh = restart(w, true).await;
    let receipt = reconcile(&fresh, w, Decision::AbandonUnaccepted, Actor::Startup)
        .await
        .unwrap();
    assert_eq!(receipt.outcome, Outcome::Abandoned);
    let mut released = receipt.released_input_event_ids.clone();
    released.sort_by_key(|event| event.to_string());
    let mut expected = vec![first.input_event_id.clone(), second.input_event_id.clone()];
    expected.sort_by_key(|event| event.to_string());
    assert_eq!(released, expected);
    for result in [&first, &second] {
        let next = retried(result, w);
        assert_eq!(
            queue(&fresh, &result.input_event_id).await,
            ("queued".into(), next.request_key.clone(), None)
        );
        // The source turn was abandoned: the dispatcher's fence check fails
        // and it withdraws the intent, which now also retires the input.
        assert!(matches!(
            fresh
                .inspect_execution_window_request_authenticated(
                    &w.browser_credential,
                    &w.f.conversation,
                    &next,
                )
                .await,
            Err(RuntimeStoreError::Fenced)
        ));
        fresh
            .withdraw_queued_execution_window_authenticated(
                &w.browser_credential,
                &w.f.conversation,
                &next.request_key,
                QueuedWindowWithdrawal::InputUnavailable,
            )
            .await
            .unwrap();
    }
    assert_eq!(
        count(
            &fresh,
            "SELECT count(*) FROM reasoning_inbox i JOIN owner_input_retirements r ON r.event_id=i.event_id WHERE i.state='retired' AND r.reason='source_superseded'"
        )
        .await,
        2
    );
    assert_eq!(
        count(
            &fresh,
            "SELECT count(*) FROM reasoning_inbox i JOIN source_admission_fences f ON f.message_id=i.message_id WHERE i.state='queued'"
        )
        .await,
        0
    );
}

#[path = "stale_input_settlement_tests.rs"]
mod stale_settlement;

#[tokio::test]
async fn withdrawal_retires_a_result_held_by_a_recorded_platform_cut_only_after_its_fence_fails() {
    withdraw_after_cross_run_cut(Cut::RecordedPlatform).await;
}

#[tokio::test]
async fn withdrawal_preserves_a_result_held_by_an_unmarked_deadline() {
    withdraw_after_cross_run_cut(Cut::UnmarkedDeadline).await;
}

#[tokio::test]
async fn withdrawal_preserves_a_result_held_by_an_unmarked_release_shaped_owner_stop() {
    withdraw_after_cross_run_cut(Cut::UnmarkedOwner).await;
}

enum Cut {
    RecordedPlatform,
    UnmarkedDeadline,
    UnmarkedOwner,
}

async fn withdraw_after_cross_run_cut(cut: Cut) {
    let w = Window::open().await;
    w.activate().await;
    let store = &w.f.store;
    let (browser, conversation) = (&w.browser_credential, &w.f.conversation);
    let source = deep_dispatch(&w, "legacy-source").await.provider().clone();
    let done = propose(&w, &source).await;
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
                run_id: source.run.run_id.clone(),
                completion_event_id: done,
                expected_revision: revision,
                request_key: "accept-legacy-source".into(),
            },
        )
        .await
        .unwrap();
    handed_back(&w, &source, "first-handback").await;
    let successor = deep_dispatch(&w, "legacy-successor")
        .await
        .provider()
        .clone();
    let still_current = queued_source(&w, &source, "current-handback", InputAuthor::V1Agent).await;
    let superseded = queued_source(&w, &source, "late-handback", InputAuthor::V1Agent).await;
    let owner = queued_source(&w, &source, "typed-followup", InputAuthor::Owner).await;
    let note = input(&w.f, "ordinary-owner-note").await;
    store
        .enqueue_execution_window_authenticated(browser, conversation, &note)
        .await
        .unwrap();
    w.bound
        .append_provider_event(
            &w.f.owner,
            &successor,
            &observation(&successor, 1, ProviderEvent::Started),
        )
        .await
        .unwrap();
    let cancel = if matches!(cut, Cut::UnmarkedOwner) {
        let revision = store
            .execution_status(&w.f.owner, conversation)
            .await
            .unwrap()
            .unwrap()
            .revision;
        let key = format!("release-0123456789ab-{}", successor.run.run_id);
        let cancel = w
            .bound
            .stop_execution_control_authenticated(
                browser,
                conversation,
                &orkestr_v2_contracts::ExecutionControlRequest {
                    run_id: successor.run.run_id.clone(),
                    expected_revision: revision,
                    expected_control_revision: None,
                    request_key: key.clone(),
                },
            )
            .await
            .unwrap()
            .1;
        let recorded: (String, Option<i64>) = sqlx::query_as(
            "SELECT request_key,request_revision FROM production_cancellations WHERE run_id=?",
        )
        .bind(successor.run.run_id.to_string())
        .fetch_one(&store.pool)
        .await
        .unwrap();
        assert_eq!(recorded, (key, Some(revision)));
        cancel
    } else {
        // Reproduce a deadline from before platform cuts stopped holding the queue.
        let cancel = w
            .bound
            .request_cancel(
                &w.f.owner,
                &successor.run.run_id,
                "execution-window-work-deadline",
            )
            .await
            .unwrap();
        if matches!(cut, Cut::RecordedPlatform) {
            // Exercise a result with an existing hold and recorded cut provenance.
            sqlx::query("UPDATE production_cancellations SET request_key='platform/' || request_key WHERE run_id=?")
                .bind(successor.run.run_id.to_string())
                .execute(&store.pool)
                .await
                .unwrap();
        }
        cancel
    };
    let withdraw = |request: &ExecutionWindowRequest| {
        let key = request.request_key.clone();
        async move {
            store
                .withdraw_queued_execution_window_authenticated(
                    browser,
                    conversation,
                    key.as_str(),
                    QueuedWindowWithdrawal::InputUnavailable,
                )
                .await
                .unwrap();
        }
    };
    // Cancellation was requested, but the live binding still accepts handbacks
    // from the original source. The withdrawal must leave this input alone.
    withdraw(&still_current).await;
    let mut stopped = successor;
    stopped.run = cancel.new_fenced_admission;
    w.bound
        .append_provider_event(
            &w.f.owner,
            &stopped,
            &observation(&stopped, 2, ProviderEvent::Stopped),
        )
        .await
        .unwrap();
    for input in [&superseded, &owner, &note] {
        withdraw(input).await;
    }
    for (input, expected) in [
        (&still_current, ("queued", None)),
        (
            &superseded,
            if matches!(cut, Cut::RecordedPlatform) {
                ("retired", Some("source_superseded"))
            } else {
                ("queued", None)
            },
        ),
        (&owner, ("queued", None)),
        (&note, ("queued", None)),
    ] {
        let actual: (String, Option<String>, String) = sqlx::query_as(
            "SELECT i.state,r.reason,b.run_id FROM reasoning_inbox i
             JOIN production_held_inputs p ON p.event_id=i.event_id
             JOIN production_stop_boundaries b ON b.event_id=p.boundary_event_id
             LEFT JOIN owner_input_retirements r ON r.event_id=i.event_id WHERE i.event_id=?",
        )
        .bind(input.input_event_id.to_string())
        .fetch_one(&store.pool)
        .await
        .unwrap();
        assert_eq!((actual.0.as_str(), actual.1.as_deref()), expected);
        assert_eq!(actual.2, stopped.run.run_id.to_string());
    }
}
