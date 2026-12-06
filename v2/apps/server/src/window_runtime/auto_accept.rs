//! Owner auto-acceptance (V1 behaviour) for conversations whose live window
//! this process runs.
//!
//! Principal: the server itself, acting for the owner. It needs no browser
//! or adapter session. Authority is the window task's own Core handle, bound
//! by the window's private credential, plus the conversation's owner setting
//! `review_before_accepting` being off (the owner's explicit, persisted
//! delegation). Core checks both again inside each acceptance transaction,
//! with every owner-path rule (exact owner, conversation and run, an
//! `awaiting_acceptance` proposal, the exact revision, no undecided
//! descendants), and audits each acceptance with actor `auto_accept`.
//! Workers are accepted before Fast and Deep, so a decided Worker never
//! holds its Deep parent. Provider output can never reach this path.
//! Logs carry static text and IDs only.
use super::controller::Controller;
use orkestr_v2_application::runtime::RuntimeStoreError;
use std::{sync::Weak, time::Duration};
use tokio::{sync::watch, time};

const SWEEP: Duration = Duration::from_secs(20);
const RETRY: Duration = Duration::from_millis(250);
const MAX_RETRY: Duration = Duration::from_secs(1);

struct AutoAcceptWake {
    changes: watch::Receiver<()>,
    sweep: time::Interval,
}

impl AutoAcceptWake {
    fn new(changes: watch::Receiver<()>) -> Self {
        let mut sweep = time::interval(SWEEP);
        sweep.set_missed_tick_behavior(time::MissedTickBehavior::Delay);
        Self { changes, sweep }
    }

    async fn next(&mut self, retry: Option<Duration>) -> bool {
        tokio::select! {
            biased;
            Ok(()) = self.changes.changed() => true,
            _ = self.sweep.tick() => false,
            _ = time::sleep(retry.unwrap_or(RETRY)), if retry.is_some() => false,
        }
    }
}

pub(super) async fn run(
    controller: Weak<Controller>,
    changes: watch::Receiver<()>,
    mut stop: watch::Receiver<bool>,
) {
    let mut wake = AutoAcceptWake::new(changes);
    let mut retry = None;
    loop {
        let changed = tokio::select! {
            biased;
            _ = stop.changed() => return,
            changed = wake.next(retry) => changed,
        };
        let Some(controller) = controller.upgrade() else {
            return;
        };
        if controller.queue.is_closed() {
            return;
        }
        if changed {
            retry = None;
        }
        retry = controller
            .auto_accept_once()
            .await
            .is_err()
            .then(|| retry.map_or(RETRY, |delay| (delay * 2).min(MAX_RETRY)));
    }
}

impl Controller {
    /// Shared discovery, then the existing fenced writer for local candidates.
    pub(super) async fn auto_accept_once(&self) -> Result<usize, RuntimeStoreError> {
        if self.queue.is_closed() {
            return Ok(0);
        }
        let owner = &self.config.owner_id;
        let candidates = self.store.pending_auto_accept_conversations(owner).await?;
        let mut accepted = 0;
        let mut error = None;
        for conversation in candidates {
            let Some(entry) = self.existing(&conversation) else {
                continue;
            };
            let Some(scope) = entry.handles().snapshot(owner, &conversation) else {
                continue;
            };
            match entry.try_has_local_task() {
                Some(true) => {}
                Some(false) => continue,
                // A concurrent window operation must not hold up the other
                // conversations in this pass.
                None => {
                    error = Some(RuntimeStoreError::Busy);
                    continue;
                }
            }
            // An error (window closing, credential retired, store busy) leaves
            // the proposal for the next pass or the owner's manual Accept.
            match scope
                .store
                .auto_accept_window_proposals(&conversation)
                .await
            {
                Ok(receipts) => {
                    for receipt in receipts {
                        eprintln!("owner auto-accept: accepted run {}", receipt.run_id);
                        accepted += 1;
                    }
                }
                Err(
                    e @ (RuntimeStoreError::Busy
                    | RuntimeStoreError::Unavailable
                    | RuntimeStoreError::Conflict),
                ) => {
                    error = Some(e);
                }
                Err(_) => {}
            }
        }
        error.map_or(Ok(accepted), Err)
    }
}

#[cfg(test)]
#[path = "auto_accept_tests.rs"]
mod tests;
