//! Operator deploy drain: pause admission so a restart needs no quiet moment.
//!
//! A root deploy tool creates `<ORKESTR_V2_HOME>/deploy-drain.request`. While it
//! exists this process:
//!
//! * opens no new execution window and joins no follow-up to a live one; every
//!   such intent is queued durably in Core (the same queue as capacity waits),
//!   so the next process admits it in FIFO order;
//! * defers timer fires: due occurrences stay due in Core and the next process
//!   (or this one, after resume) admits them;
//! * retires every live window as soon as it is idle (all roles accepted,
//!   nothing pending), so in-flight work finishes at its own pace.
//!
//! The process acknowledges in `<home>/deploy-drain.status.json` (pid, draining,
//! since, unresolved windows, queued intents). The tool waits until Core shows
//! no unresolved window, stops the unit and starts the new release; it removes
//! the request on timeout to resume admission instead. A request never
//! survives a restart: startup removes a stale one, so drain is per process.
//! The optional sealed `deploy_maintenance_marker` is independent: Root alone
//! publishes and clears it outside the Core home. Its hold survives restart and
//! composes with ordinary drain until consumer publication and health complete.
//!
//! ORK-902: the release train cuts busy turns under the drain. When the request
//! is removed while this process lives (an aborted train), admission stays
//! paused until the settle hook released the holds of the cuts made during
//! that drain ([`DrainEpisode`]). A drain the previous process was stopped in
//! is read from its last status before startup removes it
//! ([`DeployDrain::take_previous_episode`]).
use serde::Serialize;
use std::{
    future::Future,
    path::{Path, PathBuf},
    pin::Pin,
    sync::{
        atomic::{AtomicBool, AtomicI64, Ordering},
        Arc, Mutex,
    },
    time::Duration,
};

pub const REQUEST_FILE: &str = "deploy-drain.request";
pub const STATUS_FILE: &str = "deploy-drain.status.json";
#[path = "deploy_drain_diagnostics.rs"]
mod diagnostics;
pub use diagnostics::{DrainDiagnostics, DrainWindowDiagnostic, DrainWindowOutcome};

const POLL: Duration = Duration::from_secs(1);
/// Longest wait for the settle hook before admission resumes anyway.
const SETTLE_LIMIT: Duration = Duration::from_secs(30);

/// One deploy drain, from its start to its end (unix ms).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DrainEpisode {
    pub since_ms: i64,
    pub until_ms: i64,
}

/// Runs once for a drain that ended while this process lives, before
/// admission resumes (bounded by `SETTLE_LIMIT`).
pub type SettleHook =
    Arc<dyn Fn(DrainEpisode) -> Pin<Box<dyn Future<Output = ()> + Send>> + Send + Sync>;
/// Unknown counts (no owner credential seen yet) are reported as -1.
const UNKNOWN: i64 = -1;

#[derive(Default)]
pub struct DeployDrain {
    draining: AtomicBool,
    maintenance_held: AtomicBool,
    maintenance: Mutex<Option<crate::deploy_maintenance::Marker>>,
    since_ms: AtomicI64,
    unresolved: AtomicI64,
    queued: AtomicI64,
    files: Mutex<Option<(PathBuf, PathBuf)>>,
    diagnostics: Mutex<DrainDiagnostics>,
    /// The drain the previous process was stopped in (from its last status).
    previous: Mutex<Option<DrainEpisode>>,
    /// A drain that ended in this process and still awaits its settle hook.
    ended: Mutex<Option<DrainEpisode>>,
    settling: AtomicBool,
    settle: Mutex<Option<SettleHook>>,
}

#[derive(Serialize, Debug, PartialEq, Eq)]
pub struct DrainStatus {
    pub pid: u32,
    pub draining: bool,
    /// Independent Root-controlled hold, retained across process restarts.
    pub maintenance_held: bool,
    pub since_ms: i64,
    /// Execution windows Core still shows unresolved (-1: not yet observed).
    pub unresolved_windows: i64,
    /// Durable window intents waiting for the next admission (-1: unknown).
    pub queued_intents: i64,
    /// Draining and Core shows no unresolved window: safe to stop.
    pub drained: bool,
    pub updated_ms: i64,
    pub diagnostics: DrainDiagnostics,
}

