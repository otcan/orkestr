use super::tests::{browser, input};
use super::*;
use crate::production_runtime::{observation_tests::input as observation, tests as fixtures};
use orkestr_v2_contracts::{ExecutionAcceptanceRequest, InputAuthor, MessageInput};
use std::{
    io::{BufRead, BufReader, Write},
    path::Path,
    process::{Child, Command, Stdio},
    time::Duration,
};

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn expired_proposal_acceptance_closes_only_with_terminal_provenance_then_reattaches() {
    expired_proposal_with_waiting_post(WaitingPost::Queued).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn broker_acknowledged_unstarted_owner_join_admits_one_deep_run_in_the_successor() {
    expired_proposal_with_waiting_post(WaitingPost::ManagedJoin).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn replay_of_an_unrun_legacy_browser_join_recovers_through_the_broker() {
    expired_proposal_with_waiting_post(WaitingPost::LegacyJoin).await;
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum WaitingPost {
    Queued,
    ManagedJoin,
    LegacyJoin,
}

async fn expired_proposal_with_waiting_post(waiting: WaitingPost) {
    let f = fixtures::setup().await;
    let browser = browser(&f).await;
    let binding = fixtures::ready(&f).await;
    let request = input(&f, "first-window-proposal").await;
    let a = f
        .store
        .admit_execution_window_authenticated(&browser, &f.conversation, &request)
        .await
        .unwrap();
    let cap = f
        .handle
        .issue_execution_window_credential(
            &f.token,
            a.status.window_id,
            1,
            "first-boot",
            a.status.expires_at_ms,
            &"e".repeat(64),
        )
        .await
        .unwrap();
    let bound = f
        .handle
        .bind_execution_window(&f.token, &cap)
        .await
        .unwrap();
    bound
        .activate_execution_window(cap.credential(), a.status.window_id, 1, "first-boot")
        .await
        .unwrap();
    let claim = bound
        .claim_next(
            &f.owner,
            &f.conversation,
            &binding.session_id,
            Duration::from_secs(30),
        )
        .await
        .unwrap()
        .unwrap();
    let run = bound
        .admit_run(
            &claim,
            &binding.session_id,
            binding.generation,
            "terminal-window-run",
        )
        .await
        .unwrap();
    let DispatchClaimResult::Reserved(reservation) = bound
        .claim_provider_dispatch(&run, "terminal-window-dispatch")
        .await
        .unwrap()
    else {
        panic!()
    };
    let ExecutionConsumption::Dispatch(dispatch) =
        bound.consume_execution(&reservation).await.unwrap()
    else {
        panic!()
    };
    let p = dispatch.provider();
    bound
        .append_provider_event(&f.owner, p, &observation(p, 1, ProviderEvent::Started))
        .await
        .unwrap();
    let done = bound
        .append_provider_event(
            &f.owner,
            p,
            &observation(p, 2, ProviderEvent::CompletedProposal { synthetic: false }),
        )
        .await
        .unwrap();
    let note = MessageInput {
        client_message_id: "second-window-source".into(),
        text: "Synthetic follow-up".into(),
    };
    let posted = if waiting == WaitingPost::LegacyJoin {
        f.store
            .admit_authenticated_attributed(
                &browser,
                &f.owner,
                &f.conversation,
                &note,
                None,
                None,
                None,
                Some(InputAuthor::Owner),
                None,
            )
            .await
            .unwrap()
    } else {
        let (posted, queued) = f
            .store
            .admit_owner_post(
                &browser,
                &f.owner,
                &f.conversation,
                &note,
                None,
                Some(InputAuthor::Owner),
            )
            .await
            .unwrap();
        assert!(queued);
        posted
    };
    let followup = ExecutionWindowRequest {
        request_key: if waiting == WaitingPost::LegacyJoin {
            "legacy-browser-window-key".into()
        } else {
            format!("owner-post:{}", posted.receipt.event_id)
        },
        input_message_id: posted.receipt.message_id.clone(),
        input_event_id: posted.receipt.event_id.clone(),
        input_request_key: note.client_message_id,
        expected_generation: 1,
        window_id: Some(a.status.window_id),
        predecessor_window_id: None,
    };
    let mut ledger = if waiting != WaitingPost::Queued {
        let (receipt, broker_key) = f
            .store
            .admit_execution_window_with_broker_key_authenticated(
                &browser,
                &f.conversation,
                &followup,
                1,
            )
            .await
            .unwrap();
        assert_eq!(receipt.status.window_id, a.status.window_id);
        let opening = manager_request(&f.owner, &request, &a.status, &request.request_key);
        let joined = manager_request(&f.owner, &followup, &receipt.status, &broker_key.unwrap());
        Some(acknowledge_join(&f.root, opening, joined))
    } else {
        None
    };
    bound
        .begin_execution_window_retirement(cap.credential(), a.status.window_id, 1, "first-boot")
        .await
        .unwrap();
    // Deterministic clock boundary, preserving the ledger's exact duration checks.
    sqlx::query("UPDATE execution_windows SET opened_at_ms=opened_at_ms-900001,work_deadline_ms=work_deadline_ms-900001,expires_at_ms=expires_at_ms-900001 WHERE id=?")
        .bind(a.status.window_id.to_string()).execute(&f.store.pool).await.unwrap();
    assert!(bound
        .retire_execution_window(
            cap.credential(),
            a.status.window_id,
            1,
            "first-boot",
            &p.run.run_id
        )
        .await
        .is_err());
    let status = f
        .store
        .execution_status(&f.owner, &f.conversation)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        status.phase,
        orkestr_v2_contracts::ExecutionPhase::AwaitingAcceptance
    );
    assert!(!f
        .store
        .execution_window_switch_ready_authenticated(&browser, &f.conversation)
        .await
        .unwrap());
    let called = std::sync::atomic::AtomicBool::new(false);
    assert!(bound
        .with_execution_fence(p, || {
            called.store(true, std::sync::atomic::Ordering::SeqCst);
            Ok::<_, ()>(())
        })
        .is_err());
    assert!(!called.load(std::sync::atomic::Ordering::SeqCst));
    f.store
        .accept_execution_authenticated(
            &browser,
            &f.conversation,
            &ExecutionAcceptanceRequest {
                run_id: p.run.run_id.clone(),
                completion_event_id: done.event_id.clone(),
                expected_revision: status.revision,
                request_key: "post-expiry-owner-accept".into(),
            },
        )
        .await
        .unwrap();
    // The pending join prevents an idle switch. Deadline retirement still
    // releases it. Trusted teardown models the boundary after reap proof.
    assert_eq!(
        f.store
            .execution_window_switch_ready_authenticated(&browser, &f.conversation)
            .await
            .unwrap(),
        waiting == WaitingPost::Queued
    );
    bound
        .retire_terminal_supervisor(cap.credential(), &p.run.run_id)
        .await
        .unwrap();
    let (retired, handoff) = bound
        .retire_execution_window(
            cap.credential(),
            a.status.window_id,
            1,
            "first-boot",
            &p.run.run_id,
        )
        .await
        .unwrap();
    assert_eq!(handoff.credential(), cap.credential());
    assert_eq!(handoff.run_id(), &p.run.run_id);
    assert_eq!(handoff.outcome(), "accepted");
    let canonical: String =
        sqlx::query_scalar("SELECT event_id FROM production_acceptances WHERE run_id=?")
            .bind(p.run.run_id.to_string())
            .fetch_one(&f.store.pool)
            .await
            .unwrap();
    assert_eq!(handoff.terminal_event_id().to_string(), canonical);
    assert_ne!(handoff.terminal_event_id(), &done.event_id);
    // The manager replay reads exactly this committed decision back.
    assert_eq!(
        f.store
            .closed_execution_window_retirement_authenticated(
                &browser,
                &f.conversation,
                a.status.window_id,
                1,
            )
            .await
            .unwrap(),
        Some(ClosedExecutionWindowRetirement {
            outcome: orkestr_v2_contracts::ExecutionWindowTerminalOutcome::Accepted,
            run_id: p.run.run_id.clone(),
            terminal_event_id: handoff.terminal_event_id().clone(),
        })
    );
    assert_eq!(
        f.store
            .closed_execution_window_retirement_authenticated(
                &browser,
                &f.conversation,
                a.status.window_id,
                2,
            )
            .await
            .unwrap(),
        None
    );

    if waiting == WaitingPost::LegacyJoin {
        // The Core join was released and the caller only holds its exact
        // original request. The broker still remembers that admission.
        let recovered = f
            .store
            .enqueue_stale_owner_post_authenticated(&browser, &f.conversation, &followup)
            .await
            .unwrap();
        assert_eq!(recovered.request_key, followup.request_key);
    }
    let queue = f
        .store
        .execution_window_queue_authenticated(&browser, Some(&f.conversation))
        .await
        .unwrap();
    assert_eq!(queue.len(), 1);
    let row = &queue[0];
    assert_eq!(row.input_event_id, posted.receipt.event_id);
    let next = ExecutionWindowRequest {
        request_key: row.request_key.clone(),
        input_message_id: row.input_message_id.clone(),
        input_event_id: row.input_event_id.clone(),
        input_request_key: row.input_request_key.clone(),
        expected_generation: 1,
        predecessor_window_id: Some(a.status.window_id),
        window_id: None,
    };
    let (b, broker_key) = f
        .store
        .admit_execution_window_with_broker_key_authenticated(&browser, &f.conversation, &next, 1)
        .await
        .unwrap();
    assert_eq!(b.request_key, row.request_key);
    if let Some(mut ledger) = ledger.take() {
        let broker_key = broker_key.unwrap();
        let successor = manager_request(&f.owner, &next, &b.status, &broker_key);
        writeln!(
            ledger.stdin.take().unwrap(),
            "{}",
            serde_json::json!([
                successor,
                handoff.run_id(),
                handoff.terminal_event_id(),
                "accepted"
            ]),
        )
        .unwrap();
        let reply = ledger.wait_with_output().unwrap();
        assert!(
            reply.status.success(),
            "{}",
            String::from_utf8_lossy(&reply.stderr)
        );
        let expected_key = if waiting == WaitingPost::LegacyJoin {
            format!("owner-post:recovered:{}", row.input_event_id)
        } else {
            format!("{}:retry1", row.request_key)
        };
        assert_eq!(broker_key, expected_key);
    }
    let new_cap = retired
        .issue_execution_window_credential(
            handoff.credential(),
            b.status.window_id,
            2,
            "second-boot",
            b.status.expires_at_ms,
            &"f".repeat(64),
        )
        .await
        .unwrap();
    let config = fixtures::config(ProductionTakeover::ExpiredPredecessor {
        incarnation_id: retired.supervisor_incarnation().unwrap().into(),
    });
    let (new_store, metadata) = f
        .store
        .reattach_terminal_supervisor(new_cap.credential(), config, &p.run.run_id)
        .await
        .unwrap();
    assert_eq!(
        metadata.binding().native_session_id,
        p.binding.native_session_id
    );
    new_store
        .activate_execution_window(new_cap.credential(), b.status.window_id, 2, "second-boot")
        .await
        .unwrap();
    let binding = metadata.binding();
    let claim = new_store
        .claim_next(
            &f.owner,
            &f.conversation,
            &binding.session_id,
            Duration::from_secs(30),
        )
        .await
        .unwrap()
        .unwrap();
    assert_eq!(claim.event_id, posted.receipt.event_id);
    new_store
        .admit_run(
            &claim,
            &binding.session_id,
            binding.generation,
            "posted-successor-run",
        )
        .await
        .unwrap();
    let admitted_runs: Vec<String> =
        sqlx::query_scalar("SELECT role FROM production_runs WHERE event_id=?")
            .bind(posted.receipt.event_id.to_string())
            .fetch_all(&f.store.pool)
            .await
            .unwrap();
    assert_eq!(admitted_runs, ["deep"]);
    assert!(new_store
        .claim_next(
            &f.owner,
            &f.conversation,
            &binding.session_id,
            Duration::from_secs(30)
        )
        .await
        .unwrap()
        .is_none());
    assert!(retired
        .mark_execution_window_uncertain(handoff.credential(), a.status.window_id, 1, "first-boot")
        .await
        .is_err());
}

fn manager_request(
    owner: &OwnerId,
    request: &ExecutionWindowRequest,
    status: &ExecutionWindowStatus,
    broker_key: &str,
) -> serde_json::Value {
    serde_json::json!({
        "version": 1, "operation": "admit",
        "owner_id": owner, "conversation_id": status.conversation_id,
        "request_id": broker_key, "window_id": status.window_id,
        "generation": status.generation, "expected_generation": request.expected_generation,
        "input_message_id": request.input_message_id, "input_event_id": request.input_event_id,
        "input_request_key": request.input_request_key,
        "predecessor_window_id": request.predecessor_window_id,
        "opened_at_ms": status.opened_at_ms, "work_deadline_ms": status.work_deadline_ms,
        "expires_at_ms": status.expires_at_ms,
    })
}

fn acknowledge_join(root: &Path, opening: serde_json::Value, joined: serde_json::Value) -> Child {
    let mut ledger = Command::new("python3")
        .args(["-I", "-S", "-B"])
        .arg(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../tests/platform_stop_manager.py"
        ))
        .arg(root.join("owner-post-broker.sqlite3"))
        .arg(serde_json::json!([opening, joined]).to_string())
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
    ledger
}
