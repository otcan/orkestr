//! Durable FIFO intake. A browser message never supplies provider authority.
use super::inbox_wait::InboxWait;
use super::*;
use orkestr_v2_application::runtime::{
    AdmissionDisposition, DispatchClaimResult, RuntimeStore, RuntimeStoreError, SessionState,
};
use orkestr_v2_store_sqlite::{ConsumedProviderDispatch, ExecutionConsumption, InboxPoll};
use std::time::Instant;

impl ConfiguredExecution {
    /// Read-only wakeup after native retirement. A held pre-Stop input must not
    /// spend a one-use setup grant or start an idle replacement process.
    pub(super) async fn wait_eligible(
        &self,
        shutdown: &mut watch::Receiver<bool>,
        heartbeat: &mut Instant,
    ) -> Result<bool, &'static str> {
        self.wait_eligible_gated(shutdown, heartbeat, false).await
    }

    /// `wait_eligible` after an accepted turn of this window: a native-attach
    /// hold also ends the wait, and the caller retires the window through its
    /// canonical close (`native_attach`).
    pub(super) async fn wait_eligible_after_turn(
        &self,
        shutdown: &mut watch::Receiver<bool>,
        heartbeat: &mut Instant,
    ) -> Result<bool, &'static str> {
        self.wait_eligible_gated(shutdown, heartbeat, true).await
    }

    async fn wait_eligible_gated(
        &self,
        shutdown: &mut watch::Receiver<bool>,
        heartbeat: &mut Instant,
        after_turn: bool,
    ) -> Result<bool, &'static str> {
        let mut wait = InboxWait::new(&self.store);
        let mut retry_commit = false;
        loop {
            // An execution window accepts follow-up turns until its work
            // deadline; afterwards its owner retires it and a successor resumes.
            if *shutdown.borrow() || self.window.as_ref().is_some_and(|window| window.work_due()) {
                return Ok(false);
            }
            if after_turn && self.native_attach_held() {
                return Ok(false);
            }
            self.maintain(heartbeat).await?;
            let page = self
                .store
                .held_owner_inputs_authenticated(&self.token, &self.config.conversation_id, 0, 1)
                .await
                .map_err(|_| "execution input eligibility unavailable")?;
            if !page.is_valid() || page.conversation_id != self.config.conversation_id {
                return Err("execution input eligibility invalid");
            }
            if page.eligible_input_available {
                return self.provider_input_allowed(None).await;
            }
            let delay = if retry_commit {
                Duration::from_millis(100)
            } else {
                wait.next_idle_retry()
            };
            match self
                .idle_inbox_until(&mut wait, delay, shutdown, heartbeat, || {
                    Ok(!after_turn || !self.native_attach_held())
                })
                .await?
            {
                None => return Ok(false),
                Some(woke) => {
                    if woke || retry_commit {
                        retry_commit = self.store.wait_for_runtime_commit().await.is_err();
                    }
                }
            }
        }
    }

    /// Called only after setup or committed owner acceptance. Core owns the
    /// earliest unconsumed scope sequence; active input is never claimed early.
    pub(super) async fn next(
        &self,
        shutdown: &mut watch::Receiver<bool>,
        heartbeat: &mut Instant,
    ) -> Result<Option<Box<ConsumedProviderDispatch>>, &'static str> {
        self.next_with_liveness(shutdown, heartbeat, || Ok(()))
            .await
    }

    /// A retained child must remain live before claiming the next input. This
    /// callback can only refuse admission; it supplies no provider authority.
    pub(super) async fn next_with_liveness(
        &self,
        shutdown: &mut watch::Receiver<bool>,
        heartbeat: &mut Instant,
        live: impl FnMut() -> Result<(), &'static str>,
    ) -> Result<Option<Box<ConsumedProviderDispatch>>, &'static str> {
        self.next_gated(shutdown, heartbeat, false, live).await
    }

    /// `next_with_liveness` after a completed turn of this window: while a
    /// native-attach hold is active it claims nothing and returns `None`, so
    /// the caller reaps the native tree and closes the window canonically,
    /// as after its last input (`native_attach`). A window's first turn is
    /// never gated: its window was admitted before the hold and has no
    /// canonical close without a turn of its own.
    pub(super) async fn next_after_turn(
        &self,
        shutdown: &mut watch::Receiver<bool>,
        heartbeat: &mut Instant,
        live: impl FnMut() -> Result<(), &'static str>,
    ) -> Result<Option<Box<ConsumedProviderDispatch>>, &'static str> {
        self.next_gated(shutdown, heartbeat, true, live).await
    }

    async fn next_gated(
        &self,
        shutdown: &mut watch::Receiver<bool>,
        heartbeat: &mut Instant,
        after_turn: bool,
        mut live: impl FnMut() -> Result<(), &'static str>,
    ) -> Result<Option<Box<ConsumedProviderDispatch>>, &'static str> {
        let conversation = &self.config.conversation_id;
        let binding = self
            .store
            .ensure_role_bindings(&self.owner, conversation)
            .await
            .map_err(|_| "execution ready binding unavailable")?
            .deep;
        if binding.state != SessionState::Ready {
            return Err("execution binding is not ready for another run");
        }
        let mut wait = InboxWait::new(&self.store);
        'input: loop {
            let claim = loop {
                if *shutdown.borrow()
                    || self.window.as_ref().is_some_and(|window| window.work_due())
                {
                    return Ok(None);
                }
                self.maintain(heartbeat).await?;
                live()?;
                if after_turn && self.native_attach_held() {
                    return Ok(None);
                }
                if !self.provider_input_allowed(None).await? {
                    return Ok(None);
                }
                let delay = match self
                    .store
                    .poll_inbox(
                        &self.owner,
                        conversation,
                        &binding.session_id,
                        Duration::from_secs(60),
                    )
                    .await
                {
                    Ok(InboxPoll::Claimed(claim)) => break claim,
                    Ok(InboxPoll::Empty) => wait.next_idle_retry(),
                    Ok(InboxPoll::Settling(delay)) => delay,
                    Ok(InboxPoll::Leased(delay)) => delay.min(wait.next_idle_retry()),
                    // A contended writer may have prevented a look at the head.
                    Err(RuntimeStoreError::Busy) => Duration::from_millis(100),
                    // Core fences a claim once the window's work deadline has
                    // passed on its clock. The local deadline maps the same
                    // instant and can trail it by a moment: at that edge this
                    // is the window's ordinary end, not a refusal.
                    Err(RuntimeStoreError::Fenced)
                        if self.window.as_ref().is_some_and(|window| {
                            work_deadline_reached(window.work_deadline(), Instant::now())
                        }) =>
                    {
                        eprintln!("owned execution inbox closed at the window work deadline");
                        return Ok(None);
                    }
                    Err(error) => {
                        eprintln!("owned execution inbox claim refused: {error:?}");
                        return Err("execution inbox claim refused");
                    }
                };
                if self
                    .idle_inbox_until(&mut wait, delay, shutdown, heartbeat, || {
                        live()?;
                        Ok(!after_turn || !self.native_attach_held())
                    })
                    .await?
                    .is_none()
                {
                    return Ok(None);
                }
            };
            self.current().await?;
            // The admitted run's lease is capped at the supervisor deadline:
            // admit only on a heartbeat Core accepted just now.
            if !self.accepted_heartbeat(shutdown, heartbeat).await? {
                return Ok(None);
            }
            // The FIFO head can change between the prospective read and claim
            // (parallel slots). Re-evaluate the actual lease before any admission.
            if let Some(proof) = self.provider_input_refusal(&claim.message_id).await? {
                self.store
                    .release_provider_policy_claim(&claim, &proof)
                    .await
                    .map_err(|_| "provider policy claim release refused")?;
                return Ok(None);
            }
            let key = format!("http:{}", claim.message_id);
            let admitted = match self
                .store
                .admit_run(&claim, &binding.session_id, binding.generation, &key)
                .await
            {
                Ok(admitted) => admitted,
                Err(RuntimeStoreError::Fenced) => {
                    // ORK-795: a source continuation (an automatic host result)
                    // whose source run was superseded can never run. Core
                    // retires exactly that input; the window keeps every other
                    // input and claims the next one.
                    if self.retire_superseded(&claim).await? {
                        wait.reset();
                        continue 'input;
                    }
                    return Err("execution admission refused");
                }
                Err(_) => return Err("execution admission refused"),
            };
            if admitted.disposition != AdmissionDisposition::FreshCandidate {
                return Err("execution admission requires reconciliation");
            }
            let DispatchClaimResult::Reserved(reservation) = self
                .store
                .claim_provider_dispatch(&admitted, &key)
                .await
                .map_err(|error| {
                    eprintln!("owned execution reservation refused: {error:?}");
                    "execution reservation refused"
                })?
            else {
                return Err("execution reservation requires reconciliation");
            };
            self.current().await?;
            // Core authenticates inside consumption and every transport fence. This
            // preliminary current-session check is never the authority for a write.
            let ExecutionConsumption::Dispatch(mut capability) = self
                .store
                .consume_execution(&reservation)
                .await
                .map_err(|_| "execution consumption refused")?
            else {
                return Err("execution delivery is uncertain; automatic replay refused");
            };
            self.note_native_attach(&mut capability).await;
            // This writer extends its window while the turn works, so a Deep
            // turn also learns how far, not only the current deadline (which
            // is seconds away for an input joining an idle window, 2026-12-03).
            if let Some(ceiling) = self
                .window
                .as_ref()
                .and_then(|window| window.extension_ceiling_ms())
            {
                capability.set_extension_ceiling_ms(ceiling);
            }
            return Ok(Some(capability));
        }
    }

    /// `true` only when Core retired this exact claim because its source fence
    /// no longer holds. Anything else keeps the original admission refusal.
    async fn retire_superseded(
        &self,
        claim: &orkestr_v2_application::runtime::InboxClaim,
    ) -> Result<bool, &'static str> {
        let retired = self
            .store
            .retire_superseded_source_claim(claim)
            .await
            .map_err(|_| "execution admission refused")?;
        if retired {
            // Identifiers only, never message text.
            eprintln!(
                "owned execution retired a superseded source continuation: message={}",
                claim.message_id
            );
        }
        Ok(retired)
    }
}

