//! Poll only the Root-observed channel, then issue through the current Deep run.
use super::*;
use crate::window_runtime::manager_client::{ManagedProof, ManagerError};
use crate::window_runtime::manager_stall::{across_stall, RETRY_PAUSE, STALL_GRACE};
use orkestr_v2_store_sqlite::{
    ConsumedManagedOperation, ConsumedProviderDispatch, ManagedOperationConsumption,
    ManagedOperationParent, ManagedOperationSetup,
};
use std::time::Instant;
#[path = "managed_close.rs"]
mod close;
#[path = "managed_pace.rs"]
mod pace;
#[path = "managed_result.rs"]
mod result_release;
#[path = "managed_workers.rs"]
mod workers;

// Only a Root transport timeout or outage identifies a stall. Local work
// deadlines and protocol or authorization refusals keep their own outcomes.
pub(super) const ROOT_STALL: &str = "managed Root control stalled";

fn root_stall(error: ManagerError, local_open: bool) -> bool {
    local_open && crate::window_runtime::manager_stall::transient(&error)
}

#[derive(Clone, Copy, Debug)]
enum ManagedRpc {
    RunOpen,
    Pending,
    Consume,
    Query,
    Renew,
    Result,
}

// Observe only the closed error enum after the RPC has released its resources.
// The original error, deadline and caller's generic pause text remain unchanged.
fn observed_rpc<T>(
    operation: ManagedRpc,
    started: Instant,
    result: Result<T, ManagerError>,
) -> Result<T, ManagerError> {
    if let Err(error) = &result {
        use std::io::Write;
        let _ = writeln!(
            std::io::stderr().lock(),
            "owned_managed_rpc operation={operation:?} outcome={error:?} elapsed_us={}",
            started.elapsed().as_micros()
        );
    }
    result
}

