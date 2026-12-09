//! The workspace owns the ledger snapshot and command state across navigation.
use crate::ledger_post::{self, Pending, Send};
use crate::transport::{self, Failure};
use dioxus::prelude::*;
use orkestr_v2_contracts::ledger::{LedgerOverview, LedgerTask, LedgerTaskDetail, NeedsYouItem};
use orkestr_v2_ui::{ledger, route::Tab, session_scope::SessionScope};
use serde::de::DeserializeOwned;
use serde::Deserialize;
use serde_json::Value;
use std::collections::BTreeSet;

const POLL_MS: u32 = 5_000;
const POLL_MAX_MS: u32 = 30_000;

#[derive(Clone, Copy)]
pub struct LedgerRequests(pub Signal<Option<ledger::NeedsYou>>);

impl LedgerRequests {
    pub fn count(self, thread: &str) -> usize {
        self.0
            .read()
            .as_ref()
            .map_or(0, |list| list.items(thread).len())
    }
}

#[derive(Clone, Copy)]
pub struct LedgerState {
    pub requests: LedgerRequests,
    pub tasks: Signal<Option<TaskList>>,
    pub selected: Signal<Option<String>>,
    pub detail: Signal<Option<LedgerTaskDetail>>,
    pub read_error: Signal<String>,
    pub task_error: Signal<String>,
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
    let mut tasks = use_signal(|| None::<TaskList>);
    let mut selected = use_signal(|| None::<String>);
    let mut detail = use_signal(|| None::<LedgerTaskDetail>);
    let mut request_error = use_signal(String::new);
    let mut task_error = use_signal(String::new);
    let mut busy = use_signal(BTreeSet::<String>::new);
    let mut feedback = use_signal(Vec::<Feedback>::new);
    let mut refresh = use_signal(|| 0_u64);
    let jump_to = use_signal(|| None::<String>);
    let pending: Pending = use_signal(Default::default);
    let generation = scope.peek().generation();
    use_drop(move || requests.0.set(None));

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

    // The existing ledger read/wait cycle now lives for the signed-in workspace.
    // Task reads only run while the owner has the full ledger page open.
    use_future(move || async move {
        let mut failures = 0_u32;
        loop {
            while document::eval("return document.hidden === true;")
                .join::<bool>()
                .await
                .unwrap_or(false)
            {
                transport::wait_for_wake(60_000).await;
            }
            let revision = *refresh.peek();
            let result = get::<Vec<NeedsYouItem>>("/api/v2/ledger/needs-you").await;
            if !scope.peek().is_current(generation) {
                return;
            }
            match result {
                Ok(items) => {
                    requests.0.set(Some(ledger::NeedsYou::from_items(items)));
                    request_error.set(String::new());
                    failures = 0;
                }
                Err(e) if e.status == 401 => {
                    onexpired.call(());
                    return;
                }
                Err(e) => {
                    request_error.set(read_error(e));
                    failures = failures.saturating_add(1);
                }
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

            let wait = POLL_MS
                .saturating_mul(1 << failures.min(3))
                .min(POLL_MAX_MS);
            let mut waited = 0;
            while waited < wait && *refresh.peek() == revision {
                transport::sleep(250).await;
                waited += 250;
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
        read_error: request_error,
        task_error,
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
