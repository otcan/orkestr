//! Local API with separate machine Bearer and browser cookie authentication.
mod static_ui;
use axum::{
    extract::{DefaultBodyLimit, State},
    http::{header, HeaderMap, StatusCode},
    middleware,
    response::{IntoResponse, Response},
    routing::{delete, get, post},
    Json, Router,
};
use orkestr_v2_application::StoreError;
use orkestr_v2_contracts::*;
use orkestr_v2_store_sqlite::Store;
pub use static_ui::with_static_ui;
use std::{
    sync::Arc,
    time::{Duration, Instant},
};
use tokio::sync::Mutex;
use uuid::Uuid;
mod accepted_results_http;
mod agent_attachments_http;
mod agent_timers_http;
mod app_links_http;
mod archived_history_http;
pub mod attachment_keys_http;
mod attachment_transfer;
mod auth;
mod auth_limits;
mod automatic_reply_control;
mod beta_config;
mod beta_discovery_http;
mod browser;
mod browser_devices;
pub mod build_identity;
pub mod claude_execution;
pub mod control_dispatch;
pub mod control_registry;
mod conversation_grants;
mod conversation_posts_http;
mod conversation_resources_http;
mod conversation_status_http;
mod conversations_http;
mod credentials_http;
pub mod cut_release;
mod delegated_process;
pub mod deploy_drain;
mod deploy_maintenance;
mod deployment_identity;
mod desktop_broker;
mod desktop_http;
mod desktop_inventory_cache;
mod desktop_inventory_http;
mod desktop_open_http;
mod desktop_owner_actions_http;
mod desktop_reservation_http;
mod desktop_sharing_http;
mod desktop_watch_http;
mod encrypted_upload_http;
pub mod encrypted_upload_ingest;
mod execution;
mod execution_accept;
mod execution_registry;
pub mod fast_execution;
mod fast_role_settings_http;
mod fast_run_receipt_http;
pub mod google_registry_metadata;
mod held_inputs;
pub mod host_metrics;
mod intelligence_http;
pub mod ledger_binding_task;
mod ledger_http;
pub mod ledger_observer;
mod live;
pub mod live_map;
mod local_files_http;
mod local_files_waiting_http;
mod memory_service;
pub mod message_attachments;
mod message_receipt_observer;
#[cfg(test)]
mod message_receipt_test_support;
mod message_revisions_http;
mod message_times_http;
mod native_attach;
mod native_attach_http;
pub mod observability;
pub mod offline_python;
pub mod owned_children;
pub mod owned_execution;
mod owner_password;
mod private_file;
#[cfg(test)]
mod provider_handoff_http_tests;
mod provider_payload;
mod provider_policy;
#[cfg(test)]
mod provider_policy_http_tests;
pub mod provider_quota_http;
mod provider_sign_in_http;
pub mod push_http;
pub mod push_notify;
pub mod push_send;
pub mod push_vapid;
mod release_interruption;
mod resource_health;
mod response_shaping;
pub mod restricted_http;
mod retired_inputs;
mod routes;
mod run_updates_http;
mod service_credentials;
mod sidebar_http;
mod sidebar_v1;
mod sites_http;
mod source_intake_http;
mod source_receipts_http;
mod steering_http;
mod steering_registry;
pub mod stop_execution;
mod task_center_enrollment_http;
mod task_center_http;
#[cfg(test)]
mod task_center_http_tests;
mod thread_asks_http;
pub mod thread_icons;
pub mod timer_bootstrap;
mod timer_capabilities_http;
pub mod timer_http;
mod timer_lifecycle;
mod tracker_actions_http;
mod tracker_automation_http;
mod tracker_http;
mod tracker_mail_runtime;
mod tracker_mail_sources;
pub mod tracker_scan_pool;
mod v1_links;
mod v1_manage_http;
mod v1_workers_http;
mod vault_http;
pub mod whatsapp_chats;
mod whatsapp_chats_http;
mod window_http;
mod window_runtime;
mod worker_discovery;
pub mod worker_execution;
pub mod worker_tasks;
mod workspace_exec;
mod workspace_files_http;

