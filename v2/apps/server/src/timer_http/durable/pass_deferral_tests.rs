use super::*;

const BROKEN_STDERR_CHILD: &str = "ORKESTR_TIMER_BROKEN_STDERR_TEST";

#[tokio::test]
async fn controller_logs_retries_and_rearms_pass_outages() {
    let (store, _unbound, _, _, _, dir) = fixture().await;
    let bound = store.authorize_timer_supervisor(MACHINE).await.unwrap();
    let mut controller = DurableTimerController::new(bound);
    let (shutdown, receiver) = tokio::sync::watch::channel(false);
    let (passes, mut passed) = tokio::sync::mpsc::unbounded_channel();
    let mut started = None;
    controller.test_pass = Some(Box::new(move || {
        let start = started.get_or_insert_with(|| {
            // Pause only after the real startup and first heartbeat have completed.
            tokio::time::pause();
            Instant::now()
        });
        let second = start.elapsed().as_secs();
        let _ = passes.send(second);
        if second == 660 {
            Ok(DurableTick::default())
        } else {
            Err(HistoryError::Unavailable)
        }
    }));

    let (logs, mut logged) = tokio::sync::mpsc::unbounded_channel();
    if std::env::var_os(BROKEN_STDERR_CHILD).is_none() {
        let mut reject_first_alert = true;
        controller.test_deferral_log = Some(Box::new(move |line| {
            let accepted = !(line.contains("while heartbeat healthy")
                && std::mem::take(&mut reject_first_alert));
            logs.send((Instant::now(), line, accepted)).unwrap();
            accepted
        }));
    }

    // Keep virtual time from auto-advancing while SQLite answers on another thread.
    let (clock, hold) = std::sync::mpsc::channel::<()>();
    let mut guard = tokio::task::spawn_blocking(move || {
        let _ = hold.recv_timeout(Duration::from_secs(30));
    });
    let handle = tokio::spawn(controller.run(receiver));
    let drive = async {
        assert_eq!(passed.recv().await, Some(0));
        let start = Instant::now();
        let mut last = 0;
        for second in [
            1, 59, 60, 61, 119, 120, 540, 599, 600, 601, 602, 659, 660, 661, 662, 1260, 1261, 1262,
        ] {
            tokio::time::advance(Duration::from_secs(second - last)).await;
            assert_eq!(
                passed.recv().await,
                Some(second),
                "pass missing at {second}s"
            );
            last = second;
        }
        shutdown.send(true).unwrap();
        (start, handle.await.unwrap())
    };
    let (start, outcome) = tokio::select! {
        result = drive => result,
        _ = &mut guard => panic!("controller did not finish the scripted passes within 30s"),
    };
    drop(clock);
    guard.await.unwrap();
    tokio::time::resume();
    outcome.unwrap();
    store.close().await;
    std::fs::remove_dir_all(dir).unwrap();

    if std::env::var_os(BROKEN_STDERR_CHILD).is_some() {
        return;
    }
    let mut deferrals = Vec::new();
    let mut alerts = Vec::new();
    let mut recoveries = Vec::new();
    while let Ok((at, line, accepted)) = logged.try_recv() {
        let second = (at - start).as_secs();
        if line.contains("pass deferred") {
            deferrals.push(second);
            if second == 60 {
                assert!(line.contains("(2 deferrals suppressed)"), "{line}");
            }
        } else if line.contains("while heartbeat healthy") {
            alerts.push((second, line, accepted));
        } else {
            recoveries.push((second, line));
        }
    }
    assert_eq!(deferrals, [0, 60, 120, 540, 600, 1260]);
    assert_eq!(
        recoveries,
        [(
            660,
            "timer controller pass recovered after 660s (3 deferrals suppressed)".into()
        )]
    );
    assert_eq!(
        alerts,
        [
            (
                600,
                "timer controller pass failing for 600s while heartbeat healthy".into(),
                false
            ),
            (
                601,
                "timer controller pass failing for 601s while heartbeat healthy".into(),
                true
            ),
            (
                1261,
                "timer controller pass failing for 600s while heartbeat healthy".into(),
                true
            ),
        ]
    );
}

#[cfg(target_os = "linux")]
#[test]
fn broken_stderr_does_not_stop_controller_pass_retries() {
    let stderr = std::fs::OpenOptions::new()
        .write(true)
        .open("/dev/full")
        .unwrap();
    let child_test = format!(
        "{}::controller_logs_retries_and_rearms_pass_outages",
        module_path!().split_once("::").unwrap().1
    );
    let output = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", &child_test, "--nocapture"])
        .env(BROKEN_STDERR_CHILD, "1")
        .stderr(stderr)
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success() && stdout.contains("1 passed"),
        "{stdout}"
    );
}
