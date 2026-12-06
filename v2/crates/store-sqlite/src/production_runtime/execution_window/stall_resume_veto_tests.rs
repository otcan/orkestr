use super::*;
use orkestr_v2_contracts::ExecutionControlRequest;

#[tokio::test]
async fn stall_resume_owner_stop_intent_wins_without_a_live_control() {
    let w = Window::open().await;
    let deep = start_deep(&w).await;
    let status =
        w.f.store
            .execution_status(&w.f.owner, &w.f.conversation)
            .await
            .unwrap()
            .unwrap();
    let request = ExecutionControlRequest {
        run_id: deep.run.run_id.clone(),
        expected_revision: status.revision,
        expected_control_revision: status.control_revision,
        request_key: "owner-stop-during-root-poll".into(),
    };
    w.f.store
        .veto_owner_stall_resume_authenticated(&w.browser_credential, &w.f.conversation, &request)
        .await
        .unwrap();
    // The control disappears without issuing cancellation authority.
    w.bound
        .record_deep_manager_stall(w.credential.credential(), w.status.window_id)
        .await
        .unwrap();
    attest_fixture(&w).await;
    let store = finish_lapse(&w, &deep).await;
    assert_eq!(
        count(&store, "SELECT count(*) FROM production_cancellations").await,
        0
    );
    assert_eq!(attempts(&w, &store).await, 0);
    let status = recovery(&w, &store, &deep.run.run_id).await;
    assert!(!status.pending && status.run_id.is_none());
    assert_eq!(
        status.reason,
        Some(orkestr_v2_contracts::StallRecoveryReason::OwnerStopped)
    );
}

