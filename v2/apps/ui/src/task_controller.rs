use crate::{
    ledger_controller::LedgerState,
    ledger_post::Pending,
    task_api::{self, BrowserTasks, Command, Task, TaskCounts, ThreadTasks},
    task_center_controller::TaskCenterAccess,
    transport::{self, Failure},
};
use dioxus::prelude::*;
use orkestr_v2_contracts::ledger::LedgerTaskId;
use orkestr_v2_ui::session_scope::SessionScope;

#[derive(Clone, Copy)]
pub struct TaskAccess {
    csrf: Signal<String>,
    scope: Signal<SessionScope>,
    generation: u64,
    pub revision: Signal<u64>,
    pending: Pending,
    pub active_task_counts: Signal<Option<(String, TaskCounts)>>,
    onexpired: EventHandler<()>,
}

impl TaskAccess {
    pub fn current(self) -> bool {
        self.scope.peek().is_current(self.generation)
    }

    pub fn token(self) -> String {
        self.csrf.peek().clone()
    }

    pub fn error(self, error: Failure) -> String {
        if error.status == 401 {
            self.onexpired.call(());
        }
        error.message
    }

    pub async fn send(mut self, conversation: &str, command: &Command) -> Result<i64, Failure> {
        if !self.current() {
            return Err("Session expired.".to_string().into());
        }
        let result = task_api::send(
            &BrowserTasks(&self.token()),
            conversation,
            command,
            self.pending,
        )
        .await;
        if !self.current() {
            return Err("Session expired.".to_string().into());
        }
        if result.is_ok() || result.as_ref().is_err_and(|error| error.status == 409) {
            self.revision += 1;
        }
        let receipt = result.inspect_err(|error| {
            if error.status == 401 {
                self.onexpired.call(());
            }
        })?;
        task_api::applied_revision(receipt)
    }
}

pub fn provide_task_access(
    csrf: String,
    scope: Signal<SessionScope>,
    onexpired: EventHandler<()>,
    ledger: LedgerState,
) {
    let token = use_signal(|| csrf);
    let pending = use_signal(Default::default);
    let active_task_counts = use_signal(|| None);
    let generation = scope.peek().generation();
    use_context_provider(|| TaskAccess {
        csrf: token,
        scope,
        generation,
        revision: ledger.write_revision,
        pending,
        active_task_counts,
        onexpired,
    });
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TaskMessage {
    pub id: String,
    pub who: String,
    pub text: String,
    pub at_ms: Option<i64>,
}

#[derive(Clone, PartialEq, Eq)]
pub enum Dialog {
    New(Option<TaskMessage>),
    Detail {
        task_id: LedgerTaskId,
        t_ref: String,
    },
    LinkTask(TaskMessage),
}

impl Dialog {
    pub fn for_task(task: &Task) -> Self {
        Self::Detail {
            task_id: task.task_id,
            t_ref: task.t_ref.clone(),
        }
    }
}

#[derive(Clone, Copy, PartialEq)]
pub struct ThreadTaskState {
    pub available: Signal<bool>,
    pub snapshot: Signal<Option<ThreadTasks>>,
    pub read_error: Signal<Option<String>>,
    pub reads_completed: Signal<u64>,
    pub messages: Signal<Vec<TaskMessage>>,
    pub has_transcript: bool,
    pub dialog: Signal<Option<Dialog>>,
    pub retry: Callback<()>,
    pub transcript_changed: Callback<()>,
    pub clock: Signal<i64>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum TranscriptRefresh {
    Idle,
    Scheduled,
    Ready,
}

pub fn use_thread_tasks(conversation: String, updates: Option<Signal<i64>>) -> ThreadTaskState {
    let access = use_context::<TaskAccess>();
    let goals_revision = use_context::<TaskCenterAccess>().revision;
    let clock = use_context::<LedgerState>().clock;
    let mut available = use_signal(|| false);
    let mut snapshot = use_signal(|| None);
    let mut read_error = use_signal(|| None);
    let mut reads_completed = use_signal(|| 0_u64);
    let messages = use_signal(Vec::new);
    let dialog = use_signal(|| None);
    let mut refresh = use_signal(|| TranscriptRefresh::Idle);
    let transcript_changed = use_callback(move |()| {
        if *refresh.peek() != TranscriptRefresh::Idle {
            return;
        }
        refresh.set(TranscriptRefresh::Scheduled);
        // A fixed window coalesces bursts and still refreshes in a busy chat.
        spawn(async move {
            transport::sleep(1_000).await;
            refresh.set(TranscriptRefresh::Ready);
        });
    });
    let mut last_update = use_signal(|| updates.map(|signal| *signal.peek()));
    use_effect(move || {
        let next = updates.map(|signal| signal());
        if *last_update.peek() != next {
            last_update.set(next);
            transcript_changed.call(());
        }
    });
    // The sidebar shares the open conversation's snapshot.
    let mut active = access.active_task_counts;
    let active_id = conversation.clone();
    use_drop(move || {
        if updates.is_some()
            && active
                .peek()
                .as_ref()
                .is_some_and(|(id, _)| id == &active_id)
        {
            active.set(None);
        }
    });
    let mut load = use_resource(move || {
        let _ = (access.revision)();
        let _ = goals_revision();
        let conversation = conversation.clone();
        let csrf = access.token();
        async move {
            let result = task_api::thread(&BrowserTasks(&csrf), &conversation).await;
            if !access.current() {
                return;
            }
            match result {
                Ok(data) => {
                    if updates.is_some() {
                        let counts = (conversation, data.counts());
                        if active.peek().as_ref() != Some(&counts) {
                            active.set(Some(counts));
                        }
                    }
                    if snapshot.peek().as_ref() != Some(&data) {
                        snapshot.set(Some(data));
                    }
                    if !*available.peek() {
                        available.set(true);
                    }
                    if read_error.peek().is_some() {
                        read_error.set(None);
                    }
                    reads_completed += 1;
                }
                Err(error) if error.status == 404 && snapshot.peek().is_none() => {
                    available.set(false);
                    read_error.set(None);
                }
                Err(error) => {
                    available.set(true);
                    read_error.set(Some(access.error(error)));
                }
            }
        }
    });
    use_effect(move || {
        // A transcript update should never interrupt a paginated read.
        if refresh() == TranscriptRefresh::Ready && load.state()() != UseResourceState::Pending {
            refresh.set(TranscriptRefresh::Idle);
            load.restart();
        }
    });
    ThreadTaskState {
        available,
        snapshot,
        read_error,
        reads_completed,
        messages,
        has_transcript: updates.is_some(),
        dialog,
        retry: use_callback(move |()| load.restart()),
        transcript_changed,
        clock,
    }
}