pub(super) struct ManagedTools {
    store: Store,
    credential: String,
    parent: ManagedOperationParent,
    context: std::sync::Arc<crate::window_runtime::context::Context>,
    operation: Option<ConsumedManagedOperation>,
    run_closed: bool,
    workers: workers::NativeWorkers,
    /// Spacing of `managed_pending` checks while no managed call waits.
    pending_pace: pace::PendingPace,
    /// Grace for idle checks and result polls the shared Root queue did not
    /// answer in time (both read-only).
    root_outage: pace::PendingOutage,
}
impl ConfiguredExecution {
    fn managed_enabled(&self) -> bool {
        self.window.is_some()
            && self.config.role == config::ExecutionRole::Deep
            && std::env::var("ORKESTR_V2_MANAGED_OPERATIONS_ENABLED").as_deref() == Ok("1")
    }
    pub(super) fn capture_managed_setup(
        &self,
        grant: &BoundSessionMetadata,
    ) -> Result<(), &'static str> {
        if self.managed_enabled() {
            *self
                .managed_setup
                .lock()
                .map_err(|_| "managed setup unavailable")? = Some(
                ManagedOperationSetup::from_metadata(grant).map_err(|_| "managed setup refused")?,
            );
        }
        Ok(())
    }
    pub(super) async fn prepare_managed(
        &self,
        consumed: &ConsumedProviderDispatch,
    ) -> Result<Option<ManagedTools>, &'static str> {
        if !self.managed_enabled() || consumed.is_stall_resume() {
            return Ok(None);
        }
        let setup = self
            .managed_setup
            .lock()
            .map_err(|_| "managed setup unavailable")?
            .clone()
            .ok_or("managed setup missing")?;
        let parent = self
            .store
            .authorize_managed_operation_parent(&self.token, consumed, &setup)
            .await
            .map_err(|_| "managed parent refused")?;
        let context = self.window.clone().ok_or("managed window missing")?;
        let started = Instant::now();
        let result = async {
            let deadline = super::managed_observation::deadline(
                context.work_deadline(),
                parent.lease_deadline_ms(),
            )?;
            context
                .manager
                .open_managed_run(&self.store, &self.token, &context.window, &parent, deadline)
                .await
        }
        .await;
        observed_rpc(ManagedRpc::RunOpen, started, result)
            .map_err(|_| "managed run observation uncertain")?;
        let selected_budget = std::env::var("ORKESTR_V2_MANAGED_WORKER_EXECUTION_BUDGET_MS")
            .ok()
            .map(|value| {
                value
                    .parse::<u32>()
                    .ok()
                    .filter(|ms| (30_000..=3_600_000).contains(ms))
                    .ok_or("native Worker budget refused")
            })
            .transpose()?;
        let worker_budget = selected_budget.and_then(|ms| {
            self.config
                .worker
                .as_ref()
                .and_then(|policy| policy.native_execution_budget(ms))
        });
        Ok(Some(ManagedTools {
            store: self.store.clone(),
            credential: self.token.clone(),
            parent,
            context,
            operation: None,
            run_closed: false,
            pending_pace: pace::PendingPace::new(Instant::now()),
            root_outage: pace::PendingOutage::default(),
            workers: workers::NativeWorkers::new(
                self.tasks.clone(),
                consumed.provider().run.clone(),
                self.config
                    .worker
                    .as_ref()
                    .is_some_and(|policy| policy.owner_tasks())
                    && std::env::var("ORKESTR_V2_MANAGED_WORKERS_ENABLED").as_deref() == Ok("1"),
                worker_budget,
            ),
        }))
    }
}
impl ManagedTools {
    fn control_deadline(&self) -> Result<Instant, &'static str> {
        super::managed_observation::deadline(
            self.context.work_deadline(),
            self.parent.lease_deadline_ms(),
        )
        .map_err(|_| "managed control deadline passed")
    }

    fn control_attempt(&self) -> Result<super::managed_observation::ControlAttempt, ManagerError> {
        super::managed_observation::attempt(
            self.context.work_deadline(),
            self.parent.lease_deadline_ms(),
        )
    }

    pub(super) async fn refresh_lease(
        &mut self,
        authority: &orkestr_v2_store_sqlite::RunRenewalAuthority,
    ) -> Result<(), &'static str> {
        if self.operation.is_some() {
            let attempt = self
                .control_attempt()
                .map_err(|_| "managed control deadline passed")?;
            let operation = self.operation.as_mut().ok_or("managed operation lost")?;
            let renewal = self
                .store
                .renew_managed_operation(&self.credential, operation, authority)
                .await
                .map_err(|_| "managed scope renewal refused")?;
            let started = Instant::now();
            let result = self
                .context
                .manager
                .renew_managed(
                    &self.store,
                    &self.credential,
                    &self.context.window,
                    operation,
                    &renewal,
                    attempt.until,
                )
                .await;
            observed_rpc(ManagedRpc::Renew, started, result).map_err(|error| {
                if root_stall(error, attempt.local_open()) {
                    ROOT_STALL
                } else {
                    "managed renewal delivery unknown"
                }
            })?;
        }
        self.store
            .refresh_managed_operation_parent(&self.credential, &mut self.parent, authority)
            .await
            .map_err(|_| "managed parent lease transfer refused")
    }
    pub(super) async fn poll(&mut self) -> Result<(), &'static str> {
        if self.workers.pending() {
            self.poll_native_worker().await?;
        }
        if self.operation.is_none() {
            // Root serves every window's control requests one at a time; an
            // idle Deep window checks at most once a second (`managed_pace`).
            if !self.pending_pace.due(Instant::now()) {
                return Ok(());
            }
            let started = Instant::now();
            // A passed work or lease bound still pauses the window at once.
            let attempt = observed_rpc(ManagedRpc::Pending, started, self.control_attempt())
                .map_err(|_| "managed Root source unavailable")?;
            let result = self
                .context
                .manager
                .pending_managed(&self.context.window, attempt.until)
                .await;
            let found = match observed_rpc(ManagedRpc::Pending, started, result) {
                Ok(found) => {
                    self.root_outage.answered();
                    found
                }
                // Root's shared queue did not answer this read-only check in
                // time; nothing changed there. Retry at the idle pace, unless
                // the work or lease bound itself has passed meanwhile.
                Err(error) if self.root_outage.tolerates(error, Instant::now()) => {
                    self.control_deadline()?;
                    self.pending_pace.idle(Instant::now());
                    return Ok(());
                }
                Err(error) if root_stall(error, attempt.local_open()) => return Err(ROOT_STALL),
                Err(_) => return Err("managed Root source unavailable"),
            };
            let Some(request) = found else {
                self.pending_pace.idle(Instant::now());
                return Ok(());
            };
            self.pending_pace.found(Instant::now());
            if request.request.is_native_worker() {
                self.begin_native_worker(request).await?;
                return self.poll_native_worker().await;
            }
            let consumed = self
                .store
                .consume_managed_operation(
                    &self.credential,
                    &self.parent,
                    request.request_id,
                    &request.source,
                    &request.request,
                )
                .await
                .map_err(|_| "managed Core admission refused")?;
            let ManagedOperationConsumption::Operation(operation) = consumed else {
                return Err("managed operation already consumed; reconciliation required");
            };
            self.operation = Some(operation);
            let started = Instant::now();
            let deadline = self.control_deadline()?;
            let result = self
                .context
                .manager
                .start_managed(
                    &self.store,
                    &self.credential,
                    &self.context.window,
                    self.operation.as_ref().ok_or("managed operation lost")?,
                    deadline,
                )
                .await;
            if let Err(error) = observed_rpc(ManagedRpc::Consume, started, result) {
                self.settle_unanswered_consume(error, deadline).await?;
                if self.operation.is_none() {
                    return Ok(());
                }
            }
        }
        let operation = self.operation.as_ref().ok_or("managed operation lost")?;
        if self
            .store
            .managed_operation_live(&self.credential, operation)
            .await
            .is_err()
        {
            self.cancel().await?;
            return Err("managed operation fence closed");
        }
        let started = Instant::now();
        let attempt = self
            .control_attempt()
            .map_err(|_| "managed control deadline passed")?;
        let result = self
            .context
            .manager
            .query_managed(&self.context.window, operation, false, attempt.until)
            .await;
        let receipt = match observed_rpc(ManagedRpc::Query, started, result) {
            Ok(receipt) => {
                self.root_outage.answered();
                receipt
            }
            // A read-only poll: the claim keeps running in Root and the next
            // pass asks again, within the same grace as the idle checks. A
            // passed work or lease bound stays fatal, before and after the
            // pause, so nothing continues past it.
            Err(error) if self.root_outage.tolerates(error, Instant::now()) => {
                let bound = self.control_deadline()?;
                tokio::time::sleep_until((Instant::now() + RETRY_PAUSE).min(bound).into()).await;
                self.control_deadline()?;
                return Ok(());
            }
            Err(error) if root_stall(error, attempt.local_open()) => return Err(ROOT_STALL),
            Err(_) => return Err("managed Root result unknown"),
        };
        if let Some(outcome) = receipt.terminal {
            let result = self
                .store
                .complete_managed_operation(
                    &self.credential,
                    self.operation.take().ok_or("managed operation lost")?,
                    outcome,
                )
                .await
                .map_err(|_| "managed result persistence uncertain")?;
            let started = Instant::now();
            let release = self
                .context
                .manager
                .release_managed_result(
                    &self.store,
                    &self.credential,
                    &self.context.window,
                    &result,
                    self.control_deadline()?,
                )
                .await;
            // A definite refusal fails only this delivery (managed_result.rs).
            let release = observed_rpc(ManagedRpc::Result, started, release);
            if let Err(error) = &release {
                if crate::window_runtime::manager_stall::transient(error) {
                    self.settle_unanswered_release(*error, &result).await;
                    return Ok(());
                }
            }
            if let result_release::Released::Undeliverable(refused) =
                result_release::released(release)?
            {
                eprintln!(
                    "owned execution managed result undeliverable: {} reason={}; run continues",
                    refused.code(),
                    refused.reason().unwrap_or("none")
                );
            }
        }
        Ok(())
    }
    /// Core's consumption got no answer, or the manager refused it. The request
    /// carried its deadline and the manager applies nothing after it, so once
    /// that has passed Root's own record proves whether it was applied: then
    /// the claim's ordinary result follows. If it was never applied, nothing
    /// ran: a claim still pending is cancelled at the manager (its caller is
    /// answered and can file a new request), Core withdraws the operation, and
    /// the run continues. Only when no proof can be read does the window pause
    /// as before (2026-11-20 and 2026-11-22, PA).
    async fn settle_unanswered_consume(
        &mut self,
        error: ManagerError,
        deadline: Instant,
    ) -> Result<(), &'static str> {
        const UNKNOWN: &str = "managed Root delivery unknown; replay refused";
        if error != ManagerError::Refused {
            // An answered refusal was handled already; anything else may still
            // wait in the manager's queue until its deadline.
            tokio::time::sleep_until((deadline + PROOF_MARGIN).into()).await;
        }
        // One control allowance for the proof (and the cancel), inside the
        // window's work and the run's lease.
        // The proof and the cancel only read or settle Root's own record of the
        // claim, so a Root that is still stalled is asked again for up to
        // STALL_GRACE, inside the window's work and the run's lease, before the
        // window pauses. Nothing is delivered twice: an applied claim's result
        // follows, an unapplied one is cancelled at Root before Core withdraws it.
        let until = super::managed_observation::within(
            self.context.work_deadline(),
            self.parent.lease_deadline_ms(),
            STALL_GRACE,
        )
        .map_err(|_| UNKNOWN)?;
        let per_attempt = super::managed_observation::control_allowance();
        let (manager, window) = (&self.context.manager, &self.context.window);
        let operation = self.operation.as_ref().ok_or("managed operation lost")?;
        let proof = across_stall(until, per_attempt, move |deadline| {
            manager.prove_managed(window, operation, false, deadline)
        })
        .await
        .map_err(|_| UNKNOWN)?;
        match unanswered_consume_next(proof) {
            ConsumeNext::Continue => {
                eprintln!("owned execution managed consumption unanswered but applied ({error:?})");
                Ok(())
            }
            ConsumeNext::Withdraw { cancel } => {
                if cancel {
                    let cancelled = across_stall(until, per_attempt, move |deadline| {
                        manager.prove_managed(window, operation, true, deadline)
                    })
                    .await
                    .map_err(|_| UNKNOWN)?;
                    if cancelled == ManagedProof::Applied {
                        // Applied in the meantime after all: its result follows.
                        return Ok(());
                    }
                }
                self.store
                    .withdraw_managed_operation(
                        &self.credential,
                        self.operation.take().ok_or("managed operation lost")?,
                    )
                    .await
                    .map_err(|_| "managed withdrawal persistence uncertain")?;
                eprintln!(
                    "owned execution managed Root request not applied ({error:?}); withdrawn, run continues"
                );
                Ok(())
            }
        }
    }
    pub(super) async fn cancel(&mut self) -> Result<(), &'static str> {
        let unavailable = |error: &ManagerError| matches!(error, ManagerError::Unavailable);
        // One budget for the closure and the cleanup together: a run's
        // cancellation must leave the drain and the lease margin their time.
        let until = Instant::now() + close::CONTROL_BUDGET;
        if !self.run_closed {
            let (manager, window, parent) =
                (&self.context.manager, &self.context.window, &self.parent);
            close::bounded(
                until,
                &close::UNAVAILABLE_BACKOFF,
                unavailable,
                move |deadline| manager.close_managed_run(window, parent, deadline),
            )
            .await
            .map_err(|error| {
                eprintln!("owned execution managed run closure refused: {error:?}");
                "managed run closure uncertain"
            })?;
            self.run_closed = true;
        }
        let Some(operation) = self.operation.as_ref() else {
            return Ok(());
        };
        let (manager, window) = (&self.context.manager, &self.context.window);
        let mut cancel = true;
        loop {
            let receipt = close::bounded(
                until,
                &close::UNAVAILABLE_BACKOFF,
                unavailable,
                move |deadline| manager.query_managed(window, operation, cancel, deadline),
            )
            .await
            .map_err(|error| {
                eprintln!("owned execution managed cancellation cleanup refused: {error:?}");
                "managed cancellation cleanup unknown"
            })?;
            if receipt.terminal.is_some() {
                self.operation = None;
                return Ok(());
            }
            if Instant::now() >= until {
                return Err("managed cancellation cleanup timed out");
            }
            cancel = false;
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }
}

