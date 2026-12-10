//! ORK-902: which release cut's queue holds this process releases, and when.
//!
//! Core lists the candidate cuts, made by a guarded `release-…` or
//! `forced-release…` Stop (`Store::cut_release_candidates`). This process
//! accepts a candidate as the update's cut only with one of these anchors:
//!
//! - startup: Root recorded the cut run as interrupted by the release that
//!   deployed the source this process runs (`release_source`, read from the
//!   Root record, expired or not: a slow train still counts);
//! - a deploy drain the cut was made under: the drain the previous process
//!   was stopped in (startup), or a drain that ended while this process lives
//!   (an aborted train, released before admission resumes). A `release-…`
//!   cut still needs its Root record there; a `forced-release…` cut has none.
//!
//! Deadline, budget, shutdown, runtime and operator (`lead-…`) cuts are never
//! candidates, an older cut has no anchor, and a crash restart outside a
//! drain accepts nothing: their holds stay, as before.
//!
//! Ordering: a recorded cut's turn resumes once (ORK-792). Until a later
//! Deep turn of the conversation was admitted (that resume, or a newer
//! message), at most [`RESUME_WAIT_MS`] and never past the record's
//! expiry, the cut's held inputs stay held and are parked: the window
//! dispatcher skips their queued intents instead of withdrawing them. Then
//! they are released in queue order, each once (`Store::release_cut_holds`).
//! An input that cannot be released (a joined message the adapter has not
//! carried yet, a refused restore) keeps the later ones parked until the
//! same deadline; after it, it is passed over with an ALERT: it stays held
//! and never runs, and the rest follows in order. A refused restore is
//! logged once and retried with a growing backoff. A cut is dropped (and
//! unparked) [`SLACK_MS`] after its record expired.
use crate::deploy_drain::DrainEpisode;
use crate::release_interruption::{RecordedCut, ReleaseInterruptions};
use orkestr_v2_contracts::{ConversationId, RunId};
pub use orkestr_v2_store_sqlite::CUT_RELEASE_SLACK_MS as SLACK_MS;
use orkestr_v2_store_sqlite::{CutCandidate, CutPassRule, Store};
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    sync::{Arc, Mutex},
};

/// Longest wait for the cut turn's resume. The release train posts its own
/// resume after 300 s by default when the adapter's did not land.
pub const RESUME_WAIT_MS: i64 = 6 * 60 * 1000;
/// Inputs released per cut and pass.
const BATCH: u32 = 200;
/// Candidate cuts read per acceptance.
const CANDIDATES: u32 = 500;
const RETRY_FIRST_MS: i64 = 5_000;
const RETRY_MAX_MS: i64 = 10 * 60 * 1000;

type SettleFuture = std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send>>;

/// An accepted cut and its deadlines (unix ms).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Accepted {
    /// Until when its resume is awaited (0: not at all).
    pub resume_until_ms: i64,
    /// Until when an input that cannot be released blocks the later ones
    /// (they stay parked); after it, such an input is passed over.
    pub block_until_ms: i64,
    /// When this process stops working on the cut at all.
    pub until_ms: i64,
}

/// Whether `cut` is the update's cut (see the module notes). `record`: the
/// Root record of its run; `source`: the source this process runs (startup
/// only); `episodes`: the drains that may contain it.
pub(crate) fn accept(
    cut: &CutCandidate,
    record: Option<&RecordedCut>,
    source: Option<&str>,
    episodes: &[DrainEpisode],
    now_ms: i64,
) -> Option<Accepted> {
    let drained = episodes
        .iter()
        .any(|e| e.since_ms <= cut.cut_ms && cut.cut_ms <= e.until_ms);
    let block_until_ms = now_ms.saturating_add(RESUME_WAIT_MS);
    if cut.forced {
        return drained.then_some(Accepted {
            resume_until_ms: 0,
            block_until_ms,
            until_ms: now_ms.saturating_add(SLACK_MS),
        });
    }
    let record = record?;
    let deployed = source.is_some_and(|source| source == record.release_source);
    // A crash restart of the same build long after its release accepts
    // nothing: the record's expiry plus the slack bounds the cut's life.
    let until_ms = record.expires_at_ms.saturating_add(SLACK_MS);
    ((deployed || drained) && now_ms <= until_ms).then(|| Accepted {
        resume_until_ms: record.expires_at_ms.min(block_until_ms),
        block_until_ms,
        until_ms,
    })
}

/// Delay before the next restore attempt after `refusals` refusals.
pub(crate) fn retry_after_ms(refusals: u32) -> i64 {
    (RETRY_FIRST_MS << refusals.saturating_sub(1).min(10)).min(RETRY_MAX_MS)
}

#[derive(Default)]
struct Retry {
    refusals: u32,
    due_ms: i64,
}

