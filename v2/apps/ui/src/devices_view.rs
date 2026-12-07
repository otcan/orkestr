//! Settings > This device: the owner's remembered sign-ins (app lane A2).
//! Lists them without any secret and signs one out; signing out this
//! browser's own device returns to the sign-in screen.
use dioxus::prelude::*;
use serde::Deserialize;
use serde_json::Value;

#[derive(Clone, Deserialize, PartialEq)]
struct Device {
    id: String,
    label: String,
    last_seen_at: i64,
    expires_at: i64,
    current: bool,
}
#[derive(Deserialize)]
struct Devices {
    devices: Vec<Device>,
}

/// Whole days from `now_ms` until `at_secs`, never negative.
fn days_left(now_ms: i64, at_secs: i64) -> i64 {
    ((at_secs * 1000 - now_ms).max(0)) / 86_400_000
}

#[component]
pub fn RememberedDevices(csrf: String, onexpired: EventHandler<()>) -> Element {
    let mut refresh = use_signal(|| 0_u64);
    let mut status = use_signal(String::new);
    let mut busy = use_signal(|| false);
    let listed = use_resource(move || async move {
        let _ = refresh();
        let now = document::eval("return Date.now();")
            .join::<f64>()
            .await
            .unwrap_or(0.0) as i64;
        crate::transport::request::<Devices>("GET", "/api/v2/browser/devices", Value::Null, "", "")
            .await
            .map(|list| (now, list.devices))
            .map_err(|error| error.status)
    });
    // An ended sign-in (401) returns to the sign-in screen at once.
    use_effect(move || {
        if matches!(*listed.read(), Some(Err(401))) {
            onexpired.call(());
        }
    });
    let current = listed.read().clone();
    let content = match current {
        None => rsx! { p { "Loading remembered devices…" } },
        Some(Err(404)) => rsx! { p { "This server does not offer staying signed in." } },
        Some(Err(401)) => {
            rsx! { p { role: "status", "Your sign-in ended. Sign in again to manage devices." } }
        }
        Some(Err(_)) => rsx! {
            p { role: "status", "Remembered devices could not be loaded." }
            button { r#type: "button", onclick: move |_| refresh += 1, "Try again" }
        },
        Some(Ok((_, devices))) if devices.is_empty() => rsx! {
            p { "No device stays signed in. To stay signed in on a device you trust, choose Stay signed in on this device when you sign in." }
        },
        Some(Ok((now, devices))) => rsx! {
            ul { class: "remembered-device-list",
                for device in devices {
                    li { key: "{device.id}", class: if device.current { "remembered-device current" } else { "remembered-device" },
                        span { class: "remembered-device-label", "{device.label}" }
                        if device.current { span { class: "remembered-device-current", " (this browser)" } }
                        span { class: "remembered-device-meta",
                            " · last used {orkestr_v2_ui::sidebar::relative_time(now, Some(device.last_seen_at * 1000))} · {days_left(now, device.expires_at)} days left"
                        }
                        button {
                            r#type: "button",
                            disabled: busy(),
                            onclick: {
                                let id = device.id.clone();
                                let mine = device.current;
                                let csrf = csrf.clone();
                                move |_| {
                                    let id = id.clone();
                                    let csrf = csrf.clone();
                                    spawn(async move {
                                        busy.set(true);
                                        let path = format!("/api/v2/browser/devices/{id}");
                                        match crate::transport::request::<Value>("DELETE", &path, Value::Null, &csrf, "").await {
                                            // This browser's own device: its sign-in ends now.
                                            Ok(_) if mine => onexpired.call(()),
                                            Ok(_) => { status.set("That device is signed out.".into()); refresh += 1; }
                                            Err(error) if error.status == 404 => { status.set("That device was already signed out.".into()); refresh += 1; }
                                            Err(error) if error.status == 401 => onexpired.call(()),
                                            Err(error) => status.set(error.message),
                                        }
                                        busy.set(false);
                                    });
                                }
                            },
                            if device.current { "Sign out this browser" } else { "Sign out" }
                        }
                    }
                }
            }
        },
    };
    rsx! {
        div { class: "remembered-devices", role: "group", "aria-label": "Remembered devices",
            h3 { "Remembered devices" }
            {content}
            p { role: "status", "{status}" }
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn days_left_counts_whole_days_and_never_goes_negative() {
        let now = 1_000_000_000_000;
        assert_eq!(super::days_left(now, now / 1000 + 30 * 86_400), 30);
        assert_eq!(super::days_left(now, now / 1000 + 86_399), 0);
        assert_eq!(super::days_left(now, now / 1000 - 5), 0);
    }
}
