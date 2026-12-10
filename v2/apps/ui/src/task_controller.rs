use crate::{
    ledger_controller::LedgerState,
    ledger_post::Pending,
    task_api::{self, BrowserTasks, Chip, Command, Task, ThreadTasks},
    task_center_controller::TaskCenterAccess,
    transport::Failure,
};
use dioxus::prelude::*;
use orkestr_v2_ui::session_scope::SessionScope;

#[derive(Clone, Copy)]
pub struct TaskAccess {
    csrf: Signal<String>,
    scope: Signal<SessionScope>,
    generation: u64,
    pub revision: Signal<u64>,
    pending: Pending,
    pub active_open_count: Signal<Option<(String, usize)>>,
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
        if !receipt.applied {
            if let Some(note) = receipt.note {
                return Err(Failure {
                    status: 422,
                    message: note.replace('_', " "),
                });
            }
        }
        receipt
            .task
            .map(|task| task.revision)
            .ok_or_else(|| "Task receipt is missing its revision.".to_string().into())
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
    let active_open_count = use_signal(|| None);
    let generation = scope.peek().generation();
    use_context_provider(|| TaskAccess {
        csrf: token,
        scope,
        generation,
        revision: ledger.write_revision,
        pending,
        active_open_count,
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
    Detail(Task),
    Chip(Chip),
    LinkTask(TaskMessage),
}

#[derive(Clone, Copy, PartialEq)]
pub struct ThreadTaskState {
    pub available: Signal<bool>,
    pub snapshot: Signal<Option<ThreadTasks>>,
    pub read_error: Signal<Option<String>>,
    pub messages: Signal<Vec<TaskMessage>>,
    pub has_transcript: bool,
    pub dialog: Signal<Option<Dialog>>,
    pub retry: Callback<()>,
    pub clock: Signal<i64>,
}

pub fn use_thread_tasks(conversation: String, updates: Option<Signal<i64>>) -> ThreadTaskState {
    let access = use_context::<TaskAccess>();
    let goals_revision = use_context::<TaskCenterAccess>().revision;
    let clock = use_context::<LedgerState>().clock;
    let mut available = use_signal(|| false);
    let mut snapshot = use_signal(|| None);
    let mut read_error = use_signal(|| None);
    let messages = use_signal(Vec::new);
    let dialog = use_signal(|| None);
    let mut retry = use_signal(|| 0_u64);
    // The sidebar shares the open conversation's snapshot.
    let mut active = access.active_open_count;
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
    use_resource(move || {
        let _ = (access.revision)();
        let _ = goals_revision();
        let _ = updates.map(|signal| signal());
        let _ = retry();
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
                        let count = (conversation, data.open_count());
                        if active.peek().as_ref() != Some(&count) {
                            active.set(Some(count));
                        }
                    }
                    snapshot.set(Some(data));
                    available.set(true);
                    read_error.set(None);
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
    ThreadTaskState {
        available,
        snapshot,
        read_error,
        messages,
        has_transcript: updates.is_some(),
        dialog,
        retry: use_callback(move |()| retry += 1),
        clock,
    }
}
