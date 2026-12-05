//! One live channel's watch loop, shared by both transports. It re-reads the
//! watched paths shortly after a committed change (and periodically, for
//! answers that depend on state outside the store), pushes the paths whose
//! fingerprint changed, sends a heartbeat every 12 s, re-checks the browser
//! session with each heartbeat and ends on a lifetime limit, a replacement or
//! a closed transport.
use super::protocol::{ClientFrame, Frame, HEARTBEAT};
use super::reads::{ReadQueue, ResultFrame};
use super::watch;
use super::{Hub, Opening};
use crate::{observability::Observer, AppState};
use axum::Router;
use std::{
    sync::Arc,
    time::{Duration, Instant},
};
use tokio::sync::{mpsc, watch as signal};

/// A change this recent when a path starts being watched may have happened
/// between the browser's own read and the server's first one.
const RECENT: Duration = Duration::from_secs(5);

fn recent_for_watch(last_commit_age: Option<Duration>, registered_for: Duration) -> bool {
    last_commit_age.is_some_and(|age| age < RECENT + registered_for)
}

pub(crate) struct Session {
    state: AppState,
    opening: Opening,
    router: Router,
    messages: ReadQueue,
    background: ReadQueue,
}

/// Why a session ended (the metric `orkestr_v2_live_closed_total` reason).
pub(crate) type Reason = &'static str;

impl Session {
    pub(crate) fn new(state: AppState, hub: Arc<Hub>, opening: Opening) -> Self {
        // The same API the browser polls, without the outer observing layer:
        // fingerprint reads are not browser requests and never count as such.
        let router = crate::router(state.clone());
        Self {
            state,
            opening,
            router,
            // The two queues together retain 5% of wall time and 1.5 s of
            // burst credit. 1% covers a 20 ms message read every two seconds.
            messages: ReadQueue::new(hub.message_reads.clone(), 0.01, 0.15),
            background: ReadQueue::new(hub.background_reads.clone(), 0.04, 1.35),
        }
    }

    #[cfg(test)]
    pub(super) fn with_router(mut self, router: Router) -> Self {
        self.router = router;
        self
    }

    fn queue(&mut self, path: &str) -> &mut ReadQueue {
        if watch::is_message_path(path) {
            &mut self.messages
        } else {
            &mut self.background
        }
    }

    async fn send(out: &mpsc::Sender<Frame>, frame: Frame) -> Result<(), Reason> {
        out.send(frame).await.map_err(|_| "write_error")
    }

    /// Adds and removes watched paths; answers what was refused.
    async fn update(
        &mut self,
        add: Vec<String>,
        remove: Vec<String>,
        out: &mpsc::Sender<Frame>,
    ) -> Result<(), Reason> {
        for path in remove {
            self.queue(&path).remove(&path);
        }
        for path in add {
            if self.queue(&path).contains(&path) {
                continue;
            }
            let refusal = match watch::floor(&path) {
                None => Some("not_watchable"),
                Some(_) if self.messages.len() + self.background.len() >= watch::MAX_PATHS => {
                    Some("limit")
                }
                Some(floor) => {
                    self.queue(&path).insert(path.clone(), floor);
                    None
                }
            };
            if let Some(reason) = refusal {
                let path = path.chars().take(watch::MAX_PATH_LEN).collect();
                Self::send(out, Frame::Refused { path, reason }).await?;
            }
        }
        Ok(())
    }

    async fn publish(
        state: &AppState,
        result: Option<ResultFrame>,
        out: &mpsc::Sender<Frame>,
    ) -> Result<(), Reason> {
        let frame = match result {
            Some(ResultFrame::First(path, registered_at)) => {
                let recent =
                    recent_for_watch(state.store.changes().quiet_for(), registered_at.elapsed());
                Frame::Watching {
                    paths: vec![path],
                    recent,
                }
            }
            Some(ResultFrame::Changed(path)) => {
                Observer::global().metrics.live.invalidated(1);
                Frame::Changed { paths: vec![path] }
            }
            None => return Ok(()),
        };
        Self::send(out, frame).await
    }

