//! Durable window-intent dispatch. Core's queue rows are the only record of
//! pending intent; this task holds no authority beyond the owner's current
//! browser session, which Core re-authenticates on every call.
//!
//! The latest authenticated browser credential is retained in memory only so
//! queued intents can start without another request. Core rejects it once the
//! session expires or logs out; queued rows then wait for the next sign-in.
#[path = "dispatch_backoff.rs"]
mod backoff;
#[path = "deploy_drain_step.rs"]
mod deploy_drain_step;
#[path = "dispatch_round.rs"]
mod round;
#[path = "dispatch_store_retry.rs"]
mod store_retry;
#[path = "dispatch_task.rs"]
mod task;
use self::backoff::{PolicyBackoff, PolicySleep};
use self::store_retry::StoreRetry;
use super::controller::{operator_provider_policy::PolicyRoute, Controller};
use orkestr_v2_application::runtime::RuntimeStoreError;
use orkestr_v2_contracts::{
    ExecutionWindowQueued, ExecutionWindowRequest, ExecutionWindowState, ExecutionWindowStatus,
    QueuedWindowWithdrawal,
};
use std::{
    collections::{HashMap, HashSet},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    },
    time::{Duration, Instant},
};
use tokio::sync::{watch, Notify};

const POLL: Duration = Duration::from_secs(1);
/// Admission errors never consume intent; retry without a busy loop.
const RETRY_BASE: Duration = Duration::from_secs(5);
const RETRY_MAX: Duration = Duration::from_secs(60);

fn retry_delay(attempt: u32) -> Duration {
    RETRY_BASE
        .saturating_mul(1 << attempt.saturating_sub(1).min(4))
        .min(RETRY_MAX)
}

/// Bounded work per dispatch pass; later rows wait for the next pass.
const MAX_ROUNDS: usize = 32;
/// A follow-up needs this much remaining work time, else it waits for close.
const FOLLOW_UP_MARGIN_MS: i64 = 5_000;
/// A follow-up joins a live window only if it can still get this much work
/// time there (now, or by extension within the window's lifetime ceiling).
/// Otherwise it waits and opens the successor window, which resumes the same
/// native session.
pub(super) const FOLLOW_UP_MIN_WORK_MS: i64 = 600_000;

/// Whether a follow-up may join this live window rather than its successor.
pub(super) fn joinable(status: &ExecutionWindowStatus, now_ms: i64, max_lifetime_ms: i64) -> bool {
    let ceiling = status
        .opened_at_ms
        .saturating_add(max_lifetime_ms)
        .saturating_sub(orkestr_v2_store_sqlite::EXECUTION_WINDOW_CLEANUP_MS);
    status.state == ExecutionWindowState::Active
        && status.work_deadline_ms > now_ms.saturating_add(FOLLOW_UP_MARGIN_MS)
        && status.work_deadline_ms.max(ceiling) >= now_ms.saturating_add(FOLLOW_UP_MIN_WORK_MS)
}

pub(crate) struct QueueState {
    credential: Mutex<Option<String>>,
    failures: Mutex<HashMap<String, (u32, Instant)>>,
    policy_backoff: Mutex<PolicyBackoff>,
    store_retry: Mutex<StoreRetry>,
    #[cfg(test)]
    dispatch_passes: std::sync::atomic::AtomicUsize,
    wake: Arc<Notify>,
    pending: AtomicBool,
    swept: AtomicBool,
    closed: AtomicBool,
    stop: watch::Sender<bool>,
    task: Mutex<Option<tokio::task::JoinHandle<()>>>,
    changes: orkestr_v2_store_sqlite::ChangeFeed,
}
impl Default for QueueState {
    fn default() -> Self {
        Self {
            credential: Mutex::new(None),
            failures: Mutex::new(HashMap::new()),
            policy_backoff: Mutex::default(),
            store_retry: Mutex::default(),
            #[cfg(test)]
            dispatch_passes: std::sync::atomic::AtomicUsize::new(0),
            wake: Arc::default(),
            // Rows may survive a restart; the first pass discovers them.
            pending: AtomicBool::new(true),
            swept: AtomicBool::new(false),
            closed: AtomicBool::new(false),
            stop: watch::channel(false).0,
            task: Mutex::new(None),
            changes: Default::default(),
        }
    }
}
impl QueueState {
    pub(super) fn with_changes(changes: orkestr_v2_store_sqlite::ChangeFeed) -> Self {
        Self {
            changes,
            ..Self::default()
        }
    }

