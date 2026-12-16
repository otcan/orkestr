//! The workspace owns the ledger snapshot and command state across navigation.
use crate::ledger_post::{self, AnswerSend, ObservedSend, Pending, Send};
use crate::transport::{self, Failure};
use dioxus::prelude::*;
use orkestr_v2_contracts::ledger::{
    NeedsYouSnapshot, RequestKind, RequestState, ResponseValidation,
};
use orkestr_v2_ui::{ledger, session_scope::SessionScope, thread_answer::ThreadAnswer};
use serde_json::Value;
use std::collections::BTreeSet;

const SNAPSHOT: &str = "/api/v2/ledger/needs-you";
const FALLBACK_MS: u32 = 60_000;

#[derive(Clone, Copy)]
pub struct LedgerRequests {
    pub snapshot: Signal<Option<ledger::NeedsYou>>,
    pub refresh: Signal<u64>,
    pub read_error: Signal<String>,
    pub alerts: Signal<Option<orkestr_v2_contracts::operator_alerts::AlertSnapshot>>,
    pub alerts_error: Signal<String>,
}

impl LedgerRequests {
    pub fn owner_message_admitted(mut self, thread: &str) {
        let has_question = self.snapshot.peek().as_ref().is_some_and(|list| {
            list.items(thread).iter().any(|item| {
                item.request.kind == RequestKind::Information
                    && item.request.state == RequestState::Open
            })
        });
        if has_question {
            self.refresh += 1;
        }
    }

    pub fn needs_you_count(self, now_ms: i64) -> u64 {
        self.snapshot.read().as_ref().map_or(0, |list| {
            list.threads()
                .into_iter()
                .flat_map(|(_, items)| items)
                .filter(|item| orkestr_v2_ui::task_center::requires_owner(item, now_ms))
                .count() as u64
        })
    }

    pub fn count(self, thread: &str, now_ms: i64) -> u32 {
        self.snapshot.read().as_ref().map_or(0, |list| {
            list.items(thread)
                .iter()
                .filter(|item| orkestr_v2_ui::task_center::requires_owner(item, now_ms))
                .count() as u32
        })
    }
}

#[derive(Clone, Copy)]
pub struct LedgerState {
    pub requests: LedgerRequests,
    pub write_revision: Signal<u64>,
    pub scope: Signal<SessionScope>,
    pub clock: Signal<i64>,
    pub busy: Signal<BTreeSet<String>>,
    pub send: Callback<(Option<String>, Send)>,
    pub send_answer: Callback<AnswerSend>,
    pub jump_to: Signal<Option<String>>,
    pub thread_request: Signal<Option<(String, String)>>,
    pub thread_answer: Signal<Option<ThreadAnswer>>,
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
    let clock = crate::message_time_view::use_now();
    let mut busy = use_signal(BTreeSet::<String>::new);
    let mut feedback = use_signal(Vec::<Feedback>::new);
    let mut refresh = requests.refresh;
    let jump_to = use_signal(|| None::<String>);
    let initial = use_context::<crate::InitialRoute>().0.peek().clone();
    let thread_request = use_signal(|| match initial {
        Some(orkestr_v2_ui::route::Route::ConversationRequest { id, request }) => {
            Some((id, request))
        }
        _ => None,
    });
    let thread_answer = use_signal(|| None::<ThreadAnswer>);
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

    // The header, the conversation strip and both Task Center request surfaces
    // use the same Needs you snapshot.
    use_future(move || async move {
        let mut since = Some(0);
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
                    requests
                        .snapshot
                        .set(Some(ledger::NeedsYou::from_snapshot(snapshot)));
                    requests.read_error.set(String::new());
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
                if wake.reason != "timeout" || retry {
                    break;
                }
            }
        }
    });

    let dispatch = use_callback(
        move |(thread, (key, label, command), completed): ObservedSend| {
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
                let accepted = result.as_ref().is_ok_and(|receipt| {
                    receipt.response.as_ref().is_some_and(|response| {
                        matches!(
                            response.validation,
                            ResponseValidation::Accepted | ResponseValidation::Duplicate
                        )
                    })
                });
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
                if let Some(completed) = completed {
                    completed(accepted);
                }
            });
        },
    );
    let send = use_callback(move |(thread, payload)| dispatch.call((thread, payload, None)));
    let send_answer = use_callback(move |(thread, payload, completed)| {
        dispatch.call((Some(thread), payload, Some(completed)));
    });

    use_context_provider(|| LedgerState {
        requests,
        write_revision: refresh,
        scope,
        clock,
        busy,
        send,
        send_answer,
        jump_to,
        thread_request,
        thread_answer,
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
