//! "Needs you" notifier (app lane A3e-2). When work in a restricted thread
//! stops for the owner's approval (a pending `restricted_approvals` row), the
//! owner's remembered devices get one payload-free push through the reviewed
//! sender. Runs only with `ORKESTR_PUSH=on`.
//!
//! - The notifier follows approvals by a cursor (creation time, then id) kept
//!   in `<home>/push-notifier.cursor`. The cursor is saved before each send, so
//!   a retry, crash or restart never alerts the same approval twice.
//! - Right before sending, the approval must still be pending: one decided or
//!   expired in the meantime does not alert.
//! - At most one push per owner per quiet period: approvals arriving together
//!   become one "Orkestr needs you".
//! - After a tap the app asks `GET /api/v2/push/needs-you` (signed in) which
//!   conversation is waiting; nothing about it travels in the push.
use crate::{push_http::Push, push_send::Sender};
use orkestr_v2_store_sqlite::{PendingApproval, Store};
use std::{
    collections::HashMap,
    fs,
    io::Write,
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

/// The cursor file under the server home.
pub const CURSOR_FILE: &str = "push-notifier.cursor";
/// Approvals read per round.
pub const BATCH: i64 = 20;
/// At most one push per owner in this period.
pub const OWNER_QUIET: Duration = Duration::from_secs(60);
/// How often the notifier looks for new approvals.
pub const INTERVAL: Duration = Duration::from_secs(5);

/// What one round did, by approval id.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Round {
    /// A push round went to the owner's devices for this approval.
    pub alerted: Vec<String>,
    /// Pending, but the owner was alerted moments ago.
    pub coalesced: Vec<String>,
    /// Decided or expired before it could be sent.
    pub resolved: Vec<String>,
}

#[derive(serde::Serialize, serde::Deserialize)]
struct Cursor {
    created_at_ms: i64,
    id: String,
}

pub struct Notifier {
    sender: Sender,
    home: PathBuf,
    quiet: Duration,
    last: Mutex<HashMap<String, Instant>>,
}

impl Notifier {
    pub fn new(sender: Sender, home: &Path) -> Self {
        Self {
            sender,
            home: home.to_owned(),
            quiet: OWNER_QUIET,
            last: Mutex::new(HashMap::new()),
        }
    }

    #[cfg(test)]
    pub(crate) fn with_quiet(mut self, quiet: Duration) -> Self {
        self.quiet = quiet;
        self
    }

    fn cursor(&self) -> Option<Cursor> {
        let text = fs::read_to_string(self.home.join(CURSOR_FILE)).ok()?;
        serde_json::from_str(&text).ok()
    }

    /// Atomic replace: a reader sees the old or the new cursor, never half.
    fn save(&self, item: &PendingApproval) -> std::io::Result<()> {
        let cursor = serde_json::to_vec(&Cursor {
            created_at_ms: item.created_at_ms,
            id: item.id.clone(),
        })?;
        let temporary = self
            .home
            .join(format!(".{CURSOR_FILE}.{}", uuid::Uuid::new_v4()));
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&temporary)?;
        file.write_all(&cursor)?;
        file.sync_all()?;
        fs::rename(&temporary, self.home.join(CURSOR_FILE))
    }

    /// One pass over the approvals created since the cursor.
    pub async fn round(
        &self,
        push: &Push,
        store: &Store,
        now_unix: u64,
        now: Instant,
    ) -> Result<Round, &'static str> {
        let cursor = self.cursor();
        let items = store
            .pending_approvals_after(
                cursor.as_ref().map(|c| (c.created_at_ms, c.id.as_str())),
                BATCH,
            )
            .await
            .map_err(|_| "push notifier: approvals unavailable")?;
        let mut round = Round::default();
        for item in items {
            // Saved first: whatever happens next, this approval is never
            // alerted again.
            self.save(&item)
                .map_err(|_| "push notifier: cursor cannot be saved")?;
            if !store
                .restricted_approval_pending(&item.id)
                .await
                .map_err(|_| "push notifier: approvals unavailable")?
            {
                round.resolved.push(item.id);
                continue;
            }
            let owner = item.owner_id.to_string();
            let recent = self
                .last
                .lock()
                .unwrap_or_else(|poison| poison.into_inner())
                .get(&owner)
                .is_some_and(|at| now.duration_since(*at) < self.quiet);
            if recent {
                round.coalesced.push(item.id);
                continue;
            }
            self.sender
                .deliver_all(push, store, &item.owner_id, now_unix)
                .await
                .map_err(|_| "push notifier: subscriptions unavailable")?;
            self.last
                .lock()
                .unwrap_or_else(|poison| poison.into_inner())
                .insert(owner, now);
            round.alerted.push(item.id);
        }
        Ok(round)
    }

    /// Run until the process ends. Errors are reported with a fixed text and
    /// retried on the next round.
    pub async fn run(self: Arc<Self>, push: Arc<Push>, store: Store) {
        loop {
            let now_unix = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_or(0, |elapsed| elapsed.as_secs());
            if let Err(reason) = self.round(&push, &store, now_unix, Instant::now()).await {
                eprintln!("{reason}");
            }
            tokio::time::sleep(INTERVAL).await;
        }
    }
}

#[cfg(test)]
#[path = "push_notify_tests.rs"]
mod tests;
