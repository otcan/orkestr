//! "Needs you" notifier (app lane A3e-2). When work in a restricted thread
//! stops for the owner's approval (a pending `restricted_approvals` row), the
//! owner's remembered devices get a payload-free push through the reviewed
//! sender. Runs only with `ORKESTR_PUSH=on`.
//!
//! Delivery state is durable and per approval, in
//! `<home>/push-notifier.json` (atomic replace, mode 0600):
//!
//! - Every round pages through the approvals still pending (at most `PAGES`
//!   pages of `BATCH`, resuming where the last round stopped and wrapping at
//!   the end), so every pending approval is reached, also one inserted late
//!   or with an earlier timestamp. An approval missing from a page is dropped
//!   from the state only when the store says it is no longer pending.
//! - The attempt budget is checked before every send: an approval at
//!   `MAX_ATTEMPTS` (also one persisted there before a crash) is given up
//!   without sending. A store error while sending uses up an attempt too.
//! - Only a missing state file means first use. An unreadable or invalid
//!   one stops the notifier (nothing is sent) instead of forgetting which
//!   alerts were accepted.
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
//! - Each delivery attempt starts a quiet period for its owner, including
//!   attempts with an ambiguous or unsuccessful outcome. Approvals that
//!   arrive during it wait until the period ends or the owner resolves them.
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
/// Pending approvals per page (oldest first).
pub const BATCH: i64 = 200;
/// Pages read per round; the next round continues after the last one.
pub const PAGES: usize = 10;
/// Minimum time between delivery attempts for an owner (milliseconds).
pub const OWNER_QUIET_MS: i64 = 60_000;
/// Waits after the 1st, 2nd, ... unsuccessful attempt (milliseconds).
pub const BACKOFF_MS: [i64; 6] = [30_000, 60_000, 120_000, 300_000, 600_000, 1_800_000];
/// Attempts before the notifier gives up on one approval.
pub const MAX_ATTEMPTS: u32 = 8;
/// How often the notifier runs a round.
pub const INTERVAL: Duration = Duration::from_secs(5);
/// How often the notifier removes subscriptions of expired devices.
pub const SWEEP_INTERVAL: Duration = Duration::from_secs(60 * 60);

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
    /// The store could not be read while sending (nothing known to be sent).
    Unavailable,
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