pub(crate) fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .ok()
        .and_then(|elapsed| i64::try_from(elapsed.as_millis()).ok())
        .unwrap_or(0)
}

impl DeployDrain {
    pub fn is_draining(&self) -> bool {
        let held = self
            .maintenance
            .lock()
            .map_or(true, |marker| marker.as_ref().is_some_and(|m| m.held()));
        let prior = self.maintenance_held.swap(held, Ordering::AcqRel);
        if held && !prior && !self.draining.load(Ordering::Acquire) {
            self.since_ms.store(now_ms(), Ordering::Release);
            self.observe(None, None);
        }
        held || self.draining.load(Ordering::Acquire) || self.settling.load(Ordering::Acquire)
    }

    /// Run `hook` for each drain that ends while this process lives, before
    /// admission resumes (ORK-902).
    pub fn set_settle_hook(&self, hook: SettleHook) {
        if let Ok(mut slot) = self.settle.lock() {
            *slot = Some(hook);
        }
    }

    /// The drain the previous process was stopped in, once.
    pub fn take_previous_episode(&self) -> Option<DrainEpisode> {
        self.previous.lock().ok()?.take()
    }

    /// Settle a drain that ended: run the hook, then let admission resume.
    async fn settle_ended(&self) {
        let ended = self.ended.lock().ok().and_then(|mut e| e.take());
        if let Some(episode) = ended {
            let hook = self.settle.lock().ok().and_then(|h| h.clone());
            if let Some(hook) = hook {
                if tokio::time::timeout(SETTLE_LIMIT, hook(episode))
                    .await
                    .is_err()
                {
                    eprintln!("deploy drain: settle hook timed out; admission resumes");
                }
            }
        }
        if self.settling.swap(false, Ordering::AcqRel) {
            self.write_status();
        }
    }

