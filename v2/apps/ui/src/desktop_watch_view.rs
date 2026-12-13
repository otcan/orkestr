//! Viewing never writes a handoff. A stale read cannot overwrite a newer action.
use dioxus::prelude::*;
use orkestr_v2_ui::{host_metrics::clock, session_scope::SessionScope};
use serde_json::{json, Value};

#[component]
pub fn DeskControl(
    slug: String,
    #[props(default)] expected_chat: String,
    #[props(default)] link_url: String,
    csrf: String,
    session_scope: Signal<SessionScope>,
    onexpired: EventHandler<()>,
    onchanged: EventHandler<()>,
) -> Element {
    let owner = session_scope.read().generation();
    let mut snapshot = use_signal(|| Value::Null);
    let mut pending = use_signal(|| false);
    let mut serial = use_signal(|| 0u64);
    let mut unreachable = use_signal(|| false);
    let mut error = use_signal(String::new);
    let mut offset = use_signal(|| 0i64);
    let path = format!("/api/v2/desktops/{slug}/control");
    let read = path.clone();
    use_future(move || {
        let read = read.clone();
        async move {
            offset.set(crate::host_metrics_fetch::clock().await.1);
            loop {
                if !session_scope.peek().is_current(owner) {
                    return;
                }
                if !*pending.peek() {
                    let before = *serial.peek();
                    let result =
                        crate::transport::request::<Value>("GET", &read, Value::Null, "", "").await;
                    if !session_scope.peek().is_current(owner) {
                        return;
                    }
                    if before == *serial.peek() {
                        match result {
                            Ok(value) => {
                                if *unreachable.peek() {
                                    unreachable.set(false);
                                }
                                if *snapshot.peek() != value {
                                    snapshot.set(value);
                                }
                            }
                            Err(e) if e.status == 401 => {
                                onexpired.call(());
                                return;
                            }
                            Err(_) => {
                                snapshot.set(Value::Null);
                                unreachable.set(true);
                            }
                        }
                    }
                }
                crate::transport::sleep(5_000).await;
            }
        }
    });
    let act = use_callback(move |action: &'static str| {
        if *pending.peek() || !session_scope.peek().is_current(owner) {
            return;
        }
        let body = json!({"action":action,"version":snapshot.peek()["version"]});
        let (path, csrf) = (path.clone(), csrf.clone());
        pending.set(true);
        serial += 1;
        error.set(String::new());
        spawn(async move {
            let result = crate::transport::request::<Value>("POST", &path, body, &csrf, "").await;
            if !session_scope.peek().is_current(owner) {
                return;
            }
            pending.set(false);
            match result {
                Ok(value) => {
                    snapshot.set(value);
                    onchanged.call(());
                }
                Err(e) if e.status == 401 => onexpired.call(()),
                Err(_) => {
                    snapshot.set(Value::Null);
                    error.set(
                        "Control change unconfirmed. Check the refreshed status before acting."
                            .into(),
                    );
                }
            }
        });
    });
    let state = snapshot();
    let mode = state["mode"].as_str().unwrap_or("");
    let safe = state["safe_to_control"] == true;
    let chat = state["chat"].as_str().unwrap_or("Chat");
    let other = !expected_chat.is_empty()
        && state["conversation_id"]
            .as_str()
            .is_some_and(|id| id != expected_chat);
    let passive = other || !(matches!(mode, "idle" | "owner_handoff") || safe);
    let href = if passive {
        let join = if link_url.contains('?') { "&" } else { "?" };
        format!("{link_url}{join}orkestr_watch=1")
    } else {
        link_url.clone()
    };
    rsx! {
        if !link_url.is_empty() && (!mode.is_empty() || unreachable()) {
            a { href, target:"_blank", rel:"noopener noreferrer",
                if passive { "Watch desktop" } else { "Open desktop" }
            }
        }
        if unreachable() {span {role:"status", class:"field-help", "Desk status unavailable. Checking again…"}}
        if other {span { class:"field-help", "Another chat holds this desk. See Virtual Desks." }}
        if !error().is_empty() {
            span { role:"status", class:"field-help", "{error}" }
        }
        if !other && matches!(mode,"task"|"owner"|"stopped") {
            div { class:"desk-watch",
                span {role:"status", class:"desk-reservation",
                    strong {"{chat} · "}
                    if mode == "task" {
                        if state["step_active"] == true { "Desktop step active" } else { "Between desktop steps" }
                    } else if !safe {
                        "New steps blocked. Wait for the desk to confirm the previous step has ended."
                    } else if mode == "stopped" {
                        "Desk work stopped. Release to allow future work."
                    } else {
                        "You have control."
                        if !link_url.is_empty() { " Use Open desktop for input. Close the interactive tab before returning control." }
                    }
                }
                if let Some(ms) = state["last_step_ended_ms"].as_i64() {
                    span { class:"field-help", "Last step ended " {clock(ms,offset(),true)} }
                }
                div { class:"desk-action-bar",
                    if mode == "task" {
                        button {r#type:"button", disabled:pending(), onclick:move |_|act.call("take"), "Take control"}
                    }
                    if mode == "owner" && safe && state["can_return"] == true {
                        button {r#type:"button", disabled:pending(), onclick:move |_|act.call("return"), "Return to chat"}
                    }
                    if mode != "stopped" {
                        button {r#type:"button", disabled:pending(), onclick:move |_|act.call("stop"), "Stop desk work"}
                    }
                    if safe && (mode == "stopped" || (mode == "owner" && state["can_return"] != true)) {
                        button {r#type:"button", disabled:pending(), onclick:move |_|act.call("release"), "Release desk"}
                    }
                }
            }
        }
    }
}
