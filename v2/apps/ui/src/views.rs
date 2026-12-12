use crate::transport;
use dioxus::prelude::*;
use orkestr_v2_contracts::Credentials;
use orkestr_v2_ui::{session_scope::SessionScope, Draft, Projection};
use serde_json::Value;
use std::collections::BTreeMap;

/// Catch-up interval of an open chat against a server without the live
/// channel (the old event stream's idle period).
const CATCH_UP_MS: u32 = 25_000;

#[component]
pub fn Auth(onlogin: EventHandler<transport::BrowserSession>) -> Element {
    let mut username = use_signal(String::new);
    let mut password = use_signal(String::new);
    let mut bootstrap = use_signal(String::new);
    let mut setup = use_signal(|| false);
    // Desktop first run: the app handed over the setup token (no terminal).
    let mut local = use_signal(|| false);
    let mut local_account = use_signal(|| false);
    let mut checking = use_signal(|| true);
    let mut busy = use_signal(|| false);
    let mut status = use_signal(String::new);
    // Opt-in "stay signed in": off by default, offered only when the server
    // supports remembered devices (older servers refuse the extra field).
    let mut remember = use_signal(|| false);
    let mut remember_supported = use_signal(|| false);
    use_future(move || async move {
        if let Ok(health) =
            transport::request::<Value>("GET", "/api/v2/health", Value::Null, "", "").await
        {
            remember_supported.set(
                health
                    .get("features")
                    .and_then(Value::as_array)
                    .is_some_and(|features| features.iter().any(|f| f == "browser_devices_v1")),
            );
        }
    });
    use_future(move || async move {
        if let Some(token) = crate::local_setup::take().await {
            bootstrap.set(token);
            setup.set(true);
            local.set(true);
        } else if let Ok(value) =
            transport::request::<Value>("GET", "/api/v2/oss-setup/account", Value::Null, "", "")
                .await
        {
            if value["setup_required"] == true {
                setup.set(true);
                local.set(true);
                local_account.set(true);
            }
        }
        checking.set(false);
    });
    rsx! {
        form { onsubmit: move |event| {
            event.prevent_default();
            if busy() || checking() { return; }
            busy.set(true);
            spawn(async move {
                let credentials = Credentials { username: username(), password: password() };
                password.set(String::new());
                let secret = bootstrap();
                // A handed-over token stays for a retry; a typed one is cleared.
                if !local() { bootstrap.set(String::new()); }
                let body = serde_json::to_value(credentials).unwrap_or(Value::Null);
                let mut login_body = body.clone();
                if remember() && remember_supported() && !setup() {
                    if let Some(fields) = login_body.as_object_mut() {
                        fields.insert("remember".into(), Value::Bool(true));
                    }
                }
                let result = if setup() {
                    let path = if local_account() { "/api/v2/oss-setup/account" } else { "/api/v2/setup" };
                    match transport::request::<Value>("POST", path, body.clone(), "", &secret).await {
                        // This computer already has its owner: sign in instead.
                        Err(error) if local() && error.status == 409 => { setup.set(false); Ok(()) }
                        result => result.map(|_| ()),
                    }
                } else { Ok(()) };
                match result {
                    Err(error) => status.set(error.message),
                    Ok(()) => match transport::request("POST", "/api/v2/browser/session", login_body, "", "").await {
                        Ok(session) => onlogin.call(session),
                        Err(error) => status.set(error.message),
                    }
                }
                busy.set(false);
            });
        },
            h2 { if checking() { "Opening Orkestr…" } else if setup() && local() { "Create your account" } else if setup() { "Create owner account" } else { "Sign in" } }
            if setup() && local() {
                p { "This account stays on this computer. Choose a username and a password of at least 12 characters." }
            } else {
                p { "Sign in to your local assistant." }
            }
            label { r#for: "username", "Username" }
            input { id: "username", autocomplete: "username", required: true, value: "{username}", oninput: move |e| username.set(e.value()) }
            label { r#for: "password", "Password" }
            input { id: "password", r#type: "password", autocomplete: if setup() { "new-password" } else { "current-password" }, required: true, value: "{password}", oninput: move |e| password.set(e.value()) }
            if !setup() && remember_supported() {
                div { class: "remember-device",
                    input { id: "remember", r#type: "checkbox", checked: remember(), onchange: move |e| remember.set(e.checked()) }
                    label { r#for: "remember", "Stay signed in on this device" }
                    p { class: "remember-help", "Only on a device you trust. Orkestr then stays signed in for 30 days after you last open it, at most 180 days; without this, sign-in lasts 12 hours. Sign this device out any time in Orkestr settings > This device." }
                }
            }
            if setup() && !local() {
                label { r#for: "bootstrap", "Local operator bootstrap token" }
                input { id: "bootstrap", r#type: "password", autocomplete: "off", required: true, value: "{bootstrap}", oninput: move |e| bootstrap.set(e.value()) }
                p { "Use the setup token from the Orkestr logs (Docker: run docker logs orkestr) or from your operator. Keep it private. Setup creates the first owner account once." }
            }
            button { r#type: "submit", disabled: busy() || checking(), if busy() { "Connecting…" } else { "Continue" } }
            button { r#type: "button", disabled: busy() || checking(), onclick: move |_| setup.set(!setup()), if setup() { "Use existing owner account" } else { "First-time setup" } }
            p { role: "status", "{status}" }
        }
    }
}

#[component]
pub fn Conversation(
    id: String,
    thread_name: String,
    csrf: String,
    session_scope: Signal<SessionScope>,
    execution: Signal<orkestr_v2_ui::execution::Execution>,
    drafts: Signal<BTreeMap<String, Draft>>,
    /// The Files panel is open: the conversation's Files destination
    /// (`#conversation/<id>/files`, ORK-809). It docks beside the chat on a
    /// wide pane and is a full-height sheet on a narrow one; the chat (and a
    /// connected folder) stays as it is underneath.
    #[props(default)]
    files_open: bool,
    #[props(default)] question_anchor: Option<orkestr_v2_contracts::ledger::QuestionAnchor>,
    /// Opens (`true`) or closes (`false`) the Files panel.
    onfiles: EventHandler<bool>,
    onexpired: EventHandler<()>,
) -> Element {
    let generation = session_scope.read().generation();
    let viewer = session_scope
        .read()
        .retention_namespace()
        .map(str::to_owned);
    let mut projection = use_signal(Projection::default);
    let mut opened = use_signal(|| false);
    let mut status = use_signal(|| "Loading history…".to_string());
    let mut accepted_revision = use_signal(|| 0_i64);
    let task_state = crate::task_controller::use_thread_tasks(id.clone(), Some(accepted_revision));
    use_context_provider(|| task_state);
    // Default auto-accept (V1): no Accept prompt unless the owner asked to review.
    let mut auto_accept = use_signal(|| false);
    let settings_path = format!("/api/v2/conversations/{id}/settings");
    use_resource(move || {
        let path = settings_path.clone();
        async move {
            let result = transport::request::<orkestr_v2_contracts::ConversationSettings>(
                "GET",
                &path,
                Value::Null,
                "",
                "",
            )
            .await;
            if session_scope.read().is_current(generation) {
                auto_accept.set(orkestr_v2_ui::chat_settings::auto_accepts(
                    result.ok().as_ref(),
                ));
            }
        }
    });
    let mut connection = use_signal(orkestr_v2_ui::live_stream::Connection::default);
    let stream_id = id.clone();
    let stream_csrf = csrf.clone();
    use_future(move || {
        let id = stream_id.clone();
        let csrf = stream_csrf.clone();
        async move {
            use orkestr_v2_ui::live_stream::{backoff_ms, Connection};
            let mut cursor = 0;
            // The history path the live channel watches, and its version.
            let mut watched: Option<(String, u64)> = None;
            // The live channel is down (waits end on its fallback timer).
            let mut channel_down = false;
            let mut resync = true;
            // Re-read history after the cursor before the next stream read.
            let mut catch_up = false;
            // Each applied snapshot may skip journal events between the old
            // cursor and the new watermark (an accepted reply among them), so
            // every advance asks the chat to read replies after its newest.
            let mut advanced = move |watermark: i64, previous: i64| {
                if watermark > previous {
                    let revision = *accepted_revision.peek();
                    accepted_revision.set(revision + 1);
                }
            };
            loop {
                if !session_scope.read().is_current(generation) {
                    projection.set(Projection::default());
                    return;
                }
                let mut failed: Option<String> = None;
                if resync || catch_up {
                    let (after, base) = if resync {
                        (0, Projection::default())
                    } else {
                        (cursor, projection.peek().clone())
                    };
                    let result = if resync {
                        transport::opening(&id, &csrf).await
                    } else {
                        transport::snapshot(&id, &csrf, after, base, after).await
                    };
                    if !session_scope.read().is_current(generation) {
                        projection.set(Projection::default());
                        return;
                    }
                    match result {
                        Ok(snapshot) => {
                            let previous = cursor;
                            cursor = snapshot.watermark;
                            if resync || snapshot.watermark != previous {
                                projection.set(snapshot);
                            }
                            // The first load already reads every reply.
                            if !(resync && previous == 0) {
                                advanced(cursor, previous);
                            }
                            if resync {
                                opened.set(true);
                                status.set("History synchronized.".into());
                            }
                            resync = false;
                            catch_up = false;
                            if !channel_down {
                                connection.set(Connection::Live);
                            }
                        }
                        Err(error) if error.status == 401 => {
                            onexpired.call(());
                            return;
                        }
                        // A cursor the server no longer accepts: reload.
                        Err(error) if !resync && matches!(error.status, 400 | 409) => {
                            resync = true;
                            status.set("Reloading history…".into());
                            continue;
                        }
                        Err(error) => failed = Some(error.message),
                    }
                }
                if failed.is_none() {
                    // Wait until the history after the cursor changes (the
                    // live channel says so), the catch-up interval elapses,
                    // or Retry; then catch up from the cursor.
                    let path = format!("/api/v2/conversations/{id}?after={cursor}&limit=100");
                    let since = watched
                        .as_ref()
                        .filter(|(watched, _)| *watched == path)
                        .map(|(_, version)| *version);
                    let wake = crate::live::wait_conversation(&path, since, CATCH_UP_MS).await;
                    if !session_scope.read().is_current(generation) {
                        projection.set(Projection::default());
                        return;
                    }
                    watched = Some((path, wake.version));
                    channel_down = wake.degraded();
                    if !channel_down {
                        connection.set(Connection::Live);
                    } else if connection.peek().bar().is_none() {
                        connection.set(Connection::Reconnecting { failures: 1 });
                    }
                    // Back after an outage with nothing new: no read needed.
                    catch_up = wake.reason != "recovered";
                    continue;
                }
                if let Some(message) = failed {
                    // Back off, then catch up from the last applied cursor.
                    let next = connection.peek().failed();
                    connection.set(next);
                    status.set(message);
                    catch_up = !resync;
                    transport::wait_for_wake(backoff_ms(next.failures())).await;
                }
            }
        }
    });
    // Files panel (ORK-809). Focus follows the owner: into the panel when it
    // opens, back to the Files destination when Close or Escape closes it.
    let drawer_id = format!("conversation-details-{id}");
    let close_id = format!("files-drawer-close-{id}");
    let chip_id = format!("local-folder-chip-{id}");
    let files_href = format!("#conversation/{id}/files");
    let chat_files = use_signal(Vec::<orkestr_v2_ui::chat_files::ChatFile>::new);
    let mut private_open = use_signal(|| false);
    let first_render = use_hook(|| std::rc::Rc::new(std::cell::Cell::new(true)));
    {
        let close_id = close_id.clone();
        use_effect(use_reactive((&files_open,), move |(open,)| {
            if first_render.replace(false) || !open {
                return;
            }
            let target = serde_json::json!(close_id);
            let _ = document::eval(&format!("for(let i=0;i<40;i++){{const el=document.getElementById({target});if(el&&el.offsetParent!==null){{el.focus();break;}}await new Promise(r=>requestAnimationFrame(r));}}return null;"));
        }));
    }
    let close_files = move || {
        onfiles.call(false);
        let _ = document::eval("for(let i=0;i<40;i++){const el=document.getElementById('conversation-tab-files');if(el&&el.offsetParent!==null){el.focus();break;}await new Promise(r=>requestAnimationFrame(r));}return null;");
    };
    let now = use_signal(|| 0_u64);
    let posts = crate::conversation_posts_view::use_conversation_posts(id.clone(), session_scope);
    // Every interim update of the chat's runs, each its own message.
    let updates = crate::run_updates_view::use_run_updates(
        id.clone(),
        accepted_revision,
        session_scope,
        onexpired,
    );
    let messages = use_memo(move || {
        projection
            .read()
            .messages
            .values()
            .map(orkestr_v2_ui::chat_timeline::Input::from)
            .collect::<Vec<_>>()
    });
    let live_status = execution
        .read()
        .control_status()
        .filter(|s| s.conversation_id.to_string() == id);
    let failure = live_status
        .as_ref()
        .and_then(orkestr_v2_ui::execution::failure_notice);
    let escape_files = close_files;
    rsx! {
        section { class: "conversation-pane native-conversation", "aria-label": "Conversation", "data-files-open": "{files_open}", "data-stream-status": "{status}",
            style { "{include_str!(\"conversation_layout.css\")}" }
            crate::execution_poll::ExecutionPoll { key: "{id}-{generation}", id: id.clone(), csrf: csrf.clone(), session_scope, execution, worker_tasks: false, headless: true, clock: Some(now), onexpired }
            if !files_open {
                crate::chat_goals::ChatGoals { key: "{id}", conversation: id.clone() }
                if question_anchor.is_some() {
                    crate::ledger_controller::LedgerFeedback { thread: Some(id.clone()) }
                } else {
                    crate::ledger_strip::NeedsYouStrip { thread: id.clone(), viewer }
                }
            }
            div { class: "conversation-scroll", tabindex: "0", "aria-label": "Conversation transcript",
                if !opened() && connection().bar().is_some() {
                    p { class: "empty-conversation", role: "alert", "Conversation history is unavailable." }
                }
                crate::archived_history_view::ArchivedHistory { key: "archived-{id}-{generation}", id: id.clone(), session_scope, onexpired }
                crate::intelligence_view::IntelligencePanel { key:"intelligence-{id}-{generation}", id:id.clone(), csrf:csrf.clone(), session_scope, execution, onexpired }
                crate::accepted_results_view::AcceptedReplies { key: "accepted-{id}-{generation}", id: id.clone(), session_scope, messages: messages(), posts: posts(), updates: updates.read().values().cloned().collect::<Vec<_>>(), update: Some(accepted_revision), inline: true, opening: !opened(), files: files_open.then_some(chat_files), question_anchor, onexpired,
                    live: Some(crate::accepted_results_view::LiveContext { status: live_status.clone(), csrf: csrf.clone(), execution }) }
                if let Some(notice) = failure {
                    article { class: "assistant-proposal run-failed", role: "alert",
                        h3 { "Reply failed" }
                        p { "{notice}" }
                    }
                }
            }
            if let Some(text) = connection().bar() {
                div { class: "connection-bar", role: "status",
                    span { "{text}" }
                    button { r#type: "button", onclick: move |_| transport::retry_stream(), "Retry" }
                }
            }
            aside { class: "conversation-details files-drawer", id: "{drawer_id}", hidden: !files_open, "aria-labelledby": "{drawer_id}-title",
                onkeydown: move |event: KeyboardEvent| { if event.key() == Key::Escape { event.stop_propagation(); escape_files(); } },
                header { class: "files-drawer-header",
                    h2 { id: "{drawer_id}-title", "Files" }
                    button { r#type: "button", id: "{close_id}", class: "files-drawer-close", "aria-label": "Close Files", onclick: move |_| close_files(), "Close" }
                }
                // 1. The owner's folder on this computer: its state, Connect or
                // Disconnect, its own files and what the chat did in it. Always
                // mounted, so the composer's folder chip keeps working while
                // Files is closed.
                section { class: "files-section files-folder", "aria-labelledby": "files-folder-{id}",
                    h3 { id: "files-folder-{id}", "Your folder" }
                    p { class: "files-drawer-note", "A folder on this computer that this chat can read and change while this tab stays open on the chat. Disconnect stops it at once." }
                    crate::local_files_view::LocalFolder { key: "local-folder-{id}-{generation}", conversation: id.clone(), csrf: csrf.clone(), session_scope, chip_root: Some(chip_id.clone()), files_href: Some(files_href.clone()) }
                }
                // 2. Every file of this chat, newest first.
                section { class: "files-section files-in-chat", "aria-labelledby": "files-in-chat-{id}",
                    h3 { id: "files-in-chat-{id}", "In this chat" }
                    if files_open {
                        if files_open { crate::chat_files_view::ChatFiles { conversation: id.clone(), files: chat_files(), session_scope } }
                    }
                }
                // 3. More, collapsed: the folder this chat's agent works in on
                // the server (read-only) and the private locker.
                details { class: "files-more",
                    summary { class: "files-more-toggle", "More" }
                    section { class: "files-section files-workspace", "aria-labelledby": "files-workspace-{id}",
                        h3 { id: "files-workspace-{id}", "Server folder" }
                        if files_open {
                            crate::workspace_files_view::WorkspaceFiles { key: "workspace-{id}-{generation}", conversation: id.clone(), session_scope, onexpired }
                        }
                    }
                    section { class: "files-section files-private",
                        button { r#type: "button", class: "files-private-toggle", "aria-expanded": "{private_open}", "aria-controls": "files-private-{id}",
                            onclick: move |_| { let open = !private_open(); private_open.set(open); },
                            "Private copies"
                        }
                        div { id: "files-private-{id}", class: "files-private-body", hidden: !private_open(),
                            if files_open && private_open() {
                                crate::attachments_view::ThreadFiles { key: "files-{id}-{generation}", id: id.clone(), csrf: csrf.clone(), session_scope, onexpired }
                            }
                        }
                    }
                }
            }
            crate::task_dialogs::TaskDialogs { state: task_state, conversation: id.clone(), thread_name }
            div { class: "composer-dock",
                div { class: "composer-toolbar",
                    crate::execution_panel::ExecutionPanel { execution, now_ms: now(), parent_tasks: false, csrf: csrf.clone(), session_scope, onexpired, compact: true, auto_accept: auto_accept(), onaccepted: Some(EventHandler::new(move |_revision| { let next = *accepted_revision.peek() + 1; accepted_revision.set(next); })) }
                    crate::scroll_pin::ScrollPin {}
                }
                crate::composer::Composer { key: "composer-{id}-{generation}", id: id.clone(), csrf: csrf.clone(), session_scope, drafts, onexpired,
                    // The one folder item: its state, and Connect in one click (ORK-809).
                    span { id: "{chip_id}", class: "local-folder-chip-slot" }
                }
            }
        }
    }
}
