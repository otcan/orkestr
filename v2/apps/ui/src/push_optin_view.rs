//! Settings > This device: "Notify me when Orkestr needs me" (app lane A3d).
//! The browser work runs in `push_optin.mjs`. Shown only when the server
//! offers push (`push_v1`); notification permission is asked only after the
//! owner taps the button.
use dioxus::prelude::*;

fn script(call: &str) -> String {
    let source = include_str!("push_optin.mjs").replace("export ", "");
    format!("{source}\nreturn {call};")
}

async fn run(call: &str) -> String {
    document::eval(&script(call))
        .join::<String>()
        .await
        .unwrap_or_else(|_| "error".to_owned())
}

#[component]
pub fn PushOptIn(csrf: String, onexpired: EventHandler<()>) -> Element {
    let mut state = use_signal(|| "checking".to_owned());
    let mut busy = use_signal(|| false);
    use_effect(move || {
        spawn(async move {
            state.set(run("await pushState(window)").await);
        });
    });
    use_effect(move || {
        if state() == "expired" {
            onexpired.call(());
        }
    });
    let current = state();
    if matches!(current.as_str(), "disabled" | "checking" | "expired") {
        return rsx! {};
    }
    let csrf_json = serde_json::to_string(&csrf).unwrap_or_else(|_| "\"\"".to_owned());
    let act = move |call: &'static str| {
        let csrf_json = csrf_json.clone();
        move |_| {
            let csrf_json = csrf_json.clone();
            spawn(async move {
                busy.set(true);
                state.set(run(&format!("await {call}(window, {csrf_json})")).await);
                busy.set(false);
            });
        }
    };
    rsx! {
        div { class: "push-optin", role: "group", "aria-label": "Notifications",
            "data-push-state": "{current}",
            h3 { "Notifications" }
            match current.as_str() {
                "on" => rsx! {
                    p { "This device gets a notification when Orkestr needs you. It only says that; open Orkestr to see what is waiting." }
                    button { r#type: "button", disabled: busy(), onclick: act("turnOff"), "Turn off notifications" }
                },
                "off" => rsx! {
                    p { "Get a notification on this device when Orkestr needs you. Nothing from your conversations is sent in it." }
                    button { r#type: "button", disabled: busy(), onclick: act("turnOn"), "Notify me when Orkestr needs me" }
                },
                // The store did not answer: the server may or may not have it.
                // Trying again repeats the same store (no new permission prompt).
                "pending" => rsx! {
                    p { role: "status", "Orkestr could not confirm notifications with the server. They may not be on yet." }
                    button { r#type: "button", disabled: busy(), onclick: act("turnOn"), "Try again" }
                },
                // The server sends nothing any more; only the browser's own
                // cleanup is left.
                "off_cleanup" => rsx! {
                    p { role: "status", "Notifications are off. This browser could not remove its notification subscription; nothing is sent to it." }
                    button { r#type: "button", disabled: busy(), onclick: act("turnOff"), "Try again" }
                },
                "denied" => rsx! { p { role: "status", "Notifications for Orkestr are blocked in this browser. Allow them in the browser's site settings, then come back here." } },
                "not_remembered" => rsx! { p { "To get notifications on this device, sign out and sign in again with Stay signed in on this device." } },
                "unsupported" => rsx! { p { "This browser cannot show notifications from Orkestr here. Installed apps and https addresses usually can." } },
                _ => rsx! {
                    p { role: "status", "Notifications could not be changed." }
                    button { r#type: "button", disabled: busy(), onclick: move |_| {
                        spawn(async move { state.set(run("await pushState(window)").await); });
                    }, "Try again" }
                },
            }
        }
    }
}