#[derive(Clone)]
pub struct AppState {
    pub store: Store,
    tracker_mail: Arc<tracker_mail_runtime::TrackerMailRuntime>,
    executions: execution_registry::ExecutionRegistry,
    fast_executions: execution_registry::ExecutionRegistry,
    window_handles: Option<window_runtime::handles::Handles>,
    initial_window: Option<Arc<window_runtime::initial::InitialAuthority>>,
    window_controller: Option<Arc<window_runtime::Controller>>,
    bootstrap_token: Arc<String>,
    origin: Arc<String>,
    authority: Arc<String>,
    /// Independent setup, password and service authentication budgets.
    auth_limits: auth_limits::AuthBudgets,
    resources: resource_health::ResourceSampler,
    provider_quota: Option<Arc<provider_quota_http::Source>>,
    provider_sign_in: Option<Arc<dyn provider_sign_in_http::Port>>,
    timers: timer_http::DurableOwnerController,
    live_map: Option<Arc<std::path::PathBuf>>,
    desktop_broker: Option<Arc<desktop_broker::Broker>>,
    sidebar_v1: sidebar_v1::V1Cache,
    message_receipts: message_receipt_observer::Observer,
    v1_uploads: message_attachments::V1Uploads,
    attachment_export: Option<Arc<message_attachments::ExportDir>>,
    attachment_ingest: Option<Arc<encrypted_upload_ingest::Ingest>>,
    v1_chat_icons: Option<Arc<std::path::PathBuf>>,
    /// "New WhatsApp chat": owner numbers, accounts and the adapter client.
    whatsapp_chats: Option<Arc<whatsapp_chats::WhatsAppChats>>,
    /// Linked V1 timers created per owner request (idempotent create).
    v1_timers: v1_manage_http::CreatedTimers,
    /// Whether this installation can run a conversation's turns on Claude.
    claude_turns: bool,
    /// Restricted-thread broker task and its endpoints (private configuration).
    restricted: Option<Arc<restricted_http::RestrictedRuntime>>,
    /// Operator deploy drain shared by window admission and timer fires.
    deploy_drain: Arc<deploy_drain::DeployDrain>,
    /// Root-recorded release interruptions (ORK-792); unconfigured by default.
    release_interruptions: Option<Arc<release_interruption::ReleaseInterruptions>>,
    /// Release cuts whose holds this process releases (ORK-902).
    cut_releases: Arc<cut_release::CutReleases>,
    /// Root-recorded native-attach holds (`orkestr attach`); unconfigured by default.
    native_attach: Option<Arc<native_attach::NativeAttachHolds>>,
    password_rotation_ready: bool,
    provider_policy: Option<beta_config::provider_routing::ProviderRouting>,
    /// Stored-login reader (trusted startup file); unconfigured by default.
    vault_reader: Arc<vault_http::ReaderState>,
    /// The credentials page's store (ORK-826): the built-in vault by default.
    credentials: credentials_http::Backend,
    /// Where the host's sites catalog is read (ORK-834); none until startup names it.
    sites: sites_http::SitesCatalog,
    /// Where the host's list of the owner's tools and apps is read; none
    /// until startup names it.
    app_links: app_links_http::AppLinks,
    /// Reads a conversation's working folder for the Files panel; none: the
    /// panel says this host cannot show it.
    workspace_reader: Option<Arc<dyn workspace_files_http::reader::Reader>>,
    /// Browser live channels (WebSocket and event-stream push).
    live: Arc<live::Hub>,
    /// Web Push for remembered devices; none: `ORKESTR_PUSH=off` (or not
    /// configured by startup).
    push: Option<Arc<push_http::Push>>,
}
impl AppState {
    /// Asks every open browser live channel to close (server shutdown), so
    /// browsers reconnect to the next process instead of waiting it out.
    pub fn close_live_channels(&self) {
        self.live.close_all();
    }
    /// Trusted startup: Web Push for remembered devices (`ORKESTR_PUSH`).
    pub fn with_push(mut self, push: push_http::Push) -> Self {
        self.push = Some(Arc::new(push));
        self
    }
    /// Trusted startup: the "needs you" notifier, only when push is on.
    /// Returns whether it was started.
    pub fn start_push_notifier(&self, home: &std::path::Path) -> Result<bool, &'static str> {
        let Some(push) = self.push.clone() else {
            return Ok(false);
        };
        let notifier = Arc::new(push_notify::Notifier::new(push_send::Sender::new()?, home));
        tokio::spawn(notifier.run(push, self.store.clone()));
        Ok(true)
    }
    /// Trusted operator assertion after all unattended consumers use service credentials.
    pub fn with_password_rotation_ready(mut self) -> Self {
        self.password_rotation_ready = true;
        self
    }
    /// The process-wide deploy drain (inert until bound to a home directory).
    pub fn deploy_drain(&self) -> Arc<deploy_drain::DeployDrain> {
        self.deploy_drain.clone()
    }
    pub async fn shutdown_tracker_reads(&self) -> Result<(), &'static str> {
        self.tracker_mail.shutdown().await
    }
    pub async fn shutdown_beta_window(&self) -> Result<(), &'static str> {
        match &self.window_controller {
            Some(controller) => controller.shutdown().await,
            None => Ok(()),
        }
    }
    /// Load only the operator-selected private beta configuration at startup.
    pub fn with_beta_config_file(
        self,
        path: &std::path::Path,
        home: &std::path::Path,
    ) -> Result<Self, &'static str> {
        let config = beta_config::loading::load(path, home)?;
        if config
            .host_full_access
            .as_ref()
            .or(config.managed_host.as_ref())
            .is_some_and(|access| access.providers)
        {
            // Operator opt-in, before any provider session exists.
            orkestr_runtime::provider_access::enable_host_full_access();
        }
        if let Some(fallback) = &config.capacity_fallback {
            // Validated by loading; operator policy before any provider session.
            orkestr_runtime::capacity_fallback::install(fallback.policy()?);
        }
        if let Some(model) = &config.codex_default_model {
            // Validated by loading; before any Deep or Worker dispatch.
            orkestr_v2_store_sqlite::configure_codex_default_model(model)?;
        }
        let stat = std::fs::read_to_string("/proc/self/stat")
            .map_err(|_| "beta manager parent unavailable")?;
        let (_, fields) = stat
            .rsplit_once(") ")
            .ok_or("beta manager parent unavailable")?;
        let parent = fields
            .split_whitespace()
            .nth(1)
            .ok_or("beta manager parent unavailable")?
            .parse::<u32>()
            .map_err(|_| "beta manager parent unavailable")?;
        self.with_beta_config(&config, home, parent)
    }

    /// Trusted startup only. Configuration is never accepted from an HTTP body.
    pub(crate) fn with_beta_config(
        mut self,
        config: &beta_config::BetaConfig,
        home: &std::path::Path,
        manager_pid: u32,
    ) -> Result<Self, &'static str> {
        if self.initial_window.is_some() || self.window_handles.is_some() {
            return Err("beta configuration already installed");
        }
        // Root maintenance is installed before any dispatcher, timer or listener.
        self.deploy_drain
            .bind_maintenance(config.deploy_maintenance_marker.as_deref(), home)?;
        self.release_interruptions = config
            .release_interruption_dir
            .as_deref()
            .map(|dir| release_interruption::ReleaseInterruptions::bind(dir, home).map(Arc::new))
            .transpose()?;
        // Every window controller, dispatcher and Deep factory reads the same
        // Root-recorded holds through the configuration it is built from.
        self.native_attach = config
            .native_attach_dir
            .as_deref()
            .map(|dir| native_attach::NativeAttachHolds::bind(dir, home).map(Arc::new))
            .transpose()?;
        let mut config = config.clone();
        config.native_attach = self.native_attach.clone();
        let config = &config;
        self.provider_policy = config.provider_routing.clone();
        let initial = window_runtime::initial::InitialAuthority::new(config)?;
        let handles = window_runtime::handles::Handles::new(
            config.owner_id.clone(),
            config.conversation_id.clone(),
        )?;
        let initial = Arc::new(initial);
        let manager = window_runtime::manager_client::ManagerClient::new(
            config.manager_socket.clone(),
            config.owner_id.clone(),
            config.conversation_id.clone(),
            manager_pid,
        )
        .map_err(|_| "beta manager identity refused")?;
        self.provider_sign_in = Some(Arc::new(provider_sign_in_http::ManagerPort(
            manager.clone(),
        )));
        let controller = Arc::new(
            window_runtime::Controller::new(
                config.clone(),
                home.to_owned(),
                self.store.clone(),
                initial.clone(),
                handles.clone(),
                manager,
            )?
            .with_deploy_drain(self.deploy_drain.clone())
            .with_cut_releases(self.cut_releases.clone()),
        );
        controller.start_dispatcher();
        self.window_controller = Some(controller);
        self.initial_window = Some(initial);
        self.window_handles = Some(handles);
        // An installed Claude window runtime is the Claude turn path for the
        // owner's per-conversation provider setting.
        if config.claude.is_some() {
            self = self.with_claude_turns();
        }
        Ok(self)
    }
    /// Trusted startup only: V1's saved chat icon directory (read-only).
    pub fn with_v1_chat_icons(mut self, dir: std::path::PathBuf) -> Self {
        self.v1_chat_icons = Some(Arc::new(dir));
        self
    }
    /// Trusted startup only: where attached files are written for the provider.
    pub fn with_attachment_export(mut self, export: message_attachments::ExportDir) -> Self {
        self.attachment_export = Some(Arc::new(export));
        self
    }
    pub fn with_attachment_ingest_file(
        mut self,
        path: &std::path::Path,
    ) -> Result<Self, &'static str> {
        self.attachment_ingest = Some(Arc::new(encrypted_upload_ingest::Ingest::load(path)?));
        Ok(self)
    }
    pub fn with_attachment_ingest_home(
        mut self,
        home: &std::path::Path,
    ) -> Result<Self, &'static str> {
        self.attachment_ingest = Some(Arc::new(encrypted_upload_ingest::Ingest::provision(
            &home.join("keys/attachment-ingest.age"),
        )?));
        Ok(self)
    }
    pub fn with_provider_quota_file(
        mut self,
        path: &std::path::Path,
    ) -> Result<Self, &'static str> {
        self.provider_quota = Some(Arc::new(provider_quota_http::Source::load(path)?));
        Ok(self)
    }
    /// Trusted startup only: the private V1 desktop broker client configuration.
    pub fn with_desktop_broker_file(
        mut self,
        path: &std::path::Path,
    ) -> Result<Self, &'static str> {
        self.desktop_broker = Some(Arc::new(desktop_broker::Broker::load(path)?));
        Ok(self)
    }
    /// Trusted startup only: the private "New WhatsApp chat" configuration
    /// (owner numbers, accounts, adapter URL and token).
    pub fn with_whatsapp_chats_file(
        mut self,
        path: &std::path::Path,
    ) -> Result<Self, &'static str> {
        self.whatsapp_chats = Some(Arc::new(whatsapp_chats::WhatsAppChats::load(path)?));
        Ok(self)
    }
    /// The Deep house rules (ORK-794) from the configured agent grants: the
    /// reply attachment command for turns that carry no chat rules. The server
    /// binary installs them once at startup.
    pub fn deep_house_rules(
        &self,
    ) -> Option<orkestr_runtime::execution::house_rules::DeepHouseRules> {
        Some(self.whatsapp_chats.as_ref()?.agent_timers()?.house_rules())
    }
    /// Trusted startup only: the Claude execution path for conversation turns
    /// is installed, so owners may select Claude in conversation settings.
    pub fn with_claude_turns(mut self) -> Self {
        self.claude_turns = true;
        self
    }
    /// The ordinary server owns the bounded controller task and its shutdown.
    /// With a beta window runtime, every timer occurrence also queues its Deep
    /// turn and wakes the window dispatcher; otherwise only the input is admitted.
    pub fn start_timers(
        &self,
        supervisor: Option<Store>,
        bootstrap: timer_bootstrap::TimerSupervisorBootstrap,
    ) -> timer_lifecycle::TimerTask {
        timer_lifecycle::TimerTask::start(
            supervisor,
            bootstrap,
            self.durable_controller(),
            self.timers.ready.clone(),
        )
    }
    /// The controller of each timer supervisor lifecycle: the deploy drain's
    /// pause, tracker mail, the release cuts this process accepted (ORK-902,
    /// for the ledger pass) and window dispatch.
    pub(crate) fn durable_controller(
        &self,
    ) -> impl Fn(Store) -> timer_http::durable::DurableTimerController + Send + 'static {
        let drain = self.deploy_drain.clone();
        let tracker_mail = self.tracker_mail.clone();
        let cut_releases = self.cut_releases.clone();
        let window = self.window_controller.as_ref().map(Arc::downgrade);
        move |supervisor| {
            let drain = drain.clone();
            // A deploy drain defers fires: due occurrences stay due in Core.
            let mut controller = timer_http::durable::DurableTimerController::new(supervisor)
                .with_pause(Arc::new(move || drain.is_draining()))
                .with_tracker_mail(tracker_mail.clone())
                .with_cut_releases(cut_releases.clone());
            if let Some(window) = window.clone() {
                controller = controller.with_window_dispatch(Arc::new(move || {
                    if let Some(window) = window.upgrade() {
                        window.wake_dispatcher();
                    }
                }));
            }
            controller
        }
    }
    pub fn new(
        store: Store,
        bootstrap_token: String,
        origin: String,
    ) -> Result<Self, &'static str> {
        if bootstrap_token.len() < 32 {
            return Err("bootstrap token needs at least 32 characters");
        }
        let uri: axum::http::Uri = origin.parse().map_err(|_| "invalid origin")?;
        if !matches!(uri.scheme_str(), Some("http" | "https"))
            || uri.path_and_query().is_some_and(|p| p.as_str() != "/")
            || origin.ends_with('/')
        {
            return Err("origin must be an http(s) origin without path");
        }
        let authority = uri
            .authority()
            .ok_or("origin needs authority")?
            .as_str()
            .to_owned();
        if authority.contains('@') {
            return Err("origin cannot contain user information");
        }
        Ok(Self {
            timers: timer_http::DurableOwnerController::new(store.clone()),
            tracker_mail: Arc::new(tracker_mail_runtime::TrackerMailRuntime::new()?),
            store,
            executions: execution_registry::ExecutionRegistry::default(),
            fast_executions: execution_registry::ExecutionRegistry::default(),
            window_handles: None,
            initial_window: None,
            window_controller: None,
            bootstrap_token: Arc::new(bootstrap_token),
            origin: Arc::new(origin),
            authority: Arc::new(authority),
            auth_limits: auth_limits::AuthBudgets::configured(|name| std::env::var(name).ok()),
            resources: resource_health::ResourceSampler::new(),
            provider_quota: None,
            provider_sign_in: None,
            live_map: None,
            desktop_broker: None,
            sidebar_v1: sidebar_v1::V1Cache::default(),
            message_receipts: message_receipt_observer::Observer::default(),
            v1_uploads: Default::default(),
            attachment_export: None,
            attachment_ingest: None,
            v1_chat_icons: None,
            whatsapp_chats: None,
            password_rotation_ready: false,
            provider_policy: None,
            vault_reader: Arc::default(),
            credentials: Default::default(),
            sites: Default::default(),
            app_links: Default::default(),
            workspace_reader: None,
            v1_timers: Default::default(),
            claude_turns: false,
            restricted: None,
            deploy_drain: Arc::default(),
            release_interruptions: None,
            cut_releases: Arc::default(),
            native_attach: None,
            live: Arc::default(),
            push: None,
        })
    }
}
#[derive(Debug)]
pub struct Error(StatusCode, &'static str, &'static str);
impl IntoResponse for Error {
    fn into_response(self) -> Response {
        (
            self.0,
            Json(ApiError {
                code: self.1.into(),
                message: self.2.into(),
                // The id the observing layer returns in `x-request-id`.
                request_id: observability::request_id()
                    .unwrap_or_else(|| Uuid::new_v4().to_string()),
                retryable: self.0 == StatusCode::SERVICE_UNAVAILABLE,
            }),
        )
            .into_response()
    }
}
impl From<StoreError> for Error {
    fn from(e: StoreError) -> Self {
        match e {
            StoreError::ProviderGenerationMismatch => Self(
                StatusCode::CONFLICT,
                "provider_generation_changed",
                "Conversation provider changed before input admission",
            ),
            StoreError::SourceSuperseded => Self(
                StatusCode::CONFLICT,
                "source_superseded",
                "Source run no longer takes continuations",
            ),
            StoreError::Invalid => Self(
                StatusCode::BAD_REQUEST,
                "invalid_input",
                "Invalid input or cursor",
            ),
            StoreError::Conflict => Self(
                StatusCode::CONFLICT,
                "idempotency_conflict",
                "Request key already used with different content",
            ),
            StoreError::NotFound => {
                Self(StatusCode::NOT_FOUND, "not_found", "Conversation not found")
            }
            StoreError::AlreadySetup => Self(
                StatusCode::CONFLICT,
                "already_setup",
                "Administrator already exists",
            ),
            StoreError::Unavailable => Self(
                StatusCode::SERVICE_UNAVAILABLE,
                "store_unavailable",
                "Storage unavailable",
            ),
        }
    }
}
pub(crate) fn unauthorized() -> Error {
    Error(
        StatusCode::UNAUTHORIZED,
        "unauthorized",
        "Authentication required",
    )
}
/// Machine credentials and Bearer authority cannot be used by Origin-bearing clients.
pub(crate) fn machine_request(headers: &HeaderMap) -> Result<(), Error> {
    if headers.contains_key(header::ORIGIN) {
        return Err(Error(
            StatusCode::FORBIDDEN,
            "machine_origin_rejected",
            "Machine authentication requires no Origin header",
        ));
    }
    Ok(())
}
pub(crate) async fn owner(state: &AppState, headers: &HeaderMap) -> Result<OwnerId, Error> {
    if headers.contains_key(header::COOKIE) {
        if headers.contains_key(header::AUTHORIZATION) {
            return Err(unauthorized());
        }
        return browser::owner(state, headers).await;
    }
    machine_request(headers)?;
    let token = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.strip_prefix("Bearer "))
        .filter(|s| s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit()))
        .ok_or_else(unauthorized)?;
    state
        .store
        .authenticate(token)
        .await?
        .ok_or_else(unauthorized)
}
async fn guard(
    State(state): State<AppState>,
    request: axum::extract::Request,
    next: middleware::Next,
) -> Response {
    if let Some(origin) = request.headers().get(header::ORIGIN) {
        if origin.to_str().ok() != Some(state.origin.as_str()) {
            return Error(StatusCode::FORBIDDEN, "origin_rejected", "Origin rejected")
                .into_response();
        }
    }
    if let Err(error) = browser::guard(
        &state,
        request.method(),
        request.uri().path(),
        request.headers(),
    )
    .await
    {
        return error.into_response();
    }
    // V1 desktop acquire (and a renewing heartbeat) can take 8-20 s while V1
    // prepares the desktop. Dropping it at 10 s would leave a V1 lease that
    // V2 never recorded, so these two get a longer, still bounded deadline.
    let deadline = if encrypted_attachment_slow_path(request.method(), request.uri().path()) {
        // Only an authenticated native upload's bounded verification/export
        // operation gets this allowance. Chunks and every other route retain
        // their existing limits; cancellation drops the private temporary file.
        if owner(&state, request.headers()).await.is_err() {
            return unauthorized().into_response();
        }
        Duration::from_secs(15 * 60)
    } else if match desktop_open_http::authenticated_slow_path(
        &state,
        request.method(),
        request.uri().path(),
        request.headers(),
    )
    .await
    {
        Ok(value) => value,
        Err(error) => return error.into_response(),
    } {
        Duration::from_secs(50)
    } else if desktop_slow_path(request.uri().path()) {
        Duration::from_secs(60)
    } else {
        Duration::from_secs(10)
    };
    let keeps_cache = own_cache_control(request.uri().path());
    let mut response = match tokio::time::timeout(deadline, next.run(request)).await {
        Ok(response) => response,
        Err(_) => {
            return Error(
                StatusCode::REQUEST_TIMEOUT,
                "request_timeout",
                "Request deadline exceeded",
            )
            .into_response()
        }
    };
    if !(keeps_cache && response.headers().contains_key(header::CACHE_CONTROL)) {
        response
            .headers_mut()
            .insert(header::CACHE_CONTROL, "no-store".parse().unwrap());
    }
    response
        .headers_mut()
        .insert(header::X_CONTENT_TYPE_OPTIONS, "nosniff".parse().unwrap());
    response
}
/// Routes whose own `Cache-Control` stands: thread icons (cached privately
/// for an hour, so a re-mounted avatar is not fetched again) and the live
/// event stream (`no-transform` for buffering proxies). Every other API
/// response is `no-store`.
fn own_cache_control(path: &str) -> bool {
    path.starts_with("/api/v2/thread-icons/") || path == "/api/v2/live/events"
}

