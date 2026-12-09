//! Restart-safe controller with authenticated supervisor lifecycle.
//! No browser credentials, instruction cache, caller clock or HTTP dispatch port.
use crate::observability::try_log_line;
use orkestr_v2_application::runtime::RuntimeStoreError;
use orkestr_v2_store_sqlite::history_import::timers::scan_action::TimerWorkKind;
use orkestr_v2_store_sqlite::{history_import::HistoryError, Store};
use std::{collections::HashMap, sync::Arc, time::Duration};
use tokio::time::Instant;
use uuid::Uuid;

mod ledger_pass;
mod pass_deferrals;
use pass_deferrals::PassDeferrals;

#[cfg(test)]
type TestPass = Box<dyn FnMut() -> Result<DurableTick, HistoryError> + Send>;

const PAGE: u16 = 32;
/// Retry spacing for a due occurrence that could not be admitted (for example a
/// changed Stop boundary, a removed conversation or a full window queue).
const RETRY_BASE: Duration = Duration::from_secs(5);
const RETRY_MAX: Duration = Duration::from_secs(15 * 60);

/// The supervisor lease is written 60 s ahead and the heartbeat fires every
/// second, so a store that is briefly locked is survivable: the lease is still
/// valid and no other supervisor can take over inside that window. Give up
/// after half the lease, keeping a margin against the Store's deadline.
const SUPERVISOR_GRACE: Duration = Duration::from_secs(30);

/// A locked or unavailable database is not a revoked credential. Everything
/// else - revocation, fencing, expiry, a stale lease, a changed context - is
/// authority loss and must still stop the controller.
fn supervisor_authority_lost(error: &RuntimeStoreError) -> bool {
    !matches!(
        error,
        RuntimeStoreError::Busy | RuntimeStoreError::Unavailable
    )
}

fn retry_delay(failures: u32) -> Duration {
    RETRY_BASE
        .saturating_mul(1u32 << failures.saturating_sub(1).min(16))
        .min(RETRY_MAX)
}

