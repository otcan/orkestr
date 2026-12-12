use orkestr_v2_server::{
    build_identity,
    owned_execution::{ConfiguredExecution, ConfiguredExecutions},
    router_with_google_catalog, AppState,
};
use orkestr_v2_store_sqlite::{store_diagnostics::Operation as StoreOperation, Store};
use std::{ffi::OsStr, path::PathBuf};
mod bind_config;
#[cfg(target_os = "linux")]
mod password_recovery;
mod shutdown_signal;
fn main() -> Result<(), Box<dyn std::error::Error>> {
    let arguments = std::env::args().skip(1).collect::<Vec<_>>();
    if arguments == ["--recover-owner-password"] {
        #[cfg(target_os = "linux")]
        {
            let runtime = tokio::runtime::Builder::new_multi_thread()
                .enable_all()
                .build()?;
            let result = runtime.block_on(password_recovery::run());
            runtime.shutdown_timeout(std::time::Duration::from_secs(2));
            return result;
        }
        #[cfg(not(target_os = "linux"))]
        return Err("operator recovery requires Linux".into());
    }
    if let Some(output) = build_identity::version_output(&arguments)? {
        println!("{output}");
        return Ok(());
    }
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;
    let result = runtime.block_on(serve());
    // No detached task or blocking job may delay exit after serve() returns.
    runtime.shutdown_timeout(std::time::Duration::from_secs(2));
    result
}

/// Deep burst quiet window in ms (default 2500, 0 = off, at most 10000):
/// owner messages split by WhatsApp within this window get one Deep turn.
const DEEP_BURST_QUIET_ENV: &str = "ORKESTR_V2_DEEP_BURST_QUIET_MS";

fn deep_burst_quiet_ms(value: Option<&str>) -> i64 {
    use orkestr_v2_store_sqlite::{DEFAULT_DEEP_BURST_QUIET_MS, MAX_DEEP_BURST_QUIET_MS};
    match value.map(|v| v.trim().parse::<i64>()) {
        None => DEFAULT_DEEP_BURST_QUIET_MS,
        Some(Ok(ms)) if (0..=MAX_DEEP_BURST_QUIET_MS).contains(&ms) => ms,
        Some(_) => {
            // A typo never stops the server: keep the default and say so.
            eprintln!(
                "{DEEP_BURST_QUIET_ENV} must be 0..={MAX_DEEP_BURST_QUIET_MS}; using {DEFAULT_DEEP_BURST_QUIET_MS}"
            );
            DEFAULT_DEEP_BURST_QUIET_MS
        }
    }
}

const GOAL_COMPLETION_PILOT_ENV: &str = "ORKESTR_V2_GOAL_COMPLETION_PILOT_CONVERSATION";

fn goal_completion_pilot(
    value: Option<&OsStr>,
    native_execution: bool,
    durable_timers: bool,
) -> Option<orkestr_v2_contracts::ConversationId> {
    let value = value?;
    if !native_execution || !durable_timers {
        eprintln!("{GOAL_COMPLETION_PILOT_ENV} requires native execution and the durable timer supervisor; pilot off");
        return None;
    }
    let canonical = value.to_str().and_then(|value| {
        let id = uuid::Uuid::parse_str(value).ok()?;
        (!id.is_nil() && id.to_string() == value).then_some(id)
    });
    if canonical.is_none() {
        eprintln!("{GOAL_COMPLETION_PILOT_ENV} requires one canonical non-nil conversation UUID; pilot off");
    }
    canonical.map(orkestr_v2_contracts::ConversationId)
}

/// Agent timers' rolling 24-hour create cap: the server default (chats with
/// other people and chats without an owner setting, default 24) and the
/// default of chats the owner marked owner-only (default 200). Each is
/// `off` or 1..=10000; the hourly and live-timer caps are not configurable.
const AGENT_TIMER_DAILY_ENV: &str = "ORKESTR_V2_AGENT_TIMER_DAILY_CREATES_MAX";
const AGENT_TIMER_OWNER_ONLY_DAILY_ENV: &str =
    "ORKESTR_V2_AGENT_TIMER_OWNER_ONLY_DAILY_CREATES_MAX";