#[derive(Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
struct State {
    approvals: BTreeMap<String, Entry>,
    /// When each owner last started a delivery attempt.
    owners: BTreeMap<String, i64>,
    /// Where the next round's scan continues (creation time, id); none: from
    /// the start.
    #[serde(default)]
    scan_after: Option<(i64, String)>,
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
    page: i64,
    pages: usize,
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
            page: BATCH,
            pages: PAGES,
            lock: tokio::sync::Mutex::new(()),
        }
    }

    #[cfg(test)]
    pub(crate) fn with_paging(mut self, page: i64, pages: usize) -> Self {
        self.page = page;
        self.pages = pages;
        self
    }

    /// Only a missing file is a fresh start; anything else unreadable stops
    /// the round, so accepted history and retry budgets are never reset.
    fn load(&self) -> Result<State, &'static str> {
        match fs::read_to_string(self.home.join(STATE_FILE)) {
            Ok(text) => serde_json::from_str(&text).map_err(|_| "push notifier: state is invalid"),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(State::default()),
            Err(_) => Err("push notifier: state cannot be read"),
        }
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
        let written = file.write_all(&bytes).and_then(|()| file.sync_all());
        drop(file);
        let replaced = written.and_then(|()| fs::rename(&temporary, self.home.join(STATE_FILE)));
        if replaced.is_err() {
            let _ = fs::remove_file(&temporary);
        }
        replaced.map_err(failed)
    }

    fn save_if_changed(&self, state: &State, saved: &mut State) -> Result<(), &'static str> {
        if state != saved {
            self.save(state)?;
            saved.clone_from(state);
        }
        Ok(())
    }

    /// The durable state of one approval (for tests and diagnostics).
    pub fn entry(&self, approval: &str) -> Option<Entry> {
        self.load().ok()?.approvals.get(approval).cloned()
    }

    /// One round at `now` (milliseconds since the epoch).
    pub async fn round(&self, push: &Push, store: &Store, now: i64) -> Result<Round, &'static str> {
        self.round_with_clock(push, store, || now).await
    }

    async fn round_with_clock(
        &self,
        push: &Push,
        store: &Store,
        clock: impl Fn() -> i64,
    ) -> Result<Round, &'static str> {
        let _one = self.lock.lock().await;
        let unavailable = |_| "push notifier: approvals unavailable";
        let mut saved = self.load()?;
        let mut state = saved.clone();
        // Page through the pending approvals from where the last round stopped.
        let mut seen: Vec<PendingApproval> = Vec::new();
        let mut after = state.scan_after.clone();
        let mut finished = false;
        for _ in 0..self.pages {
            let page = store
                .pending_approvals_after(
                    after.as_ref().map(|(at, id)| (*at, id.as_str())),
                    self.page,
                )
                .await
                .map_err(unavailable)?;
            let full = page.len() as i64 >= self.page;
            after = page
                .last()
                .map(|last| (last.created_at_ms, last.id.clone()));
            seen.extend(page);
            if !full {
                finished = true;
                break;
            }
        }
        state.scan_after = if finished { None } else { after };
        // Absent from the pages read is not resolved: ask the store.
        let seen_ids: std::collections::HashSet<&str> =
            seen.iter().map(|a| a.id.as_str()).collect();
        let unseen: Vec<String> = state
            .approvals
            .keys()
            .filter(|id| !seen_ids.contains(id.as_str()))
            .cloned()
            .collect();
        for id in unseen {
            if !store
                .restricted_approval_pending(&id)
                .await
                .map_err(unavailable)?
            {
                state.approvals.remove(&id);
            }
        }
        let mut round = Round::default();
        // Due approvals, grouped by owner: one push covers all of them. The
        // attempt budget is checked before any send.
        let now = clock();
        let mut due: HashMap<String, Vec<&PendingApproval>> = HashMap::new();
        for approval in &seen {
            let entry = state
                .approvals
                .entry(approval.id.clone())
                .or_insert(Entry::Waiting {
                    attempts: 0,
                    next_ms: now,
                    last: None,
                });
            if let Entry::Waiting {
                attempts,
                next_ms,
                last,
            } = entry
            {
                if *next_ms > now {
                    continue;
                }
                if *attempts >= MAX_ATTEMPTS {
                    let last = *last;
                    *entry = Entry::GaveUp { last };
                    round.gave_up.push(approval.id.clone());
                    continue;
                }
                due.entry(approval.owner_id.to_string())
                    .or_default()
                    .push(approval);
            }
        }
        self.save_if_changed(&state, &mut saved)?;
        for (owner, approvals) in due {
            let quiet_until = state
                .owners
                .get(&owner)
                .map_or(i64::MIN, |at| at + OWNER_QUIET_MS);
            if clock() < quiet_until {
                for approval in approvals {
                    if let Some(Entry::Waiting { next_ms, .. }) =
                        state.approvals.get_mut(&approval.id)
                    {
                        *next_ms = quiet_until;
                    }
                    round.deferred.push(approval.id.clone());
                }
                self.save_if_changed(&state, &mut saved)?;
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
                self.save_if_changed(&state, &mut saved)?;
                continue;
            }
            // Persist the attempt and quiet period before sending. A crash
            // mid-send may have left an alert on the phone.
            // NoTarget and KeyUnavailable also start the 60-second quiet period.
            let now = clock();
            state.owners.insert(owner, now);
            for approval in &current {
                if let Some(Entry::Waiting {
                    attempts, next_ms, ..
                }) = state.approvals.get_mut(&approval.id)
                {
                    let index = (*attempts as usize).min(BACKOFF_MS.len() - 1);
                    *attempts += 1;
                    *next_ms = now + BACKOFF_MS[index].max(OWNER_QUIET_MS);
                }
            }
            self.save_if_changed(&state, &mut saved)?;
            let owner_id = &current[0].owner_id;
            let results = match self
                .sender
                .deliver_all(push, store, owner_id, (now / 1000).max(0) as u64)
                .await
            {
                Ok(results) => results,
                Err(_) => {
                    // Counted above; record why and stop this round.
                    for approval in &current {
                        if let Some(Entry::Waiting { last, .. }) =
                            state.approvals.get_mut(&approval.id)
                        {
                            *last = Some(Unsent::Unavailable);
                        }
                    }
                    self.save_if_changed(&state, &mut saved)?;
                    return Err("push notifier: subscriptions unavailable");
                }
            };
            match classify(&results) {
                Ok(()) => {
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
            self.save_if_changed(&state, &mut saved)?;
        }
        Ok(round)
    }

    /// Run until the process ends. Errors are reported with a fixed text and
    /// retried on the next round.
    pub async fn run(self: Arc<Self>, push: Arc<Push>, store: Store) {
        let mut swept = tokio::time::Instant::now();
        loop {
            if let Err(reason) = self.round_with_clock(&push, &store, now_ms).await {
                eprintln!("{reason}");
            }
            // Subscriptions of devices that expired meanwhile (hourly).
            if swept.elapsed() >= SWEEP_INTERVAL {
                swept = tokio::time::Instant::now();
                if store.sweep_push_subscriptions().await.is_err() {
                    eprintln!("push notifier: subscriptions cannot be swept");
                }
            }
            tokio::time::sleep(INTERVAL).await;
        }
    }
}

#[cfg(test)]
#[path = "push_notify_tests.rs"]
mod tests;