pub(super) fn heartbeat_due(previous: Instant, now: Instant) -> bool {
    now.saturating_duration_since(previous) >= Duration::from_secs(10)
}

/// How far the local work deadline may trail Core's view of the same instant.
const WORK_DEADLINE_SKEW: Duration = Duration::from_secs(2);

/// Whether the window's work deadline has been reached, allowing for the
/// local clock trailing Core's by up to `WORK_DEADLINE_SKEW`.
fn work_deadline_reached(deadline: Instant, now: Instant) -> bool {
    now.checked_add(WORK_DEADLINE_SKEW)
        .is_none_or(|edge| edge >= deadline)
}

#[cfg(test)]
mod work_deadline_tests {
    use super::*;

    #[test]
    fn a_claim_fenced_at_the_work_deadline_edge_ends_the_window() {
        let now = Instant::now();
        // Core already saw the deadline; locally it is a moment ahead.
        assert!(work_deadline_reached(now + Duration::from_millis(500), now));
        assert!(work_deadline_reached(now + WORK_DEADLINE_SKEW, now));
        assert!(work_deadline_reached(now, now));
        // Well before the deadline a fenced claim stays a refusal.
        assert!(!work_deadline_reached(
            now + WORK_DEADLINE_SKEW + Duration::from_millis(1),
            now
        ));
        assert!(!work_deadline_reached(now + Duration::from_secs(300), now));
    }
}

#[cfg(all(test, unix))]
#[path = "superseded_source_tests.rs"]
mod superseded_source_tests;

#[cfg(test)]
mod metadata_heartbeat_tests {
    use super::*;

    #[test]
    fn metadata_heartbeat_keeps_original_cadence_past_work_and_cleanup_deadlines() {
        let start = Instant::now();
        let mut heartbeat = start + Duration::from_secs(870);
        // No work/cleanup deadline resets or disables the metadata lease cadence.
        for seconds in 871..=1000 {
            let now = start + Duration::from_secs(seconds);
            let due = heartbeat_due(heartbeat, now);
            assert_eq!(due, seconds % 10 == 0);
            if due {
                heartbeat = now;
            }
        }
    }
}
