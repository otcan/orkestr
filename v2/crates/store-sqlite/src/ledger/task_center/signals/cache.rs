use super::{raised_digest, Conn, Result};
use crate::ChangeFeed;
use std::{collections::VecDeque, sync::Mutex};

const CAPACITY: usize = 16;
// Time-driven signals and writes from outside this pool are refreshed within
// this window. Lists and previews always evaluate the current snapshot.
const MAX_AGE_MS: i64 = 10_000;

#[derive(Default)]
pub(crate) struct RaisedSignalCache {
    entries: Mutex<VecDeque<Entry>>,
}

struct Entry {
    owner: String,
    cuts: String,
    revision: u64,
    as_of_ms: i64,
    digest: [u8; 32],
}

impl RaisedSignalCache {
    pub(in crate::ledger) async fn digest(
        &self,
        c: &mut Conn,
        changes: &ChangeFeed,
        revision: u64,
        owner: &str,
        now: i64,
        cuts: &str,
    ) -> Result<[u8; 32]> {
        // The caller records the revision before establishing its read
        // snapshot. An intervening commit makes this read ineligible for reuse.
        if changes.revision() == revision {
            if let Some(digest) = self.entries.lock().unwrap().iter().find_map(|entry| {
                (entry.owner == owner
                    && entry.cuts == cuts
                    && entry.revision == revision
                    && now >= entry.as_of_ms
                    && now.saturating_sub(entry.as_of_ms) < MAX_AGE_MS)
                    .then_some(entry.digest)
            }) {
                return Ok(digest);
            }
        }

        let digest = raised_digest(c, owner, now, cuts).await?;
        if changes.revision() == revision {
            let mut entries = self.entries.lock().unwrap();
            entries.retain(|entry| entry.owner != owner);
            if entries.len() == CAPACITY {
                entries.pop_back();
            }
            entries.push_front(Entry {
                owner: owner.to_owned(),
                cuts: cuts.to_owned(),
                revision,
                as_of_ms: now,
                digest,
            });
        }
        Ok(digest)
    }
}
