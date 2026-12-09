//! The workspace owns the ledger snapshot and command state across navigation.
use crate::ledger_post::{self, Pending, Send};
use crate::transport::{self, Failure};
use dioxus::prelude::*;
use orkestr_v2_contracts::ledger::{
    LedgerOverview, LedgerTask, LedgerTaskDetail, NeedsYouSnapshot,
};
use orkestr_v2_ui::{ledger, route::Tab, session_scope::SessionScope};
use serde::de::DeserializeOwned;
use serde::Deserialize;
use serde_json::Value;
use std::collections::BTreeSet;

const SNAPSHOT: &str = "/api/v2/ledger/needs-you";
const FALLBACK_MS: u32 = 60_000;

#[derive(Clone, Copy)]
pub struct LedgerRequests {
    pub snapshot: Signal<Option<ledger::NeedsYou>>,
    pub read_error: Signal<String>,
    pub alerts: Signal<Option<orkestr_v2_contracts::operator_alerts::AlertSnapshot>>,
    pub alerts_error: Signal<String>,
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
    pub tasks: Signal<Option<TaskList>>,
    pub selected: Signal<Option<String>>,
    pub detail: Signal<Option<LedgerTaskDetail>>,
    pub task_error: Signal<String>,
    pub clock: Signal<i64>,
    pub busy: Signal<BTreeSet<String>>,
    pub send: Callback<(Option<String>, Send)>,
    pub jump_to: Signal<Option<String>>,
    pub refresh: Signal<u64>,
    feedback: Signal<Vec<Feedback>>,
}

pub struct TaskList {
    pub overview: LedgerOverview,
    pub tasks: Vec<LedgerTask>,
}

#[derive(Deserialize)]
struct Tasks {
    tasks: Vec<LedgerTask>,
}

#[derive(Clone)]
struct Feedback {
    thread: Option<String>,
    text: String,
    error: bool,
}

async fn get<T: DeserializeOwned>(path: &str) -> Result<T, Failure> {
    transport::request("GET", path, Value::Null, "", "").await
}

async fn read_tasks() -> Result<TaskList, Failure> {
    let overview = get("/api/v2/ledger").await?;
    let tasks = get::<Tasks>("/api/v2/ledger/tasks?closed=false")
        .await?
        .tasks;
    Ok(TaskList { overview, tasks })
}

fn read_error(error: Failure) -> String {
    match error.status {
        503 => "The ledger is unavailable on this server right now.".into(),
        _ => error.message,
    }
}

pub fn use_ledger(
    tab: Signal<Tab>,
    csrf: String,
    scope: Signal<SessionScope>,
    onexpired: EventHandler<()>,
) -> LedgerState {
    let mut requests = use_context::<LedgerRequests>();
    crate::operator_alerts_view::use_alerts(requests, scope, onexpired);
    let mut tasks = use_signal(|| None::<TaskList>);
    let mut selected = use_signal(|| None::<String>);
    let mut detail = use_signal(|| None::<LedgerTaskDetail>);
    let mut task_error = use_signal(String::new);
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

    let show_tasks = use_memo(move || tab() == Tab::Ledger);
    use_effect(move || {
        if !show_tasks() {
            selected.set(None);
            detail.set(None);
            tasks.set(None);
            task_error.set(String::new());
        }
        refresh += 1;
    });

    // Both request views share one watch. The snapshot's event sequence also
    // wakes task details, which are fetched only while the Ledger page is open.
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
            let result = get::<NeedsYouSnapshot>(SNAPSHOT).await;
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

            if *show_tasks.peek() {
                let task_id = selected.peek().clone();
                let result = read_tasks().await;
                let task_detail = match task_id.as_ref() {
                    Some(id) => Some(get(&format!("/api/v2/ledger/tasks/{id}")).await),
                    None => None,
                };
                if !scope.peek().is_current(generation) {
                    return;
                }
                if result.as_ref().err().is_some_and(|e| e.status == 401)
                    || matches!(&task_detail, Some(Err(e)) if e.status == 401)
                {
                    onexpired.call(());
                    return;
                }
                if *show_tasks.peek() {
                    match result {
                        Ok(list) => {
                            tasks.set(Some(list));
                            task_error.set(String::new());
                        }
                        Err(e) => task_error.set(read_error(e)),
                    }
                    if *selected.peek() == task_id {
                        match task_detail {
                            Some(Ok(value)) => detail.set(Some(value)),
                            Some(Err(e)) if e.status == 404 => {
                                selected.set(None);
                                detail.set(None);
                            }
                            Some(Err(e)) => task_error.set(read_error(e)),
                            None => detail.set(None),
                        }
                    }
                }
            }

            while *refresh.peek() == revision {
                let retry = !requests.read_error.peek().is_empty()
                    || (*show_tasks.peek() && !task_error.peek().is_empty());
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
        tasks,
        selected,
        detail,
        task_error,
        clock,
        busy,
        send,
        jump_to,
        refresh,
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
