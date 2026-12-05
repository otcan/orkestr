//! One bounded controller per ordinary server; no detached timer tasks.
use crate::observability::try_log_line;
use crate::timer_bootstrap::TimerSupervisorBootstrap;
use crate::timer_http::durable::DurableTimerController;
use orkestr_v2_store_sqlite::{history_import::HistoryError, Store};
use std::{
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    time::Duration,
};
use tokio::{sync::watch, task::JoinHandle, time::Instant};

struct Ready(Arc<AtomicBool>);
impl Ready {
    fn new(ready: Arc<AtomicBool>) -> Self {
        ready.store(true, Ordering::Release);
        Self(ready)
    }
}
impl Drop for Ready {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}
pub struct TimerTask {
    shutdown: watch::Sender<bool>,
    stopped: watch::Receiver<bool>,
    task: JoinHandle<Result<(), &'static str>>,
}

impl TimerTask {
    pub(crate) fn start(
        mut supervisor: Option<Store>,
        bootstrap: TimerSupervisorBootstrap,
        controller: impl Fn(Store) -> DurableTimerController + Send + 'static,
        ready: Arc<AtomicBool>,
    ) -> Self {
        let (shutdown, mut requested) = watch::channel(false);
        let (finished, stopped) = watch::channel(false);
        let mut guard = supervisor.as_ref().map(|_| Ready::new(ready.clone()));
        Self {
            shutdown,
            stopped,
            task: tokio::spawn(async move {
                let result = loop {
                    if *requested.borrow() {
                        break Ok(());
                    }
                    if let Some(bound) = &supervisor {
                        let result = controller(bound.clone()).run(requested.clone()).await;
                        drop(guard.take());
                        match result {
                            Err(HistoryError::Unauthorized | HistoryError::Unavailable) => {}
                            Ok(()) => break Ok(()),
                            Err(_) => break Err("timer controller failed"),
                        }
                    }
                    let Some(acquired) = reacquire(&bootstrap, &mut requested).await else {
                        break Ok(());
                    };
                    // Keep the new identity even when shutdown arrived during
                    // commit. The controller must never run in that case.
                    supervisor = Some(acquired);
                    if !*requested.borrow() {
                        guard = Some(Ready::new(ready.clone()));
                    }
                };
                drop(guard);
                let retirement = match supervisor {
                    Some(bound) => bound.retire_timer_supervisor().await.map_err(|error| {
                        try_log_line(format!("timer supervisor retirement failed: {error:?}"));
                        "timer supervisor retirement failed"
                    }),
                    None => Ok(()),
                };
                let _ = finished.send(true);
                result.and(retirement)
            }),
        }
    }

    /// An unexpected task exit still asks the server to shut down.
    pub async fn stopped(&mut self) {
        if !*self.stopped.borrow() {
            let _ = self.stopped.changed().await;
        }
    }
    pub fn request_shutdown(&self) {
        let _ = self.shutdown.send(true);
    }

    pub async fn shutdown(mut self) -> Result<(), &'static str> {
        self.request_shutdown();
        // A controller pass has its own five-second deadline. Give that pass
        // time to finish, then refuse clean shutdown if it cannot be joined.
        match tokio::time::timeout(Duration::from_secs(6), &mut self.task).await {
            Ok(Ok(result)) => result,
            Ok(Err(_)) => Err("timer controller failed during shutdown"),
            Err(_) => {
                self.task.abort();
                let _ = (&mut self.task).await;
                Err("timer controller shutdown timed out")
            }
        }
    }
}

async fn reacquire(
    bootstrap: &TimerSupervisorBootstrap,
    shutdown: &mut watch::Receiver<bool>,
) -> Option<Store> {
    let lost = Instant::now();
    let mut delay = Duration::from_secs(1);
    loop {
        tokio::select! {
            biased;
            _ = async { let _ = shutdown.wait_for(|requested| *requested).await; } => return None,
            _ = tokio::time::sleep(delay) => {}
        }
        try_log_line("timer supervisor lease acquisition retry".to_owned());
        let attempt = bootstrap.acquire_until(async {
            let _ = shutdown.wait_for(|requested| *requested).await;
        });
        if let Ok(Some(supervisor)) = attempt.await {
            try_log_line(format!(
                "timer supervisor lease re-acquired after {}s",
                lost.elapsed().as_secs()
            ));
            return Some(supervisor);
        }
        delay = (delay * 2).min(Duration::from_secs(30));
    }
}

impl Drop for TimerTask {
    fn drop(&mut self) {
        let _ = self.shutdown.send(true);
        self.task.abort();
    }
}