fn agent_timer_daily_caps(
    default: Option<&str>,
    owner_only: Option<&str>,
) -> orkestr_v2_contracts::AgentTimerDailyCaps {
    use orkestr_v2_contracts::parse_agent_timer_daily_cap;
    let mut caps = orkestr_v2_contracts::AgentTimerDailyCaps::default();
    for (name, value, slot) in [
        (AGENT_TIMER_DAILY_ENV, default, &mut caps.default),
        (
            AGENT_TIMER_OWNER_ONLY_DAILY_ENV,
            owner_only,
            &mut caps.owner_only,
        ),
    ] {
        let Some(value) = value else { continue };
        match parse_agent_timer_daily_cap(value) {
            Some(cap) => *slot = cap,
            // A typo never stops the server: keep the default and say so.
            None => eprintln!("{name} must be off or 1..=10000; using the default"),
        }
    }
    caps
}

fn coordinator_config_path() -> PathBuf {
    std::env::var_os("ORKESTR_V2_COORDINATOR_CONFIG_FILE")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/var/lib/orkestr-coordinator/pin/coordinator-pin.json"))
}

async fn serve() -> Result<(), Box<dyn std::error::Error>> {
    let home =
        PathBuf::from(std::env::var("ORKESTR_V2_HOME").map_err(|_| "ORKESTR_V2_HOME is required")?);
    if !home.is_absolute() {
        return Err("ORKESTR_V2_HOME must be absolute".into());
    }
    std::fs::create_dir_all(&home)?;
    let home = home.canonicalize()?;
    if let Ok(legacy) = std::env::var("ORKESTR_HOME") {
        let legacy = PathBuf::from(legacy).canonicalize()?;
        if home.starts_with(&legacy) || legacy.starts_with(&home) {
            return Err("v2 home overlaps legacy home".into());
        }
    }
    let config = bind_config::BindConfig::parse(
        std::env::var("ORKESTR_V2_BIND").ok().as_deref(),
        std::env::var("ORKESTR_V2_CONTAINER_BIND").ok().as_deref(),
        std::env::var("ORKESTR_V2_ORIGIN").ok().as_deref(),
    )?;
    let bind = config.bind;
    let token = std::env::var("ORKESTR_V2_BOOTSTRAP_TOKEN")
        .map_err(|_| "ORKESTR_V2_BOOTSTRAP_TOKEN is required")?;
    let execution_config = std::env::var_os("ORKESTR_V2_EXECUTION_CONFIG");
    let execution_set = std::env::var_os("ORKESTR_V2_EXECUTION_SET");
    let timer_config = std::env::var_os("ORKESTR_V2_TIMER_CONFIG");
    let pilot = goal_completion_pilot(
        std::env::var_os(GOAL_COMPLETION_PILOT_ENV).as_deref(),
        execution_config.is_some() ^ execution_set.is_some(),
        timer_config.is_some(),
    );
    let database = home.join("core.sqlite3");
    let store = match StoreOperation::Startup.scope(Store::open(&database)).await {
        Ok(store) => store,
        Err(error) => {
            eprintln!("orkestr-v2-server store_startup_failed outcome={error:?}");
            // Name the one refusal an owner can act on: data from a newer version.
            if let Some((recorded, known)) = StoreOperation::Startup
                .scope(Store::newer_schema(&database))
                .await
            {
                eprintln!("{}", newer_schema_message(recorded, known));
            }
            return Err("store startup failed".into());
        }
    }
    .with_deep_burst_quiet_ms(deep_burst_quiet_ms(
        std::env::var(DEEP_BURST_QUIET_ENV).ok().as_deref(),
    ))
    .with_agent_timer_daily_caps(agent_timer_daily_caps(
        std::env::var(AGENT_TIMER_DAILY_ENV).ok().as_deref(),
        std::env::var(AGENT_TIMER_OWNER_ONLY_DAILY_ENV)
            .ok()
            .as_deref(),
    ))
    .with_coordinator_config(Some(coordinator_config_path()));
    let store = match pilot {
        Some(conversation) => store.with_goal_completion_pilot(conversation),
        None => store,
    };
    // Import operator-supplied V1 browser recipients and seal plaintext residue.
    orkestr_v2_server::attachment_keys_http::startup(&store, &home).await;
    let origin = config.origin;
    let mut state = AppState::new(store.clone(), token, origin)?;
    match std::env::var("ORKESTR_V2_PASSWORD_ROTATION_READY").as_deref() {
        Ok("1") => state = state.with_password_rotation_ready(),
        Ok("0") | Err(_) => {}
        Ok(_) => return Err("ORKESTR_V2_PASSWORD_ROTATION_READY must be 0 or 1".into()),
    }
    // Web Push for remembered devices: off unless ORKESTR_PUSH=on until the
    // sender is qualified. The key is created on first use.
    if let Some(push) = orkestr_v2_server::push_http::Push::from_env(&home)? {
        // Subscriptions of expired devices, or made under a key this home no
        // longer has, are removed before anything is sent.
        orkestr_v2_server::push_http::startup(&store, &home).await?;
        state = state.with_push(push);
    }
    // "Needs you" pushes for pending approvals; only when push is on.
    state.start_push_notifier(&home)?;
    // Operator deploy drain: `<home>/deploy-drain.request` pauses admission.
    let deploy_drain = state.deploy_drain();
    deploy_drain.bind(&home);
    deploy_drain.start();
    let beta = std::env::var_os("ORKESTR_V2_BETA_CONFIG");
    if let Some(path) = &beta {
        // Timers may run beside beta windows: occurrences queue their Deep turn
        // through the same durable window queue as owner input.
        if ["ORKESTR_V2_EXECUTION_CONFIG", "ORKESTR_V2_EXECUTION_SET"]
            .iter()
            .any(|key| std::env::var_os(key).is_some())
        {
            return Err(
                "beta configuration cannot be combined with execution configuration".into(),
            );
        }
        state = state.with_beta_config_file(&PathBuf::from(path), &home)?;
    }
    if let Some(path) =
        std::env::var_os(orkestr_v2_server::owned_execution::PARALLEL_DEEP_QUOTA_FILE_ENV)
    {
        // The Codex quota projection read by the parallel Deep gate; absent,
        // the gate stays closed and no parallel turn starts.
        orkestr_v2_server::owned_execution::set_parallel_deep_quota_file(PathBuf::from(path));
    }
    if let Some(path) = std::env::var_os(orkestr_v2_server::live_map::LIVE_MAP_ENV) {
        // Opt-in: absent means the live map endpoint reports "not configured".
        state = state.with_live_map_file(&PathBuf::from(path))?;
    }
    let attachment_export = orkestr_v2_server::message_attachments::ExportDir::from_env(&home);
    let recovered =
        orkestr_v2_server::encrypted_upload_ingest::recover_export_temporaries(&attachment_export)?;
    if recovered.removed > 0 {
        eprintln!(
            "attachment recovery: removed {} abandoned private temporary files",
            recovered.removed
        );
    }
    state = state.with_attachment_export(attachment_export);
    if let Some(path) = std::env::var_os("ORKESTR_V2_ATTACHMENT_INGEST_IDENTITY_FILE") {
        state = state.with_attachment_ingest_file(&PathBuf::from(path))?;
    } else {
        state = state.with_attachment_ingest_home(&home)?;
    }
    if let Some(dir) = std::env::var_os(orkestr_v2_server::thread_icons::V1_ICONS_ENV)
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
    {
        state = state.with_v1_chat_icons(dir);
    }
    if let Some(path) = std::env::var_os(orkestr_v2_server::provider_quota_http::CONFIG_ENV) {
        state = state.with_provider_quota_file(&PathBuf::from(path))?;
    }
    if let Some(path) = std::env::var_os("ORKESTR_V2_DESKTOP_BROKER_CONFIG") {
        state = state.with_desktop_broker_file(&PathBuf::from(path))?;
    }
    if let Some(path) = std::env::var_os(orkestr_v2_server::whatsapp_chats::CONFIG_ENV) {
        state = state.with_whatsapp_chats_file(&PathBuf::from(path))?;
    }
    // Deep turns without chat rules (web-created conversations) learn the
    // reply attachment command and never link host paths (ORK-794).
    if let Some(rules) = state.deep_house_rules() {
        orkestr_runtime::execution::house_rules::set(rules);
    }
    if let Some(path) = std::env::var_os(orkestr_v2_server::restricted_http::CONFIG_ENV) {
        state = state.with_restricted_config_file(&PathBuf::from(path))?;
    }
    // Optional: a missing or refused file only turns stored-login reads off.
    state = state.with_vault_stored_login(&home);
    if let Some(reason) = state.vault_stored_login_rejection() {
        eprintln!(
            "vault: stored-login configuration refused ({reason}); stored-login reads are off"
        );
    }
    // Optional: without a file the credentials page manages the built-in vault.
    state = state.with_credentials_backend(&home);
    match state.credentials_backend_rejection() {
        Some(reason) => eprintln!(
            "credentials: configuration refused ({reason}); the credentials page reports it"
        ),
        None => eprintln!("credentials: store {}", state.credentials_backend()),
    }
    // Optional: the host's sites catalog (ORK-834), read per request; a
    // missing file lists no sites.
    state = state.with_sites_catalog(&home);
    // Optional: the host's list of the owner's tools and apps (the Apps
    // page), read per request; a missing file lists none.
    state = state.with_app_links(&home);
    // Optional: the Files panel's folder view reads through the workspace
    // reader socket; without one the panel says this host cannot show it.
    state = state.with_workspace_reader_from_env();
    let listener = tokio::net::TcpListener::bind(bind).await?;
    let catalog = match std::env::var_os("ORKESTR_V2_GOOGLE_CATALOG") {
        Some(path) => {
            orkestr_v2_server::google_registry_metadata::catalog_config::load_private_catalog(
                &PathBuf::from(path),
            )?
        }
        None => orkestr_v2_server::google_registry_metadata::RegistryCatalog::empty(),
    };
    let execution = match (execution_config, execution_set) {
        (None, None) => None,
        (Some(file), None) => {
            let execution =
                ConfiguredExecution::load(&store, &home, bind, &PathBuf::from(file)).await?;
            Some(ConfiguredExecutions::single(execution))
        }
        (None, Some(file)) => {
            Some(ConfiguredExecutions::load_set(&store, &home, bind, &PathBuf::from(file)).await?)
        }
        (Some(_), Some(_)) => return Err("select one execution configuration mode".into()),
    };
    if let Some(execution) = &execution {
        state = execution.install_control(state)?;
    }
    let timer_supervisor = match timer_config {
        Some(file) => {
            let bootstrap = orkestr_v2_server::timer_bootstrap::TimerSupervisorBootstrap::new(
                store.clone(),
                home.clone(),
                PathBuf::from(file),
            );
            let supervisor = bootstrap.acquire().await?;
            if supervisor.is_none() {
                eprintln!("timer supervisor lease busy at startup; timers disarmed");
            }
            Some((supervisor, bootstrap))
        }
        None => None,
    };
    eprintln!(
        "orkestr-v2-server schema=1 home={} bind={} execution={} connections=none",
        home.display(),
        listener.local_addr()?,
        if execution.is_some() {
            "isolated-acceptance"
        } else {
            "disabled"
        }
    );
    let beta_state = state.clone();
    let timer_state = state.clone();
    let restricted_state = state.clone();
    let mut app = router_with_google_catalog(state, catalog);
    if let Some(dist) = std::env::var_os("ORKESTR_V2_UI_DIST") {
        app = orkestr_v2_server::with_static_ui(app, &PathBuf::from(dist))?;
    }
    // Host CPU, memory, disk, network and service samples for the metrics panel.
    let host_metrics = orkestr_v2_server::host_metrics::start(&home, deploy_drain.clone());
    // Request ids, per-request logs and metrics for the API and the UI assets.
    let app = orkestr_v2_server::observability::layer(app);
    if let Ok(bind) =
        std::env::var(orkestr_v2_server::observability::metrics_http::METRICS_BIND_ENV)
    {
        // Observability never blocks serving: a bad or busy port is logged.
        match orkestr_v2_server::observability::metrics_http::parse_bind(&bind) {
            Ok(address) => {
                match orkestr_v2_server::observability::metrics_http::spawn(address).await {
                    Ok(bound) => eprintln!("orkestr-v2-server metrics=http://{bound}/metrics"),
                    Err(error) => eprintln!(
                        "orkestr-v2-server metrics=unavailable bind_error={}",
                        error.kind()
                    ),
                }
            }
            Err(reason) => eprintln!("orkestr-v2-server metrics=unavailable reason={reason:?}"),
        }
    }
    let execution = execution.map(ConfiguredExecutions::start);
    let restricted = restricted_state.start_restricted();
    // Task Ledger (ORK-888): binds the owner's own replies to ledger requests.
    let ledger_binding = orkestr_v2_server::ledger_binding_task::start(store.clone());
    // ORK-902: release the queue holds of the update's cut, before this
    // process serves anything, so the dispatcher finds their intents queued
    // (or parked for the cut turn's resume).
    let started_ms = orkestr_v2_server::ledger_observer::now_ms();
    let cut_releases = timer_state.start_cut_release(started_ms).await;
    // Task Ledger: follows queued continuations to their runs (ORK-886), and
    // wakes the window dispatcher when it puts a stranded answer back in line.
    let ledger_observer = orkestr_v2_server::ledger_observer::start_waking(
        store.clone(),
        timer_state.ledger_dispatch_wake(),
        Some(cut_releases),
    );
    let mut timers = timer_supervisor
        .map(|(supervisor, bootstrap)| timer_state.start_timers(supervisor, bootstrap));
    let (shutdown, mut requested) = tokio::sync::watch::channel(false);
    let mut serving = tokio::spawn(async move {
        // Peer addresses key the authentication limits per source.
        axum::serve(
            listener,
            app.into_make_service_with_connect_info::<std::net::SocketAddr>(),
        )
        .with_graceful_shutdown(async move {
            let _ = requested.changed().await;
        })
        .await
    });
    let completed = tokio::select! {
        result = &mut serving => Some(result),
        _ = shutdown_signal::requested() => None,
        _ = async { match &mut timers { Some(timers) => timers.stopped().await, None => std::future::pending::<()>().await } } => None,
    };
    // An open SSE connection must not delay the owned execution fence/cleanup.
    // Stop accepting HTTP and stop the supervisor before waiting for HTTP drain.
    let _ = shutdown.send(true);
    if let Some(timers) = &timers {
        timers.request_shutdown();
    }
    // Open browser live channels say goodbye now; browsers reconnect to the
    // next process instead of holding this one's drain.
    beta_state.close_live_channels();
    // Kills a running `du` so the stop never waits for a disk scan.
    host_metrics.shutdown().await;
    ledger_binding.shutdown().await;
    if let Some(restricted) = restricted {
        restricted.shutdown().await;
    }
    ledger_observer.shutdown().await;
    let beta_cleanup = beta_state.shutdown_beta_window().await;
    let timer_cleanup = match timers {
        Some(timers) => timers.shutdown().await,
        None => Ok(()),
    };
    let tracker_cleanup = timer_state.shutdown_tracker_reads().await;
    let cleanup = match execution {
        Some(execution) => execution.shutdown().await,
        None => Ok(()),
    };
    if let Some(result) = completed {
        result??;
    } else {
        match tokio::time::timeout(std::time::Duration::from_secs(2), &mut serving).await {
            Ok(result) => result??,
            Err(_) => {
                serving.abort();
                let _ = serving.await;
            }
        }
    }
    beta_cleanup?;
    timer_cleanup?;
    tracker_cleanup?;
    cleanup?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{
        agent_timer_daily_caps, coordinator_config_path, deep_burst_quiet_ms,
        goal_completion_pilot, OsStr, PathBuf,
    };

    #[test]
    fn goal_completion_pilot_needs_one_pinned_conversation_and_both_runtime_paths() {
        let id = "21516a42-b166-4a2d-b224-363ec3fe3ad3";
        assert!(goal_completion_pilot(None, true, true).is_none());
        assert!(goal_completion_pilot(Some(OsStr::new(id)), false, true).is_none());
        assert!(goal_completion_pilot(Some(OsStr::new(id)), true, false).is_none());
        for invalid in [
            "",
            "all",
            "00000000-0000-0000-0000-000000000000",
            &format!("{id},{id}"),
        ] {
            assert!(goal_completion_pilot(Some(OsStr::new(invalid)), true, true).is_none());
        }
        assert_eq!(
            goal_completion_pilot(Some(OsStr::new(id)), true, true)
                .unwrap()
                .to_string(),
            id
        );
    }

    #[test]
    fn coordinator_config_file_override() {
        const EXPECTED: &str = "ORKESTR_TEST_EXPECTED_COORDINATOR_CONFIG";
        const OVERRIDE: &str = "ORKESTR_V2_COORDINATOR_CONFIG_FILE";
        if let Some(expected) = std::env::var_os(EXPECTED) {
            assert_eq!(coordinator_config_path(), PathBuf::from(expected));
            return;
        }

        let mut child = std::process::Command::new(std::env::current_exe().unwrap());
        child.args(["--exact", "tests::coordinator_config_file_override"]);
        assert!(child
            .env_remove(OVERRIDE)
            .env(
                EXPECTED,
                "/var/lib/orkestr-coordinator/pin/coordinator-pin.json"
            )
            .status()
            .unwrap()
            .success());
        let custom = "/example/operator/coordinator-config.json";
        assert!(child
            .env(OVERRIDE, custom)
            .env(EXPECTED, custom)
            .status()
            .unwrap()
            .success());
    }

    #[test]
    fn agent_timer_daily_caps_from_env() {
        let caps = agent_timer_daily_caps(None, None);
        assert_eq!((caps.default, caps.owner_only), (Some(24), Some(200)));
        let caps = agent_timer_daily_caps(Some("48"), Some("off"));
        assert_eq!((caps.default, caps.owner_only), (Some(48), None));
        let caps = agent_timer_daily_caps(Some("0"), Some("lots"));
        assert_eq!((caps.default, caps.owner_only), (Some(24), Some(200)));
    }

    #[test]
    fn the_deep_burst_window_defaults_to_two_and_a_half_seconds_and_is_bounded() {
        assert_eq!(deep_burst_quiet_ms(None), 2_500);
        assert_eq!(
            deep_burst_quiet_ms(Some("0")),
            0,
            "0 turns burst waiting off"
        );
        assert_eq!(deep_burst_quiet_ms(Some(" 4000 ")), 4_000);
        for bad in ["-1", "10001", "2.5", "soon", ""] {
            assert_eq!(deep_burst_quiet_ms(Some(bad)), 2_500, "{bad}");
        }
    }
}

/// Startup refusal for a database written by a newer Orkestr version.
fn newer_schema_message(recorded: usize, known: usize) -> String {
    format!(
        "store startup failed: this database was written by a newer Orkestr version \
         ({recorded} schema migrations; this version knows {known}). Start the newer version \
         again, or restore the backup of the state and credentials volumes taken before \
         upgrading. An older version cannot open upgraded data."
    )
}

#[cfg(test)]
mod newer_schema_message_tests {
    #[test]
    fn names_both_counts_and_the_restore_step() {
        let message = super::newer_schema_message(105, 84);
        assert!(message.starts_with("store startup failed: "));
        assert!(message.contains("(105 schema migrations; this version knows 84)"));
        assert!(message.contains("restore the backup"));
    }
}