    /// Trusted sealed startup configuration only. Core never clears this hold.
    pub(crate) fn bind_maintenance(
        &self,
        path: Option<&Path>,
        home: &Path,
    ) -> Result<(), &'static str> {
        let marker = path
            .map(|p| crate::deploy_maintenance::Marker::bind(p, home))
            .transpose()?;
        let mut slot = self
            .maintenance
            .lock()
            .map_err(|_| "deploy maintenance unavailable")?;
        if slot.is_some() {
            return Err("deploy maintenance already bound");
        }
        *slot = marker;
        drop(slot);
        self.is_draining();
        Ok(())
    }

    /// Bind to a home directory. A request left by a previous process is
    /// stale by construction (its deploy restarted us) and is removed.
    pub fn bind(&self, home: &Path) {
        let request = home.join(REQUEST_FILE);
        let status = home.join(STATUS_FILE);
        let previous = previous_episode(&status);
        if let Ok(mut slot) = self.previous.lock() {
            *slot = previous;
        }
        if std::fs::remove_file(&request).is_ok() {
            eprintln!("deploy drain: removed a stale request from a previous process");
        }
        let _ = std::fs::remove_file(&status);
        if let Ok(mut files) = self.files.lock() {
            *files = Some((request, status));
        }
    }

    /// Window runtime observation while draining (or `None` when unknown).
    pub fn observe(&self, unresolved: Option<u32>, queued: Option<usize>) {
        self.unresolved
            .store(unresolved.map_or(UNKNOWN, i64::from), Ordering::Release);
        self.queued.store(
            queued
                .and_then(|value| i64::try_from(value).ok())
                .unwrap_or(UNKNOWN),
            Ordering::Release,
        );
    }

    /// Metadata only: never changes the unresolved-count drain decision.
    pub(crate) fn observe_diagnostics(&self, mut windows: Vec<DrainWindowDiagnostic>) {
        let total = windows.len();
        windows.truncate(64);
        if let Ok(mut value) = self.diagnostics.lock() {
            *value = DrainDiagnostics {
                observed_ms: now_ms(),
                total,
                windows,
            };
        }
    }

    /// Apply the request file's presence; returns whether the state changed.
    pub fn poll(&self) -> bool {
        let prior = self.maintenance_held.load(Ordering::Acquire);
        let requested = self.request_path().is_some_and(|request| request.exists());
        let changed = requested != self.draining.load(Ordering::Acquire);
        if changed {
            self.set(requested);
        }
        self.is_draining();
        changed || prior != self.maintenance_held.load(Ordering::Acquire)
    }

    pub(crate) fn set(&self, draining: bool) {
        if draining {
            self.since_ms.store(now_ms(), Ordering::Release);
            self.observe(None, None);
            if let Ok(mut value) = self.diagnostics.lock() {
                *value = DrainDiagnostics::default();
            }
            eprintln!("deploy drain: requested; admission paused, timer fires deferred");
        } else {
            eprintln!("deploy drain: per-process request removed; Root maintenance still applies");
            if self.draining.load(Ordering::Acquire) {
                let episode = DrainEpisode {
                    since_ms: self.since_ms.load(Ordering::Acquire),
                    until_ms: now_ms(),
                };
                let hooked = self.settle.lock().is_ok_and(|h| h.is_some());
                if hooked {
                    // Admission stays paused until the hook ran.
                    self.settling.store(true, Ordering::Release);
                    if let Ok(mut slot) = self.ended.lock() {
                        *slot = Some(episode);
                    }
                }
            }
        }
        self.draining.store(draining, Ordering::Release);
    }

    fn request_path(&self) -> Option<PathBuf> {
        self.files.lock().ok()?.as_ref().map(|(r, _)| r.clone())
    }

    pub fn status(&self) -> DrainStatus {
        let draining = self.is_draining();
        let unresolved = self.unresolved.load(Ordering::Acquire);
        DrainStatus {
            pid: std::process::id(),
            draining,
            maintenance_held: self.maintenance_held.load(Ordering::Acquire),
            since_ms: if draining {
                self.since_ms.load(Ordering::Acquire)
            } else {
                0
            },
            unresolved_windows: if draining { unresolved } else { UNKNOWN },
            queued_intents: if draining {
                self.queued.load(Ordering::Acquire)
            } else {
                UNKNOWN
            },
            drained: draining && unresolved == 0,
            updated_ms: now_ms(),
            diagnostics: if draining {
                self.diagnostics
                    .lock()
                    .ok()
                    .map(|d| d.clone())
                    .unwrap_or_default()
            } else {
                DrainDiagnostics::default()
            },
        }
    }

    /// Atomically replace the status file (best effort; never blocks serving).
    pub fn write_status(&self) {
        let Some(path) = self
            .files
            .lock()
            .ok()
            .and_then(|f| f.as_ref().map(|(_, s)| s.clone()))
        else {
            return;
        };
        let Ok(body) = serde_json::to_vec(&self.status()) else {
            return;
        };
        let pending = path.with_extension("json.pending");
        if std::fs::write(&pending, body).is_ok() {
            let _ = std::fs::rename(&pending, &path);
        }
    }

    /// Poll the request every second; refresh the status while draining.
    pub fn start(self: &Arc<Self>) {
        let drain = Arc::downgrade(self);
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(POLL).await;
                let Some(drain) = drain.upgrade() else {
                    return;
                };
                if drain.poll() || drain.is_draining() {
                    drain.write_status();
                }
                drain.settle_ended().await;
            }
        });
    }
}

/// The drain a previous process left in its last status: it was stopped
/// while draining (the release train stops it there).
fn previous_episode(status: &Path) -> Option<DrainEpisode> {
    let raw = std::fs::read(status).ok()?;
    let value: serde_json::Value = serde_json::from_slice(&raw).ok()?;
    let since_ms = value.get("since_ms")?.as_i64()?;
    let pid = value.get("pid")?.as_u64()?;
    (value.get("draining")?.as_bool()? && since_ms > 0 && pid != u64::from(std::process::id()))
        .then(|| DrainEpisode {
            since_ms,
            until_ms: now_ms(),
        })
}

#[cfg(test)]
#[path = "deploy_drain_tests.rs"]
mod tests;
