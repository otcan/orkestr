//! Task Ledger reply binding loop (ORK-888): binds the owner's own WhatsApp
//! and web replies to the ledger requests they name, once at startup and then
//! every few seconds until shutdown. The store does the work, one transaction
//! per message, so stopping or restarting in the middle of a backlog loses or
//! repeats nothing. The message route, the adapter and admission are
//! untouched: this only reads what was admitted.
use orkestr_v2_store_sqlite::{ResourceError, Store};
use std::{
    future::Future,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    time::Duration,
};
use tokio::{sync::Notify, task::JoinHandle, time::MissedTickBehavior};

/// Time between passes.
pub const PERIOD: Duration = Duration::from_secs(3);
/// Messages per store call.
const BATCH: u32 = 50;
/// Store calls per tick while a backlog keeps filling whole batches.
const BATCHES_PER_TICK: usize = 8;

/// The running loop. `shutdown` stops it.
pub struct LedgerBinding {
    cancel: Arc<AtomicBool>,
    wake: Arc<Notify>,
    task: JoinHandle<()>,
}

impl LedgerBinding {
    /// Stops the loop after the message transaction in flight, if any; a
    /// pass still running after two seconds is aborted, which rolls its open
    /// transaction back (the message is considered again by the next process).
    pub async fn shutdown(self) {
        self.cancel.store(true, Ordering::Release);
        self.wake.notify_one();
        let mut task = self.task;
        if tokio::time::timeout(Duration::from_secs(2), &mut task)
            .await
            .is_err()
        {
            task.abort();
            let _ = task.await;
        }
    }
}

/// Start the loop on the server's own store handle (trusted startup only).
pub fn start(store: Store) -> LedgerBinding {
    start_with(PERIOD, move |limit| {
        let store = store.clone();
        async move { store.ledger_bind_owner_messages(limit).await }
    })
}

pub(crate) fn start_with<F, P>(period: Duration, pass: F) -> LedgerBinding
where
    F: Fn(u32) -> P + Send + 'static,
    P: Future<Output = Result<u32, ResourceError>> + Send + 'static,
{
    let cancel = Arc::new(AtomicBool::new(false));
    let wake = Arc::new(Notify::new());
    let (stop, notified) = (cancel.clone(), wake.clone());
    let task = tokio::spawn(async move {
        let mut ticker = tokio::time::interval(period);
        ticker.set_missed_tick_behavior(MissedTickBehavior::Delay);
        let mut failing = false;
        loop {
            // The first tick completes at once: the startup pass.
            tokio::select! {
                biased;
                _ = notified.notified() => break,
                _ = ticker.tick() => {}
            }
            for _ in 0..BATCHES_PER_TICK {
                if stop.load(Ordering::Acquire) {
                    return;
                }
                match pass(BATCH).await {
                    Ok(considered) => {
                        if failing {
                            eprintln!("ledger binding: passes succeed again");
                            failing = false;
                        }
                        if considered < BATCH {
                            break;
                        }
                    }
                    Err(error) => {
                        // Once per failure streak; the next tick retries.
                        if !failing {
                            eprintln!("ledger binding: pass failed ({error:?}); retrying");
                            failing = true;
                        }
                        break;
                    }
                }
            }
        }
    });
    LedgerBinding { cancel, wake, task }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{atomic::AtomicU32, Mutex};

    /// A pass that replays `results` in order, then reports an empty backlog.
    fn scripted(
        results: Vec<Result<u32, ResourceError>>,
    ) -> (
        Arc<AtomicU32>,
        impl Fn(u32) -> std::future::Ready<Result<u32, ResourceError>> + Send + 'static,
    ) {
        let calls = Arc::new(AtomicU32::new(0));
        let script = Arc::new(Mutex::new(results.into_iter()));
        let counted = calls.clone();
        let pass = move |limit: u32| {
            assert_eq!(limit, BATCH);
            counted.fetch_add(1, Ordering::SeqCst);
            std::future::ready(script.lock().unwrap().next().unwrap_or(Ok(0)))
        };
        (calls, pass)
    }

    async fn until(calls: &AtomicU32, wanted: u32) {
        for _ in 0..1000 {
            if calls.load(Ordering::SeqCst) >= wanted {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("{} passes, wanted {wanted}", calls.load(Ordering::SeqCst));
    }

    #[tokio::test]
    async fn the_startup_pass_drains_a_backlog_without_waiting_a_period() {
        let (calls, pass) = scripted(vec![Ok(BATCH), Ok(BATCH), Ok(3)]);
        let binding = start_with(Duration::from_secs(3600), pass);
        until(&calls, 3).await;
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert_eq!(
            calls.load(Ordering::SeqCst),
            3,
            "a short batch ends the tick"
        );
        binding.shutdown().await;
    }

    #[tokio::test]
    async fn a_failed_pass_is_retried_on_the_next_tick_and_shutdown_stops_it() {
        let (calls, pass) = scripted(vec![Err(ResourceError::Unavailable), Ok(1)]);
        let binding = start_with(Duration::from_millis(20), pass);
        until(&calls, 3).await;
        binding.shutdown().await;
        let stopped = calls.load(Ordering::SeqCst);
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert_eq!(
            calls.load(Ordering::SeqCst),
            stopped,
            "no pass after shutdown"
        );
    }
}