#[test]
fn only_icons_and_the_live_stream_keep_their_cache_header() {
    assert!(own_cache_control("/api/v2/thread-icons/0123456789abcdef"));
    assert!(own_cache_control("/api/v2/live/events"));
    assert!(!own_cache_control("/api/v2/live"));
    assert!(!own_cache_control("/api/v2/attachments/x"));
    assert!(!own_cache_control("/api/v2/sidebar"));
}
fn encrypted_attachment_slow_path(method: &axum::http::Method, path: &str) -> bool {
    if *method != axum::http::Method::POST {
        return false;
    }
    let parts: Vec<_> = path.trim_start_matches('/').split('/').collect();
    match parts.as_slice() {
        ["api", "v2", "conversations", conversation, "encrypted-uploads", upload, "attachment"] => {
            [conversation, upload]
                .iter()
                .all(|v| uuid::Uuid::parse_str(v).is_ok_and(|id| !id.is_nil()))
        }
        _ => false,
    }
}

#[test]
fn encrypted_upload_attachment_deadline_is_exact_post_and_valid_scopes_only() {
    use axum::http::Method;
    let path="/api/v2/conversations/00000000-0000-4000-8000-000000000001/encrypted-uploads/00000000-0000-4000-8000-000000000002/attachment";
    assert!(encrypted_attachment_slow_path(&Method::POST, path));
    assert!(!encrypted_attachment_slow_path(&Method::GET, path));
    assert!(!encrypted_attachment_slow_path(
        &Method::POST,
        &path.replace("/attachment", "/complete")
    ));
    assert!(!encrypted_attachment_slow_path(
        &Method::POST,
        &path.replace("00000000-0000-4000-8000-000000000001", "invalid")
    ));
    assert!(!encrypted_attachment_slow_path(
        &Method::POST,
        &path.replace(
            "00000000-0000-4000-8000-000000000002",
            "00000000-0000-0000-0000-000000000000"
        )
    ));
}
/// `/api/v2/conversations/{id}/desktops/{slug}/acquire` or `/heartbeat`.
fn desktop_slow_path(path: &str) -> bool {
    let parts: Vec<&str> = path.trim_start_matches('/').split('/').collect();
    matches!(
        parts.as_slice(),
        [
            "api",
            "v2",
            "conversations",
            _,
            "desktops",
            _,
            "acquire" | "heartbeat" | "reset"
        ] | ["api", "v2", "desktops", _, "start" | "stop" | "link"]
    )
}