#[derive(Default, Debug, PartialEq, Eq)]
pub struct DurableTick {
    pub scanned: u32,
    pub admitted: u32,
    /// Not due or concurrently disabled/stopped; no authority is recreated.
    pub deferred: u32,
    /// Runs started by inbound trigger events.
    pub triggered: u32,
    /// Digests created with content.
    pub digests: u32,
    /// Typed mailbox actions; these admit no model or window work.
    pub tracker_actions: u32,
    /// Cross-conversation requests queued, settled or returned (same authority).
    pub thread_asks: u32,
    /// Task ledger system continuations admitted (same authority, ORK-896).
    pub ledger: u32,
}
/// Own exactly one per authenticated supervisor lifecycle. Not a cloned task pool.
pub struct DurableTimerController {
    supervisor: Store,
    after: Option<Uuid>,
    /// Process-local backoff per namespace; never authority, lost on restart.
    backoff: HashMap<Uuid, (u32, Instant)>,
    /// When a window dispatcher runs, each occurrence also queues its Deep turn.
    queue_window: bool,
    wake: Option<Arc<dyn Fn() + Send + Sync>>,
    /// While true (an operator deploy drain) no occurrence fires; due ones
    /// stay due in Core and fire on a later pass or in the next process.
    paused: Option<Arc<dyn Fn() -> bool + Send + Sync>>,
    /// Digests are due at most a few times a day; check twice a minute.
    digest_checked: Option<Instant>,
    tracker_mail: Option<Arc<crate::tracker_mail_runtime::TrackerMailRuntime>>,
    scan_in_progress: Option<Uuid>,
    timeout_retry: Option<Instant>,
    /// Last logged thread-ask refusal, so a lasting one is logged once.
    thread_ask_refusal: Option<String>,
    /// Last logged ledger pass refusal, likewise.
    ledger_refusal: Option<String>,
    /// The release cuts this process accepted (ORK-902): the ledger pass
    /// admits nothing in a conversation they still hold inputs of.
    cut_releases: Option<Arc<crate::cut_release::CutReleases>>,
    /// Rotation over open requests; process-local, never authority.
    thread_ask_cursor: orkestr_v2_store_sqlite::ThreadAskCursor,
    #[cfg(test)]
    pub(crate) test_scan_delay: Option<Duration>,
    #[cfg(test)]
    pub(crate) test_trigger_delay: Option<(Duration, Arc<std::sync::atomic::AtomicBool>)>,
    /// Shortens SUPERVISOR_GRACE so the bound itself is testable in seconds.
    #[cfg(test)]
    pub(crate) test_grace: Option<Duration>,
    /// Stands in for a pass that was not polled for this long and then resumed
    /// into a store call whose own deadline had lapsed meanwhile.
    #[cfg(test)]
    pub(crate) test_unscheduled_pass: Option<Duration>,
    #[cfg(test)]
    test_pass: Option<TestPass>,
    #[cfg(test)]
    test_deferral_log: Option<Box<dyn FnMut(String) -> bool + Send>>,
    /// Records the release cuts each ledger pass got.
    #[cfg(test)]
    pub(crate) test_ledger_cuts: Option<Arc<std::sync::Mutex<Vec<Vec<String>>>>>,
}
const DIGEST_CHECK: Duration = Duration::from_secs(30);
impl DurableTimerController {
    /// A normal/worker Store cannot pass Core's subsequent context validation.
    pub fn new(supervisor: Store) -> Self {
        Self {
            supervisor,
            after: None,
            backoff: HashMap::new(),
            queue_window: false,
            wake: None,
            paused: None,
            digest_checked: None,
            tracker_mail: None,
            scan_in_progress: None,
            timeout_retry: None,
            thread_ask_refusal: None,
            ledger_refusal: None,
            cut_releases: None,
            thread_ask_cursor: Default::default(),
            #[cfg(test)]
            test_scan_delay: None,
            #[cfg(test)]
            test_trigger_delay: None,
            #[cfg(test)]
            test_grace: None,
            #[cfg(test)]
            test_unscheduled_pass: None,
            #[cfg(test)]
            test_pass: None,
            #[cfg(test)]
            test_deferral_log: None,
            #[cfg(test)]
            test_ledger_cuts: None,
        }
    }
    pub(crate) fn with_tracker_mail(
        mut self,
        runtime: Arc<crate::tracker_mail_runtime::TrackerMailRuntime>,
    ) -> Self {
        self.tracker_mail = Some(runtime);
        self
    }
    /// Defer every fire while `paused` answers true (deploy drain).
    pub fn with_pause(mut self, paused: Arc<dyn Fn() -> bool + Send + Sync>) -> Self {
        self.paused = Some(paused);
        self
    }
    /// What the ledger pass gets: the release cuts this process accepted.
    fn release_cuts(&self) -> Vec<String> {
        self.cut_releases
            .as_ref()
            .map(|cuts| cuts.accepted_cuts())
            .unwrap_or_default()
    }
    /// The release cuts this process accepted (ORK-902), for the ledger pass.
    pub(crate) fn with_cut_releases(
        mut self,
        cut_releases: Arc<crate::cut_release::CutReleases>,
    ) -> Self {
        self.cut_releases = Some(cut_releases);
        self
    }
    /// Queue a Deep window intent with every admitted occurrence and wake the
    /// dispatcher. Only the trusted server composition selects this.
    pub fn with_window_dispatch(mut self, wake: Arc<dyn Fn() + Send + Sync>) -> Self {
        self.queue_window = true;
        self.wake = Some(wake);
        self
    }
    /// Test hook: make the next pass check for due digests regardless of spacing.
    #[cfg(test)]
    pub(crate) fn check_digests_next_pass(&mut self) {
        self.digest_checked = None;
    }
    /// One bounded page; cursor is process-local fairness metadata, never authority.
    pub async fn tick(&mut self) -> Result<DurableTick, HistoryError> {
        self.tick_with_completion().await.map(|(tick, _)| tick)
    }
    // Only a completed pass confirms recovery from a store outage.
    async fn tick_with_completion(&mut self) -> Result<(DurableTick, bool), HistoryError> {
        if self.paused.as_ref().is_some_and(|paused| paused()) {
            return Ok((DurableTick::default(), false));
        }
        if self.timeout_retry.is_some_and(|at| at > Instant::now()) {
            return Ok((
                DurableTick {
                    deferred: 1,
                    ..Default::default()
                },
                false,
            ));
        }
        #[cfg(test)]
        if let Some(unscheduled) = self.test_unscheduled_pass.take() {
            tokio::time::sleep(unscheduled).await;
            return Err(HistoryError::Unavailable);
        }
        match tokio::time::timeout(Duration::from_secs(5), self.pass()).await {
            Ok(result) => result.map(|tick| (tick, true)),
            Err(_) => {
                self.timeout_retry = Some(Instant::now() + RETRY_BASE);
                if let Some(namespace) = self.scan_in_progress.take() {
                    self.hold(namespace, Instant::now());
                    self.alert(namespace, "tracker_scan_pass_timed_out");
                    self.after = Some(namespace);
                } else {
                    // A scan may already have committed before triggers/digests
                    // exhausted this pass. Report no withdrawal or delivery.
                    eprintln!(
                        "{}",
                        serde_json::json!({"event":"timer_controller_pass_timeout","retry_after_ms":5000,"receipts_remain_authoritative":true})
                    );
                }
                Ok((
                    DurableTick {
                        deferred: 1,
                        ..Default::default()
                    },
                    false,
                ))
            }
        }
    }
    async fn pass(&mut self) -> Result<DurableTick, HistoryError> {
        #[cfg(test)]
        if let Some(pass) = &mut self.test_pass {
            return pass();
        }
        // Only occurrences that are due by the Store clock are scanned.
        let candidates = self
            .supervisor
            .due_timer_scheduler_candidates(self.after, PAGE)
            .await?;
        let mut next = next_cursor(&candidates);
        let mut result = DurableTick::default();
        let now = Instant::now();
        for namespace in candidates {
            if self
                .backoff
                .get(&namespace)
                .is_some_and(|(_, retry)| *retry > now)
            {
                result.deferred += 1;
                continue;
            }
            // Fresh issuer every time: discovery/UUID alone never grants admission.
            let issuer = match self.supervisor.authorize_timer_scheduler(namespace).await {
                Ok(issuer) => issuer,
                Err(RuntimeStoreError::Unavailable) => return Err(HistoryError::Unavailable),
                Err(RuntimeStoreError::Unauthorized) => return Err(HistoryError::Unauthorized),
                Err(_) => {
                    self.hold(namespace, now);
                    self.alert(namespace, "timer_issuer_refused");
                    result.deferred += 1;
                    continue;
                }
            };
            result.scanned += 1;
            let kind = self.supervisor.timer_work_kind(&issuer, namespace).await;
            let scan = matches!(kind, Ok(TimerWorkKind::TrackerScan));
            if scan {
                self.scan_in_progress = Some(namespace);
            }
            let admission = match kind {
                Ok(TimerWorkKind::Instruction) => self
                    .supervisor
                    .admit_authorized_timer_turn(&issuer, namespace, self.queue_window)
                    .await
                    .map(|r| !r.duplicate),
                Ok(TimerWorkKind::TrackerScan) => match &self.tracker_mail {
                    Some(runtime) => {
                        let result = runtime
                            .run(&self.supervisor, &issuer, namespace)
                            .await
                            .map(|_| true);
                        #[cfg(test)]
                        if let Some(delay) = self.test_scan_delay.take() {
                            tokio::time::sleep(delay).await;
                        }
                        result
                    }
                    None => {
                        self.alert(namespace, "tracker_reader_not_configured");
                        Err(HistoryError::Conflict)
                    }
                },
                Err(error @ (HistoryError::Unavailable | HistoryError::Unauthorized)) => {
                    return Err(error);
                }
                Err(_) => {
                    self.alert(namespace, "timer_work_kind_refused");
                    self.hold(namespace, now);
                    result.deferred += 1;
                    continue;
                }
            };
            match admission {
                Ok(fresh) => {
                    self.backoff.remove(&namespace);
                    if scan {
                        result.tracker_actions += 1;
                    } else if fresh {
                        result.admitted += 1;
                    }
                }
                // Concurrently disabled/stopped, Stop boundary changed or the
                // window queue is full: hold with backoff, recreate nothing.
                Err(_) if scan => {
                    self.hold(namespace, now);
                    self.alert(namespace, "tracker_scan_failed_occurrence_held");
                    result.deferred += 1;
                }
                Err(
                    HistoryError::Conflict | HistoryError::NotFound | HistoryError::Unavailable,
                ) => {
                    self.hold(namespace, now);
                    result.deferred += 1;
                }
                Err(error) => return Err(error),
            }
            // At most one bounded I/O wait per five-second pass. Rotate after
            // this namespace even if the read is held, so other work stays fair.
            if scan {
                self.scan_in_progress = None;
                next = Some(namespace);
                break;
            }
            // Issuer drops here; no instruction or credential is retained locally.
        }
        self.after = next;
        self.triggers(&mut result, now).await?;
        if self
            .digest_checked
            .is_none_or(|at| at.elapsed() >= DIGEST_CHECK)
        {
            result.digests = self.supervisor.generate_timer_digests().await?;
            self.digest_checked = Some(Instant::now());
        }
        let mut asked = false;
        match self
            .supervisor
            .advance_thread_asks(self.queue_window, &mut self.thread_ask_cursor)
            .await
        {
            Ok(tick) => {
                result.thread_asks = tick.queued + tick.settled + tick.returned;
                asked = tick.queued + tick.returned > 0;
                self.thread_ask_refusal = None;
            }
            // Never stops timers: requests stay durable and retry next pass.
            Err(error) => {
                let reason = format!("{error:?}");
                if self.thread_ask_refusal.as_deref() != Some(reason.as_str()) {
                    eprintln!(
                        "{}",
                        serde_json::json!({"event":"thread_ask_pass_refused","reason":reason,"requests_remain_durable":true})
                    );
                    self.thread_ask_refusal = Some(reason);
                }
            }
        }
        let release_cuts = self.release_cuts();
        #[cfg(test)]
        if let Some(seen) = &self.test_ledger_cuts {
            seen.lock().unwrap().push(release_cuts.clone());
        }
        result.ledger = ledger_pass::advance(
            &self.supervisor,
            self.queue_window,
            &release_cuts,
            &mut self.ledger_refusal,
        )
        .await;
        if result.admitted + result.triggered + result.ledger > 0 || asked {
            if let Some(wake) = &self.wake {
                wake();
            }
        }
        Ok(result)
    }
    fn hold(&mut self, namespace: Uuid, now: Instant) {
        let failures = self
            .backoff
            .get(&namespace)
            .map_or(1, |(n, _)| n.saturating_add(1));
        self.backoff
            .insert(namespace, (failures, now + retry_delay(failures)));
    }
    fn alert(&self, namespace: Uuid, reason: &'static str) {
        if let Some(runtime) = &self.tracker_mail {
            runtime.alert(namespace, reason);
        } else {
            eprintln!(
                "{}",
                serde_json::json!({"event":"timer_work_refused","namespace":namespace,"reason":reason,"occurrence_held":true})
            );
        }
    }
    /// Runs for recorded inbound events (new message or email). Same fresh
    /// issuer, backoff and window queue as clock occurrences.
    async fn triggers(
        &mut self,
        result: &mut DurableTick,
        now: Instant,
    ) -> Result<(), HistoryError> {
        #[cfg(test)]
        if let Some((delay, started)) = self.test_trigger_delay.take() {
            started.store(true, std::sync::atomic::Ordering::Relaxed);
            tokio::time::sleep(delay).await;
        }
        for namespace in self
            .supervisor
            .pending_timer_trigger_namespaces(PAGE)
            .await?
        {
            if self
                .backoff
                .get(&namespace)
                .is_some_and(|(_, retry)| *retry > now)
            {
                continue;
            }
            let issuer = match self.supervisor.authorize_timer_scheduler(namespace).await {
                Ok(issuer) => issuer,
                Err(RuntimeStoreError::Unavailable) => return Err(HistoryError::Unavailable),
                Err(RuntimeStoreError::Unauthorized) => return Err(HistoryError::Unauthorized),
                Err(_) => {
                    self.hold(namespace, now);
                    self.alert(namespace, "trigger_issuer_refused");
                    result.deferred += 1;
                    continue;
                }
            };
            match self.supervisor.timer_work_kind(&issuer, namespace).await {
                Ok(TimerWorkKind::Instruction) => {}
                Err(error @ (HistoryError::Unavailable | HistoryError::Unauthorized)) => {
                    return Err(error);
                }
                Ok(TimerWorkKind::TrackerScan) | Err(_) => {
                    self.alert(namespace, "trigger_action_kind_refused");
                    let failures = self.backoff.get(&namespace).map_or(0, |(n, _)| *n) + 1;
                    self.backoff
                        .insert(namespace, (failures, now + retry_delay(failures)));
                    result.deferred += 1;
                    continue;
                }
            }
            match self
                .supervisor
                .admit_authorized_trigger_turn(&issuer, namespace, self.queue_window)
                .await
            {
                Ok(admitted) => {
                    self.backoff.remove(&namespace);
                    result.triggered += u32::from(admitted.is_some_and(|r| !r.duplicate));
                }
                Err(
                    HistoryError::Conflict | HistoryError::NotFound | HistoryError::Unavailable,
                ) => {
                    let failures = self.backoff.get(&namespace).map_or(0, |(n, _)| *n) + 1;
                    self.backoff
                        .insert(namespace, (failures, now + retry_delay(failures)));
                    result.deferred += 1;
                }
                Err(error) => return Err(error),
            }
        }
        Ok(())
    }
    /// How long a store may stay unavailable before the controller gives up.
    fn grace(&self) -> Duration {
        #[cfg(test)]
        if let Some(grace) = self.test_grace {
            return grace;
        }
        SUPERVISOR_GRACE
    }
    /// The caller joins this future before retiring the bound supervisor.
    /// Auth/context failure ends this incarnation; trusted bootstrap can acquire a new one.
    pub async fn run(
        mut self,
        mut shutdown: tokio::sync::watch::Receiver<bool>,
    ) -> Result<(), HistoryError> {
        let mut interval = tokio::time::interval(Duration::from_secs(1));
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        // Refresh a still-current session at startup too; a session may be near
        // expiry when an operator restarts the trusted service. Never resurrect it.
        let started = Instant::now();
        loop {
            match self.supervisor.renew_timer_supervisor_credential().await {
                Ok(_) => break,
                Err(error) if supervisor_authority_lost(&error) => {
                    try_log_line(format!(
                        "timer supervisor authority lost at startup: {error:?}"
                    ));
                    return Err(HistoryError::Unauthorized);
                }
                Err(error) => {
                    if *shutdown.borrow() || started.elapsed() >= self.grace() {
                        eprintln!(
                            "timer supervisor credential unavailable for {}s at startup: {error:?}",
                            started.elapsed().as_secs()
                        );
                        return Err(HistoryError::Unavailable);
                    }
                    eprintln!("timer supervisor credential deferred at startup: {error:?}");
                    tokio::time::sleep(Duration::from_secs(1)).await;
                }
            }
        }
        let mut renewal = tokio::time::Instant::now();
        // Last call the Store accepted. The lease is good for 60 s beyond it.
        let mut accepted = tokio::time::Instant::now();
        #[cfg(test)]
        let mut test_log = self.test_deferral_log.take();
        let mut deferrals = PassDeferrals::new(move |line| {
            #[cfg(test)]
            if let Some(log) = &mut test_log {
                return log(line);
            }
            try_log_line(line)
        });
        loop {
            if *shutdown.borrow() {
                return Ok(());
            }
            tokio::select! {
                biased;
                _ = shutdown.changed() => return Ok(()),
                _=interval.tick()=>{
                    let heartbeat_healthy = match self.supervisor.heartbeat_supervisor().await {
                        Ok(_) => {
                            accepted = tokio::time::Instant::now();
                            true
                        }
                        Err(error) if supervisor_authority_lost(&error) => {
                            try_log_line(format!("timer supervisor authority lost on heartbeat: {error:?}"));
                            return Err(HistoryError::Unauthorized);
                        }
                        Err(error) => {
                            if accepted.elapsed() >= self.grace() {
                                eprintln!(
                                    "timer supervisor heartbeat unavailable for {}s: {error:?}",
                                    accepted.elapsed().as_secs()
                                );
                                return Err(HistoryError::Unavailable);
                            }
                            // Lease still valid; the next tick retries in a second.
                            eprintln!("timer supervisor heartbeat deferred: {error:?}");
                            false
                        }
                    };
                    if *shutdown.borrow() {
                        return Ok(());
                    }
                    if renewal.elapsed() >= Duration::from_secs(3600) {
                        match self.supervisor.renew_timer_supervisor_credential().await {
                            Ok(_) => {
                                renewal = tokio::time::Instant::now();
                                accepted = tokio::time::Instant::now();
                            }
                            Err(error) if supervisor_authority_lost(&error) => {
                                try_log_line(format!("timer supervisor authority lost on credential renewal: {error:?}"));
                                return Err(HistoryError::Unauthorized);
                            }
                            Err(error) => {
                                if accepted.elapsed() >= self.grace() {
                                    eprintln!(
                                        "timer supervisor credential unavailable for {}s: {error:?}",
                                        accepted.elapsed().as_secs()
                                    );
                                    return Err(HistoryError::Unavailable);
                                }
                                // Leave `renewal` unmoved so the next tick retries it.
                                eprintln!("timer supervisor credential renewal deferred: {error:?}");
                            }
                        }
                    }
                    if *shutdown.borrow() {
                        return Ok(());
                    }
                    let pass_started = tokio::time::Instant::now();
                    let pass = self.tick_with_completion().await;
                    // A pass ends within its five-second deadline. Longer means it was
                    // delayed (not polled, or blocked inside a poll), which no store
                    // error below can show.
                    if pass_started.elapsed() >= Duration::from_secs(10) {
                        eprintln!(
                            "timer controller pass stalled for {}s",
                            pass_started.elapsed().as_secs()
                        );
                    }
                    match pass {
                        // NOT a lease renewal. tick() returns Ok without touching the
                        // store when paused, while timeout_retry is pending, and after a
                        // pass timeout, so resetting the window here would let the
                        // controller outlive its real lease without ever renewing.
                        // Only heartbeat_supervisor and renew_timer_supervisor_credential
                        // extend lease_deadline_ms, so only they may move `accepted`.
                        Ok((_, true)) => deferrals.recover(Instant::now()),
                        Ok((_, false)) => {},
                        // Only an unavailable store is transient here: `fn db()` and
                        // `unavailable()` collapse every sqlx failure to this variant,
                        // so a locked database arrives as Unavailable and nothing else
                        // does. Authority errors keep terminating the controller.
                        Err(HistoryError::Unavailable) if accepted.elapsed() < self.grace() => {
                            deferrals.record(Instant::now(), heartbeat_healthy);
                        }
                        // The window can also lapse because this task was delayed
                        // while the store answered everyone else. The
                        // stamp cannot tell that from an outage; the heartbeat can,
                        // and it alone knows whether the lease survived.
                        Err(HistoryError::Unavailable) => {
                            let unrenewed = accepted.elapsed().as_secs();
                            match self.supervisor.heartbeat_supervisor().await {
                                Ok(_) => {
                                    eprintln!(
                                        "timer controller pass deferred after {unrenewed}s without a heartbeat: lease renewed"
                                    );
                                    accepted = tokio::time::Instant::now();
                                    deferrals.record(accepted, true);
                                }
                                Err(error) if supervisor_authority_lost(&error) => {
                                    eprintln!(
                                        "timer supervisor lease lost after {unrenewed}s without a heartbeat: {error:?}"
                                    );
                                    return Err(HistoryError::Unauthorized);
                                }
                                Err(error) => {
                                    eprintln!(
                                        "timer controller pass refused after {unrenewed}s: {error:?}"
                                    );
                                    return Err(HistoryError::Unavailable);
                                }
                            }
                        }
                        Err(HistoryError::Unauthorized) => {
                            try_log_line(format!(
                                "timer supervisor authority lost on controller pass after {}s without renewal: Unauthorized",
                                accepted.elapsed().as_secs()
                            ));
                            return Err(HistoryError::Unauthorized);
                        }
                        Err(error) => {
                            eprintln!(
                                "timer controller pass refused after {}s: {error:?}",
                                accepted.elapsed().as_secs()
                            );
                            return Err(error);
                        }
                    }
                }
            }
        }
    }
}
fn next_cursor(page: &[Uuid]) -> Option<Uuid> {
    if page.len() == usize::from(PAGE) {
        page.last().copied()
    } else {
        None
    }
}
#[cfg(test)]
#[path = "durable_tests.rs"]
mod tests;
