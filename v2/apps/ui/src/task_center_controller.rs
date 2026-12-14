use crate::{
    ledger_controller::LedgerState,
    task_center_client::{BrowserTaskCenter, TaskCenterRead, COUNTERS_PATH},
    transport::{self, Failure},
};
use dioxus::prelude::*;
use orkestr_v2_contracts::task_center::TaskCenterSnapshot;
use orkestr_v2_ui::task_center::Page;
use serde_json::Value;
use std::{future::Future, hash::Hash};

#[derive(Clone, Copy)]
pub struct TaskCenterAccess {
    pub ledger: LedgerState,
    pub revision: Signal<u64>,
    pub csrf: Signal<String>,
    pub onexpired: EventHandler<()>,
}

impl TaskCenterAccess {
    pub fn session(self) -> u64 {
        self.ledger.scope.peek().generation()
    }

    pub fn current(self, session: u64) -> bool {
        self.ledger.scope.peek().is_current(session)
    }

    pub fn read_error(self, error: Failure) -> Option<String> {
        if error.status == 401 {
            self.onexpired.call(());
            None
        } else if error.status == 404 || error.status == 503 {
            Some("Task Center updates are unavailable.".into())
        } else {
            Some(error.message)
        }
    }
}

#[derive(Clone, Copy, PartialEq)]
pub struct TaskCenterTotals {
    pub snapshot: Signal<Option<TaskCenterSnapshot>>,
    pub error: Signal<Option<String>>,
    pub retry: Callback<()>,
}

pub fn use_task_center_csrf(csrf: String) -> Signal<String> {
    let mut current = use_signal(|| csrf.clone());
    use_effect(use_reactive((&csrf,), move |(csrf,)| {
        if *current.peek() != csrf {
            current.set(csrf);
        }
    }));
    current
}

pub fn provide_task_center(ledger: LedgerState, csrf: String, onexpired: EventHandler<()>) {
    let revision = use_signal(|| 0_u64);
    let csrf = use_task_center_csrf(csrf);
    use_context_provider(|| TaskCenterAccess {
        csrf,
        ledger,
        revision,
        onexpired,
    });
}

pub fn use_task_center() -> TaskCenterTotals {
    let access = use_context::<TaskCenterAccess>();
    let ledger = access.ledger;
    let mut revision = access.revision;
    let mut snapshot = use_signal(|| None::<TaskCenterSnapshot>);
    let mut error = use_signal(|| None::<String>);
    let mut retry = use_signal(|| 0_u64);
    let mut changed = use_signal(|| 0_u64);
    let mut waiting = use_signal(|| None::<document::Eval>);
    use_drop(move || {
        if let Some(wait) = waiting.peek().as_ref() {
            let _ = wait.send(Value::Null);
        }
    });
    // The shared live connection already carries Needs you. Add the counters
    // watch only while Task Center is open. Its revision includes status,
    // fields and thread directory changes even when the totals stay the same.
    use_future(move || async move {
        const WAIT_MS: u32 = 60_000;
        let mut since = Some(0);
        loop {
            let wait = crate::live::waiting(COUNTERS_PATH, since, WAIT_MS);
            waiting.set(Some(wait));
            let wake = wait.join::<crate::live::Wake>().await;
            waiting.set(None);
            if let Ok(wake) = wake {
                since = Some(wake.version);
                if matches!(wake.reason.as_str(), "changed" | "recovered" | "retry") {
                    changed += 1;
                }
            } else {
                transport::sleep(WAIT_MS).await;
            }
        }
    });
    let _load = use_resource(move || {
        let _ = changed();
        let _ = (ledger.write_revision)();
        let _ = retry();
        let session = access.session();
        async move {
            let result = BrowserTaskCenter.counters().await;
            if !access.current(session) {
                return;
            }
            match result {
                Ok(value) => {
                    // Task pages load independently and may predate even the
                    // first counters response. Invalidate them on that first
                    // successful observation as well as later revision changes.
                    let updated = snapshot.peek().as_ref().is_none_or(|previous| {
                        previous.snapshot_revision != value.snapshot_revision
                    });
                    let recovered = error.peek().is_some();
                    snapshot.set(Some(value));
                    error.set(None);
                    if updated || recovered {
                        revision += 1;
                    }
                }
                Err(failure) => error.set(access.read_error(failure)),
            }
        }
    });
    TaskCenterTotals {
        snapshot,
        error,
        retry: use_callback(move |()| retry += 1),
    }
}

