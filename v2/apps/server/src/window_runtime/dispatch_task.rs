//! Background queue dispatch and independent acceptance wake handling.
use super::*;

impl Controller {
    pub(super) async fn refresh_stall_dispatch(&self, browser: &str) {
        // Clear before reading. A new marker committed during this read keeps
        // its own wake, independently of the ordinary queue snapshot.
        if self.stall_dispatch.swap(false, Ordering::AcqRel)
            && !matches!(
                self.store.pending_deep_stall_authenticated(browser).await,
                Ok(false)
            )
        {
            self.stall_dispatch.store(true, Ordering::Release);
        }
    }

    pub(crate) fn wake_stall_dispatch(&self, credential: &str) {
        self.stall_dispatch.store(true, Ordering::Release);
        self.wake_source_continuation(credential);
    }

    /// Start the background dispatcher. It holds only a weak controller link.
    pub(crate) fn start_dispatcher(self: &Arc<Self>) {
        let Ok(runtime) = tokio::runtime::Handle::try_current() else {
            return;
        };
        let weak = Arc::downgrade(self);
        let mut stop = self.queue.stop.subscribe();
        let auto_accept = super::super::auto_accept::run(
            weak.clone(),
            self.queue.changes.subscribe_acceptance(),
            stop.clone(),
        );
        let wake = self.queue.wake.clone();
        let dispatch = async move {
            let mut sleep: Option<PolicySleep> = None;
            loop {
                let deferred = sleep.is_some();
                let maintenance_only = tokio::select! {
                    _ = wake.notified() => false,
                    _ = async {
                        if let Some(policy) = sleep.as_mut() {
                            policy.until_change_or_deadline().await;
                        } else {
                            tokio::time::sleep(POLL).await;
                        }
                    } => false,
                    _ = tokio::time::sleep(POLL), if deferred => true,
                    _ = stop.changed() => return,
                };
                let Some(controller) = weak.upgrade() else {
                    return;
                };
                if controller.queue.is_closed() {
                    return;
                }
                if controller.drain.is_draining() {
                    sleep = None;
                    controller.drain_step().await;
                } else if maintenance_only {
                    controller.reconcile_while_dispatch_deferred().await;
                } else {
                    sleep = controller.dispatch_once().await;
                }
            }
        };
        let task = runtime.spawn(async move {
            tokio::join!(dispatch, auto_accept);
        });
        if let Ok(mut slot) = self.queue.task.lock() {
            *slot = Some(task);
        }
    }
}
