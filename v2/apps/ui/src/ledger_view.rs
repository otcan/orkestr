//! The Task Ledger page (`#ledger`, ORK-889): what needs the owner, and his
//! tasks. One loop reads, waits and reads again while the page is open and
//! the tab is visible; the page unmounts when another view opens, which ends
//! it. Sends run here, not in the cards, so a poll that rebuilds a card never
//! loses a receipt or an error.
use crate::ledger_post::{self, Pending, Send};
use crate::{ledger_card::NeedsYouCard, ledger_detail::TaskDetail};
use dioxus::prelude::*;
use orkestr_v2_contracts::ledger::{LedgerOverview, LedgerTask, LedgerTaskDetail};
use orkestr_v2_ui::{ledger, session_scope::SessionScope};
use serde::Deserialize;
use serde_json::Value;
use std::collections::BTreeSet;

#[derive(Deserialize)]
struct Tasks {
    tasks: Vec<LedgerTask>,
}

type Failure = crate::transport::Failure;
const POLL_MS: u32 = 5_000;
const POLL_MAX_MS: u32 = 30_000;

struct Round {
    overview: LedgerOverview,
    tasks: Vec<LedgerTask>,
    detail: Option<Result<LedgerTaskDetail, Failure>>,
}

async fn read(selected: Option<String>) -> Result<Round, Failure> {
    let get = |path: String| async move {
        crate::transport::request::<Value>("GET", &path, Value::Null, "", "").await
    };
    let overview = get("/api/v2/ledger".into()).await?;
    let tasks = get("/api/v2/ledger/tasks?closed=false".into()).await?;
    let detail = match selected {
        Some(id) => Some(get(format!("/api/v2/ledger/tasks/{id}")).await),
        None => None,
    };
    Ok(Round {
        overview: parse(overview)?,
        tasks: parse::<Tasks>(tasks)?.tasks,
        detail: detail.map(|d| d.and_then(parse)),
    })
}

fn parse<T: serde::de::DeserializeOwned>(value: Value) -> Result<T, Failure> {
    serde_json::from_value(value).map_err(|_| Failure::from("Unexpected API contract".to_string()))
}

async fn tab_hidden() -> bool {
    document::eval("return document.hidden === true;")
        .join::<bool>()
        .await
        .unwrap_or(false)
}

/// Waits `ms`, ending early when `kick` changes (a send finished, a task was
/// opened).
async fn pause(kick: Signal<u64>, ms: u32) {
    let start = *kick.peek();
    let mut waited = 0;
    while waited < ms && *kick.peek() == start {
        crate::transport::sleep(250).await;
        waited += 250;
    }
}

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
    let mut send_error = use_signal(String::new);
    let mut receipts = use_signal(Vec::<String>::new);
    let mut now_ms = use_signal(|| 0_i64);
    let mut kick = use_signal(|| 0_u64);
    let mut busy = use_signal(BTreeSet::<String>::new);
    let pending: Pending = use_signal(Default::default);
    use_future(move || async move {
        let generation = session_scope.peek().generation();
        let mut failures = 0_u32;
        loop {
            // A hidden tab reads nothing until it is shown again.
            while tab_hidden().await {
                crate::transport::wait_for_wake(60_000).await;
            }
            let clock = document::eval("return Date.now();").join::<f64>().await;
            let result = read(selected.peek().clone()).await;
            if !session_scope.peek().is_current(generation) {
                return;
            }
            match result {
                Ok(round) => {
                    failures = 0;
                    failure.set(String::new());
                    if let Ok(ms) = clock {
                        now_ms.set(ms as i64);
                    }
                    overview.set(Some(round.overview));
                    tasks.set(round.tasks);
                    match round.detail {
                        Some(Ok(d)) => detail.set(Some(d)),
                        Some(Err(e)) if e.status == 404 => {
                            selected.set(None);
                            detail.set(None);
                        }
                        Some(Err(e)) => failure.set(e.message),
                        None => detail.set(None),
                    }
                }
                Err(e) if e.status == 401 => {
                    onexpired.call(());
                    return;
                }
                Err(e) => {
                    failures += 1;
                    failure.set(match e.status {
                        503 => "The ledger is unavailable on this server right now.".into(),
                        _ => e.message,
                    });
                }
            }
            // Wait after the round finished; back off while it keeps failing.
            let wait = POLL_MS
                .saturating_mul(1 << failures.min(3))
                .min(POLL_MAX_MS);
            pause(kick, wait).await;
        }
    });
    let send = {
        let csrf = csrf.clone();
        use_callback(move |(key, label, command): Send| {
            if busy.peek().contains(&key) {
                return;
            }
            busy.write().insert(key.clone());
            send_error.set(String::new());
            let csrf = csrf.clone();
            spawn(async move {
                match ledger_post::send(&csrf, &key, command, pending).await {
                    Ok(receipt) => {
                        let mut list = receipts.write();
                        list.insert(0, format!("{label}: {}", ledger::receipt_text(&receipt)));
                        list.truncate(5);
                    }
                    Err(e) if e.status == 401 => onexpired.call(()),
                    Err(e) => send_error.set(ledger::failure_text(&label, e.status, &e.message)),
                }
                busy.write().remove(&key);
                kick += 1;
            });
        })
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
            if !send_error().is_empty() {
                p { class: "ledger-error", role: "alert", "{send_error}" }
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
                    Some(o) => rsx! {
                        p { class: "ledger-meta", "{ledger::needs_you_summary(&items, o.open_requests)}" }
                        ul { class: "ledger-cards",
                            for item in items.iter() {
                                NeedsYouCard {
                                    key: "{item.request.id}",
                                    item: item.clone(),
                                    busy: busy.read().contains(&item.request.id.to_string()),
                                    onsend: send,
                                }
                            }
                        }
                    },
                }
            }
            section { class: "ledger-section", "aria-label": "Tasks",
                h2 { "Tasks" }
                match current.as_ref() {
                    None => rsx! { p { class: "ledger-status", role: "status", "Loading…" } },
                    Some(_) if tasks.read().is_empty() => rsx! { p { class: "ledger-status", "No open tasks." } },
                    Some(o) => rsx! {
                        p { class: "ledger-meta", "{ledger::tasks_summary(ledger::open_task_total(&o.tasks_by_state), tasks.read().len(), groups.len())}" }
                    },
                }
                for (id, title, rows) in groups {
                    section { key: "{id}", class: "ledger-group", "aria-label": "{title}",
                        h3 { "{title}" }
                        ul { class: "ledger-tasks",
                            for t in rows {
                                li { key: "{t.id}",
                                    button { r#type: "button", class: "ledger-task",
                                        "aria-pressed": if selected().as_deref() == Some(&t.id.to_string()) { "true" } else { "false" },
                                        onclick: { let id = t.id.to_string(); move |_| { selected.set(Some(id.clone())); kick += 1; } },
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
                    key: "{d.task.id}",
                    busy: busy.read().contains(&d.task.id.to_string()),
                    detail: d, now_ms: now_ms(),
                    onsend: send,
                    onclose: move |_| { selected.set(None); detail.set(None); },
                }
            }
        }
    }
}