pub struct Paged<T: 'static> {
    pub displayed: Signal<Option<Loaded<T>>>,
    pub loading: Signal<bool>,
    pub error: Signal<Option<String>>,
    pub more: Callback<()>,
    pub retry: Callback<()>,
}

pub struct Loaded<T> {
    pub page: Page<T>,
    pages: usize,
    revision: u64,
    request: u64,
}

pub fn use_pages<T, K, Read, ReadFuture>(read: Read, key: fn(&T) -> K) -> Paged<T>
where
    T: 'static,
    K: Eq + Hash + 'static,
    Read: Fn(Option<String>) -> ReadFuture + Clone + 'static,
    ReadFuture: Future<Output = Result<Page<T>, Failure>> + 'static,
{
    let access = use_context::<TaskCenterAccess>();
    let mut displayed = use_signal(|| None::<Loaded<T>>);
    let mut loading = use_signal(|| true);
    let mut error = use_signal(|| None::<String>);
    let mut requested = use_signal(|| 0_u64);
    let mut retry = use_signal(|| 0_u64);
    let _load = use_resource(move || {
        let revision = (access.revision)();
        let request = requested();
        let _ = retry();
        let session = access.session();
        let read = read.clone();
        let (pages, more, cursor) = displayed
            .peek()
            .as_ref()
            .map_or((1, false, None), |loaded| {
                let more = request != loaded.request && loaded.page.next_cursor.is_some();
                let cursor = (more && revision == loaded.revision)
                    .then(|| loaded.page.next_cursor.clone())
                    .flatten();
                (loaded.pages, more, cursor)
            });
        async move {
            loading.set(true);
            error.set(None);
            let result = if let Some(cursor) = cursor {
                match read(Some(cursor)).await {
                    // A snapshot changed between page reads. Start at its first
                    // page and retain the user's requested depth.
                    Err(e) if e.status == 409 => read_pages(&read, key, pages + 1).await,
                    result => result.map(|page| (page, pages + 1, true)),
                }
            } else {
                read_pages(&read, key, pages + usize::from(more)).await
            };
            if !access.current(session) {
                return;
            }
            match result {
                Ok((page, pages, append)) => {
                    let mut shown = displayed.write();
                    if let Some(loaded) = shown.as_mut().filter(|_| append) {
                        loaded.page.append(page, key);
                        loaded.pages = pages;
                        loaded.request = request;
                    } else {
                        *shown = Some(Loaded {
                            page,
                            pages,
                            revision,
                            request,
                        });
                    }
                }
                Err(failure) => error.set(access.read_error(failure)),
            }
            loading.set(false);
        }
    });
    let more = use_callback(move |()| {
        if !*loading.peek()
            && displayed
                .peek()
                .as_ref()
                .is_some_and(|p| p.page.next_cursor.is_some())
        {
            loading.set(true);
            requested += 1;
        }
    });
    Paged {
        displayed,
        loading,
        error,
        more,
        retry: use_callback(move |()| retry += 1),
    }
}

async fn read_pages<T, K, Read, ReadFuture>(
    read: &Read,
    key: fn(&T) -> K,
    target: usize,
) -> Result<(Page<T>, usize, bool), Failure>
where
    K: Eq + Hash,
    Read: Fn(Option<String>) -> ReadFuture,
    ReadFuture: Future<Output = Result<Page<T>, Failure>>,
{
    let mut page = read(None).await?;
    let mut pages = 1;
    while pages < target {
        let Some(cursor) = page.next_cursor.clone() else {
            break;
        };
        page.append(read(Some(cursor)).await?, key);
        pages += 1;
    }
    Ok((page, pages, false))
}
