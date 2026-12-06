//! Windows the manager never admitted, and the reconcile log.
//!
//! Core makes an opening durable before manager IPC. When the manager then
//! refuses the admission (2026-10-26: a timer retry reused its failed
//! window's request key and got `idempotency_conflict`), Core's window has no
//! manager record at all. Every reconcile step asked the manager to retire
//! that exact window first, which it refuses (`window_generation`), so the
//! conversation stayed `reconciliation_required` forever.
//!
//! Such a window holds nothing of the manager's: no admission, no budget, no
//! credential (Core never issues one before a fresh manager acknowledgement).
//! Core's failed-open decision is committed locally, without the manager call,
//! only when the manager's own status proves that: its latest window for the
//! conversation is an earlier generation and retired (or it has none), and
//! Core's plan is a failed open whose credential was never issued.
//!
//! The manager refuses such an admission also when its latest window is the
//! direct predecessor that Core already closed but whose manager retirement
//! was refused (2026-10-28: a Fast companion failed at the work deadline, the
//! manager still owned its child and marked the window uncertain). No Core
//! window is unfinished for that predecessor, so nothing reconciled it and the
//! conversation stayed blocked. Before the never-admitted check, the server
//! hands the manager exactly the retirement Core committed for that
//! predecessor (`accepted`/`stopped`, its run and terminal event): the manager
//! then holds it retired and the successor's failed open commits locally.
//!
//! A refusal the opener itself received is the same proof, without waiting:
//! the manager answered `control_refused` with a receipt that excludes the
//! window (2026-11-27: a timer firing released by a turn reconciliation was
//! refused as `input_reused`, and its conversation stayed blocked until the
//! operator reconciled it). `close_refused_admission` commits that failed
//! open at once, recorded as the server's decision, but only for a code about
//! the request itself (`manager_admission.rs`); a refusal that may clear by
//! itself (`window_capacity`), a deadline or an unavailable manager stays
//! uncertain.
use super::super::Controller;
use super::{Actor, Decision, Scope};
use crate::window_runtime::conversation::ConversationController;
use crate::window_runtime::manager_client::{
    ManagerReceipt, RefusedAdmission, TerminalOutcome, Window, WindowState,
};
use orkestr_v2_contracts::{
    ConversationId, ExecutionWindowOpenFailureCause as Cause, ExecutionWindowState,
    ExecutionWindowStatus, ExecutionWindowTerminalOutcome as Outcome,
};
use orkestr_v2_store_sqlite::StrandedExecutionWindow;
use std::{
    collections::HashMap,
    sync::{Mutex, OnceLock},
    time::{Duration, Instant},
};

/// A manager admission in flight has a 5 s client deadline. Waiting well past
/// it before trusting "never admitted" keeps a slow reply from racing the
/// local close.
pub(super) const UNADMITTED_MIN_AGE_MS: i64 = 60_000;
/// One line per window and cause in this period; later repeats are counted.
const LOG_PERIOD: Duration = Duration::from_secs(600);

/// Whether a plan is the shape a never-admitted window can have: a failed
/// open naming no run, whose private credential was never issued.
pub(super) fn unadmitted_shape(plan: &StrandedExecutionWindow) -> bool {
    let (outcome, cause, run, event) = match plan {
        StrandedExecutionWindow::Pending(p) => (
            p.outcome,
            p.open_failure_cause,
            p.prior_run_id.is_some(),
            p.terminal_event_id.is_some(),
        ),
        StrandedExecutionWindow::Reconciled(r) => (
            r.outcome,
            r.open_failure_cause,
            r.prior_run_id.is_some(),
            r.terminal_event_id.is_some(),
        ),
    };
    outcome == Outcome::Failed && cause == Some(Cause::CredentialUnissued) && !run && !event
}

/// The manager's status proves it never admitted `window`: it has nothing
/// for the conversation, or its latest window is an earlier, retired one.
pub(super) fn never_admitted(receipt: &ManagerReceipt, window: &ExecutionWindowStatus) -> bool {
    receipt.never_admitted(&Window {
        window_id: window.window_id,
        generation: window.generation,
    })
}

