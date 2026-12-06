//! Schedules fingerprint reads for one class of live watches. The message
//! and background queues have separate permits and shares of the read budget.
use super::{
    protocol::Fingerprint,
    watch::{self, Answer},
};
use axum::{http::HeaderMap, Router};
use std::{
    collections::BTreeMap,
    future::{pending, Future},
    pin::Pin,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    time::{Duration, Instant},
};
use tokio::sync::Semaphore;

/// A committed change is read this long after its signal, so that the
/// commit is visible and a burst of commits costs one read.
const DEBOUNCE: Duration = Duration::from_millis(150);
/// One more read this long after the last change of a burst.
const SETTLE: Duration = Duration::from_secs(1);
/// A path is read at most once per this multiple of its last read time...
const COST_FACTOR: u32 = 40;
/// ...and at most every 2 s (the old fastest poll), and never less often
/// than its floor. The first change after a quiet spell is read at once.
const MIN_INTERVAL: Duration = Duration::from_secs(2);
const MAX_INTERVAL: Duration = Duration::from_secs(15);
/// Upper bound for an individual fingerprint read.
const READ_TIMEOUT: Duration = Duration::from_secs(12);
/// Read time a queue may still spend, in seconds; negative means owed.
struct Budget {
    seconds: f64,
    at: Instant,
    rate: f64,
    cap: f64,
}

impl Budget {
    fn new(rate: f64, cap: f64) -> Self {
        Self {
            seconds: cap,
            at: Instant::now(),
            rate,
            cap,
        }
    }

    fn refill(&mut self, now: Instant) {
        let gained = now.saturating_duration_since(self.at).as_secs_f64() * self.rate;
        self.seconds = (self.seconds + gained).min(self.cap);
        self.at = now;
    }

    fn spend(&mut self, elapsed: Duration) {
        self.seconds -= elapsed.as_secs_f64();
    }

    fn ready_at(&self) -> Instant {
        self.at + Duration::from_secs_f64((-self.seconds / self.rate).max(0.0))
    }
}

struct Watched {
    answer: Option<Answer>,
    registered_at: Instant,
    floor: Duration,
    read_at: Option<Instant>,
    cost: Duration,
    /// A read is due no earlier than this (a change was signalled).
    pending: Option<Instant>,
    /// One more read after the last change of a burst.
    settle: Option<Instant>,
}

impl Watched {
    fn new(floor: Duration) -> Self {
        let registered_at = Instant::now();
        Self {
            answer: None,
            registered_at,
            floor,
            read_at: None,
            cost: Duration::ZERO,
            pending: Some(registered_at),
            settle: None,
        }
    }
    fn min_interval(&self) -> Duration {
        (self.cost * COST_FACTOR).clamp(MIN_INTERVAL, MAX_INTERVAL.min(self.floor))
    }
    /// When this path should next be read.
    fn due(&self) -> Instant {
        let Some(read_at) = self.read_at else {
            return self.pending.unwrap_or_else(Instant::now);
        };
        let earliest = read_at + self.min_interval();
        [self.pending, self.settle]
            .into_iter()
            .flatten()
            .map(|at| at.max(earliest))
            .chain([read_at + self.floor])
            .min()
            .unwrap_or(read_at + self.floor)
    }
}

type Read = Pin<Box<dyn Future<Output = (Instant, Duration, Option<Answer>)> + Send>>;

struct InFlight {
    /// Cleared if the client stopped watching this path during the read.
    path: Option<String>,
    result: Read,
    started: Arc<AtomicBool>,
}

pub(super) enum ResultFrame {
    First(Fingerprint, Instant),
    Changed(Fingerprint),
}

pub(super) struct ReadQueue {
    watched: BTreeMap<String, Watched>,
    budget: Budget,
    permits: Arc<Semaphore>,
    in_flight: Option<InFlight>,
}

impl ReadQueue {
    pub(super) fn new(permits: Arc<Semaphore>, rate: f64, cap: f64) -> Self {
        Self {
            watched: BTreeMap::new(),
            budget: Budget::new(rate, cap),
            permits,
            in_flight: None,
        }
    }

    pub(super) fn len(&self) -> usize {
        self.watched.len()
    }

    pub(super) fn contains(&self, path: &str) -> bool {
        self.watched.contains_key(path)
    }

    pub(super) fn insert(&mut self, path: String, floor: Duration) {
        self.watched.insert(path, Watched::new(floor));
    }

    pub(super) fn remove(&mut self, path: &str) {
        self.watched.remove(path);
        if let Some(read) = self
            .in_flight
            .as_mut()
            .filter(|read| read.path.as_deref() == Some(path))
        {
            if read.started.load(Ordering::Relaxed) {
                // Charge work already underway even if its answer is no longer needed.
                read.path = None;
            } else {
                // Drop the permit waiter before it can read an unwatched path.
                self.in_flight = None;
            }
        }
    }

    pub(super) fn signal(&mut self, now: Instant) {
        for watched in self.watched.values_mut() {
            let at = now + DEBOUNCE;
            watched.pending = Some(watched.pending.map_or(at, |p| p.min(at)));
            watched.settle = Some(now + SETTLE);
        }
    }

