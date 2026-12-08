//! Task Ledger run observation (ORK-886): once at startup and every five
//! seconds, a bounded store pass correlates queued ledger continuations with
//! the runs the existing window dispatcher started for their inputs. It
//! needs no credential and never launches, retries, retires or completes
//! anything: the dispatcher stays the only launcher.
use orkestr_v2_store_sqlite::Store;
use std::time::Duration;
use tokio::{sync::watch, task::JoinHandle};

const PERIOD: Duration = Duration::from_secs(5);
/// Continuations moved per pass; a full pass is followed by another one at
/// once, at most `PASSES` times before the next tick.
const BATCH: u32 = 64;
const PASSES: usize = 8;

pub struct LedgerObserver {
    stop: watch::Sender<bool>,
    handle: JoinHandle<()>,
}

pub fn start(store: Store) -> LedgerObserver {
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