    pub(super) fn remember(&self, browser: &str) {
        if let Ok(mut credential) = self.credential.lock() {
            if credential.as_deref() != Some(browser) {
                *credential = Some(browser.to_owned());
                self.pending.store(true, Ordering::Release);
                self.wake.notify_one();
            }
        }
    }
    fn forget(&self, browser: &str) {
        if let Ok(mut credential) = self.credential.lock() {
            if credential.as_deref() == Some(browser) {
                *credential = None;
            }
        }
    }
    fn begin_scan(&self) -> bool {
        self.pending.swap(false, Ordering::AcqRel)
    }

    fn keep_scanning(&self, was_pending: bool, found_pending: bool) {
        if was_pending && found_pending {
            self.pending.store(true, Ordering::Release);
        }
    }

    fn credential(&self) -> Option<String> {
        self.credential.lock().ok()?.clone()
    }
    pub(super) fn wake(&self) {
        self.pending.store(true, Ordering::Release);
        self.wake.notify_one();
        self.changes.wake_acceptance();
    }
    pub(super) fn is_closed(&self) -> bool {
        self.closed.load(Ordering::Acquire)
    }
    fn retry_due(&self, key: &str) -> bool {
        self.failures.lock().is_ok_and(|failures| {
            failures
                .get(key)
                .is_none_or(|(_, next)| Instant::now() >= *next)
        })
    }
    fn failed(&self, key: &str) -> u32 {
        let Ok(mut failures) = self.failures.lock() else {
            return 0;
        };
        let retry = failures
            .entry(key.to_owned())
            .or_insert((0, Instant::now()));
        retry.0 = retry.0.saturating_add(1);
        retry.1 = Instant::now() + retry_delay(retry.0);
        retry.0
    }
    fn settled(&self, key: &str) {
        if let Ok(mut failures) = self.failures.lock() {
            failures.remove(key);
        }
    }
    pub(super) async fn close(&self) {
        self.closed.store(true, Ordering::Release);
        let _ = self.stop.send(true);
        let task = self.task.lock().ok().and_then(|mut task| task.take());
        if let Some(task) = task {
            let _ = task.await;
        }
        if let Ok(mut credential) = self.credential.lock() {
            *credential = None;
        }
    }
}

enum Plan {
    Admit(ExecutionWindowRequest),
    Wait,
    Withdraw(QueuedWindowWithdrawal),
}

/// Rebuild the request against the conversation's current durable window.
fn plan(
    row: &ExecutionWindowQueued,
    status: Option<&ExecutionWindowStatus>,
    now_ms: i64,
    max_lifetime_ms: i64,
) -> Plan {
    let mut request = ExecutionWindowRequest {
        request_key: row.request_key.clone(),
        input_message_id: row.input_message_id.clone(),
        input_event_id: row.input_event_id.clone(),
        input_request_key: row.input_request_key.clone(),
        expected_generation: 0,
        window_id: None,
        predecessor_window_id: None,
    };
    match status {
        None => {}
        Some(status) => {
            request.expected_generation = status.generation;
            match status.state {
                ExecutionWindowState::Closed => {
                    request.predecessor_window_id = Some(status.window_id)
                }
                ExecutionWindowState::Active if joinable(status, now_ms, max_lifetime_ms) => {
                    request.window_id = Some(status.window_id)
                }
                // Core's own intent has no sender who could send it again:
                // it waits for the reconciliation instead of being withdrawn.
                ExecutionWindowState::ReconciliationRequired if core_owned(&row.request_key) => {
                    return Plan::Wait
                }
                ExecutionWindowState::ReconciliationRequired => {
                    return Plan::Withdraw(QueuedWindowWithdrawal::ReconciliationRequired)
                }
                _ => return Plan::Wait,
            }
        }
    }
    Plan::Admit(request)
}

