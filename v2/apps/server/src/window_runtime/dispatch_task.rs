//! Background queue dispatch and independent acceptance wake handling.
use super::*;

impl Controller {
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
        let mut queue_changes = self.queue.changes.subscribe_window_dispatch();
        let dispatch = async move {
            let mut sleep: Option<PolicySleep> = None;
            loop {
                let deferred = sleep.is_some();
                let (maintenance_only, queue_changed) = tokio::select! {
                    _ = wake.notified() => (false, false),
                    changed = queue_changes.changed() => {
                        if changed.is_err() { return; }
                        (false, true)
                    }
                    _ = async {
                        if let Some(policy) = sleep.as_mut() {
                            policy.until_change_or_deadline().await;
                        } else {
                            tokio::time::sleep(POLL).await;
                        }
                    } => (false, false),
                    _ = tokio::time::sleep(POLL), if deferred => (true, false),
                    _ = stop.changed() => return,
                };
                let Some(controller) = weak.upgrade() else {
                    return;
                };
                if controller.queue.is_closed() {
                    return;
                }
                if queue_changed {
                    controller.queue.poll_queue.store(true, Ordering::Release);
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
