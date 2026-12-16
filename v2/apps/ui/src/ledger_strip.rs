use crate::{
    ledger_card::NeedsYouCard,
    ledger_controller::{LedgerFeedback, LedgerState},
    transport,
};
use dioxus::prelude::*;
use orkestr_v2_ui::ledger::needs_you_hide_key;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Hide {
    Loading,
    Visible,
    Legacy,
    AtCount(u32),
}

impl Hide {
    fn from_storage(value: Option<&str>) -> Self {
        match value {
            Some("1") => Self::Legacy,
            Some(value) => value
                .strip_prefix("count:")
                .and_then(|n| n.parse().ok())
                .map_or(Self::Visible, Self::AtCount),
            None => Self::Visible,
        }
    }

    fn after_count(self, count: u32) -> Self {
        match self {
            Self::Legacy if count > 0 => Self::AtCount(count),
            Self::AtCount(previous) if count > 0 && count <= previous => Self::AtCount(count),
            Self::Legacy | Self::AtCount(_) => Self::Visible,
            other => other,
        }
    }

    fn persist(self, key: &str) {
        match self {
            Self::Visible => transport::store_flag(key, false),
            Self::AtCount(count) => transport::store_value(key, &format!("count:{count}")),
            _ => {}
        }
    }
}

#[component]
pub fn NeedsYouPill(thread: String, onopen: EventHandler<()>) -> Element {
    let LedgerState {
        requests,
        mut jump_to,
        clock,
        ..
    } = use_context();
    let count = requests.count(&thread, clock());
    rsx! {
        if count > 0 {
            button { class: "ledger-pill", r#type: "button", onclick: move |_| {
                    onopen.call(());
                    jump_to.set(Some(thread.clone()));
                },
                "Needs you here {count}"
            }
        }
    }
}

#[component]
pub fn NeedsYouStrip(
    thread: String,
    viewer: Option<String>,
    #[props(default)] source_focused: bool,
) -> Element {
    let ledger = use_context::<LedgerState>();
    let mut jump_to = ledger.jump_to;
    let storage_key = needs_you_hide_key(viewer.as_deref(), &thread);
    let mut hide = use_signal(|| Hide::Loading);
    let mut expanded = use_signal(|| false);
    // An exact request already shows its context in the transcript. Keep the
    // other cards collapsed unless the owner explicitly opens the header pill.
    // This is navigation state, not the persisted Hide preference.
    let mut expanded_for_request = use_signal(|| None::<String>);
    let load_key = storage_key.clone();
    use_future(move || {
        let key = load_key.clone();
        async move {
            let saved = transport::stored_value(&key).await;
            if *hide.peek() == Hide::Loading {
                hide.set(Hide::from_storage(saved.as_deref()));
            }
        }
    });
    let watched_thread = thread.clone();
    let count = use_memo(move || {
        ledger.requests.snapshot.read().as_ref().map(|list| {
            list.items(&watched_thread)
                .iter()
                .filter(|item| orkestr_v2_ui::task_center::requires_owner(item, (ledger.clock)()))
                .count() as u32
        })
    });
    let update_key = storage_key.clone();
    use_effect(move || {
        if let Some(count) = count() {
            let previous = hide();
            let next = previous.after_count(count);
            if previous != next {
                hide.set(next);
                next.persist(&update_key);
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
        expanded_for_request.set(
            ledger
                .thread_request
                .peek()
                .as_ref()
                .filter(|(thread, _)| thread == &focus_thread)
                .map(|(_, request)| request.clone()),
        );
        hide.set(Hide::Visible);
        Hide::Visible.persist(&show_key);
        // The owner can return to the composer before the opening frame runs.
        // A pending strip jump must not override that newer focus choice.
        let source = include_str!("request_context_focus.mjs").replace("export ", "");
        let _ = document::eval(&format!(
            "{source}\nfocusRequestContext('needs-you-here',globalThis,'nearest');return null;"
        ));
    });

    let snapshot = ledger.requests.snapshot.read();
    let items: Vec<_> = snapshot
        .as_ref()
        .into_iter()
        .flat_map(|list| list.items(&thread))
        .filter(|item| orkestr_v2_ui::task_center::requires_owner(item, (ledger.clock)()))
        .cloned()
        .collect();
    let open = count().unwrap_or_default();
    let omitted = u64::from(open).saturating_sub(items.len() as u64);
    let focused = ledger
        .thread_request
        .read()
        .as_ref()
        .filter(|(selected, _)| selected == &thread)
        .map(|(_, request)| request.clone());
    let visible = hide() == Hide::Visible
        && open > 0
        && !source_focused
        && (focused.is_none() || focused == expanded_for_request());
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
                        let preference = Hide::AtCount(open);
                        hide.set(preference);
                        expanded.set(false);
                        preference.persist(&storage_key);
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
                if omitted > 0 {
                    p { class: "ledger-status ledger-omitted", "{omitted} more not shown" }
                }
            }
        }
    }
}
