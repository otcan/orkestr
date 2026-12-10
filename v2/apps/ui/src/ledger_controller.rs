//! The workspace owns the ledger snapshot and command state across navigation.
use crate::ledger_post::{self, Pending, Send};
use crate::transport::{self, Failure};
use dioxus::prelude::*;
use orkestr_v2_contracts::ledger::NeedsYouSnapshot;
use orkestr_v2_ui::{ledger, session_scope::SessionScope};
use serde_json::Value;
use std::collections::BTreeSet;

const SNAPSHOT: &str = "/api/v2/ledger/needs-you";
const FALLBACK_MS: u32 = 60_000;

#[derive(Clone, Copy)]
pub struct LedgerRequests {
    pub snapshot: Signal<Option<ledger::NeedsYou>>,
    pub read_error: Signal<String>,
}

impl LedgerRequests {
    pub fn count(self, thread: &str) -> u32 {
        self.snapshot
            .read()
            .as_ref()
            .map_or(0, |list| list.count(thread))
    }
}

#[derive(Clone, Copy)]
pub struct LedgerState {
    pub requests: LedgerRequests,
    pub task_center_revision: Signal<u64>,
    pub scope: Signal<SessionScope>,
    pub clock: Signal<i64>,
    pub busy: Signal<BTreeSet<String>>,
    pub send: Callback<(Option<String>, Send)>,
    pub jump_to: Signal<Option<String>>,
    feedback: Signal<Vec<Feedback>>,
}

#[derive(Clone)]
struct Feedback {
    thread: Option<String>,
    text: String,
    error: bool,
}

fn read_error(error: Failure) -> String {
    match error.status {
        503 => "The ledger is unavailable on this server right now.".into(),
        _ => error.message,
    }
}

pub fn use_ledger(
    csrf: String,
    scope: Signal<SessionScope>,
    onexpired: EventHandler<()>,
) -> LedgerState {
    let mut requests = use_context::<LedgerRequests>();
    let mut task_center_revision = use_signal(|| 0_u64);
    let clock = crate::message_time_view::use_now();
    let mut busy = use_signal(BTreeSet::<String>::new);
    let mut feedback = use_signal(Vec::<Feedback>::new);
    let mut refresh = use_signal(|| 0_u64);
    let jump_to = use_signal(|| None::<String>);
    let pending: Pending = use_signal(Default::default);
    let generation = scope.peek().generation();
    let mut waiting = use_signal(|| None::<document::Eval>);
    let stop_wait = move || {
        if let Some(wait) = waiting.peek().as_ref() {
            let _ = wait.send(Value::Null);
        }
    };
    use_drop(move || {
        stop_wait();
        requests.snapshot.set(None);
        requests.read_error.set(String::new());
    });
    use_effect(move || {
        let _ = refresh();
        stop_wait();
    });

    // Task Center shares this subscription with the header and both request
    // surfaces. Timed fallback reads on old servers refresh the cards as
    // before, but only a new sequence or a live wake invalidates Task Center.
    use_future(move || async move {
        let mut since = Some(0);
        let mut sequence = None;
        let mut live_wake = false;
        let mut notified_revision = 0;
        loop {
            while document::eval("return document.hidden === true;")
                .join::<bool>()
                .await
                .unwrap_or(false)
            {
                transport::wait_for_wake(FALLBACK_MS).await;
            }
            let revision = *refresh.peek();
            let result =
                transport::request::<NeedsYouSnapshot>("GET", SNAPSHOT, Value::Null, "", "").await;
            if !scope.peek().is_current(generation) {
                return;
            }
            match result {
                Ok(snapshot) => {
                    let changed = sequence.is_some_and(|last| last != snapshot.snapshot_sequence);
                    sequence = Some(snapshot.snapshot_sequence);
                    requests
                        .snapshot
                        .set(Some(ledger::NeedsYou::from_snapshot(snapshot)));
                    requests.read_error.set(String::new());
                    if changed || live_wake || revision != notified_revision {
                        task_center_revision += 1;
                        notified_revision = revision;
                        live_wake = false;
                    }
                }
                Err(e) if e.status == 401 => {
                    onexpired.call(());
                    return;
                }
                Err(e) => requests.read_error.set(read_error(e)),
            }

            while *refresh.peek() == revision {
                let retry = !requests.read_error.peek().is_empty();
                let wait = if retry {
                    crate::live::waiting_with_retry(SNAPSHOT, since, FALLBACK_MS)
                } else {
                    crate::live::waiting(SNAPSHOT, since, FALLBACK_MS)
                };
                waiting.set(Some(wait));
                let wake = wait.join::<crate::live::Wake>().await;
                waiting.set(None);
                let Ok(wake) = wake else {
                    transport::sleep(FALLBACK_MS).await;
                    break;
                };
                since = Some(wake.version);
                live_wake |= matches!(wake.reason.as_str(), "changed" | "recovered");
                if wake.reason != "timeout" || retry {
                    break;
                }
            }
        }
    });

    let send = use_callback(
        move |(thread, (key, label, command)): (Option<String>, Send)| {
            if !scope.peek().is_current(generation) || busy.peek().contains(&key) {
                return;
            }
            busy.write().insert(key.clone());
            feedback.write().retain(|f| f.thread != thread || !f.error);
            let csrf = csrf.clone();
            spawn(async move {
                let result = ledger_post::send(&csrf, &key, command, pending).await;
                if !scope.peek().is_current(generation) {
                    return;
                }
                let (text, error) = match result {
                    Ok(receipt) => (
                        format!("{label}: {}", ledger::receipt_text(&receipt)),
                        false,
                    ),
                    Err(e) if e.status == 401 => {
                        onexpired.call(());
                        return;
                    }
                    Err(e) => (ledger::failure_text(&label, e.status, &e.message), true),
                };
                let mut list = feedback.write();
                list.insert(
                    0,
                    Feedback {
                        thread,
                        text,
                        error,
                    },
                );
                list.truncate(5);
                busy.write().remove(&key);
                refresh += 1;
            });
        },
    );

    use_context_provider(|| LedgerState {
        requests,
        task_center_revision,
        scope,
        clock,
        busy,
        send,
        jump_to,
        feedback,
    })
}

#[component]
pub fn LedgerFeedback(thread: Option<String>) -> Element {
    let mut feedback = use_context::<LedgerState>().feedback;
    let matches_thread = move |f: &Feedback| thread.is_none() || f.thread == thread;
    let shown: Vec<_> = feedback
        .read()
        .iter()
        .filter(|f| matches_thread(f))
        .cloned()
        .collect();
    if shown.is_empty() {
        return rsx! {};
    }
    rsx! {
        div { class: "ledger-receipts",
            for item in shown {
                p { role: if item.error { "alert" } else { "status" }, "{item.text}" }
            }
            button { r#type: "button", onclick: move |_| feedback.write().retain(|f| !matches_thread(f)), "Dismiss" }
        }
    }
}

impl LedgerState {
    pub fn has_feedback(self, thread: &str) -> bool {
        self.feedback
            .read()
            .iter()
            .any(|f| f.thread.as_deref() == Some(thread))
    }
}