/// Past the consumption deadline the manager's clock has passed it too.
const PROOF_MARGIN: std::time::Duration = std::time::Duration::from_millis(100);

#[derive(Debug, PartialEq, Eq)]
enum ConsumeNext {
    /// Applied: the claim's ordinary result follows.
    Continue,
    /// Never applied: end the claim (cancelling it at the manager first while
    /// its caller still waits) and let the run continue.
    Withdraw { cancel: bool },
}

/// One write per Core operation (its launch fence): a claim that was never
/// applied is withdrawn, never sent again. The agent may file it again.
fn unanswered_consume_next(proof: ManagedProof) -> ConsumeNext {
    match proof {
        ManagedProof::Applied => ConsumeNext::Continue,
        ManagedProof::Pending => ConsumeNext::Withdraw { cancel: true },
        ManagedProof::NotApplied => ConsumeNext::Withdraw { cancel: false },
    }
}

#[cfg(test)]
mod unanswered_consume_tests {
    use super::*;

    #[test]
    fn an_unanswered_consumption_continues_or_is_withdrawn_never_replayed() {
        assert_eq!(
            unanswered_consume_next(ManagedProof::Applied),
            ConsumeNext::Continue
        );
        assert_eq!(
            unanswered_consume_next(ManagedProof::Pending),
            ConsumeNext::Withdraw { cancel: true }
        );
        // 2026-11-22: the caller went away; the manager refused the consumption.
        assert_eq!(
            unanswered_consume_next(ManagedProof::NotApplied),
            ConsumeNext::Withdraw { cancel: false }
        );
    }
}

