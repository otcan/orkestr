use dioxus::prelude::*;
use orkestr_v2_ui::{
    desk_presentation::{viewer_not_recorded, VIEW_NOT_RECORDED},
    session_scope::SessionScope,
};
use serde_json::{json, Value};

/// A bound desktop remains visible while its bridge is unavailable. Preparing
/// an owner link never edits grants or creates/restarts a desktop.
#[component]
pub fn DesktopOpen(
    conversation: String,
    slug: String,
    csrf: String,
    session_scope: Signal<SessionScope>,
    onexpired: EventHandler<()>,
    #[props(default = false)] compact: bool,
    #[props(default = None)] association: Option<(i64, i64)>,
) -> Element {
    let owner = session_scope.read().generation();
    let mut busy = use_signal(|| false);
    let mut status = use_signal(String::new);
    let mut link = use_signal(|| None::<String>);
    let open_csrf = csrf.clone();
    let path = format!("/api/v2/conversations/{conversation}/desktops/{slug}/open");
    rsx! {
        li {
            if !compact { strong { "{slug}" } }
            if let Some(url) = link() {
                a { href: url, target: "_blank", rel: "noopener noreferrer", "Open desktop" }
                span { class: "field-help", "The desktop may ask you to approve a viewing challenge." }
            } else {
                button { r#type: "button", disabled: busy(), onclick: move |_| {
                    if busy() { return; }
                    busy.set(true); status.set(String::new());
                    let (path, csrf) = (path.clone(), open_csrf.clone());
                    spawn(async move {
                        let result = crate::transport::request::<Value>("POST", &path, json!({}), &csrf, "").await;
                        if !session_scope.read().is_current(owner) { return; }
                        busy.set(false);
                        match result {
                            Ok(value) => if let Some(url) = value.get("url").and_then(Value::as_str) {
                                link.set(Some(url.to_owned()));
                                if viewer_not_recorded(&value) { status.set(VIEW_NOT_RECORDED.into()); }
                            } else { status.set("Desktop viewing did not return a link.".into()); },
                            Err(error) if error.status == 401 => onexpired.call(()),
                            Err(error) => status.set(error.message),
                        }
                    });
                }, if busy() { "Preparing desktop…" } else if compact { "Get viewing link" } else { "Open desktop" } }
            }
            if let Some((revision, generation)) = association {
                details {
                    summary { "Already watching this desktop?" }
                    p { class: "field-help",
                        "Only continue if nobody else is controlling this desktop. This chat can use it while you watch. The initial reservation lasts up to 30 minutes. To revoke it, choose Free desk in Virtual desks."
                    }
                    button { r#type: "button", disabled: busy(), onclick: move |_| {
                        if busy() { return; }
                        busy.set(true);
                        status.set(String::new());
                        let endpoint = format!("/api/v2/conversations/{conversation}/desktops/{slug}/allow-while-viewing");
                        let csrf = csrf.clone();
                        let desk = slug.clone();
                        spawn(async move {
                            let body = json!({"binding_revision": revision, "grant_generation":generation});
                            let result = crate::transport::request::<orkestr_v2_contracts::DesktopReservationState>("POST", &endpoint, body, &csrf, "").await;
                            if !session_scope.read().is_current(owner) { return; }
                            busy.set(false);
                            match result {
                                Ok(state) if state.desk == desk && state.verdict == orkestr_v2_contracts::DeskVerdict::Allowed &&
                                    state.reservation.as_ref().is_some_and(|r| r.mine && r.desk == desk && r.kind == orkestr_v2_contracts::DesktopReservationKind::Task) =>
                                    status.set(format!("This chat can now use {desk} while you watch. Keep your current window open.")),
                                Ok(_) => status.set("Could not verify the reservation. Check Virtual desks.".into()),
                                Err(error) if error.status == 401 => onexpired.call(()),
                                Err(error) if error.status == 409 => status.set("The desktop is busy or access changed. Check Virtual desks and refresh chat settings.".into()),
                                Err(error) => status.set(error.message),
                            }
                        });
                    }, "Let this chat work while I watch" }
                }
            }
            if !status().is_empty() { span { role: "status", class: "field-help", "{status}" } }
        }
    }
}
