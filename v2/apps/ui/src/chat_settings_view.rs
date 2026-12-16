use dioxus::prelude::*;
use orkestr_v2_contracts::{
    CodexModelCatalog, ConversationProvider, ConversationSettings, DesktopBinding,
    DesktopLeaseList, DesktopLeaseState,
};
use orkestr_v2_ui::{
    chat_settings::{slugs, SettingsForm},
    desk_presentation::DeskSharing,
    execution::Execution,
    session_scope::SessionScope,
};
use serde_json::{json, Value};

/// Owner controls scoped to the open conversation.
#[component]
pub fn ChatSettings(
    conversation: String,
    csrf: String,
    session_scope: Signal<SessionScope>,
    execution: Signal<Execution>,
    mut model_refresh: Signal<u32>,
    onexpired: EventHandler<()>,
) -> Element {
    let owner = session_scope.read().generation();
    let mut form = use_signal(|| None::<SettingsForm>);
    let mut status = use_signal(String::new);
    let mut busy = use_signal(|| false);
    let mut reload = use_signal(|| 0_u32);
    let open_settings = use_context::<crate::GlobalViews>().settings;
    let mut advanced = use_signal(|| false);
    let id = orkestr_v2_ui::task_center::conversation_id(&conversation);
    let path = format!("/api/v2/conversations/{conversation}/settings?include_goal_footer=true");
    let read_path = path.clone();
    use_resource(move || {
        let _ = reload();
        let path = read_path.clone();
        async move {
            let result = crate::transport::request::<ConversationSettings>(
                "GET",
                &path,
                Value::Null,
                "",
                "",
            )
            .await;
            if !session_scope.read().is_current(owner) {
                return;
            }
            match result {
                Ok(value) => form.set(Some(SettingsForm::from_settings(&value))),
                Err(error) if error.status == 401 => onexpired.call(()),
                Err(error) => status.set(format!("Settings unavailable: {}", error.message)),
            }
        }
    });
    let mut catalog = use_signal(|| None::<Option<CodexModelCatalog>>);
    let models_path = format!("/api/v2/conversations/{conversation}/settings/models");
    use_future(move || {
        let path = models_path.clone();
        async move {
            let result =
                crate::transport::request::<CodexModelCatalog>("GET", &path, Value::Null, "", "")
                    .await;
            if !session_scope.read().is_current(owner) {
                return;
            }
            match result {
                Err(error) if error.status == 401 => onexpired.call(()),
                result => catalog.set(Some(result.ok())),
            }
        }
    });
    let current = form();
    let options = catalog.read();
    let models = options.as_ref().and_then(Option::as_ref);
    let displayed = current
        .as_ref()
        .and_then(|f| models.and_then(|catalog| catalog.models.iter().find(|m| m.id == f.model)));
    let efforts = current
        .as_ref()
        .map(|settings| {
            if settings.provider == ConversationProvider::Codex {
                if let Some(model) = displayed {
                    return model.efforts.iter().map(String::as_str).collect::<Vec<_>>();
                }
            }
            settings.provider.efforts().to_vec()
        })
        .unwrap_or_default();
    let save_csrf = csrf.clone();
    let save = move |event: FormEvent| {
        event.prevent_default();
        if busy() {
            return;
        }
        let Some(update) = form.read().as_ref().map(SettingsForm::update) else {
            return;
        };
        let update = match update {
            Ok(update) => update,
            Err(message) => {
                status.set(message.into());
                return;
            }
        };
        busy.set(true);
        let (path, csrf) = (path.clone(), save_csrf.clone());
        spawn(async move {
            let result = crate::transport::request::<ConversationSettings>(
                "PUT",
                &path,
                json!(update),
                &csrf,
                "",
            )
            .await;
            if !session_scope.read().is_current(owner) {
                return;
            }
            busy.set(false);
            match result {
                Ok(value) => {
                    form.set(Some(SettingsForm::from_settings(&value)));
                    status.set(format!(
                        "Saved (revision {}). Applies from the next turn.",
                        value.revision
                    ));
                    model_refresh += 1;
                }
                Err(error) if error.status == 401 => onexpired.call(()),
                Err(error) if error.status == 409 => {
                    status.set(format!("{} Reloaded the current settings.", error.message));
                    reload += 1;
                }
                Err(error) => status.set(error.message),
            }
        });
    };
    let pending = status();
    rsx! {
        section { class: "chat-settings", "aria-label": "Chat settings",
            h2 { "Chat settings" }
            if let Some(current) = current.clone() {
                form { id: "chat-settings-form", class: "settings-form", "aria-label": "Thread settings", onsubmit: save,
                    label { r#for: "settings-model", "Model" }
                    select { id: "settings-model", value: "{current.model}", disabled: busy(),
                        onchange: move |e| {
                            let model = e.value();
                            let catalog = catalog.read();
                            if let Some(f) = form.write().as_mut() {
                                f.model = model;
                                if f.provider == ConversationProvider::Codex {
                                    if let Some(option) = catalog.as_ref().and_then(Option::as_ref)
                                        .and_then(|catalog| catalog.models.iter().find(|m| m.id == f.model))
                                    {
                                        if !option.efforts.contains(&f.effort) {
                                            f.effort.clear();
                                        }
                                    }
                                }
                            }
                        },
                        option { value: "", selected: current.model.is_empty(), "Installation default" }
                        if current.provider == ConversationProvider::Codex {
                            if !current.model.is_empty() && displayed.is_none() {
                                option { value: "{current.model}", selected: true, "{current.model}" }
                            }
                            if let Some(models) = models {
                                for model in &models.models {
                                    option { key: "{model.id}", value: "{model.id}", selected: current.model == model.id, "{model.id}" }
                                }
                            }
                        } else {
                            if !current.model.is_empty() && !["opus", "sonnet"].contains(&current.model.as_str()) {
                                option { value: "{current.model}", selected: true, "{current.model}" }
                            }
                            option { value: "opus", selected: current.model == "opus", "opus" }
                            option { value: "sonnet", selected: current.model == "sonnet", "sonnet" }
                        }
                    }
                    if current.provider == ConversationProvider::Codex && models.is_none() {
                        p { class: "field-help", role: "status",
                            if options.is_none() { "Loading Codex models…" } else { "Codex catalog unavailable. Enter a model under Advanced." }
                        }
                    }
                    label { r#for: "settings-effort", "Reasoning effort" }
                    select { id: "settings-effort", value: "{current.effort}", disabled: busy(),
                        onchange: move |e| if let Some(f) = form.write().as_mut() { f.effort = e.value(); },
                        option { value: "", selected: current.effort.is_empty(), "Default" }
                        if !current.effort.is_empty() && !efforts.contains(&current.effort.as_str()) {
                            option { value: "{current.effort}", selected: true, "{current.effort} (saved)" }
                        }
                        for effort in efforts { option { value: effort, selected: current.effort == effort, "{effort}" } }
                    }
                    label { class: "checkbox",
                        input { id: "settings-goal-footer", r#type: "checkbox", disabled: busy(),
                            checked: current.goal_footer.unwrap_or(false),
                            onchange: move |e| if let Some(f) = form.write().as_mut() { f.goal_footer = Some(e.checked()); }
                        }
                        "Show routine work summaries in WhatsApp replies"
                    }
                    if current.goal_footer.is_none() {
                        p { class: "field-help", "Uses the WhatsApp binding’s default until you save a choice." }
                    }
                    button { r#type: "submit", disabled: busy(), if busy() { "Saving…" } else { "Save settings" } }
                    if !pending.is_empty() { p { role: "status", class: "settings-status", "{pending}" } }
                }
            } else {
                p { class: "settings-loading", if pending.is_empty() { "Loading settings…" } else { "{pending}" } }
            }
            section { class: "chat-stop", "aria-label": "Stop",
                crate::execution_poll::ExecutionPoll { id: conversation.clone(), csrf: csrf.clone(),
                    session_scope, execution, onexpired, headless: true }
                crate::stop_button::StopButton { execution, csrf: csrf.clone(), session_scope, onexpired }
            }
            if let Some(id) = id.clone() {
                crate::background_work_settings::BackgroundWorkSettings { conversation: id, csrf: csrf.clone() }
            }
            details { class: "chat-settings-advanced",
                summary { onclick: move |_| advanced.set(true), "Advanced" }
                if advanced() {
                    div { class: "advanced-settings-body",
                        button { r#type: "button", onclick: move |_| { let mut open = open_settings; open += 1; }, "Open Orkestr settings" }
                        crate::model_settings_view::ModelSummary { conversation: conversation.clone(), session_scope, refresh: model_refresh, onexpired }
                        if let Some(current) = current {
                            section { class: "settings-form", "aria-label": "Advanced thread settings",
                                label { r#for: "settings-provider", "Provider" }
                                select { id: "settings-provider", value: "{current.provider.as_str()}", disabled: busy(),
                                    onchange: move |e| if let Some(f) = form.write().as_mut() { f.set_provider(ConversationProvider::parse(&e.value()).unwrap_or_default()); },
                                    option { value: "codex", "Codex" }
                                    option { value: "claude", "Claude" }
                                }
                                label { r#for: "settings-custom-model", "Custom model" }
                                input { id: "settings-custom-model", value: "{current.model}", disabled: busy(), placeholder: "Installation default",
                                    oninput: move |e| if let Some(f) = form.write().as_mut() { f.model = e.value(); } }
                                label { class: "checkbox",
                                    input { r#type: "checkbox", disabled: busy(), checked: current.honor_no_reply, onchange: move |e| if let Some(f) = form.write().as_mut() { f.honor_no_reply = e.checked(); } }
                                    "Never deliver an exact NO_REPLY answer"
                                }
                                label { class: "checkbox",
                                    input { r#type: "checkbox", disabled: busy(), checked: current.review_before_accepting, onchange: move |e| if let Some(f) = form.write().as_mut() { f.review_before_accepting = e.checked(); } }
                                    "Review replies before accepting"
                                }
                                p { class: "field-help", "Off (default): replies are accepted automatically. On: each reply waits for your Accept." }
                                label { r#for: "settings-prefix", "Reply prefix" }
                                input { id: "settings-prefix", value: "{current.reply_prefix}", disabled: busy(), maxlength: 64,
                                    oninput: move |e| if let Some(f) = form.write().as_mut() { f.reply_prefix = e.value(); } }
                                label { r#for: "settings-footer", "Reply footer" }
                                textarea { id: "settings-footer", rows: 2, value: "{current.reply_footer}", disabled: busy(),
                                    oninput: move |e| if let Some(f) = form.write().as_mut() { f.reply_footer = e.value(); } }
                                p { class: "field-help", "Prompts and instructions come from the chat's workspace (AGENTS.md) and are not edited here. A provider change starts the next turn on the new provider." }
                                button { r#type: "submit", form: "chat-settings-form", disabled: busy(), "Save thread settings" }
                            }
                        }
                        crate::enrollment_view::Participation { conversation: conversation.clone(), csrf: csrf.clone(), session_scope, onexpired }
                        if let Some(id) = id {
                            crate::background_work_settings::BackgroundWorkSettings { conversation: id, csrf: csrf.clone(), goals: true }
                        }
                        crate::provider_handoff_view::ProviderHandoff { conversation: conversation.clone(), csrf: csrf.clone(), session_scope, onexpired }
                        Desktops { conversation: conversation.clone(), csrf: csrf.clone(), session_scope, onexpired }
                        crate::restricted_view::RestrictedPanel { conversation, csrf, session_scope, onexpired }
                    }
                }
            }
        }
    }
}

#[component]
fn Desktops(
    conversation: String,
    csrf: String,
    session_scope: Signal<SessionScope>,
    onexpired: EventHandler<()>,
) -> Element {
    let owner = session_scope.read().generation();
    let mut list = use_signal(|| None::<DesktopLeaseList>);
    let mut status = use_signal(String::new);
    let mut thread = use_signal(String::new);
    let mut slug_text = use_signal(String::new);
    let mut busy = use_signal(|| false);
    let mut reload = use_signal(|| 0_u32);
    let read_path = format!("/api/v2/conversations/{conversation}/desktops");
    let bind_path = format!("/api/v2/conversations/{conversation}/desktop-binding");
    use_resource(move || {
        let _ = reload();
        let path = read_path.clone();
        async move {
            let result =
                crate::transport::request::<DesktopLeaseList>("GET", &path, Value::Null, "", "")
                    .await;
            if !session_scope.read().is_current(owner) {
                return;
            }
            match result {
                Ok(value) => {
                    if let Some(binding) = &value.binding {
                        thread.set(binding.v1_thread_id.clone());
                        slug_text.set(binding.desktop_slugs.join(", "));
                    }
                    list.set(Some(value));
                }
                Err(error) if error.status == 401 => onexpired.call(()),
                Err(error) => status.set(format!("Desktops unavailable: {}", error.message)),
            }
        }
    });
    let revision = list
        .read()
        .as_ref()
        .and_then(|l| l.binding.as_ref())
        .map_or(0, |b| b.revision);
    let leases = list
        .read()
        .as_ref()
        .map(|l| l.leases.clone())
        .unwrap_or_default();
    let bound_slugs = list
        .read()
        .as_ref()
        .and_then(|l| l.binding.as_ref())
        .map(|binding| binding.desktop_slugs.clone())
        .unwrap_or_default();
    // All desks shared: the binding only names the V1 thread; slugs are optional.
    let shared = list
        .read()
        .as_ref()
        .is_some_and(|l| l.shared_with_all_chats);
    let bound = list.read().as_ref().is_some_and(|l| l.binding.is_some());
    let save_csrf = csrf.clone();
    rsx! {
        form { class: "settings-form", "aria-label": "Desktops", onsubmit: move |event| {
            event.prevent_default();
            if busy() { return; }
            let body = json!({"expected_revision": revision, "v1_thread_id": thread().trim(), "desktop_slugs": slugs(&slug_text())});
            busy.set(true);
            let (path, csrf) = (bind_path.clone(), save_csrf.clone());
            spawn(async move {
                let result = crate::transport::request::<DesktopBinding>("PUT", &path, body, &csrf, "").await;
                if !session_scope.read().is_current(owner) { return; }
                busy.set(false);
                match result {
                    Ok(binding) => { status.set(format!("Desktops saved (revision {}).", binding.revision)); reload += 1; }
                    Err(error) if error.status == 401 => onexpired.call(()),
                    Err(error) => { status.set(error.message); reload += 1; }
                }
            });
        },
            h3 { "Desktops" }
            ul { class: "lease-list", "aria-label": "Available desktops",
                for slug in bound_slugs {
                    crate::desktop_open_view::DesktopOpen {
                        key: "{conversation}:{revision}:{slug}", conversation: conversation.clone(), slug,
                        csrf: csrf.clone(), session_scope, onexpired,
                    }
                }
            }
            p { class: "field-help desk-sharing-help", "{DeskSharing::chat_help(shared, bound)}" }
            label { r#for: "desktop-thread", "Linked thread (grant holder)" }
            input { id: "desktop-thread", value: "{thread}", oninput: move |e| thread.set(e.value()) }
            label { r#for: "desktop-slugs", "{DeskSharing::slugs_label(shared)}" }
            input { id: "desktop-slugs", value: "{slug_text}", placeholder: "slug, slug", oninput: move |e| slug_text.set(e.value()) }
            button { r#type: "submit", disabled: busy() || thread().trim().is_empty() || (!shared && slugs(&slug_text()).is_empty()), if busy() { "Saving…" } else { "Save desktops" } }
            h4 { "Leases" }
            if leases.is_empty() { p { class: "field-help", "No leases." } }
            ul { class: "lease-list",
                for lease in leases {
                    li { key: "{lease.v1_lease_id}",
                        strong { "{lease.desktop_slug}" }
                        span { class: if lease.state == DesktopLeaseState::Active { "source-badge status-working" } else { "source-badge" }, "{lease.state.as_str()}" }
                        if let Some(at) = lease.expires_at.clone() { span { class: "field-help", " until {at}" } }
                        if let Some(reason) = lease.end_reason.clone() { span { class: "field-help", " ({reason})" } }
                    }
                }
            }
            if !status().is_empty() { p { role: "status", class: "settings-status", "{status}" } }
        }
    }
}
