use dioxus::prelude::*;
use orkestr_v2_ui::{route::Tab, session_scope::SessionScope, Draft};
use std::collections::BTreeMap;

/// Discover the selected conversation before mounting its chat or files view.
#[component]
pub(super) fn SelectedConversation(
    id: String,
    thread_name: String,
    csrf: String,
    session_scope: Signal<SessionScope>,
    execution: Signal<orkestr_v2_ui::execution::Execution>,
    drafts: Signal<BTreeMap<String, Draft>>,
    files_open: bool,
    #[props(default)] question_anchor: Option<orkestr_v2_contracts::ledger::QuestionAnchor>,
    onfiles: EventHandler<bool>,
    onexpired: EventHandler<()>,
) -> Element {
    let mut ready = use_signal(|| false);
    let mut retry = use_signal(|| 0_u64);
    rsx! {
        if ready() {
            crate::views::Conversation { id, thread_name, csrf, session_scope, execution, drafts, files_open, question_anchor, onfiles, onexpired }
        } else {
            div { class: "conversation-loading",
                crate::beta_discovery::BetaDiscoveryGate {
                    key: "{retry}", conversation: Some(id), session_scope, onexpired,
                    onready: move |_| ready.set(true)
                }
                button { onclick: move |_| retry += 1, "Check conversation again" }
            }
        }
    }
}

/// A conversation's destinations (ORK-786): Chat, Work and Files, and the
/// rest under "More". A disclosure, not an ARIA menu: Tab moves through the
/// items, Escape closes and returns to "More", and picking closes it. The
/// items stay in the document while closed (hidden), so every destination
/// keeps one stable control.
#[component]
pub(super) fn ConversationNav(tab: Tab, onpick: EventHandler<Tab>) -> Element {
    let mut open = use_signal(|| false);
    let in_more = tab.in_more();
    let mut close = move |refocus: bool| {
        open.set(false);
        if refocus {
            let _ =
                document::eval("document.getElementById('more-tabs-toggle')?.focus();return null;");
        }
    };
    rsx! {
        nav { class: "conversation-nav", "aria-label": "Conversation",
            onkeydown: move |event| {
                if event.key() == Key::Escape && open() {
                    close(true);
                }
            },
            for name in Tab::PRIMARY {
                button { r#type: "button", id: "conversation-tab-{name.slug()}", class: "nav-tab", "aria-current": if tab == name { "page" } else { "false" },
                    onclick: move |_| { close(false); onpick.call(name); },
                    "{name.label()}"
                }
            }
            div { class: "more-tabs",
                button { id: "more-tabs-toggle", r#type: "button", class: "nav-tab more-toggle",
                    "aria-expanded": "{open}", "aria-controls": "more-tabs-list",
                    "aria-current": if in_more { "page" } else { "false" },
                    onclick: move |_| open.set(!open()),
                    "More"
                    if in_more { span { class: "more-current", ": {tab.label()}" } }
                    Chevron {}
                }
                ul { id: "more-tabs-list", class: "more-list", hidden: !open(),
                    for name in Tab::MORE {
                        li { key: "{name.slug()}",
                            button { r#type: "button", class: "more-item", "aria-current": if tab == name { "page" } else { "false" },
                                onclick: move |_| { close(false); onpick.call(name); },
                                "{name.label()}"
                            }
                        }
                    }
                }
            }
        }
        if open() { div { class: "menu-scrim", "aria-hidden": "true", onclick: move |_| close(false) } }
    }
}

/// A small down chevron drawn as SVG (font-independent).
#[component]
pub fn Chevron() -> Element {
    rsx! {
        svg { class: "chevron", "aria-hidden": "true", view_box: "0 0 10 10", width: "10", height: "10",
            path { d: "M2 3.5l3 3 3-3", fill: "none", stroke: "currentColor", stroke_width: "1.5", stroke_linecap: "round", stroke_linejoin: "round" }
        }
    }
}