/// Intents Core queued itself: a timer firing (`timer-window:<event>`, and
/// its one retry `…:retry1`), an automatic result
/// (`source-continuation:<event>`, likewise) or a task ledger system
/// continuation (`ledger-window:<event>`, ORK-896, likewise). Withdrawing one while the
/// conversation's window awaits reconciliation lost it for good: nothing
/// re-admits a result, and the adapter reopened a withdrawn timer firing
/// under a fresh request key the manager refuses (`input_reused`), so that
/// opening failed as well (2026-11-27). Waiting keeps the intent's own key,
/// which Core and the manager both accept once the window is reconciled.
fn core_owned(request_key: &str) -> bool {
    ["timer-window:", "source-continuation:", "ledger-window:"]
        .iter()
        .any(|prefix| request_key.starts_with(prefix))
}

/// Operator alert for an intent that keeps waiting; it is never withdrawn.
fn deferred_alert(row: &ExecutionWindowQueued, cause: &str) -> String {
    format!(
        "ALERT orkestr-v2-server window_queue_deferred conversation={} event={} cause={cause}",
        row.conversation_id, row.input_event_id
    )
}

pub(super) fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .ok()
        .and_then(|elapsed| i64::try_from(elapsed.as_millis()).ok())
        .unwrap_or(i64::MAX)
}

impl Controller {
    /// Another trusted producer (the timer scheduler) queued durable intents.
    pub(crate) fn wake_dispatcher(&self) {
        self.queue.wake();
    }

    /// A freshly authenticated source continuation already has durable intent.
    /// Re-authentication still happens at every normal window admission.
    pub(crate) fn wake_source_continuation(&self, credential: &str) {
        self.queue.remember(credential);
        self.queue.wake();
    }

    pub(super) async fn dispatch_once(&self) -> Option<PolicySleep> {
        if !self.queue.pending.load(Ordering::Acquire) {
            return None;
        }
        let browser = self.queue.credential()?;
        let _opening = self.opening.lock().await;
        if self.queue.is_closed() {
            return None;
        }
        #[cfg(test)]
        self.queue.dispatch_passes.fetch_add(1, Ordering::Relaxed);
        self.sweep(&browser).await;
        self.reconcile_expired_locked(&browser).await;
        self.drain_locked(&browser).await
    }

    /// Keep custody maintenance on its own cadence while dispatch is parked.
    async fn reconcile_while_dispatch_deferred(&self) {
        let Some(browser) = self.queue.credential() else {
            return;
        };
        let _opening = self.opening.lock().await;
        if !self.queue.is_closed() {
            self.reconcile_expired_locked(&browser).await;
        }
    }

    /// Once per process: windows left unfinished by a previous process have no
    /// local owner. Mark each uncertain so it blocks only its own conversation
    /// and stops consuming capacity. Caller holds `opening`.
    pub(super) async fn sweep(&self, browser: &str) {
        if self.queue.swept.load(Ordering::Acquire) {
            return;
        }
        let Ok(unresolved) = self
            .store
            .unresolved_execution_windows_authenticated(browser)
            .await
        else {
            return;
        };
        let mut complete = true;
        for status in unresolved {
            let local = match self.existing(&status.conversation_id) {
                Some(entry) => entry.has_local_task().await,
                None => false,
            };
            if !local
                && self
                    .store
                    .reconcile_execution_window_authenticated(
                        browser,
                        &status.conversation_id,
                        status.window_id,
                        status.generation,
                    )
                    .await
                    .is_err()
            {
                complete = false;
            }
        }
        self.queue.swept.store(complete, Ordering::Release);
    }

    /// Free one slot by retiring the oldest idle live window: every role
    /// accepted, nothing pending in Core. Conversations in `keep` (the caller's
    /// own, or any with queued intents) are never reclaimed. Caller holds
    /// `opening`. Idle windows otherwise stay open for follow-ups until expiry.
    pub(super) async fn reclaim_idle(
        &self,
        browser: &str,
        keep: &HashSet<orkestr_v2_contracts::ConversationId>,
    ) -> bool {
        let Ok(live) = self
            .store
            .unresolved_execution_windows_authenticated(browser)
            .await
        else {
            return false;
        };
        let now = now_ms();
        for status in live {
            if status.expires_at_ms <= now || keep.contains(&status.conversation_id) {
                continue;
            }
            let Some(entry) = self.existing(&status.conversation_id) else {
                continue;
            };
            match entry.retire_if_idle(browser).await {
                Ok(true) => return true,
                Ok(false) => {}
                Err(reason) => eprintln!("idle window reclamation failed: {reason}"),
            }
        }
        false
    }
}

#[cfg(test)]
#[path = "dispatch_tests.rs"]
mod tests;