    /// Runs until the browser leaves, the session ends or the server closes
    /// the channel. Returns the close reason.
    pub(crate) async fn run(
        mut self,
        mut inbound: mpsc::Receiver<ClientFrame>,
        out: mpsc::Sender<Frame>,
        mut closing: signal::Receiver<Option<Reason>>,
    ) -> Reason {
        let metrics = &Observer::global().metrics.live;
        let mut changes = self.state.store.changes().subscribe();
        changes.borrow_and_update();
        let started = Instant::now();
        let lifetime = started + self.opening.lifetime;
        let mut heartbeat = tokio::time::interval_at(
            tokio::time::Instant::from_std(started + HEARTBEAT),
            HEARTBEAT,
        );
        heartbeat.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        let hello = Frame::Hello {
            v: super::protocol::PROTOCOL,
            channel: self.opening.channel.clone(),
            transport: self.opening.transport,
            heartbeat_ms: HEARTBEAT.as_millis() as u64,
            max_paths: watch::MAX_PATHS,
        };
        if let Err(reason) = Self::send(&out, hello).await {
            return reason;
        }
        let initial = std::mem::take(&mut self.opening.paths);
        if let Err(reason) = self.update(initial, Vec::new(), &out).await {
            return reason;
        }
        loop {
            tokio::select! {
                biased;
                _ = closing.changed() => {
                    let reason = closing.borrow().unwrap_or("shutdown");
                    let _ = Self::send(&out, Frame::Bye { reason }).await;
                    return reason;
                }
                frame = inbound.recv() => match frame {
                    None => return "client",
                    Some(ClientFrame::Watch { add, remove }) => {
                        if let Err(reason) = self.update(add, remove, &out).await {
                            return reason;
                        }
                    }
                    Some(ClientFrame::Report { fallback_polls, reconnects }) => {
                        metrics.reported(fallback_polls, reconnects);
                    }
                    Some(ClientFrame::Hb {}) => {}
                },
                changed = changes.changed() => {
                    if changed.is_err() {
                        let _ = Self::send(&out, Frame::Bye { reason: "shutdown" }).await;
                        return "shutdown";
                    }
                    changes.borrow_and_update();
                    let now = Instant::now();
                    self.messages.signal(now);
                    self.background.signal(now);
                }
                _ = heartbeat.tick() => {
                    if crate::browser::owner(&self.state, &self.opening.headers).await.is_err() {
                        let _ = Self::send(&out, Frame::Expired {}).await;
                        return "expired";
                    }
                    let at_ms = std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .map_or(0, |d| d.as_millis() as i64);
                    if let Err(reason) = Self::send(&out, Frame::Hb { at_ms }).await {
                        return reason;
                    }
                }
                _ = tokio::time::sleep_until(tokio::time::Instant::from_std(lifetime)) => {
                    let _ = Self::send(&out, Frame::Bye { reason: "lifetime" }).await;
                    return "lifetime";
                }
                result = self.messages.next(&self.router, &self.opening.headers) => {
                    if let Err(reason) = Self::publish(&self.state, result, &out).await {
                        return reason;
                    }
                }
                result = self.background.next(&self.router, &self.opening.headers) => {
                    if let Err(reason) = Self::publish(&self.state, result, &out).await {
                        return reason;
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn commits_during_a_queued_first_read_are_recent_for_that_watch() {
        let queued = Duration::from_secs(8);
        assert!(recent_for_watch(Some(Duration::from_secs(7)), queued));
        assert!(recent_for_watch(Some(Duration::from_secs(10)), queued));
        assert!(!recent_for_watch(Some(Duration::from_secs(15)), queued));
        assert!(!recent_for_watch(None, queued));
    }
}
