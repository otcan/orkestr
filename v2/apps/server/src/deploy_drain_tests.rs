use super::*;

fn home() -> PathBuf {
    let dir = std::env::temp_dir().join(format!("deploy-drain-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir(&dir).unwrap();
    dir
}

#[test]
fn unbound_drain_is_inert() {
    let drain = DeployDrain::default();
    assert!(!drain.poll());
    assert!(!drain.is_draining());
    assert!(!drain.status().drained);
}

#[test]
fn startup_removes_a_stale_request_so_drain_never_survives_a_restart() {
    let dir = home();
    std::fs::write(dir.join(REQUEST_FILE), b"").unwrap();
    std::fs::write(dir.join(STATUS_FILE), b"{}").unwrap();
    let drain = DeployDrain::default();
    drain.bind(&dir);
    assert!(!dir.join(REQUEST_FILE).exists());
    assert!(!dir.join(STATUS_FILE).exists());
    assert!(!drain.poll());
    assert!(!drain.is_draining());
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn request_file_pauses_and_its_removal_resumes() {
    let dir = home();
    let drain = DeployDrain::default();
    drain.bind(&dir);
    std::fs::write(dir.join(REQUEST_FILE), b"").unwrap();
    assert!(drain.poll());
    assert!(drain.is_draining());
    assert!(!drain.poll(), "no change while the request stays");
    // Unknown until the window runtime observes Core: never "drained".
    let status = drain.status();
    assert!(status.draining && !status.drained);
    assert_eq!(status.unresolved_windows, -1);
    drain.observe(Some(2), Some(1));
    assert!(!drain.status().drained);
    drain.observe(Some(0), Some(3));
    let status = drain.status();
    assert!(status.drained);
    assert_eq!(status.queued_intents, 3);
    assert!(status.since_ms > 0);
    drain.write_status();
    let written: serde_json::Value =
        serde_json::from_slice(&std::fs::read(dir.join(STATUS_FILE)).unwrap()).unwrap();
    assert_eq!(written["drained"], true);
    assert_eq!(written["pid"], std::process::id());
    std::fs::remove_file(dir.join(REQUEST_FILE)).unwrap();
    assert!(drain.poll());
    assert!(!drain.is_draining());
    let status = drain.status();
    assert!(!status.draining && !status.drained);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn predicate_metadata_is_bounded_and_cannot_decide_the_drain() {
    let drain = DeployDrain::default();
    drain.set(true);
    drain.observe(Some(1), Some(3));
    let conversation = orkestr_v2_contracts::ConversationId(uuid::Uuid::new_v4());
    let mut diagnostic = DrainWindowDiagnostic::new(conversation);
    diagnostic.local_roles_ready = Some(true);
    diagnostic.core_switch_ready = Some(false);
    diagnostic.outcome = DrainWindowOutcome::CoreSwitchNotReady;
    drain.observe_diagnostics(vec![diagnostic; 65]);
    let status = drain.status();
    assert!(
        !status.drained,
        "metadata never declares an unresolved window drained"
    );
    assert_eq!(status.diagnostics.total, 65);
    assert_eq!(status.diagnostics.windows.len(), 64);
    assert!(status.diagnostics.observed_ms > 0);
    let json = serde_json::to_value(&status).unwrap();
    assert_eq!(
        json["diagnostics"]["windows"][0]["outcome"],
        "core_switch_not_ready"
    );
    assert_eq!(
        json["diagnostics"]["windows"][0]["core_switch_ready"],
        false
    );
    // Existing gate remains solely the existing authenticated unresolved count.
    drain.observe(Some(0), Some(3));
    assert!(drain.status().drained);
    drain.set(false);
    assert_eq!(drain.status().diagnostics, DrainDiagnostics::default());
}

#[test]
fn unobserved_core_predicate_stays_unknown_and_resets_between_requests() {
    let drain = DeployDrain::default();
    drain.set(true);
    let mut diagnostic =
        DrainWindowDiagnostic::new(orkestr_v2_contracts::ConversationId(uuid::Uuid::new_v4()));
    diagnostic.local_roles_ready = Some(false);
    diagnostic.outcome = DrainWindowOutcome::LocalRolesNotReady;
    drain.observe_diagnostics(vec![diagnostic]);
    let json = serde_json::to_value(drain.status()).unwrap();
    assert!(json["diagnostics"]["windows"][0]["core_switch_ready"].is_null());
    assert!(
        !drain.status().drained,
        "unknown Core count remains unknown"
    );
    drain.set(false);
    drain.set(true);
    assert_eq!(drain.status().diagnostics, DrainDiagnostics::default());
}

#[test]
fn startup_reads_the_drain_the_previous_process_was_stopped_in() {
    let dir = home();
    let status = serde_json::json!({"pid": u64::from(std::process::id()) + 1, "draining": true, "since_ms": 1_700_000_000_000_i64});
    std::fs::write(dir.join(STATUS_FILE), serde_json::to_vec(&status).unwrap()).unwrap();
    let drain = DeployDrain::default();
    drain.bind(&dir);
    let episode = drain.take_previous_episode().unwrap();
    assert_eq!(episode.since_ms, 1_700_000_000_000);
    assert!(episode.until_ms >= episode.since_ms);
    assert!(drain.take_previous_episode().is_none(), "taken once");
    // A previous process that was not draining left no drain.
    let idle = serde_json::json!({"pid": 1, "draining": false, "since_ms": 0});
    std::fs::write(dir.join(STATUS_FILE), serde_json::to_vec(&idle).unwrap()).unwrap();
    let drain = DeployDrain::default();
    drain.bind(&dir);
    assert!(drain.take_previous_episode().is_none());
    std::fs::remove_dir_all(dir).unwrap();
}

#[tokio::test]
async fn a_drain_removed_in_process_settles_before_admission_resumes() {
    let dir = home();
    let drain = Arc::new(DeployDrain::default());
    drain.bind(&dir);
    let seen = Arc::new(Mutex::new(Vec::new()));
    let (hook_seen, hook_drain) = (seen.clone(), Arc::downgrade(&drain));
    drain.set_settle_hook(Arc::new(
        move |episode: DrainEpisode| -> Pin<Box<dyn Future<Output = ()> + Send>> {
            let (seen, drain) = (hook_seen.clone(), hook_drain.clone());
            Box::pin(async move {
                // Admission is still paused while the hook runs.
                let paused = drain.upgrade().is_some_and(|d| d.is_draining());
                seen.lock().unwrap().push((episode, paused));
            })
        },
    ));
    std::fs::write(dir.join(REQUEST_FILE), b"").unwrap();
    assert!(drain.poll());
    let since = drain.status().since_ms;
    std::fs::remove_file(dir.join(REQUEST_FILE)).unwrap();
    assert!(drain.poll());
    assert!(drain.is_draining(), "paused until settled");
    drain.settle_ended().await;
    assert!(!drain.is_draining());
    let seen = seen.lock().unwrap().clone();
    assert_eq!(seen.len(), 1);
    assert_eq!(seen[0].0.since_ms, since);
    assert!(seen[0].0.until_ms >= since);
    assert!(seen[0].1);
    let status: serde_json::Value =
        serde_json::from_slice(&std::fs::read(dir.join(STATUS_FILE)).unwrap()).unwrap();
    assert_eq!(status["draining"], false);
    std::fs::remove_dir_all(dir).unwrap();
}