#[derive(Default)]
struct State {
    accepted: BTreeMap<String, Accepted>,
    /// Parked input event -> its cut.
    parked: HashMap<String, String>,
    retries: HashMap<String, Retry>,
    /// (cut, input) blocks already logged.
    blocked: HashSet<(String, String)>,
}

/// The release cuts this process accepted, shared by the startup pass, the
/// drain settle hook, the ledger observer's ticks and the window dispatcher.
#[derive(Default)]
pub struct CutReleases {
    state: Mutex<State>,
}

impl CutReleases {
    /// Whether the dispatcher must leave this input's intent queued.
    pub fn is_parked(&self, event: &str) -> bool {
        self.state
            .lock()
            .is_ok_and(|state| state.parked.contains_key(event))
    }

    /// The Stop boundaries of the cuts this process accepted and still works
    /// on. The timer supervisor's ledger pass admits no system continuation
    /// of a conversation one of them still holds inputs of (ORK-896): its
    /// turn would run ahead of them and count as the cut turn's resume.
    pub fn accepted_cuts(&self) -> Vec<String> {
        self.state
            .lock()
            .map(|state| state.accepted.keys().cloned().collect())
            .unwrap_or_default()
    }

    /// Test-only: accept `cut` with these deadlines, as `accept_from` does.
    #[cfg(test)]
    pub(crate) fn accept_for_tests(&self, cut: &str, accepted: Accepted) {
        self.state
            .lock()
            .unwrap()
            .accepted
            .insert(cut.into(), accepted);
    }

    /// Test-only: park `event` for `cut`, as a pass awaiting the resume does.
    #[cfg(test)]
    pub(crate) fn park_for_tests(&self, event: &str, cut: &str) {
        self.state
            .lock()
            .unwrap()
            .parked
            .insert(event.into(), cut.into());
    }

    /// Accept the candidates cut in `[since_ms, before_ms)` that have an
    /// anchor. Returns how many were newly accepted.
    pub(crate) async fn accept_from(
        &self,
        store: &Store,
        records: Option<&ReleaseInterruptions>,
        source: Option<&str>,
        episodes: &[DrainEpisode],
        (since_ms, before_ms): (Option<i64>, i64),
        now_ms: i64,
    ) -> usize {
        let candidates = match store
            .cut_release_candidates(since_ms, before_ms, CANDIDATES)
            .await
        {
            Ok(candidates) => candidates,
            Err(error) => {
                eprintln!("orkestr-v2-server cut_release_candidates_failed error={error:?}");
                return 0;
            }
        };
        let mut accepted = 0;
        for cut in &candidates {
            let record = if cut.forced {
                None
            } else {
                record_of(records, cut)
            };
            let Some(decision) = accept(cut, record.as_ref(), source, episodes, now_ms) else {
                continue;
            };
            let Ok(mut state) = self.state.lock() else {
                return accepted;
            };
            if state
                .accepted
                .insert(cut.boundary_event_id.clone(), decision)
                .is_none()
            {
                accepted += 1;
                eprintln!(
                    "orkestr-v2-server cut_release_accepted conversation={} run={} boundary={} stop={} resume_wait_ms={}",
                    cut.conversation_id,
                    cut.run_id,
                    cut.boundary_event_id,
                    if cut.forced { "forced-release" } else { "release" },
                    (decision.resume_until_ms - now_ms).max(0)
                );
            }
        }
        accepted
    }

