//! Diagnostic repro only (lane V2, 2026-12-08); never merged.
//! A blocking pool that starts the fenced spawn later than QUEUE_DEADLINE
//! refuses the spawn after the grant was durably consumed. Nothing is logged,
//! the child never starts, and `wait_started` would report exactly
//! "owned worker never spawned".
use super::*;

#[test]
fn blocking_pool_delay_past_spawn_deadline_never_spawns_and_spends_the_grant() {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .max_blocking_threads(1)
        .enable_all()
        .build()
        .unwrap();
    runtime.block_on(async {
        let _serial = SERIAL.lock().await;
        let f = Case::new().await;
        let dispatcher = f.dispatcher();
        let source = "print('must-not-run')";
        let grant = f.grant("tool", source).await;
        let (_control, signals) = offline_python_controls();
        // Occupy the only blocking thread well past QUEUE_DEADLINE, as CPU
        // starvation or a busy blocking pool would.
        // DIAG_BLOCK_MS=50 is the negative control (below QUEUE_DEADLINE).
        let block_ms: u64 = std::env::var("DIAG_BLOCK_MS")
            .ok()
            .and_then(|value| value.parse().ok())
            .unwrap_or(1000);
        let (busy, occupied) = tokio::sync::oneshot::channel();
        let blocker = tokio::task::spawn_blocking(move || {
            busy.send(()).unwrap();
            std::thread::sleep(Duration::from_millis(block_ms));
        });
        occupied.await.unwrap();
        let started = Instant::now();
        let result = dispatcher.run(grant, signals).await;
        let elapsed = started.elapsed();
        blocker.await.unwrap();
        let (receipt, reason) = match result {
            OfflinePythonResult::Unknown { receipt, reason } => (receipt, reason),
            OfflinePythonResult::Finished { receipt, .. } => {
                panic!("spawned anyway: Finished({:?})", receipt.state)
            }
            _ => panic!("unexpected outcome"),
        };
        eprintln!(
            "repro outcome=Unknown({reason:?}) state={:?} elapsed={elapsed:?}",
            receipt.state
        );
        assert_eq!(reason, UnknownReason::SpawnDeadline);
        assert_eq!(receipt.state, OfflinePythonState::DeliveryUnknown);
        assert_eq!(dispatcher.spawned.load(Ordering::Acquire), 0);
        // The grant is spent: a replay returns the terminal receipt, no retry.
        let OfflinePythonAdmission::Existing(replay) = f
            .handle
            .delegate_offline_python(&f.token, &f.parent, "tool", source, 5000)
            .await
            .unwrap()
        else {
            panic!("consumed grant must replay its receipt");
        };
        assert_eq!(replay.state, OfflinePythonState::DeliveryUnknown);
        f.cleanup().await;
    });
}
