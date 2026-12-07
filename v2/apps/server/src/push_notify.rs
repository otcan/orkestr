//! "Needs you" notifier (app lane A3e-2). When work in a restricted thread
//! stops for the owner's approval (a pending `restricted_approvals` row), the
//! owner's remembered devices get a payload-free push through the reviewed
//! sender. Runs only with `ORKESTR_PUSH=on`.
//!
//! Delivery state is durable and per approval, in
//! `<home>/push-notifier.json` (atomic replace, mode 0600):
//!
//! - Every round looks at **all** approvals still pending (bounded), never at
//!   a cursor, so an approval inserted late or with an earlier timestamp is
//!   not skipped.
//! - An approval is done once a push service **accepted** a push for its
//!   owner (2xx). Accepted approvals are never alerted again, also after a
//!   restart.
//! - No subscribed device, the server's key unavailable, or every send
//!   failing keeps the approval **unresolved**: it is tried again with a
//!   bounded backoff, so a device that opts in later still gets it. After
//!   `MAX_ATTEMPTS` the notifier gives up on it (it stays visible in the app).
//! - A timeout or network error after the request left is ambiguous: the
//!   phone may already show it. Such an approval is retried, so the owner
//!   can see the alert twice but never loses it. Nothing here promises
//!   exactly-once delivery to the phone.
//! - At most one accepted push per owner per quiet period. An approval that
//!   arrives during it is deferred to the end of the period, not dropped; if
//!   the owner resolved it by then, nothing is sent.
//! - Decided or expired approvals leave the state at the next round.
//!
//! After a tap the app asks `GET /api/v2/push/needs-you` (signed in) which
//! conversation is waiting; nothing about it travels in the push.
use crate::{
    push_http::Push,
    push_send::{Delivery, Sender},
};
use orkestr_v2_store_sqlite::{
    push_subscriptions::{PushFailure, PushOutcome},
    PendingApproval, Store,
};
use std::{
    collections::{BTreeMap, HashMap},
    fs,
    io::Write,
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

/// The delivery state under the server home.
pub const STATE_FILE: &str = "push-notifier.json";
/// Pending approvals considered per round (oldest first).
pub const BATCH: i64 = 200;
/// At most one accepted push per owner in this period (milliseconds).
pub const OWNER_QUIET_MS: i64 = 60_000;
/// Waits after the 1st, 2nd, ... unsuccessful attempt (milliseconds).
pub const BACKOFF_MS: [i64; 6] = [30_000, 60_000, 120_000, 300_000, 600_000, 1_800_000];
/// Attempts before the notifier gives up on one approval.
pub const MAX_ATTEMPTS: u32 = 8;
/// How often the notifier runs a round.
pub const INTERVAL: Duration = Duration::from_secs(5);

/// Why an attempt did not reach an accepting push service.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Unsent {
    /// No subscribed device (or none whose subscription still works).
    NoTarget,
    /// The server's own VAPID key could not be loaded.
    KeyUnavailable,
    /// Every send failed with a timeout, network or service error, or a
    /// rate limit. After a timeout the push may have arrived anyway.
    Failed,
}

/// The durable state of one approval.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum Entry {
    /// A push service accepted a push for it: never alerted again.
    Accepted { at_ms: i64 },
    /// Not yet accepted; the next attempt is due at `next_ms`.
    Waiting {
        attempts: u32,
        next_ms: i64,
        last: Option<Unsent>,
    },
    /// No accepted push after `MAX_ATTEMPTS`; still visible in the app.
    GaveUp { last: Option<Unsent> },
}

#[derive(Default, serde::Serialize, serde::Deserialize)]
struct State {
    approvals: BTreeMap<String, Entry>,
    /// When each owner last had a push accepted.
    owners: BTreeMap<String, i64>,
}

/// What one round did, by approval id.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Round {
    /// A push service accepted the push sent for these.
    pub accepted: Vec<String>,
    /// Still unresolved and will be tried again.
    pub retrying: Vec<(String, Unsent)>,
    /// Waiting for the owner's quiet period to end.
    pub deferred: Vec<String>,
    /// No accepted push after the last allowed attempt.
    pub gave_up: Vec<String>,
}

pub struct Notifier {
    sender: Sender,
    home: PathBuf,
    /// One round at a time, also across tasks.
    lock: tokio::sync::Mutex<()>,
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_millis() as i64)
}

/// Accepted if any device's push service accepted; otherwise why not.
fn classify(results: &[Delivery]) -> Result<(), Unsent> {
    if results.contains(&Delivery::Recorded(PushOutcome::Delivered)) {
        return Ok(());
    }
    if results.contains(&Delivery::KeyUnavailable) {
        return Err(Unsent::KeyUnavailable);
    }
    let transient = results.iter().any(|result| {
        matches!(
            result,
            Delivery::Recorded(PushOutcome::Failed(
                PushFailure::Timeout
                    | PushFailure::Network
                    | PushFailure::ServiceError
                    | PushFailure::RateLimited
            ))
        )
    });
    Err(if transient {
        Unsent::Failed
    } else {
        Unsent::NoTarget
    })
}

impl Notifier {
    pub fn new(sender: Sender, home: &Path) -> Self {
        Self {
            sender,
            home: home.to_owned(),
            lock: tokio::sync::Mutex::new(()),
        }
    }