/// The manager's refusal of this very window's admission is the proof: no
/// admission can still be in flight, so no age applies. The plan must still
/// be the never-admitted shape.
pub(super) fn refused_commit_allowed(
    plan: &StrandedExecutionWindow,
    window: &ExecutionWindowStatus,
    refused: &ManagerReceipt,
) -> bool {
    unadmitted_shape(plan) && never_admitted(refused, window)
}

/// Core may commit this plan without the manager call. Any doubt (no
/// manager answer, a young window, another plan shape) keeps the ordinary
/// manager-first path.
pub(super) fn local_commit_allowed(
    plan: &StrandedExecutionWindow,
    window: &ExecutionWindowStatus,
    now_ms: i64,
    manager: Option<&ManagerReceipt>,
) -> bool {
    candidate(plan, window, now_ms)
        && manager.is_some_and(|receipt| never_admitted(receipt, window))
}

/// The manager's latest window is the retired Core window `window` continues
/// from (its effective predecessor), still
/// awaiting its manager retirement (uncertain or expired, never live). Only
/// for the never-admitted plan shape; Core must still prove the predecessor's
/// committed retirement before anything is sent.
pub(super) fn unretired_predecessor(
    plan: &StrandedExecutionWindow,
    window: &ExecutionWindowStatus,
    now_ms: i64,
    manager: Option<&ManagerReceipt>,
) -> Option<Window> {
    if !candidate(plan, window, now_ms) {
        return None;
    }
    match manager? {
        ManagerReceipt::Window(r)
            if r.window_id != window.window_id
                && r.generation < window.generation
                && restored(plan) == Some(r.window_id)
                && matches!(r.state, WindowState::Reconciliation | WindowState::Expired) =>
        {
            Some(Window {
                window_id: r.window_id,
                generation: r.generation,
            })
        }
        _ => None,
    }
}

/// The retired window Core's failed-open plan continues from (the effective
/// predecessor, skipping earlier failed opens).
fn restored(plan: &StrandedExecutionWindow) -> Option<uuid::Uuid> {
    match plan {
        StrandedExecutionWindow::Pending(p) => p.restored_window_id,
        StrandedExecutionWindow::Reconciled(r) => r.restored_window_id,
    }
}

fn candidate(plan: &StrandedExecutionWindow, window: &ExecutionWindowStatus, now_ms: i64) -> bool {
    unadmitted_shape(plan) && window.opened_at_ms.saturating_add(UNADMITTED_MIN_AGE_MS) <= now_ms
}

impl Controller {
    /// Replay Core's committed retirement of the direct predecessor to a
    /// manager that never recorded it (see `unretired_predecessor`). Best
    /// effort: any refusal leaves the manager-first path to refuse as before.
    pub(super) async fn retire_unretired_predecessor(
        &self,
        browser: &str,
        window: &ExecutionWindowStatus,
        plan: &StrandedExecutionWindow,
        now_ms: i64,
    ) {
        if !candidate(plan, window, now_ms) {
            return;
        }
        let Ok(manager) = self
            .manager
            .for_conversation(window.conversation_id.clone())
        else {
            return;
        };
        let receipt = manager
            .status(
                &format!("predecessor:{}", uuid::Uuid::new_v4()),
                Instant::now() + Duration::from_secs(5),
            )
            .await
            .ok();
        let Some(predecessor) = unretired_predecessor(plan, window, now_ms, receipt.as_ref())
        else {
            return;
        };
        if self
            .replay_committed_predecessor(browser, window, &manager, &predecessor, true)
            .await
        {
            eprintln!(
                "ALERT orkestr-v2-server window_manager_predecessor_retired conversation={} window={} generation={} predecessor={} predecessor_generation={}",
                window.conversation_id,
                window.window_id,
                window.generation,
                predecessor.window_id,
                predecessor.generation,
            );
        }
    }