    /// The read survives losing a select branch, and is dropped with the
    /// queue when the channel closes. One completed read can publish without
    /// waiting for the rest of the queue.
    pub(super) async fn next(
        &mut self,
        router: &Router,
        headers: &HeaderMap,
    ) -> Option<ResultFrame> {
        if self.in_flight.is_none() {
            let Some((path, due)) = self
                .watched
                .iter()
                .map(|(path, w)| (path, w.due()))
                .min_by_key(|(_, due)| *due)
            else {
                return pending().await;
            };
            tokio::time::sleep_until(due.max(self.budget.ready_at()).into()).await;
            let path = path.clone();
            let watched = self.watched.get_mut(&path).expect("scheduled watch");
            let now = Instant::now();
            watched.pending = None;
            if watched.settle.is_some_and(|at| at <= now) {
                watched.settle = None;
            }
            let (permits, router, headers, route) = (
                self.permits.clone(),
                router.clone(),
                headers.clone(),
                path.clone(),
            );
            let started_flag = Arc::new(AtomicBool::new(false));
            let reading = started_flag.clone();
            let result = Box::pin(async move {
                let _permit = permits
                    .acquire()
                    .await
                    .expect("live read semaphore remains open");
                reading.store(true, Ordering::Relaxed);
                let started = Instant::now();
                let answer =
                    tokio::time::timeout(READ_TIMEOUT, watch::read(&router, &headers, &route))
                        .await
                        .ok()
                        .flatten();
                (started, started.elapsed(), answer)
            });
            self.in_flight = Some(InFlight {
                path: Some(path),
                result,
                started: started_flag,
            });
        }
        let (started, cost, answer) = self
            .in_flight
            .as_mut()
            .expect("started read")
            .result
            .as_mut()
            .await;
        let path = self.in_flight.take().and_then(|read| read.path);
        crate::observability::Observer::global()
            .metrics
            .live
            .read(cost);
        self.budget.refill(started);
        self.budget.spend(cost);

        let path = path?;
        let watched = self.watched.get_mut(&path).expect("read still watched");
        watched.cost = cost;
        watched.read_at = Some(started);
        // An unreadable answer keeps the last fingerprint.
        let answer = answer?;
        let fingerprint = Fingerprint {
            path,
            fp: answer.fp.clone(),
        };
        match watched.answer.replace(answer) {
            None => Some(ResultFrame::First(fingerprint, watched.registered_at)),
            Some(previous) if previous.fp != fingerprint.fp => {
                Some(ResultFrame::Changed(fingerprint))
            }
            Some(_) => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_busy_store_costs_a_channel_a_bounded_share_of_read_time() {
        let mut budget = Budget::new(0.05, 1.5);
        let start = budget.at;
        assert_eq!(budget.ready_at(), start);
        budget.spend(Duration::from_secs(2));
        // 0.5 s owed at 5 % of wall time: ten seconds until the next read.
        let wait = budget.ready_at().duration_since(start);
        assert!(wait.abs_diff(Duration::from_secs(10)) < Duration::from_millis(1));
        budget.refill(start + Duration::from_secs(10));
        assert!(budget.seconds.abs() < 1e-9);
        budget.refill(start + Duration::from_secs(1000));
        assert!((budget.seconds - budget.cap).abs() < 1e-9);
    }

    #[tokio::test]
    async fn removing_a_watch_cancels_a_read_waiting_for_a_permit() {
        let path = "/api/v2/sidebar";
        let mut queue = ReadQueue::new(Arc::new(Semaphore::new(0)), 0.04, 1.35);
        queue.insert(path.into(), Duration::from_secs(30));
        let router = Router::new();
        let headers = HeaderMap::new();
        assert!(
            tokio::time::timeout(Duration::from_millis(50), queue.next(&router, &headers))
                .await
                .is_err()
        );
        assert!(queue.in_flight.is_some());
        queue.remove(path);
        assert!(queue.in_flight.is_none());
    }

    #[test]
    fn reads_are_debounced_rate_limited_and_floored() {
        let floor = Duration::from_secs(30);
        let mut watched = Watched::new(floor);
        // A new path is read at once.
        assert!(watched.due() <= Instant::now());
        let read = Instant::now();
        watched.read_at = Some(read);
        watched.pending = None;
        watched.cost = Duration::from_millis(5);
        // Without a change only the floor brings the next read.
        assert_eq!(watched.due(), read + floor);
        // A change is read after the debounce, but not before the minimum
        // interval since the last read.
        watched.pending = Some(read + Duration::from_millis(10));
        assert_eq!(watched.due(), read + MIN_INTERVAL);
        // An expensive read is repeated less often.
        watched.cost = Duration::from_millis(270);
        assert_eq!(
            watched.due(),
            read + Duration::from_millis(270) * COST_FACTOR
        );
        watched.cost = Duration::from_secs(5);
        assert_eq!(watched.due(), read + MAX_INTERVAL);
        // The settle read comes after the burst, no sooner than the minimum.
        watched.cost = Duration::from_millis(5);
        watched.pending = None;
        watched.settle = Some(read + MIN_INTERVAL + SETTLE);
        assert_eq!(watched.due(), read + MIN_INTERVAL + SETTLE);
        watched.settle = Some(read + SETTLE);
        assert_eq!(watched.due(), read + MIN_INTERVAL);
        // A short floor caps the interval.
        let mut v1 = Watched::new(Duration::from_secs(10));
        v1.read_at = Some(read);
        v1.pending = Some(read);
        v1.cost = Duration::from_secs(1);
        assert_eq!(v1.due(), read + Duration::from_secs(10));
    }
}