#[cfg(test)]
#[test]
fn only_desktop_acquire_and_heartbeat_get_the_long_deadline() {
    assert!(desktop_slow_path(
        "/api/v2/conversations/c/desktops/pa/acquire"
    ));
    assert!(desktop_slow_path(
        "/api/v2/conversations/c/desktops/pa/heartbeat"
    ));
    assert!(!desktop_slow_path(
        "/api/v2/conversations/c/desktops/pa/release"
    ));
    assert!(!desktop_slow_path("/api/v2/conversations/c/desktops"));
    assert!(!desktop_slow_path("/api/v2/conversations/c/messages"));
}

pub fn router(state: AppState) -> Router {
    router_with_google_catalog(state, google_registry_metadata::RegistryCatalog::empty())
}
pub fn router_with_google_catalog(
    state: AppState,
    catalog: google_registry_metadata::RegistryCatalog,
) -> Router {
    Router::new()
        .route("/api/v2/health",get(|State(state): State<AppState>| async move { Json(serde_json::json!({"status":"ok","product":"orkestr-v2","contract_version":0,"fixture_mode":false,"features":native_attach_http::features(&state,&["message_author","message_revisions_v1","message_retries_v1","thread_asks","agent_timers","source_receipts_v1","root_intake_v1","fast_run_receipts_v1","provider_quotas_v1","provider_sign_in_v1","local_files_v1","local_file_writes_waiting_v1","vault_v1","held_input_lookup_v1","credentials_v1","sites_v1","app_links_v1","history_before_v1","request_metrics_v1","workspace_files_v1","run_updates_v1","live_channel_v1","browser_devices_v1","task_ledger_v1","ledger_needs_you_v2","whatsapp_needs_you_v1"]),"build":build_identity::identity(),"deployment":deployment_identity::identity()})) }))
        .route("/api/v2/setup",get(auth::setup_status).post(auth::setup))
        .route("/api/v2/session",post(auth::session))
        .route("/api/v2/machine/session",post(auth::session))
        .route("/api/v2/browser/session",post(browser::login).get(browser::session).delete(browser::logout))
        .route("/api/v2/browser/password",post(owner_password::change))
        .route("/api/v2/browser/security",get(owner_password::status))
        .route("/api/v2/browser/service-credentials",get(service_credentials::list).post(service_credentials::create))
        .route("/api/v2/browser/service-credentials/{id}",delete(service_credentials::revoke))
        .route("/api/v2/browser/devices",get(browser_devices::list))
        .route("/api/v2/browser/devices/{id}",delete(browser_devices::revoke))
        .route("/api/v2/push/vapid-key",get(push_http::vapid_key))
        .route("/api/v2/push/needs-you",get(push_http::needs_you))
        .route("/api/v2/push/subscription",get(push_http::status).put(push_http::subscribe).delete(push_http::unsubscribe))
        .route("/api/v2/machine/service-session",post(service_credentials::exchange))
        .route("/api/v2/projects",get(routes::projects).post(routes::create_project))
        .route("/api/v2/resources",get(resource_health::resources))
        .route("/api/v2/provider-quotas",get(provider_quota_http::read))
        .route("/api/v2/live-map",get(live_map::read))
        .route("/api/v2/conversations/{id}",get(routes::snapshot))
        .route("/api/v2/conversations",get(conversations_http::list).post(conversations_http::create))
        .route("/api/v2/conversations/{id}/accepted-results",get(accepted_results_http::read))
        .route("/api/v2/conversations/{id}/updates",get(run_updates_http::read))
        .route("/api/v2/beta",get(beta_discovery_http::read))
        .route("/api/v2/conversations/{id}/intelligence",get(intelligence_http::read))
        .route("/api/v2/conversations/{id}/window",get(window_http::status).post(window_http::admit))
        .route("/api/v2/conversations/{id}/window/queue",get(window_http::queue))
        .route("/api/v2/conversations/{id}/window/reconcile",post(window_http::reconcile))
        .route("/api/v2/conversations/{id}/window/reset-native",post(window_http::reset_native))
        .route("/api/v2/conversations/{id}/provider-handoffs",post(window_http::handoff_provider))
        .route("/api/v2/conversations/{id}/provider-handoffs/{key}",get(window_http::handoff_receipt))
        .route("/api/v2/conversations/{id}/execution",get(execution::status))
        .route("/api/v2/conversations/{id}/fast/execution",get(execution::fast_status))
        .route("/api/v2/conversations/{id}/workers",get(worker_discovery::list))
        .route("/api/v2/conversations/{id}/worker-tasks",get(worker_tasks::list).post(worker_tasks::create))
        .route("/api/v2/conversations/{id}/worker-tasks/{task}/hold",post(worker_tasks::hold))
        .route("/api/v2/conversations/{id}/worker-tasks/{task}/payload",delete(worker_tasks::remove))
        .route("/api/v2/conversations/{id}/stop",post(execution::stop))
        .route("/api/v2/conversations/{id}/parallel/stop",post(execution::parallel_stop))
        .route("/api/v2/conversations/{id}/fast/stop",post(execution::fast_stop))
        .route("/api/v2/conversations/{id}/steer",post(steering_http::submit))
        .route("/api/v2/conversations/{id}/steering/{key}",get(steering_http::status))
        .route("/api/v2/conversations/{id}/accept",post(execution_accept::accept))
        .route("/api/v2/conversations/{id}/payloads",get(provider_payload::read_many))
        .route("/api/v2/conversations/{id}/payloads/{payload}",get(provider_payload::read).delete(provider_payload::remove))
        .route("/api/v2/conversations/{id}/held-inputs",get(held_inputs::read))
        .route("/api/v2/conversations/{id}/inputs/{input}/retire",post(retired_inputs::retire))
        .route("/api/v2/conversations/{id}/inputs/{input}/settle-stale",post(retired_inputs::settle_stale))
        .route("/api/v2/conversations/{id}/messages",post(routes::message))
        .route("/api/v2/conversations/{id}/messages/{message}/revisions",get(message_revisions_http::history).post(message_revisions_http::revise))
        .route("/api/v2/conversations/{id}/events",get(routes::events))
        .merge(timer_http::routes(state.timers.clone()))
        .nest("/api/v2",attachment_transfer::router())
        .nest("/api/v2",automatic_reply_control::router())
        .merge(memory_service::router(state.clone()))
        .merge(archived_history_http::router())
        .merge(source_receipts_http::router())
        .merge(source_intake_http::router())
        .merge(fast_run_receipt_http::router())
        .merge(conversation_resources_http::router())
        .merge(fast_role_settings_http::router())
        .merge(provider_sign_in_http::router())
        .merge(conversation_status_http::router())
        .merge(native_attach_http::router())
        .merge(host_metrics::router())
        .merge(observability::owner_http::router())
        .merge(desktop_http::router())
        .merge(desktop_watch_http::router())
        .merge(desktop_inventory_http::router())
        .merge(desktop_owner_actions_http::router())
        .merge(desktop_open_http::router())
        .merge(desktop_sharing_http::router())
        .merge(desktop_reservation_http::router())
        .merge(sidebar_http::router())
        .merge(message_attachments::router())
        .merge(encrypted_upload_http::router())
        .merge(attachment_keys_http::router())
        .merge(message_times_http::router())
        .merge(conversation_posts_http::router())
        .merge(tracker_http::router())
        .merge(tracker_actions_http::router())
        .merge(tracker_automation_http::router())
        .merge(thread_icons::router())
        .merge(thread_asks_http::router())
        .merge(local_files_http::router())
        .merge(local_files_waiting_http::router())
        .merge(agent_timers_http::router())
        .merge(ledger_http::router())
        .merge(task_center_http::router())
        .merge(task_center_enrollment_http::router())
        .merge(agent_attachments_http::router())
        .merge(timer_capabilities_http::router())
        .merge(v1_links::router())
        .merge(v1_manage_http::router())
        .merge(v1_workers_http::router())
        .merge(whatsapp_chats_http::router())
        .merge(restricted_http::router())
        .merge(google_registry_metadata::router(catalog))
        .merge(vault_http::router())
        .merge(credentials_http::router())
        .merge(sites_http::router())
        .merge(app_links_http::router())
        .merge(workspace_files_http::router())
        .merge(live::router())
        // Labels each matched request with its route template for logs and metrics.
        .route_layer(middleware::from_fn(observability::record_route))
        .fallback(|| async { Error(StatusCode::NOT_FOUND,"not_found","Endpoint not found") })
        .layer(DefaultBodyLimit::max(40 * 1024))
        .layer(middleware::from_fn_with_state(state.clone(),guard))
        .layer(middleware::from_fn(response_shaping::shape))
        .with_state(state)
}