    pub(in crate::window_runtime) async fn replay_committed_predecessor(
        &self,
        browser: &str,
        window: &ExecutionWindowStatus,
        manager: &crate::window_runtime::manager_client::ManagerClient,
        predecessor: &Window,
        stranded: bool,
    ) -> bool {
        let retirement = match self
            .store
            .closed_execution_window_retirement_authenticated(
                browser,
                &window.conversation_id,
                predecessor.window_id,
                predecessor.generation,
            )
            .await
        {
            Ok(Some(retirement)) => retirement,
            Ok(None) => {
                warn_refused(
                    "predecessor",
                    window,
                    "predecessor has no committed retirement",
                );
                return false;
            }
            Err(_) => {
                warn_refused("predecessor", window, "predecessor retirement unavailable");
                return false;
            }
        };
        let outcome = match retirement.outcome {
            Outcome::Accepted => TerminalOutcome::Accepted,
            Outcome::Stopped => TerminalOutcome::Stopped,
            _ => return false,
        };
        let id = format!("predecessor:{}", uuid::Uuid::new_v4());
        let deadline = Instant::now() + Duration::from_secs(5);
        let receipt = if stranded {
            manager
                .reconcile(
                    &id,
                    predecessor,
                    outcome,
                    Some((retirement.run_id.0, retirement.terminal_event_id)),
                    deadline,
                )
                .await
        } else {
            // The ordinary retirement also verifies the manager's original
            // child reap before it can record this exact committed decision.
            manager
                .retire(
                    &id,
                    predecessor,
                    outcome,
                    retirement.run_id.0,
                    retirement.terminal_event_id,
                    deadline,
                )
                .await
        };
        if receipt.is_err() {
            warn_refused(
                "predecessor",
                window,
                "manager predecessor retirement refused",
            );
        }
        receipt.is_ok()
    }

    pub(in crate::window_runtime) async fn prepare_owner_broker_predecessor(
        &self,
        browser: &str,
        closed: &ExecutionWindowStatus,
    ) -> bool {
        let Ok(manager) = self
            .manager
            .for_conversation(closed.conversation_id.clone())
        else {
            return false;
        };
        match manager
            .status(
                &format!("owner-successor:{}", uuid::Uuid::new_v4()),
                Instant::now() + Duration::from_secs(5),
            )
            .await
        {
            Ok(ManagerReceipt::Idle { .. }) => true,
            Ok(ManagerReceipt::Window(receipt))
                if receipt.generation < closed.generation
                    || (receipt.generation == closed.generation
                        && receipt.window_id == closed.window_id) =>
            {
                receipt.state == WindowState::Retired
                    || self
                        .replay_committed_predecessor(
                            browser,
                            closed,
                            &manager,
                            &Window {
                                window_id: receipt.window_id,
                                generation: receipt.generation,
                            },
                            matches!(
                                receipt.state,
                                WindowState::Reconciliation | WindowState::Expired
                            ),
                        )
                        .await
            }
            _ => false,
        }
    }

    /// The manager refused this conversation's opening for good, with proof
    /// that it never admitted the window (kept by `entry`; only a code about
    /// the request itself counts): close Core's opening as a failed open now,
    /// as the server's decision, so the conversation does not stay blocked
    /// until the owner or the hard deadline decides. Its input is released
    /// (a timer firing gets its one retry) exactly as on every failed open.
    /// Any doubt leaves the window to the ordinary paths. The caller holds
    /// `opening`.
    pub(in crate::window_runtime) async fn close_refused_admission(
        &self,
        browser: &str,
        conversation: &ConversationId,
        entry: &ConversationController,
    ) {
        let Some(refused) = entry
            .take_refused_admission()
            .filter(RefusedAdmission::is_definite)
        else {
            return;
        };
        if self.live_owner(conversation).await {
            return;
        }
        let Ok(Some(status)) = self
            .store
            .execution_window_status_authenticated(browser, conversation)
            .await
        else {
            return;
        };
        if status.window_id != refused.window.window_id
            || status.generation != refused.window.generation
            || status.state == ExecutionWindowState::Closed
        {
            return;
        }
        // Closed static token or `unknown`: never request values.
        eprintln!(
            "ALERT orkestr-v2-server window_admission_refused conversation={} window={} generation={} code={}",
            conversation,
            status.window_id,
            status.generation,
            refused.refusal.reason.as_deref().unwrap_or("unknown"),
        );
        if let Err(cause) = self
            .reconcile_planned(
                browser,
                &status,
                Decision::AbandonUnaccepted,
                // Nobody asked for it: the server's decision, never the owner's.
                Actor::Server,
                Scope::FailedOpenOnly,
                Some(&refused.refusal.receipt),
            )
            .await
        {
            warn_refused("refused_admission", &status, cause);
        }
    }