#[tokio::test]
async fn stall_resume_yields_to_release_evidence_before_queue_or_before_dispatch() {
    for late in [false, true] {
        let w = Window::open().await;
        let deep = stalled(&w).await;
        let grant = crate::ReleasedContinuation {
            source_run_id: deep.run.run_id.clone(),
            provider_generation: 0,
        };
        if !late {
            assert!(w
                .f
                .store
                .veto_released_stall_resume_authenticated(
                    &w.browser_credential,
                    &w.f.conversation,
                    &grant,
                )
                .await
                .unwrap());
        }
        let store = finish_lapse(&w, &deep).await;
        if late {
            let row = store
                .execution_window_queue_authenticated(
                    &w.browser_credential,
                    Some(&w.f.conversation),
                )
                .await
                .unwrap()
                .pop()
                .unwrap();
            assert_eq!(
                store
                    .stall_resume_source_authenticated(
                        &w.browser_credential,
                        &w.f.conversation,
                        &row.input_message_id,
                    )
                    .await
                    .unwrap(),
                Some(deep.run.run_id.clone())
            );
            assert!(store
                .veto_released_stall_resume_authenticated(
                    &w.browser_credential,
                    &w.f.conversation,
                    &grant,
                )
                .await
                .unwrap());
            assert!(matches!(
                store
                    .admit_execution_window_authenticated(
                        &w.browser_credential,
                        &w.f.conversation,
                        &ExecutionWindowRequest {
                            request_key: row.request_key,
                            input_message_id: row.input_message_id,
                            input_event_id: row.input_event_id,
                            input_request_key: row.input_request_key,
                            expected_generation: 1,
                            window_id: None,
                            predecessor_window_id: Some(w.status.window_id),
                        }
                    )
                    .await,
                Err(RuntimeStoreError::Fenced)
            ));
        } else {
            assert_eq!(attempts(&w, &store).await, 0);
        }
        assert_eq!(
            count(&store, "SELECT count(*) FROM production_cancellations").await,
            0
        );
        let status = recovery(&w, &store, &deep.run.run_id).await;
        assert!(!status.pending && status.run_id.is_none());
        assert_eq!(
            status.reason,
            Some(orkestr_v2_contracts::StallRecoveryReason::PlatformRelease)
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn stall_resume_first_provider_write_rechecks_release_and_owner_stop_after_consume() {
    for release in [true, false] {
        let w = Window::open().await;
        let deep = stalled(&w).await;
        let running =
            w.f.store
                .execution_status(&w.f.owner, &w.f.conversation)
                .await
                .unwrap()
                .unwrap();
        let stop = ExecutionControlRequest {
            run_id: deep.run.run_id.clone(),
            expected_revision: running.revision,
            expected_control_revision: running.control_revision,
            request_key: Uuid::new_v4().to_string(),
        };
        let store = finish_lapse(&w, &deep).await;
        let (bound, resume) = consume_successor(&w, &store, &deep, false).await;
        // The authorized successor has already consumed; its first write has
        // not run. Commit the veto on a separate Store handle before it tries.
        let reason = if release {
            let grant = crate::ReleasedContinuation {
                source_run_id: deep.run.run_id.clone(),
                provider_generation: 0,
            };
            assert!(store
                .veto_released_stall_resume_authenticated(
                    &w.browser_credential,
                    &w.f.conversation,
                    &grant
                )
                .await
                .unwrap());
            orkestr_v2_contracts::StallRecoveryReason::PlatformRelease
        } else {
            let control: i64 = sqlx::query_scalar(
                "SELECT revision FROM production_control_revisions WHERE run_id=?",
            )
            .bind(deep.run.run_id.to_string())
            .fetch_one(&store.pool)
            .await
            .unwrap();
            assert_eq!(Some(control - 1), stop.expected_control_revision);
            let stale = ExecutionControlRequest {
                expected_control_revision: Some(control - 2),
                ..stop.clone()
            };
            store
                .veto_owner_stall_resume_authenticated(
                    &w.browser_credential,
                    &w.f.conversation,
                    &stale,
                )
                .await
                .unwrap();
            assert!(recovery(&w, &store, &deep.run.run_id)
                .await
                .run_id
                .is_some());
            store
                .veto_owner_stall_resume_authenticated(
                    &w.browser_credential,
                    &w.f.conversation,
                    &stop,
                )
                .await
                .unwrap();
            orkestr_v2_contracts::StallRecoveryReason::OwnerStopped
        };
        let status = recovery(&w, &store, &deep.run.run_id).await;
        assert_eq!(status.reason, Some(reason));
        assert!(status.run_id.is_none());
        assert!(matches!(
            bound.with_execution_fence(resume.provider(), || -> std::result::Result<(), ()> {
                panic!("provider write escaped the durable veto")
            }),
            Err(RuntimeStoreError::Fenced)
        ));
    }
}

#[tokio::test]
async fn stall_resume_decline_cannot_be_bypassed_by_a_release_grant() {
    let w = Window::open().await;
    let deep = start_deep(&w).await;
    w.bound
        .record_deep_manager_stall(w.credential.credential(), w.status.window_id)
        .await
        .unwrap();
    let grant = crate::ReleasedContinuation {
        source_run_id: deep.run.run_id.clone(),
        provider_generation: 0,
    };
    assert!(w
        .f
        .store
        .veto_released_stall_resume_authenticated(&w.browser_credential, &w.f.conversation, &grant)
        .await
        .unwrap());
    let store = finish_lapse(&w, &deep).await;
    assert_eq!(attempts(&w, &store).await, 0);
    // The old release path would otherwise accept the ready binding.
    let mut snapshot = store.pool.acquire().await.unwrap();
    assert!(crate::source_context::source_binding_released_once(
        &mut snapshot,
        &w.f.owner,
        &w.f.conversation,
        &deep.run.run_id,
        None
    )
    .await
    .unwrap());
    drop(snapshot);
    assert!(matches!(
        store
            .admit_authenticated_attributed(
                &w.browser_credential,
                &w.f.owner,
                &w.f.conversation,
                &MessageInput {
                    client_message_id: "synthetic-release-replay".into(),
                    text: "Synthetic request".into()
                },
                None,
                Some(0),
                Some(&deep.run.run_id),
                None,
                Some(&grant),
            )
            .await,
        Err(crate::StoreError::SourceSuperseded)
    ));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn stall_resume_writer_denies_external_release_publication_before_veto_import() {
    let w = Window::open().await;
    let deep = stalled(&w).await;
    let store = finish_lapse(&w, &deep).await;
    let (bound, resume) = consume_successor(&w, &store, &deep, false).await;
    // The release publisher can write independently at this point, before
    // the HTTP Stop imports anything. Model the protected record outside
    // SQLite and verify the configured boundary needs no DB veto to deny.
    std::fs::write(
        w.f.root.join(format!("{}.json", deep.run.run_id)),
        serde_json::json!({
            "format": "orkestr-release-interruption-v1",
            "conversation_id": w.f.conversation,
            "run_id": deep.run.run_id,
            "provider_generation": 0
        })
        .to_string(),
    )
    .unwrap();
    assert!(recovery(&w, &store, &deep.run.run_id)
        .await
        .reason
        .is_none());
    let bound = bound.with_external_release_publication();
    assert!(matches!(
        bound.with_execution_fence(resume.provider(), || -> std::result::Result<(), ()> {
            panic!("provider write raced the external release publisher")
        }),
        Err(RuntimeStoreError::Fenced)
    ));
}

#[tokio::test]
async fn stall_resume_does_not_enqueue_with_external_release_publication() {
    let w = Window::open().await;
    let deep = stalled(&w).await;
    let store = restart_window(&w, w.status.window_id, 1)
        .await
        .with_external_release_publication();
    expire(&store, &deep).await;
    assert_eq!(
        settle(&store, &w, w.status.window_id, 1).await.as_slice(),
        std::slice::from_ref(&deep.run.run_id)
    );
    reconcile(&store, &w, Decision::AbandonUnaccepted, Actor::Startup)
        .await
        .unwrap();
    assert_eq!(attempts(&w, &store).await, 0);
    assert_eq!(
        recovery(&w, &store, &deep.run.run_id).await.reason,
        Some(orkestr_v2_contracts::StallRecoveryReason::ReleasePublicationUnserialized)
    );
}