    /// One pass over every accepted cut. Returns how many inputs it released.
    pub async fn pass(&self, store: &Store, now_ms: i64) -> usize {
        let (cuts, skip) = match self.state.lock() {
            Ok(state) => (
                state
                    .accepted
                    .iter()
                    .map(|(cut, accepted)| (cut.clone(), *accepted))
                    .collect::<Vec<_>>(),
                state
                    .retries
                    .iter()
                    .filter(|(_, retry)| retry.due_ms > now_ms)
                    .map(|(event, _)| event.clone())
                    .collect::<HashSet<_>>(),
            ),
            Err(_) => return 0,
        };
        let mut total = 0;
        for (cut, accepted) in cuts {
            if now_ms > accepted.until_ms {
                self.drop_cut(&cut);
                continue;
            }
            let rule = CutPassRule {
                wait_for_resume: accepted.resume_until_ms > now_ms,
                pass_blockers: now_ms >= accepted.block_until_ms,
            };
            let pass = match store.release_cut_holds(&cut, rule, &skip, BATCH).await {
                Ok(pass) => pass,
                Err(error) => {
                    eprintln!(
                        "orkestr-v2-server cut_hold_release_failed boundary={cut} error={error:?}"
                    );
                    continue;
                }
            };
            for hold in &pass.released {
                eprintln!(
                    "orkestr-v2-server cut_hold_released conversation={} message={} boundary={} intent={}",
                    hold.conversation_id,
                    hold.message_id,
                    hold.boundary_event_id,
                    if hold.restored_intent { "restored" } else { "queued" }
                );
            }
            for hold in &pass.retry_queued {
                eprintln!(
                    "INFO orkestr-v2-server cut_hold_retry_queued conversation={} message={} event={} boundary={cut}",
                    hold.conversation_id, hold.message_id, hold.event_id
                );
            }
            total += pass.released.len() + pass.retry_queued.len();
            let Ok(mut state) = self.state.lock() else {
                return total;
            };
            state.parked.retain(|_, parked_cut| parked_cut != &cut);
            for event in &pass.parked {
                state.parked.insert(event.clone(), cut.clone());
            }
            for hold in pass.released.iter().chain(&pass.retry_queued) {
                state.retries.remove(&hold.event_id);
            }
            for event in &pass.refused {
                let retry = state.retries.entry(event.clone()).or_default();
                retry.refusals += 1;
                retry.due_ms = now_ms.saturating_add(retry_after_ms(retry.refusals));
                if retry.refusals == 1 {
                    eprintln!(
                        "ALERT orkestr-v2-server cut_hold_restore_refused boundary={cut} event={event}; retried with backoff, logged once"
                    );
                }
            }
            for hold in &pass.skipped {
                if state
                    .blocked
                    .insert((cut.clone(), format!("skip:{}", hold.event_id)))
                {
                    eprintln!(
                        "ALERT orkestr-v2-server cut_hold_passed_over conversation={} message={} boundary={cut} reason={:?}",
                        hold.conversation_id, hold.message_id,
                        hold.disposition.unwrap_or("input held after the release deadline")
                    );
                }
            }
            if let Some(blocked) = &pass.blocked {
                let key = (cut.clone(), blocked.event_id.clone());
                if !pass.refused.contains(&blocked.event_id) && state.blocked.insert(key) {
                    eprintln!(
                        "orkestr-v2-server cut_hold_kept conversation={} message={} boundary={cut}: it stays held and keeps the later inputs of this cut",
                        blocked.conversation_id, blocked.message_id
                    );
                }
            }
            if pass.remaining == 0 {
                drop(state);
                self.drop_cut(&cut);
            }
        }
        total
    }

    /// Stop working on `cut`: nothing of it stays parked.
    fn drop_cut(&self, cut: &str) {
        if let Ok(mut state) = self.state.lock() {
            let parked = state.parked.len();
            state.parked.retain(|_, parked_cut| parked_cut != cut);
            if state.parked.len() < parked {
                eprintln!(
                    "ALERT orkestr-v2-server cut_hold_unparked boundary={cut}: its deadline passed; its held inputs stay held"
                );
            }
            state.accepted.remove(cut);
            state.blocked.retain(|(blocked_cut, _)| blocked_cut != cut);
        }
    }
}

fn record_of(records: Option<&ReleaseInterruptions>, cut: &CutCandidate) -> Option<RecordedCut> {
    let records = records?;
    let conversation = ConversationId(cut.conversation_id.parse().ok()?);
    let run = RunId(cut.run_id.parse().ok()?);
    records.recorded(&conversation, &run)
}

impl crate::AppState {
    /// Trusted startup, before serving: accept the update's cut(s) and run
    /// the first pass, so the dispatcher finds their intents queued (or
    /// parked). Registers the drain settle hook for a train that aborts while
    /// this process lives. Returns the shared state for the observer's ticks.
    pub async fn start_cut_release(&self, started_ms: i64) -> Arc<CutReleases> {
        let releases = self.cut_releases.clone();
        let source = crate::build_identity::identity()["source_commit"]
            .as_str()
            .map(str::to_owned);
        let previous = self.deploy_drain.take_previous_episode();
        releases
            .accept_from(
                &self.store,
                self.release_interruptions.as_deref(),
                source.as_deref(),
                previous.as_slice(),
                (None, started_ms),
                started_ms,
            )
            .await;
        releases.pass(&self.store, started_ms).await;
        let (store, records, settled, wake) = (
            self.store.clone(),
            self.release_interruptions.clone(),
            releases.clone(),
            self.ledger_dispatch_wake(),
        );
        self.deploy_drain
            .set_settle_hook(Arc::new(move |episode: DrainEpisode| -> SettleFuture {
                let (store, records, releases, wake) = (
                    store.clone(),
                    records.clone(),
                    settled.clone(),
                    wake.clone(),
                );
                Box::pin(async move {
                    let now = crate::deploy_drain::now_ms();
                    releases
                        .accept_from(
                            &store,
                            records.as_deref(),
                            None,
                            &[episode],
                            (Some(episode.since_ms), episode.until_ms.saturating_add(1)),
                            now,
                        )
                        .await;
                    if releases.pass(&store, now).await > 0 {
                        if let Some(wake) = &wake {
                            wake();
                        }
                    }
                })
            }));
        releases
    }
}

#[cfg(test)]
#[path = "cut_release_tests.rs"]
mod tests;
