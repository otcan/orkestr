use super::super::stranded::timer_retry::fired;
use super::*;
use orkestr_v2_contracts::InputAuthor;

#[tokio::test]
async fn platform_stop_preserves_inputs_and_owner_stop_holds_them() {
    queued_inputs_after_stop(true).await;
    queued_inputs_after_stop(false).await;
}

async fn queued_inputs_after_stop(platform: bool) {
    let w = Window::open().await;
    w.activate().await;
    switch(&w, true).await;
    join(&w, 1).await;
    let writing = writer(&w, "cut-writer").await;
    let p = writing.provider();
    w.bound
        .append_provider_event(&w.f.owner, p, &observation(p, 1, ProviderEvent::Started))
        .await
        .unwrap();

    // This result belongs to a separate live Deep slot. Its source fence
    // survives the writer's cut and still applies when the writer takes it.
    let (binding, _) = slot(&w, "result-source").await;
    let source = parallel(&w, &binding).await;
    let note = join(&w, 2).await;
    let timer = fired(&w).await;
    let key = "automatic-host-result-other-slot";
    let result =
        w.f.store
            .admit_authenticated_attributed(
                &w.browser_credential,
                &w.f.owner,
                &w.f.conversation,
                &MessageInput {
                    client_message_id: key.into(),
                    text: "Synthetic result".into(),
                },
                None,
                Some(0),
                Some(&source.provider().run.run_id),
                Some(InputAuthor::V1Agent),
                None,
            )
            .await
            .unwrap()
            .receipt;
    for request in [
        timer.clone(),
        ExecutionWindowRequest {
            request_key: format!("source-continuation:{}", result.event_id.0),
            input_message_id: result.message_id,
            input_event_id: result.event_id.clone(),
            input_request_key: key.into(),
            expected_generation: 1,
            window_id: None,
            predecessor_window_id: None,
        },
    ] {
        w.f.store
            .admit_execution_window_authenticated(
                &w.browser_credential,
                &w.f.conversation,
                &ExecutionWindowRequest {
                    window_id: Some(w.status.window_id),
                    ..request
                },
            )
            .await
            .unwrap();
    }

    let cancel = if platform {
        w.bound
            .request_platform_cancel(&w.f.owner, &p.run.run_id, "execution-window-work-deadline")
            .await
            .unwrap()
    } else {
        w.bound
            .request_cancel(&w.f.owner, &p.run.run_id, "owner-stop")
            .await
            .unwrap()
    };
    let mut stopped = p.clone();
    stopped.run = cancel.new_fenced_admission;
    w.bound
        .append_provider_event(
            &w.f.owner,
            &stopped,
            &observation(&stopped, 2, ProviderEvent::Stopped),
        )
        .await
        .unwrap();
    let inputs = [
        (note.input_event_id, "next-note"),
        (timer.input_event_id, "next-timer"),
        (result.event_id, "next-result"),
    ];
    let held = w
        .bound
        .held_owner_inputs_authenticated(&w.browser_credential, &w.f.conversation, 0, 50)
        .await
        .unwrap();
    if platform {
        assert!(held.held.is_empty());
        for (event, key) in inputs {
            let next = writer(&w, key).await;
            assert_eq!(next.source_event_id(), &event);
            accept(&w, next.provider(), "Synthetic answer").await;
        }
    } else {
        for (event, _) in inputs {
            assert!(held.held.iter().any(|input| input.source_event_id == event));
        }
    }
}