#[cfg(test)]
mod rpc_diagnostic_tests {
    use super::*;

    #[test]
    fn only_a_transport_failure_with_live_local_authority_marks_a_stall() {
        assert!(!root_stall(ManagerError::Deadline, true)); // preflight or local expiry
        assert!(root_stall(ManagerError::TransportTimeout, true));
        assert!(root_stall(ManagerError::Unavailable, true));
        assert!(!root_stall(ManagerError::TransportTimeout, false));
    }

    #[test]
    fn observation_preserves_each_closed_rpc_error() {
        for operation in [
            ManagedRpc::RunOpen,
            ManagedRpc::Pending,
            ManagedRpc::Consume,
            ManagedRpc::Query,
            ManagedRpc::Renew,
            ManagedRpc::Result,
        ] {
            for error in [
                ManagerError::InvalidRequest,
                ManagerError::Peer,
                ManagerError::Deadline,
                ManagerError::TransportTimeout,
                ManagerError::Unavailable,
                ManagerError::Protocol,
                ManagerError::Refused,
            ] {
                assert_eq!(
                    observed_rpc::<()>(operation, Instant::now(), Err(error)),
                    Err(error)
                );
            }
        }
    }

    #[test]
    fn observation_preserves_success_value() {
        let value = Box::new(17);
        let address = std::ptr::from_ref(value.as_ref());
        let observed = observed_rpc(ManagedRpc::Pending, Instant::now(), Ok(value)).unwrap();
        assert_eq!(std::ptr::from_ref(observed.as_ref()), address);
    }
}
