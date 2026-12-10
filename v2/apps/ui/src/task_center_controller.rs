use crate::{ledger_controller::LedgerState, transport::Failure};
use dioxus::prelude::*;
use orkestr_v2_ui::task_center::Page;
use std::{future::Future, hash::Hash};

#[derive(Clone, Copy)]
pub struct TaskCenterAccess {
    pub ledger: LedgerState,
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
        let revision = (access.ledger.task_center_revision)();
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
                    Err(e) if matches!(e.status, 400 | 409 | 410) => {
                        read_pages(&read, key, pages + 1).await
                    }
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
