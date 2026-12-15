mod about;
mod acceptance_button;
mod accepted_payloads_view;
mod accepted_results_bridge;
mod accepted_results_newest;
mod accepted_results_view;
mod apps_view;
mod archived_history_view;
mod attachment_keys_view;
mod attachments_view;
mod beta_bridge;
mod beta_discovery;
mod beta_settings;
mod beta_window_view;
mod build_badge;
mod chat_files_view;
mod chat_goals;
mod chat_input_view;
mod chat_settings_view;
mod composer;
mod composer_answer;
mod composer_tools;
mod conversation_location;
mod conversation_posts_view;
mod conversation_sidebar;
mod conversation_status_poll;
mod copy_button;
mod credentials_view;
mod desk_owner_actions;
mod desk_sharing_view;
mod desktop_open_view;
mod desktop_resource_row;
mod devices_view;
mod enrollment_view;
mod execution_panel;
mod execution_poll;
mod goal_answers;
mod held_inputs_poll;
mod held_inputs_view;
mod history;
mod host_dashboard;
mod host_metrics_chart;
mod host_metrics_fetch;
mod host_metrics_panel;
mod host_metrics_poll;
mod host_metrics_view;
mod host_overview;
mod install_hint_view;
mod intelligence_view;
mod ledger_card;
mod ledger_controller;
mod ledger_detail;
mod ledger_post;
mod ledger_strip;
mod ledger_view;
mod live;
mod live_map_view;
mod local_files_view;
mod local_setup;
mod memory_export_guard;
mod memory_transport;
mod memory_view;
mod message_actions_view;
mod message_time_view;
mod model_settings_view;
mod new_whatsapp_chat;
mod operator_alerts_view;
mod orkestr_settings_view;
mod outbox_driver;
mod outbox_view;
mod owner_password_view;
mod page_memory_bridge;
mod page_request;
mod progress_view;
mod projects_view;
mod provider_handoff_view;
mod provider_quota_panel;
mod provider_sign_in_view;
mod push_optin_view;
mod reply_quote_view;
mod request_thread_view;
mod restricted_view;
mod rich_text_view;
mod run_updates_view;
mod scroll_pin;
mod sidebar_resize;
mod sites_view;
mod steering_view;
mod stop_button;
mod task_api;
mod task_center_client;
mod task_center_controller;
mod task_center_goal_editor;
mod task_center_goal_history;
mod task_center_goals;
mod task_center_rows;
mod task_center_threads;
mod task_chips;
mod task_controller;
mod task_detail_dialog;
mod task_dialogs;
mod task_panel;
mod task_plan_view;
mod thread_overview;
mod timer_bridge;
mod timer_card_view;
mod timer_detail_view;
mod timer_editor_view;
mod timer_pause_view;
mod timer_screen;
mod tracker_automation_view;
mod tracker_bridge;
mod tracker_controller;
mod tracker_poll;
mod tracker_row_view;
mod tracker_source_view;
mod tracker_table_view;
mod tracker_view;
mod transport;
mod ui_build_notice;
mod upload_progress_view;
mod v1_manage_view;
mod v1_thread_view;
mod v1_workers_view;
mod views;
mod virtual_desks_view;
mod work_view;
mod work_wait;
mod worker_tasks_panel;
mod worker_tasks_view;
mod workers_view;
mod workspace;
mod workspace_files_view;
mod workspace_navigation;
use dioxus::prelude::*;
use orkestr_v2_ui::{session_scope::SessionScope, Draft};
use serde_json::Value;
use std::collections::BTreeMap;

fn main() {
    dioxus::launch(App);
}

/// The view named by the URL fragment when the page loaded.
#[derive(Clone, Copy)]
pub struct InitialRoute(pub Signal<Option<orkestr_v2_ui::route::Route>>);