    fn load(&self) -> State {
        fs::read_to_string(self.home.join(STATE_FILE))
            .ok()
            .and_then(|text| serde_json::from_str(&text).ok())
            .unwrap_or_default()
    }

    /// Atomic replace: a reader sees the old or the new state, never half.
    fn save(&self, state: &State) -> Result<(), &'static str> {
        let failed = |_| "push notifier: state cannot be saved";
        let bytes =
            serde_json::to_vec(state).map_err(|_| "push notifier: state cannot be saved")?;
        let temporary = self
            .home
            .join(format!(".{STATE_FILE}.{}", uuid::Uuid::new_v4()));
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&temporary)
            .map_err(failed)?;
        file.write_all(&bytes).map_err(failed)?;
        file.sync_all().map_err(failed)?;
        fs::rename(&temporary, self.home.join(STATE_FILE)).map_err(failed)
    }

    /// The durable state of one approval (for tests and diagnostics).
    pub fn entry(&self, approval: &str) -> Option<Entry> {
        self.load().approvals.get(approval).cloned()
    }

    /// One round at `now` (milliseconds since the epoch).
    pub async fn round(&self, push: &Push, store: &Store, now: i64) -> Result<Round, &'static str> {
        let _one = self.lock.lock().await;
        let unavailable = |_| "push notifier: approvals unavailable";
        let pending = store
            .pending_approvals_after(None, BATCH)
            .await
            .map_err(unavailable)?;
        let mut state = self.load();
        // Decided or expired approvals leave the state.
        let live: std::collections::HashSet<&str> = pending.iter().map(|a| a.id.as_str()).collect();
        state.approvals.retain(|id, _| live.contains(id.as_str()));
        let mut round = Round::default();
        // Due approvals, grouped by owner: one push covers all of them.
        let mut due: HashMap<String, Vec<&PendingApproval>> = HashMap::new();
        for approval in &pending {
            let entry = state
                .approvals
                .entry(approval.id.clone())
                .or_insert(Entry::Waiting {
                    attempts: 0,
                    next_ms: now,
                    last: None,
                });
            if let Entry::Waiting { next_ms, .. } = entry {
                if *next_ms <= now {
                    due.entry(approval.owner_id.to_string())
                        .or_default()
                        .push(approval);
                }
            }
        }
        self.save(&state)?;
        for (owner, approvals) in due {
            let quiet_until = state
                .owners
                .get(&owner)
                .map_or(i64::MIN, |at| at + OWNER_QUIET_MS);
            if now < quiet_until {
                for approval in approvals {
                    if let Some(Entry::Waiting { next_ms, .. }) =
                        state.approvals.get_mut(&approval.id)
                    {
                        *next_ms = quiet_until;
                    }
                    round.deferred.push(approval.id.clone());
                }
                self.save(&state)?;
                continue;
            }
            // Still pending right now? An approval decided meanwhile is not alerted.
            let mut current = Vec::new();
            for approval in approvals {
                if store
                    .restricted_approval_pending(&approval.id)
                    .await
                    .map_err(unavailable)?
                {
                    current.push(approval);
                } else {
                    state.approvals.remove(&approval.id);
                }
            }
            if current.is_empty() {
                self.save(&state)?;
                continue;
            }
            // Count the attempt before sending: a crash mid-send still uses
            // up an attempt, so the retries stay bounded.
            for approval in &current {
                if let Some(Entry::Waiting {
                    attempts, next_ms, ..
                }) = state.approvals.get_mut(&approval.id)
                {
                    let index = (*attempts as usize).min(BACKOFF_MS.len() - 1);
                    *attempts += 1;
                    *next_ms = now + BACKOFF_MS[index];
                }
            }
            self.save(&state)?;
            let owner_id = &current[0].owner_id;
            let results = self
                .sender
                .deliver_all(push, store, owner_id, (now / 1000).max(0) as u64)
                .await
                .map_err(|_| "push notifier: subscriptions unavailable")?;
            match classify(&results) {
                Ok(()) => {
                    state.owners.insert(owner.clone(), now);
                    for approval in current {
                        state
                            .approvals
                            .insert(approval.id.clone(), Entry::Accepted { at_ms: now });
                        round.accepted.push(approval.id.clone());
                    }
                }
                Err(why) => {
                    for approval in current {
                        let entry = state.approvals.get_mut(&approval.id);
                        if let Some(Entry::Waiting { attempts, last, .. }) = entry {
                            *last = Some(why);
                            if *attempts >= MAX_ATTEMPTS {
                                let last = *last;
                                state
                                    .approvals
                                    .insert(approval.id.clone(), Entry::GaveUp { last });
                                round.gave_up.push(approval.id.clone());
                                continue;
                            }
                        }
                        round.retrying.push((approval.id.clone(), why));
                    }
                }
            }
            self.save(&state)?;
        }
        Ok(round)
    }

    /// Run until the process ends. Errors are reported with a fixed text and
    /// retried on the next round.
    pub async fn run(self: Arc<Self>, push: Arc<Push>, store: Store) {
        loop {
            if let Err(reason) = self.round(&push, &store, now_ms()).await {
                eprintln!("{reason}");
            }
            tokio::time::sleep(INTERVAL).await;
        }
    }
}

#[cfg(test)]
#[path = "push_notify_tests.rs"]
mod tests;
