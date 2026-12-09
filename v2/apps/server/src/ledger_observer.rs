//! Task Ledger run observation (ORK-886): once at startup and every five
//! seconds, a bounded store pass correlates queued ledger continuations with
//! the runs the existing window dispatcher started for their inputs. It
//! needs no credential and never launches, retries, retires or completes
//! anything: the dispatcher stays the only launcher. A second pass
//! (`Store::ledger_rebind`) puts back in line, once, a web answer whose
//! withdrawn intent a system Stop of its source turn stranded, or retires it
//! visibly. It then wakes the dispatcher, which repeats every check.
//! ORK-902: each tick (and once at startup, before serving) also releases the
//! queue holds of the system cut this process follows
//! (`Store::release_current_cut_holds`).
use orkestr_v2_store_sqlite::Store;
use std::{sync::Arc, time::Duration};
use tokio::{sync::watch, task::JoinHandle};

const PERIOD: Duration = Duration::from_secs(5);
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
    start_waking(store, None, now_ms())
}

pub fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .ok()
        .and_then(|elapsed| i64::try_from(elapsed.as_millis()).ok())
        .unwrap_or(i64::MAX)
}

/// Inputs released per pass of the current cut's holds (ORK-902).
const CUT_BATCH: u32 = 200;

/// Release the queue holds of the system cut this process, started at
/// `started_ms`, follows (`Store::release_current_cut_holds`), in bounded
/// passes. Returns how many were released. Each release is logged with
/// identifiers only.
pub async fn release_cut_holds(store: &Store, started_ms: i64) -> usize {
    let mut total = 0;
    for _ in 0..PASSES {
        match store.release_current_cut_holds(started_ms, CUT_BATCH).await {
            Ok(released) => {
                for hold in &released {
                    eprintln!(
                        "orkestr-v2-server cut_hold_released conversation={} message={} boundary={} intent={}",
                        hold.conversation_id,
                        hold.message_id,
                        hold.boundary_event_id,
                        if hold.restored_intent { "restored" } else { "queued" }
                    );
                }
                total += released.len();
                if released.len() < CUT_BATCH as usize {
                    break;
                }
            }
            Err(error) => {
                eprintln!("orkestr-v2-server cut_hold_release_failed error={error:?}");
                break;
            }
        }
    }
    total
}

/// `wake`: the window dispatcher's wake (`AppState::ledger_dispatch_wake`).
/// Without it, a re-queued intent waits for the dispatcher's next wake.
/// `started_ms`: this process's start, for the current cut's holds (ORK-902):
/// each tick releases any of them that became releasable (for example a
/// Stop acknowledged late), never one this process cut itself.
pub fn start_waking(store: Store, wake: Option<DispatchWake>, started_ms: i64) -> LedgerObserver {
    let (stop, mut stopped) = watch::channel(false);
    let handle = tokio::spawn(async move {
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
            let released = release_cut_holds(&store, started_ms).await;
            match store.ledger_rebind(BATCH).await {
                Ok(0) if released == 0 => {}
                Ok(_) => {
                    if let Some(wake) = &wake {
                        wake();
                    }
                }
                Err(error) => {
                    eprintln!("orkestr-v2-server ledger_observer rebind_failed error={error:?}");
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
