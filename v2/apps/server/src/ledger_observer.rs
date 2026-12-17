//! Task Ledger run observation (ORK-886): once at startup and every five
//! seconds, a bounded store pass correlates queued ledger continuations with
//! the runs the existing window dispatcher started for their inputs. It
//! needs no credential and never launches, retries, retires or completes
//! anything: the dispatcher stays the only launcher. A second pass
//! (`Store::ledger_rebind`) puts back in line, once, a web answer whose
//! withdrawn intent a system Stop of its source turn stranded, or retires it
//! visibly. It then wakes the dispatcher, which repeats every check.
//! ORK-902: each tick also releases the queue holds of the release cuts this
//! process accepted (`cut_release::CutReleases`).
//! ORK-919: a separate sweep retires deferred host results after their cut
//! has left the release pass.
use crate::cut_release::CutReleases;
use orkestr_v2_store_sqlite::Store;
use std::{sync::Arc, time::Duration};
use tokio::time::Instant;
use tokio::{sync::watch, task::JoinHandle};

const PERIOD: Duration = Duration::from_secs(5);
const HOST_RESULT_SWEEP_PERIOD: Duration = Duration::from_secs(60);
/// Continuations moved per pass; a full pass is followed by another one at
/// once, at most `PASSES` times before the next tick.
const BATCH: u32 = 64;
const PASSES: usize = 8;

/// Wakes the window dispatcher.
pub type DispatchWake = Arc<dyn Fn() + Send + Sync>;

pub struct LedgerObserver {
    stop: watch::Sender<bool>,
    handle: JoinHandle<()>,
}

pub fn start(store: Store) -> LedgerObserver {
    start_waking(store, None, None)
}

pub fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .ok()
        .and_then(|elapsed| i64::try_from(elapsed.as_millis()).ok())
        .unwrap_or(i64::MAX)
}

/// `wake`: the window dispatcher's wake (`AppState::ledger_dispatch_wake`).
/// Without it, a re-queued intent waits for the dispatcher's next wake.
/// `cut_releases`: the release cuts this process accepted (ORK-902); each
/// tick releases their holds once the cut turn's resume ran or is no longer
/// awaited, and those that became releasable.
pub fn start_waking(
    store: Store,
    wake: Option<DispatchWake>,
    cut_releases: Option<Arc<CutReleases>>,
) -> LedgerObserver {
    let (stop, mut stopped) = watch::channel(false);
    let handle = tokio::spawn(async move {
        let mut next_host_result_sweep = Instant::now();
        loop {
            for _ in 0..PASSES {
                if *stopped.borrow() {
                    return;
                }
                match store.ledger_observe(BATCH).await {
                    Ok(moved) if moved == BATCH => continue,
                    Ok(_) => break,
                    Err(error) => {
                        eprintln!("orkestr-v2-server ledger_observer pass_failed error={error:?}");
                        break;
                    }
                }
            }
            // Work-accountability recovery is independent of continuation admission.
            // A missing disposition is visible, but never launches a repair loop.
            if let Err(error) = store.ledger_reconcile_turns(BATCH).await {
                eprintln!("orkestr-v2-server ledger_disposition pass_failed error={error:?}");
            }
            let released = match &cut_releases {
                Some(cuts) => cuts.pass(&store, now_ms()).await,
                None => 0,
            };
            if Instant::now() >= next_host_result_sweep {
                match store.retire_deferred_host_results(BATCH).await {
                    Ok(moved) if moved == BATCH as usize => {}
                    Ok(_) => next_host_result_sweep = Instant::now() + HOST_RESULT_SWEEP_PERIOD,
                    Err(error) => {
                        eprintln!(
                            "orkestr-v2-server held_host_result_retirement_failed error={error:?}"
                        );
                        next_host_result_sweep = Instant::now() + HOST_RESULT_SWEEP_PERIOD;
                    }
                }
            }
            let rebound = match store.ledger_rebind(BATCH).await {
                Ok(moved) => moved,
                Err(error) => {
                    eprintln!("orkestr-v2-server ledger_observer rebind_failed error={error:?}");
                    0
                }
            };
            if released > 0 || rebound > 0 {
                if let Some(wake) = &wake {
                    wake();
                }
            }
            tokio::select! {
                _ = stopped.changed() => return,
                _ = tokio::time::sleep(PERIOD) => {}
            }
        }
    });
    LedgerObserver { stop, handle }
}

impl LedgerObserver {
    pub async fn shutdown(self) {
        let _ = self.stop.send(true);
        let _ = tokio::time::timeout(Duration::from_secs(5), self.handle).await;
    }
}

impl crate::AppState {
    /// The window dispatcher's wake for [`start_waking`]; None without a
    /// beta window runtime. It holds only a weak link to the dispatcher.
    pub fn ledger_dispatch_wake(&self) -> Option<DispatchWake> {
        let window = Arc::downgrade(self.window_controller.as_ref()?);
        Some(Arc::new(move || {
            if let Some(window) = window.upgrade() {
                window.wake_dispatcher();
            }
        }))
    }
}
