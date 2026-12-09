use crate::{
    ledger_card::NeedsYouCard,
    ledger_controller::{LedgerFeedback, LedgerState},
    transport,
};
use dioxus::prelude::*;

#[component]
pub fn NeedsYouPill(thread: String, onopen: EventHandler<()>) -> Element {
    let LedgerState {
        requests,
        mut jump_to,
        ..
    } = use_context();
    let count = requests.count(&thread);
    rsx! {
        if count > 0 {
            button { class: "ledger-pill", r#type: "button", onclick: move |_| {
                    jump_to.set(Some(thread.clone()));
                    onopen.call(());
                },
                "Needs you here {count}"
            }
        }
    }
}

#[component]
pub fn NeedsYouStrip(thread: String, viewer: String) -> Element {
    let ledger = use_context::<LedgerState>();
    let mut jump_to = ledger.jump_to;
    let storage_key = format!("orkestr.v2.needsYouHidden.{viewer}.{thread}");
    let mut hidden = use_signal(|| None::<bool>);
    let mut expanded = use_signal(|| false);
    let load_key = storage_key.clone();
    use_future(move || {
        let key = load_key.clone();
        async move {
            let saved = transport::stored_flag(&key).await.unwrap_or(false);
            if hidden.peek().is_none() {
                hidden.set(Some(saved));
            }
        }
    });
    let focus_thread = thread.clone();
    let show_key = storage_key.clone();
    use_effect(move || {
        if jump_to.read().as_deref() != Some(&focus_thread) {
            return;
        }
        jump_to.set(None);
        hidden.set(Some(false));
        transport::store_flag(&show_key, false);
        let _ = document::eval(
            "requestAnimationFrame(() => { const strip = document.getElementById('needs-you-here'); strip?.scrollIntoView({block: 'nearest'}); strip?.focus({preventScroll: true}); }); return null;",
        );
    });

    let snapshot = ledger.requests.0.read();
    let items: &[_] = snapshot.as_ref().map_or(&[], |list| list.items(&thread));
    let visible = hidden() == Some(false) && !items.is_empty();
    if !visible && !ledger.has_feedback(&thread) {
        return rsx! {};
    }

    rsx! {
        section { id: "needs-you-here", class: "ledger-strip", tabindex: "-1", "aria-label": "Needs you here",
            LedgerFeedback { thread: Some(thread) }
            if visible {
                div { class: "ledger-group-heading",
                    h3 { "Needs you here" }
                    button { r#type: "button", class: "ledger-hide", onclick: move |_| {
                        hidden.set(Some(true));
                        expanded.set(false);
                        transport::store_flag(&storage_key, true);
                    }, "Hide" }
                }
                ul { class: "ledger-cards",
                    if let Some((first, rest)) = items.split_first() {
                        NeedsYouCard { key: "{first.request.id}", item: first.clone() }
                        if let Some(next) = rest.first() {
                            li { class: "ledger-more",
                                button { r#type: "button", "aria-expanded": "{expanded}", "aria-controls": "needs-you-more",
                                    onclick: move |_| expanded.set(!expanded()),
                                    if expanded() { "Show fewer requests" } else { "{rest.len()} more: {next.request.question}" }
                                }
                            }
                            li { class: "ledger-more-items", id: "needs-you-more", "data-expanded": "{expanded}",
                                ul { class: "ledger-cards",
                                    for item in rest {
                                        NeedsYouCard { key: "{item.request.id}", item: item.clone() }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}
