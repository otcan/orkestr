//! Settings > This device: how to install Orkestr as an app on this device.
//! The decision runs in `install_hint.mjs`; this view never claims an
//! installation happened, it only shows the honest next step.
use dioxus::prelude::*;

fn script(call: &str) -> String {
    let source = include_str!("install_hint.mjs").replace("export ", "");
    format!("{source}\nreturn {call};")
}

#[component]
pub fn InstallHint() -> Element {
    let mut state = use_signal(|| "checking".to_owned());
    let mut outcome = use_signal(|| None::<String>);
    use_effect(move || {
        spawn(async move {
            // If the browser check cannot run, fall back to the generic menu hint
            // rather than showing nothing.
            let value = document::eval(&script("installState(environment(window))"))
                .join::<String>()
                .await
                .unwrap_or_else(|_| "manual".to_owned());
            state.set(value);
        });
    });
    let current = state();
    rsx! {
        div { class: "install-hint", role: "group", "aria-label": "Install Orkestr",
            "data-install-state": "{current}",
            h3 { "Install on this device" }
            match current.as_str() {
                "installed" => rsx! { p { "Orkestr is installed on this device. Open it from your home screen or app list." } },
                "insecure" => rsx! { p { "Installing Orkestr as an app needs a secure connection. Open Orkestr over https, or at http://127.0.0.1 on this computer." } },
                "prompt" => rsx! {
                    p { "Your browser can add Orkestr to your apps, so it opens in its own window." }
                    button { r#type: "button", disabled: outcome().is_some(), onclick: move |_| {
                        spawn(async move {
                            let result = document::eval(&script("await promptInstall(window)"))
                                .join::<String>()
                                .await
                                .unwrap_or_else(|_| "unavailable".to_owned());
                            outcome.set(Some(result));
                        });
                    }, "Install Orkestr" }
                    match outcome().as_deref() {
                        Some("accepted") => rsx! { p { role: "status", "You confirmed the install. Your browser adds Orkestr to your apps." } },
                        Some("dismissed") => rsx! { p { role: "status", "Not installed. You can install later from your browser's menu." } },
                        Some(_) => rsx! { p { role: "status", "Your browser did not offer the install. Use its menu to install Orkestr." } },
                        None => rsx! {},
                    }
                },
                "checking" => rsx! { p { "Checking how this browser installs apps…" } },
                "ios" => rsx! {
                    ol {
                        li { "Open Orkestr in Safari." }
                        li { "Tap the Share button." }
                        li { "Choose Add to Home Screen, then Add." }
                    }
                },
                _ => rsx! { p { "If your browser offers Install app or Add to Home screen in its menu, use it to add Orkestr to your apps." } },
            }
        }
    }
}