    /// Before the deadline, only attempt to settle a fresh post's failed
    /// opening when the broker has no admission or no live, spent budget.
    pub(super) async fn recoverable_owner_opening(
        &self,
        browser: &str,
        window: &ExecutionWindowStatus,
        now_ms: i64,
    ) -> Option<ManagerReceipt> {
        if !matches!(
            window.state,
            ExecutionWindowState::Opening | ExecutionWindowState::ReconciliationRequired
        ) || window.opened_at_ms.saturating_add(UNADMITTED_MIN_AGE_MS) > now_ms
            || !self
                .store
                .unfinished_owner_opening_authenticated(browser, Some(window.window_id))
                .await
                .ok()?
        {
            return None;
        }
        let manager = self
            .manager
            .for_conversation(window.conversation_id.clone())
            .ok()?;
        let receipt = manager
            .status(
                &format!("unadmitted-owner:{}", uuid::Uuid::new_v4()),
                Instant::now() + Duration::from_secs(5),
            )
            .await
            .ok()?;
        let unused = matches!(&receipt, ManagerReceipt::Window(r)
            if r.window_id == window.window_id && r.generation == window.generation
                && r.attempts == 0 && r.reserved_bytes == 0
                && r.run_id.is_none() && r.terminal_event_id.is_none()
                && (matches!(r.state, WindowState::Reconciliation | WindowState::Expired)
                    || (r.state == WindowState::Retired && r.outcome == Some(TerminalOutcome::Failed))));
        (never_admitted(&receipt, window) || unused).then_some(receipt)
    }

    /// Ask the manager whether it ever admitted this window (see
    /// `local_commit_allowed`). Only the never-admitted shape asks at all.
    pub(super) async fn manager_never_admitted(
        &self,
        window: &ExecutionWindowStatus,
        plan: &StrandedExecutionWindow,
        now_ms: i64,
    ) -> bool {
        if !candidate(plan, window, now_ms) {
            return false;
        }
        let Ok(manager) = self
            .manager
            .for_conversation(window.conversation_id.clone())
        else {
            return false;
        };
        let receipt = manager
            .status(
                &format!("unadmitted:{}", uuid::Uuid::new_v4()),
                Instant::now() + Duration::from_secs(5),
            )
            .await
            .ok();
        local_commit_allowed(plan, window, now_ms, receipt.as_ref())
    }
}

/// (window, cause) -> (last line, repeats suppressed since).
type Recent = HashMap<(uuid::Uuid, &'static str), (Instant, u64)>;
static RECENT: OnceLock<Mutex<Recent>> = OnceLock::new();

/// Warn about a reconcile step that was refused, at most once per window and
/// cause per period. Identifiers and closed static causes only.
pub(super) fn warn_refused(
    step: &'static str,
    window: &ExecutionWindowStatus,
    cause: &'static str,
) {
    if let Some(line) = rate_limited(window.window_id, cause, Instant::now()) {
        eprintln!(
            "WARN orkestr-v2-server window_reconcile_refused step={step} conversation={} window={} generation={} cause=\"{cause}\"{line}",
            window.conversation_id, window.window_id, window.generation,
        );
    }
}

/// `Some(suffix)` when a line is due; the suffix counts suppressed repeats.
fn rate_limited(window: uuid::Uuid, cause: &'static str, now: Instant) -> Option<String> {
    let mut recent = RECENT.get_or_init(Default::default).lock().ok()?;
    // Bounded: forget entries whose period ended.
    if recent.len() > 1024 {
        recent.retain(|_, (at, _)| now.duration_since(*at) < LOG_PERIOD);
    }
    match recent.get_mut(&(window, cause)) {
        Some((at, suppressed)) if now.duration_since(*at) < LOG_PERIOD => {
            *suppressed = suppressed.saturating_add(1);
            None
        }
        Some((at, suppressed)) => {
            let line = format!(" suppressed={suppressed}");
            *at = now;
            *suppressed = 0;
            Some(line)
        }
        None => {
            recent.insert((window, cause), (now, 0));
            Some(String::new())
        }
    }
}

#[cfg(test)]
#[path = "stranded_unadmitted_tests.rs"]
mod tests;
