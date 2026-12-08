//! The Task Ledger page (`#ledger`, ORK-889): what needs the owner, and his
//! tasks. Polls every 5 s while it is open; the page unmounts when another
//! view opens, which ends the polling.
use crate::{ledger_card::NeedsYouCard, ledger_detail::TaskDetail};
use dioxus::prelude::*;
use orkestr_v2_contracts::ledger::{LedgerOverview, LedgerTask, LedgerTaskDetail};
use orkestr_v2_ui::{ledger, session_scope::SessionScope};
use serde::Deserialize;
use serde_json::Value;

#[derive(Deserialize)]
struct Tasks {
    tasks: Vec<LedgerTask>,
}

const POLL_MS: u32 = 5_000;

#[component]
pub fn Ledger(
    csrf: String,
    session_scope: Signal<SessionScope>,
    onexpired: EventHandler<()>,
) -> Element {
    let mut overview = use_signal(|| None::<LedgerOverview>);
    let mut tasks = use_signal(Vec::<LedgerTask>::new);
    let mut selected = use_signal(|| None::<String>);
    let mut detail = use_signal(|| None::<LedgerTaskDetail>);
    let mut failure = use_signal(String::new);
    let mut receipts = use_signal(Vec::<String>::new);
    let mut now_ms = use_signal(|| 0_i64);
    let mut refresh = use_signal(|| 0_u64);
    // Reads again on every tick, after a send and when another task is opened.
    use_resource(move || async move {
        let _ = refresh();
        let wanted = selected();
        let generation = session_scope.peek().generation();
        let clock = document::eval("return Date.now();").join::<f64>().await;
        let fetched = async {
            let o = crate::transport::request::<LedgerOverview>(
                "GET",
                "/api/v2/ledger",
                Value::Null,
                "",
                "",
            )
            .await?;
            let t = crate::transport::request::<Tasks>(
                "GET",
                "/api/v2/ledger/tasks?closed=false",
                Value::Null,
                "",
                "",
            )
            .await?;
            let d = match &wanted {
                Some(id) => Some(
                    crate::transport::request::<LedgerTaskDetail>(
                        "GET",
                        &format!("/api/v2/ledger/tasks/{id}"),
                        Value::Null,
                        "",
                        "",
                    )
                    .await,
                ),
                None => None,
            };
            Ok::<_, crate::transport::Failure>((o, t.tasks, d))
        }
        .await;
        if !session_scope.peek().is_current(generation) {
            return;
        }
        match fetched {
            Ok((o, t, d)) => {
                failure.set(String::new());
                if let Ok(ms) = clock {
                    now_ms.set(ms as i64);
                }
                overview.set(Some(o));
                tasks.set(t);
                match d {
                    Some(Ok(d)) => detail.set(Some(d)),
                    Some(Err(e)) if e.status == 404 => {
                        selected.set(None);
                        detail.set(None);
                    }
                    Some(Err(e)) => failure.set(e.message),
                    None => detail.set(None),
                }
            }
            Err(e) if e.status == 401 => onexpired.call(()),
            Err(e) => failure.set(match e.status {
                503 => "The ledger is unavailable on this server right now.".into(),
                _ => e.message,
            }),
        }
    });
    use_future(move || async move {
        loop {
            crate::transport::sleep(POLL_MS).await;
            refresh += 1;
        }
    });
    let on_receipt = move |text: String| {
        receipts.write().insert(0, text);
        receipts.write().truncate(5);
        refresh += 1;
    };
    let current = overview();
    let items = current
        .as_ref()
        .map(|o| o.needs_you.clone())
        .unwrap_or_default();
    let groups = ledger::group_by_conversation(&tasks.read())
        .into_iter()
        .map(|(id, rows)| {
            let title = ledger::conversation_label(&items, &id);
            (id, title, rows.into_iter().cloned().collect::<Vec<_>>())
        })
        .collect::<Vec<_>>();
    rsx! {
        section { class: "ledger-page", "aria-label": "Needs you",
            style { "{include_str!(\"ledger.css\")}" }
            if !failure().is_empty() {
                p { class: "ledger-error", role: "alert", "{failure}" }
            }
            if !receipts.read().is_empty() {
                div { class: "ledger-receipts", role: "status", "aria-live": "polite",
                    for (i, text) in receipts.read().iter().enumerate() {
                        p { key: "{i}-{text}", "{text}" }
                    }
                    button { r#type: "button", onclick: move |_| receipts.set(Vec::new()), "Dismiss" }
                }
            }
            section { class: "ledger-section", "aria-label": "Needs you",
                h2 { "Needs you" }
                match current.as_ref() {
                    None => rsx! { p { class: "ledger-status", role: "status", "Loading…" } },
                    Some(o) if items.is_empty() => rsx! {
                        p { class: "ledger-status", role: "status", "{ledger::empty_text(o.enrolled_conversations)}" }
                    },
                    Some(_) => rsx! {
                        p { class: "ledger-meta", "{ledger::needs_you_summary(&items)}" }
                        ul { class: "ledger-cards",
                            for item in items.iter() {
                                NeedsYouCard {
                                    key: "{item.request.id}-{item.request.revision}",
                                    item: item.clone(), csrf: csrf.clone(),
                                    onreceipt: on_receipt, onexpired,
                                }
                            }
                        }
                    },
                }
            }
            section { class: "ledger-section", "aria-label": "Tasks",
                h2 { "Tasks" }
                if tasks.read().is_empty() {
                    p { class: "ledger-status", "No open tasks." }
                } else {
                    p { class: "ledger-meta", "{ledger::tasks_summary(tasks.read().len(), groups.len())}" }
                }
                for (id, title, rows) in groups {
                    section { key: "{id}", class: "ledger-group", "aria-label": "{title}",
                        h3 { "{title}" }
                        ul { class: "ledger-tasks",
                            for t in rows {
                                li { key: "{t.id}",
                                    button { r#type: "button", class: "ledger-task",
                                        "aria-pressed": if selected().as_deref() == Some(&t.id.to_string()) { "true" } else { "false" },
                                        onclick: { let id = t.id.to_string(); move |_| { selected.set(Some(id.clone())); } },
                                        span { class: "ledger-task-title", "{t.short_ref} {t.title}" }
                                        span { class: "ledger-task-state", "{ledger::state_label(t.display)}" }
                                        span { class: "ledger-task-next", "{t.next_step.clone().unwrap_or_else(|| \"No next step recorded\".into())}" }
                                        span { class: "ledger-task-meta", "{ledger::open_requests_text(t.open_requests)} · updated {ledger::ago(now_ms(), t.updated_ms)}" }
                                    }
                                }
                            }
                        }
                    }
                }
            }
            if let Some(d) = detail() {
                TaskDetail {
                    key: "{d.task.id}-{d.task.revision}",
                    detail: d, now_ms: now_ms(), csrf: csrf.clone(),
                    onreceipt: on_receipt, onexpired,
                    onclose: move |_| { selected.set(None); detail.set(None); },
                }
            }
        }
    }
}
