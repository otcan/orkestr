use super::super::stranded::timer_retry::fired;
use super::*;
use orkestr_v2_contracts::{ExecutionControlRequest, InputAuthor};
use std::io::{BufRead, BufReader, Write};
use std::process::{Command, Stdio};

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
    let (posted, queued) =
        w.f.store
            .admit_owner_post(
                &w.browser_credential,
                &w.f.owner,
                &w.f.conversation,
                &MessageInput {
                    client_message_id: "posted-before-stop".into(),
                    text: "Synthetic queued note".into(),
                },
                None,
                Some(InputAuthor::Owner),
            )
            .await
            .unwrap();
    assert!(queued);
    let posted = posted.receipt;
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
        assert!(held
            .held
            .iter()
            .any(|input| input.source_event_id == posted.event_id));
        let intent = ExecutionWindowRequest {
            request_key: format!("owner-post:{}", posted.event_id),
            input_message_id: posted.message_id,
            input_event_id: posted.event_id,
            input_request_key: "posted-before-stop".into(),
            expected_generation: w.status.generation,
            window_id: Some(w.status.window_id),
            predecessor_window_id: None,
        };
        assert!(matches!(
            w.f.store
                .check_execution_window_source_authenticated(
                    &w.browser_credential,
                    &w.f.conversation,
                    &intent,
                )
                .await,
            Err(RuntimeStoreError::Fenced)
        ));
        for (event, _) in inputs {
            assert!(held.held.iter().any(|input| input.source_event_id == event));
        }
    }
}

#[tokio::test]
async fn refused_join_is_admitted_by_the_successor_when_withdrawn_before_retirement() {
    refused_join_after_platform_stop(false).await;
}

#[tokio::test]
async fn refused_join_is_admitted_by_the_successor_when_withdrawn_after_retirement() {
    refused_join_after_platform_stop(true).await;
}

async fn refused_join_after_platform_stop(retire_first: bool) {
    let w = Window::open().await;
    w.activate().await;
    let (store, browser, conversation) = (&w.f.store, &w.browser_credential, &w.f.conversation);
    let (credential, window) = (w.credential.credential(), w.status.window_id);
    let writing = writer(&w, "platform-cut-writer").await;
    let p = writing.provider();
    w.bound
        .append_provider_event(&w.f.owner, p, &observation(p, 1, ProviderEvent::Started))
        .await
        .unwrap();
    let refused = ExecutionWindowRequest {
        window_id: Some(window),
        expected_generation: 1,
        ..input(&w.f, "manager-refused-note").await
    };
    let waiting = ExecutionWindowRequest {
        window_id: Some(window),
        expected_generation: 1,
        ..input(&w.f, "manager-pending-note").await
    };
    for request in [&refused, &waiting] {
        store
            .enqueue_execution_window_authenticated(browser, conversation, request)
            .await
            .unwrap();
        store
            .admit_execution_window_authenticated(browser, conversation, request)
            .await
            .unwrap();
    }
    let cancel = w
        .bound
        .request_platform_cancel(&w.f.owner, &p.run.run_id, "execution-window-work-deadline")
        .await
        .unwrap();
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
    let withdraw = || async {
        assert!(store
            .withdraw_unstarted_window_join_authenticated(browser, conversation, &refused)
            .await
            .unwrap());
    };
    let holds = || async {
        sqlx::query_scalar::<_, String>(
            "SELECT event_id FROM production_held_inputs ORDER BY scope_sequence",
        )
        .fetch_all(&store.pool)
        .await
        .unwrap()
    };
    if !retire_first {
        withdraw().await;
    }
    w.bound
        .begin_execution_window_retirement(credential, window, 1, "role-test-boot")
        .await
        .unwrap();
    w.bound
        .retire_terminal_supervisor(credential, &p.run.run_id)
        .await
        .unwrap();
    w.bound
        .retire_execution_window(credential, window, 1, "role-test-boot", &p.run.run_id)
        .await
        .unwrap();
    if retire_first {
        assert_eq!(
            holds().await,
            [
                refused.input_event_id.to_string(),
                waiting.input_event_id.to_string()
            ]
        );
        withdraw().await;
    }
    withdraw().await;
    assert_eq!(holds().await, [waiting.input_event_id.to_string()]);
    let queue = store
        .execution_window_queue_authenticated(browser, Some(conversation))
        .await
        .unwrap();
    assert_eq!(queue.len(), 1);
    assert_eq!(queue[0].request_key, refused.request_key);
    let successor = store
        .admit_execution_window_authenticated(
            browser,
            conversation,
            &ExecutionWindowRequest {
                window_id: None,
                predecessor_window_id: Some(window),
                ..refused.clone()
            },
        )
        .await
        .unwrap();
    assert_eq!(successor.status.generation, 2);
    assert_eq!(successor.input_event_id, refused.input_event_id);
    assert_eq!(successor.request_key, refused.request_key);
}