/// Owner-wide views opened from the app header (ORK-786). The workspace shows
/// them; `shown` tells the header which one is open.
#[derive(Clone, Copy)]
pub struct GlobalViews {
    /// Bumped by the header's Virtual desks button.
    pub desks: Signal<u64>,
    /// Bumped by the header's Settings button (Orkestr settings, ORK-789).
    pub settings: Signal<u64>,
    /// Bumped by Orkestr settings' "Open credentials" (ORK-826).
    pub credentials: Signal<u64>,
    /// Bumped by Orkestr settings' "Open sites" (ORK-834) and the Apps
    /// page's "All sites and versions".
    pub sites: Signal<u64>,
    /// Bumped by the header's Apps button: the owner's tools, apps and sites.
    pub apps: Signal<u64>,
    pub ledger: Signal<u64>,
    pub shown: Signal<Option<orkestr_v2_ui::route::Tab>>,
}

/// `(instance ref, thread ref)` of an old V1 deep link.
#[derive(Clone, PartialEq)]
pub struct V1Link(pub (String, String));
#[component]
fn App() -> Element {
    // The page-wide push channel every poller waits on (connects on sign-in).
    use_hook(live::install);
    let mut csrf = use_signal(String::new);
    let mut global = use_signal(String::new);
    let mut current = use_signal(String::new);
    let mut requested_conversation = use_signal(|| None::<String>);
    // An old V1 deep link (instance, thread refs), opened once the workspace mounts.
    let mut v1_link = use_signal(|| None::<V1Link>);
    use_context_provider(move || v1_link);
    let mut drafts = use_signal(BTreeMap::<String, Draft>::new);
    use_context_provider(move || drafts);
    let mut session_scope = use_signal(SessionScope::default);
    let mut saved_inputs = use_signal(orkestr_v2_ui::beta_inputs::SavedInputs::default);
    use_context_provider(move || saved_inputs);
    let mut window_intent = use_signal(orkestr_v2_ui::beta_window::WindowIntents::default);
    use_context_provider(move || window_intent);
    // Unsent messages of this owner; sent in the background by `OutboxDriver`.
    let mut outbox = use_signal(orkestr_v2_ui::outbox::Outbox::default);
    use_context_provider(move || outbox);
    let mut task_drafts = use_signal(|| {
        orkestr_v2_ui::task_draft_lifetime::TaskDrafts::new(dioxus::dioxus_core::current_scope_id())
    });
    use_context_provider(move || task_drafts);
    // Owner-scoped high-water marks outlive keyed conversation and tab remounts.
    let mut execution = use_signal(orkestr_v2_ui::execution::Execution::default);
    let mut host_resources = use_signal(orkestr_v2_ui::host_resources::HostResources::default);
    let open_metrics = use_context_provider(|| host_metrics_panel::OpenHostMetrics(Signal::new(0)));
    let ledger_requests = use_context_provider(|| ledger_controller::LedgerRequests {
        snapshot: Signal::new(None),
        read_error: Signal::new(String::new()),
        alerts: Signal::new(None),
        alerts_error: Signal::new(String::new()),
    });
    let global_views = use_context_provider(|| GlobalViews {
        desks: Signal::new(0),
        settings: Signal::new(0),
        credentials: Signal::new(0),
        sites: Signal::new(0),
        apps: Signal::new(0),
        ledger: Signal::new(0),
        shown: Signal::new(None),
    });
    // The view named by the URL at load; the workspace opens it once mounted.
    let mut initial_route = use_context_provider(|| InitialRoute(Signal::new(None)));
    let mut held_inputs = use_signal(orkestr_v2_ui::held_inputs::HeldInputs::default);
    // Tab-scoped reload recovery; writes start only after this owner's restore.
    let mut memory_key = use_signal(|| None::<String>);
    let mut restored = use_signal(|| false);
    let mut recover = move |global: String| {
        let key = orkestr_v2_ui::page_memory::key(&global);
        restored.set(false);
        memory_key.set(key.clone());
        let Some(key) = key else { return };
        spawn(async move {
            let raw = page_memory_bridge::load(&key).await;
            if memory_key.peek().as_deref() != Some(key.as_str()) {
                return;
            }
            if let Some(raw) = raw {
                orkestr_v2_ui::page_memory::restore(
                    &raw,
                    &mut drafts.write(),
                    &mut saved_inputs.write(),
                    &mut window_intent.write(),
                );
            }
            restored.set(true);
        });
    };
    use_effect(move || {
        let drafts = drafts.read();
        let saved = saved_inputs.read();
        let intents = window_intent.read();
        if let (Some(key), true) = (memory_key(), restored()) {
            page_memory_bridge::store(
                &key,
                orkestr_v2_ui::page_memory::encode(&drafts, &saved, &intents),
            );
        }
    });
    let mut notice = use_signal(|| "Sign in to your local server.".to_string());
    let mut refresh = use_signal(|| 0_u64);
    let mut resuming = use_signal(|| true);
    let mut logging_out = use_signal(|| false);
    use_future(move || async move {
        requested_conversation.set(conversation_location::read().await);
        initial_route
            .0
            .set(conversation_location::read_route().await);
        v1_link.set(conversation_location::read_v1_link().await.map(V1Link));
        match transport::request::<transport::BrowserSession>(
            "GET",
            "/api/v2/browser/session",
            Value::Null,
            "",
            "",
        )
        .await
        {
            Ok(session) => {
                execution.write().authorization_lost();
                saved_inputs.write().clear_owner();
                window_intent.write().clear_scope();
                outbox.write().clear_owner();
                host_resources.write().clear_owner();
                held_inputs.write().clear_owner();
                task_drafts.write().clear_owner();
                let namespace = session.global_conversation_id.unwrap_or_default();
                session_scope
                    .write()
                    .activate(&namespace, &mut drafts.write());
                task_drafts
                    .write()
                    .activate(session_scope.read().generation());
                recover(namespace);
                global.set(String::new());
                current.set(String::new());
                csrf.set(session.csrf_token);
                notice.set("Signed in.".into());
            }
            Err(error) => {
                if error.status != 401 {
                    notice.set(error.message);
                }
            }
        }
        resuming.set(false);
    });
    let mut expired = move |_| {
        execution.write().authorization_lost();
        saved_inputs.write().clear_owner();
        window_intent.write().clear_scope();
        outbox.write().clear_owner();
        host_resources.write().clear_owner();
        held_inputs.write().clear_owner();
        task_drafts.write().clear_owner();
        session_scope.write().invalidate();
        memory_key.set(None);
        global.set(String::new());
        current.set(String::new());
        requested_conversation.set(None);
        conversation_location::replace(None);
        refresh += 1;
        csrf.set(String::new());
        notice.set("Session expired. Sign in again; unsent drafts remain in this page.".into());
    };
    rsx! {
        style { "{include_str!(\"style.css\")}" }
        style { "{include_str!(\"host_metrics.css\")}" }
        style { "{include_str!(\"shell_layout.css\")}" }
        style { "{include_str!(\"message_marks.css\")}" }
        style { "{include_str!(\"ledger.css\")}" }
        style { "{include_str!(\"operator_alerts.css\")}" }
        style { "{include_str!(\"task_center.css\")}" }
        style { "{include_str!(\"owner_tasks.css\")}" }
        main { class: "app-shell",
            // Global header: owner-wide resources only, never a conversation's views.
            header { class: "app-heading", h1 { class: "app-brand", "Orkestr" }
                if !csrf().is_empty() && !current().is_empty() {
                    nav { class: "global-nav", "aria-label": "Global",
                        button { r#type: "button", class: "global-link",
                            "aria-current": if (global_views.shown)() == Some(orkestr_v2_ui::route::Tab::VirtualDesks) { "page" } else { "false" },
                            onclick: move |_| { let mut desks = global_views.desks; desks += 1; },
                            // "Desks" on narrow phones, so Settings fits on the same row.
                            span { class: "global-link-qualifier", "Virtual " }
                            span { class: "global-link-noun", "desks" }
                        }
                        // The owner's tools and apps the host lists (the vault's own UI,
                        // dashboards) and his published sites, each opened in a new tab.
                        button { r#type: "button", class: "global-link global-apps", title: "Apps: your tools, apps and published sites",
                            "aria-current": if (global_views.shown)() == Some(orkestr_v2_ui::route::Tab::Apps) { "page" } else { "false" },
                            onclick: move |_| { let mut apps = global_views.apps; apps += 1; },
                            "Apps"
                        }
                        {
                            let count = ledger_requests.needs_you_count();
                            let unavailable = !ledger_requests.read_error.read().is_empty() || !ledger_requests.alerts_error.read().is_empty();
                            let label = orkestr_v2_ui::route::Tab::Ledger.label();
                            rsx! {
                                button { r#type: "button", class: "global-link global-needs-you",
                                    "aria-current": if (global_views.shown)() == Some(orkestr_v2_ui::route::Tab::Ledger) { "page" } else { "false" },
                                    "aria-label": if unavailable { "{label}, {count} open, updates unavailable" } else { "{label}, {count} open" },
                                    title: if unavailable { "{label} updates are unavailable" } else { "Open {label}" },
                                    onclick: move |_| { let mut ledger = global_views.ledger; ledger += 1; },
                                    span { class: "global-needs-you-label", "{label}" }
                                    span { class: "ledger-count", "aria-hidden": "true", "{count}" }
                                    if unavailable {
                                        span { class: "ledger-update-error", "aria-hidden": "true", "!" }
                                    }
                                }
                            }
                        }
                        // Account and server-wide settings; a chat's own settings stay under its More menu.
                        button { r#type: "button", class: "global-link global-settings", title: "Orkestr settings: account, credentials, provider sign-in and this installation",
                            "aria-current": if matches!((global_views.shown)(), Some(orkestr_v2_ui::route::Tab::OrkestrSettings | orkestr_v2_ui::route::Tab::Credentials | orkestr_v2_ui::route::Tab::Sites)) { "page" } else { "false" },
                            onclick: move |_| { let mut settings = global_views.settings; settings += 1; },
                            svg { "aria-hidden": "true", view_box: "0 0 20 20", width: "18", height: "18",
                                circle { cx: "10", cy: "10", r: "2.6", fill: "none", stroke: "currentColor", stroke_width: "1.5" }
                                path { d: "M10 2.5v2.2M10 15.3v2.2M2.5 10h2.2M15.3 10h2.2M4.7 4.7l1.55 1.55M13.75 13.75l1.55 1.55M4.7 15.3l1.55-1.55M13.75 6.25l1.55-1.55", fill: "none", stroke: "currentColor", stroke_width: "1.5", stroke_linecap: "round" }
                            }
                            span { class: "global-link-label", "Settings" }
                        }
                    }
                }
                if !csrf().is_empty() && !current().is_empty() {
                    div { key: "{session_scope.read().generation()}", class: "resource-bar", role: "group", "aria-label": "Host resources and provider quotas",
                        host_metrics_panel::HostMetricsPanel { session_scope, onexpired: expired,
                            active: (global_views.shown)() == Some(orkestr_v2_ui::route::Tab::Host),
                            onopen: move |_| { let mut open = open_metrics.0; open += 1; } }
                        provider_quota_panel::ProviderQuotaPanel { session_scope, onexpired: expired }
                    }
                }
                build_badge::BuildBadge {}
                if !csrf().is_empty() {
                    button { class: "sign-out", disabled: logging_out(), onclick: move |_| {
                        if logging_out() { return; }
                        logging_out.set(true);
                        let secret = csrf();
                        let generation = session_scope.read().generation();
                        spawn(async move {
                            let result = transport::request::<Value>("DELETE", "/api/v2/browser/session", Value::Null, &secret, "").await;
                            if !session_scope.read().is_current(generation) { logging_out.set(false); return; }
                            match result {
                                Ok(_) => {
                                    execution.write().authorization_lost();
                                    saved_inputs.write().clear_owner();
                                    window_intent.write().clear_scope();
        outbox.write().clear_owner();
                                    host_resources.write().clear_owner();
                                    held_inputs.write().clear_owner();
                                    task_drafts.write().clear_owner();
                                    session_scope.write().invalidate();
                                    if let Some(key) = memory_key.take() { page_memory_bridge::store(&key, None); }
                                    global.set(String::new()); current.set(String::new()); refresh += 1;
                                    requested_conversation.set(None); conversation_location::replace(None);
                                    csrf.set(String::new());
                                    notice.set("Signed out. Server session revoked; unsent drafts remain in this page.".into());
                                }
                                Err(error) if error.status == 401 => expired(()),
                                Err(error) => notice.set(format!("Sign-out not confirmed. {}", error.message)),
                            }
                            logging_out.set(false);
                        });
                    }, if logging_out() { "Signing out…" } else { "Sign out" } }
                }
            }
            ui_build_notice::UiBuildNotice {}
            if csrf().is_empty() || notice().contains("not confirmed") {
                p { class: "app-notice", role: "status", "{notice}" }
            }
            if resuming() {
                p { role: "status", "Checking browser session…" }
            } else if logging_out() && csrf().is_empty() {
                p { role: "status", "Finishing sign-out before another sign-in…" }
            } else if csrf().is_empty() {
                views::Auth { onlogin: move |session: transport::BrowserSession| {
                    if logging_out() { return; }
                    execution.write().authorization_lost();
                    saved_inputs.write().clear_owner();
                    window_intent.write().clear_scope();
        outbox.write().clear_owner();
                    host_resources.write().clear_owner();
                    held_inputs.write().clear_owner();
                    task_drafts.write().clear_owner();
                    let namespace = session.global_conversation_id.unwrap_or_default();
                    session_scope.write().activate(&namespace, &mut drafts.write());
                    task_drafts.write().activate(session_scope.read().generation());
                    recover(namespace);
                    refresh += 1;
                    global.set(String::new());
                    current.set(String::new());
                    csrf.set(session.csrf_token);
                    notice.set("Signed in.".into());
                } }
            } else if current().is_empty() {
                beta_discovery::BetaDiscoveryGate {
                    key: "{session_scope.read().generation()}-{refresh}", session_scope, conversation: requested_conversation(),
                    onexpired: expired,
                    onready: move |value: orkestr_v2_contracts::BetaDiscovery| {
                        global.set(value.conversation_id.to_string());
                        current.set(value.conversation_id.to_string());
                        conversation_location::replace(Some(&value.conversation_id.to_string()));
                    }
                }
                if requested_conversation().is_some() { button { onclick: move |_| { requested_conversation.set(None); refresh += 1; conversation_location::replace(None); }, "Open default conversation" } }
            } else {
                workspace::Workspace { key: "{session_scope.read().generation()}-{refresh}", current, csrf: csrf(), session_scope, execution, drafts, held_inputs, onexpired: expired }
            }
            if !csrf().is_empty() { outbox_view::ReplyGestures {} }
            if !csrf().is_empty() { LiveChannel { key: "live-{session_scope.read().generation()}", generation: session_scope.read().generation() } }
            if !csrf().is_empty() && !current().is_empty() && !global().is_empty() {
                outbox_driver::OutboxDriver { key: "outbox-{session_scope.read().generation()}-{global}", global: global(), csrf: csrf(), session_scope, onexpired: expired }
            }
            if !csrf().is_empty() {
                    attachment_keys_view::AttachmentKeyEnrollment { key: "keys-{session_scope.read().generation()}", csrf: csrf() }
            }
        }
    }
}

/// Signed in: the push channel connects now (again after a new sign-in,
/// which remounts this with the new session generation).
#[component]
fn LiveChannel(generation: u64) -> Element {
    let _ = generation;
    use_hook(live::start);
    rsx! {}
}

mod message_files_view;
mod oversized_composer;