#[tokio::test]
async fn platform_stop_retirement_dispatches_only_inputs_that_never_joined() {
    let w = Window::open().await;
    w.activate().await;
    let (store, browser, conversation) = (&w.f.store, &w.browser_credential, &w.f.conversation);
    let writing = writer(&w, "platform-cut-writer").await;
    let p = writing.provider();
    w.bound
        .append_provider_event(&w.f.owner, p, &observation(p, 1, ProviderEvent::Started))
        .await
        .unwrap();
    let (posted, queued) = store
        .admit_owner_post(
            browser,
            &w.f.owner,
            conversation,
            &MessageInput {
                client_message_id: "pending-joined-note".into(),
                text: "Synthetic follow-up".into(),
            },
            None,
            Some(InputAuthor::Owner),
        )
        .await
        .unwrap();
    assert!(queued);
    let joined = ExecutionWindowRequest {
        window_id: Some(w.status.window_id),
        expected_generation: 1,
        predecessor_window_id: None,
        request_key: format!("owner-post:{}", posted.receipt.event_id),
        input_message_id: posted.receipt.message_id,
        input_event_id: posted.receipt.event_id,
        input_request_key: "pending-joined-note".into(),
    };
    store
        .admit_execution_window_authenticated(browser, conversation, &joined)
        .await
        .unwrap();
    let manager = |request: &ExecutionWindowRequest, status: &ExecutionWindowStatus| {
        serde_json::json!({
            "version": 1, "operation": "admit",
            "owner_id": w.f.owner, "conversation_id": conversation,
            "request_id": request.request_key, "window_id": status.window_id,
            "generation": status.generation, "expected_generation": request.expected_generation,
            "input_message_id": request.input_message_id, "input_event_id": request.input_event_id,
            "input_request_key": request.input_request_key,
            "predecessor_window_id": request.predecessor_window_id,
            "opened_at_ms": status.opened_at_ms, "work_deadline_ms": status.work_deadline_ms,
            "expires_at_ms": status.expires_at_ms,
        })
    };
    let mut ledger = Command::new("python3")
        .arg("-B")
        .arg(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../tests/platform_stop_manager.py"
        ))
        .arg(w.f.root.join("platform-stop-manager.sqlite3"))
        .arg(
            serde_json::json!([manager(&w.source, &w.status), manager(&joined, &w.status)])
                .to_string(),
        )
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut ack = String::new();
    BufReader::new(ledger.stdout.take().unwrap())
        .read_line(&mut ack)
        .unwrap();
    if ack.trim() != "joined" {
        let output = ledger.wait_with_output().unwrap();
        panic!(
            "manager join refused: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
    let waiting = input(&w.f, "ordinary-waiting-note").await;
    store
        .enqueue_execution_window_authenticated(browser, conversation, &waiting)
        .await
        .unwrap();
    let timer = fired(&w).await;
    let result = store
        .admit_authenticated_attributed(
            browser,
            &w.f.owner,
            conversation,
            &MessageInput {
                client_message_id: "ordinary-waiting-result".into(),
                text: "Synthetic host result".into(),
            },
            None,
            Some(0),
            Some(&p.run.run_id),
            Some(InputAuthor::V1Agent),
            None,
        )
        .await
        .unwrap()
        .receipt;
    let revision = store
        .execution_status(&w.f.owner, conversation)
        .await
        .unwrap()
        .unwrap()
        .revision;
    let (_, cancel) = w
        .bound
        .stop_execution_for_release_train_authenticated(
            browser,
            conversation,
            &ExecutionControlRequest {
                run_id: p.run.run_id.clone(),
                expected_revision: revision,
                expected_control_revision: None,
                request_key: "synthetic-release-cut".into(),
            },
        )
        .await
        .unwrap();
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
    let (credential, window) = (w.credential.credential(), w.status.window_id);
    w.bound
        .begin_execution_window_retirement(credential, window, 1, "role-test-boot")
        .await
        .unwrap();
    w.bound
        .retire_terminal_supervisor(credential, &p.run.run_id)
        .await
        .unwrap();
    let (_, terminal) = w
        .bound
        .retire_execution_window(credential, window, 1, "role-test-boot", &p.run.run_id)
        .await
        .unwrap();
    let queue = store
        .execution_window_queue_authenticated(browser, Some(conversation))
        .await
        .unwrap();
    assert_eq!(
        queue
            .iter()
            .map(|row| row.input_event_id.clone())
            .collect::<Vec<_>>(),
        [
            waiting.input_event_id.clone(),
            timer.input_event_id,
            result.event_id
        ]
    );
    let holds: Vec<String> = sqlx::query_scalar("SELECT event_id FROM production_held_inputs")
        .fetch_all(&store.pool)
        .await
        .unwrap();
    assert_eq!(holds, [joined.input_event_id.to_string()]);

    let successor_request = |request: &ExecutionWindowRequest| ExecutionWindowRequest {
        window_id: None,
        predecessor_window_id: Some(window),
        expected_generation: 1,
        ..request.clone()
    };
    for old in [&joined, &w.source] {
        let replay = store
            .admit_execution_window_authenticated(browser, conversation, old)
            .await
            .unwrap();
        assert!(replay.duplicate);
        assert_eq!(replay.status.window_id, window);
        let mut next = successor_request(old);
        assert!(matches!(
            store
                .admit_execution_window_authenticated(browser, conversation, &next)
                .await,
            Err(RuntimeStoreError::Conflict)
        ));
        next.request_key = format!("fresh:{}", old.request_key);
        assert!(matches!(
            store
                .admit_execution_window_authenticated(browser, conversation, &next)
                .await,
            Err(RuntimeStoreError::Fenced)
        ));
    }
    let next = successor_request(&waiting);
    let successor = store
        .admit_execution_window_authenticated(browser, conversation, &next)
        .await
        .unwrap();
    assert_eq!(successor.status.generation, 2);
    assert_eq!(successor.request_key, queue[0].request_key);
    assert_eq!(successor.input_event_id, queue[0].input_event_id);

    writeln!(
        ledger.stdin.as_mut().unwrap(),
        "{}",
        serde_json::json!([
            manager(&next, &successor.status),
            terminal.run_id(),
            terminal.terminal_event_id(),
        ]),
    )
    .unwrap();
    let output = ledger.wait_with_output().unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}
