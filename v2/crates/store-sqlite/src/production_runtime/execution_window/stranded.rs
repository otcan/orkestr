//! Audited recovery of a window whose opening process incarnation is gone.
//!
//! `retire_execution_window` needs the exact boot and private credential of the
//! opener, which a restarted process never has. Without this path a window left
//! `reconciliation_required` (for example with proposals still awaiting owner
//! acceptance) blocks every later window of the owner forever.
//!
//! This is owner-authenticated (browser credential, rechecked in the same write
//! transaction) and negative-first: the window must already be marked
//! `reconciliation_required`, its supervisor must still be the window's own
//! incarnation, and every unresolved run must be a completed Deep/Fast proposal
//! awaiting acceptance or a Worker left `cancel_requested` after its lease
//! deadline. Such proposals are explicitly ABANDONED, never accepted and never
//! re-executed; such Workers are FAILED with their cause, never stopped. The
//! private window credential is revoked, so a surviving holder of it is fenced.
//! Inputs admitted to the window that no Deep run consumed are released back to
//! ordinary admission. A window whose open failed before it ran anything of its
//! own is closed as `failed` instead (see `stranded_open.rs`). Every decision
//! leaves an immutable audit row; observations, payloads and receipts are kept.
#[path = "stranded_release_inputs.rs"]
mod release_inputs;
use release_inputs::release_inputs;
#[path = "stranded_plan.rs"]
mod plan;
use super::*;
use orkestr_v2_contracts::{
    ExecutionWindowOpenFailureCause as Cause, ExecutionWindowReconciliation,
    ExecutionWindowReconciliationActor as Actor, ExecutionWindowReconciliationDecision as Decision,
    ExecutionWindowTerminalOutcome as Outcome,
};
use plan::plan_in;

/// Locators for the trusted server's manager step. Not authority: commit
/// revalidates everything under its own write transaction.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StrandedExecutionWindowPlan {
    pub window_id: Uuid,
    pub conversation_id: ConversationId,
    pub generation: u64,
    pub outcome: Outcome,
    /// The window's own last Deep turn; None only for a `failed` open.
    pub prior_run_id: Option<RunId>,
    pub terminal_event_id: Option<EventId>,
    pub abandoned_run_ids: Vec<RunId>,
    pub failed_run_ids: Vec<RunId>,
    pub open_failure_cause: Option<Cause>,
    pub restored_window_id: Option<Uuid>,
    pub hard_deadline_passed: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StrandedExecutionWindow {
    Pending(StrandedExecutionWindowPlan),
    Reconciled(ExecutionWindowReconciliation),
}

struct Abandon {
    run: String,
    completion: String,
    session: String,
    binding_generation: i64,
    /// The owner can read and accept it: it keeps the acceptance grace.
    acceptable: bool,
    worker: bool,
    fast: bool,
}

struct Plan {
    public: StrandedExecutionWindowPlan,
    kind: Kind,
    /// The owner's acceptance grace after the hard deadline has passed.
    abandon_grace_passed: bool,
}

/// Proposals awaiting acceptance stay acceptable this long after their
/// window's hard deadline; only then may the automatic path abandon them.
/// The owner may abandon earlier through the explicit endpoint.
pub(super) const ACCEPTANCE_GRACE_MS: i64 = 86_400_000;

enum Kind {
    Turns(Box<Turns>),
    Open(Box<open::OpenPlan>),
}

struct Turns {
    context: String,
    incarnation: String,
    supervisor_generation: i64,
    credential_hash: String,
    prior_session: String,
    provenance_exists: bool,
    abandon: Vec<Abandon>,
    rejected_model_with_only_fast_proposals: bool,
    fail: Vec<Fail>,
    release: Vec<String>,
    /// Read-only parallel Deep slot runs whose input goes back to the writer
    /// (`(run, event)`): an abandoned slot proposal or a failed slot turn
    /// never answered it (the defer rule, applied after a crash).
    requeue: Vec<(String, String)>,
}

enum Planned {
    Plan(Box<Plan>),
    Replay(ExecutionWindowReconciliation),
}

#[path = "stranded_receipt.rs"]
mod receipt;
use receipt::receipt_in;
#[path = "stranded_open.rs"]
mod open;
#[path = "stranded_worker.rs"]
mod worker;
use worker::{descendants_clear_except, failed_worker, Fail};
#[path = "stranded_commit.rs"]
mod commit;
#[path = "stranded_continuation.rs"]
mod continuation;
#[path = "stranded_lapse.rs"]
mod lapse;
#[path = "stranded_released_resume.rs"]
mod released_resume;
use commit::commit_turns;

fn decision_name(decision: Decision) -> &'static str {
    match decision {
        Decision::AbandonUnaccepted => "abandon_unaccepted",
        Decision::RetireResolved => "retire_resolved",
    }
}
fn actor_name(actor: Actor) -> &'static str {
    match actor {
        Actor::Startup => "startup",
        Actor::Owner => "owner",
        Actor::Server => "server",
    }
}

impl Store {
    /// Every unfinished window of the authenticated owner, oldest first.
    pub async fn unfinished_execution_windows_authenticated(
        &self,
        credential: &str,
    ) -> Result<Vec<ExecutionWindowStatus>> {
        let mut tx = self.pool.begin().await.map_err(db)?;
        let owner = browser_owner(self, &mut tx, credential).await?;
        let rows = sqlx::query("SELECT * FROM execution_windows WHERE owner_id=? AND state!='closed' ORDER BY opened_at_ms,generation")
            .bind(owner.to_string()).fetch_all(&mut *tx).await.map_err(db)?;
        let result = rows.iter().map(status).collect::<Result<Vec<_>>>()?;
        tx.commit().await.map_err(db)?;
        Ok(result)
    }

    /// Read-only preflight used before the manager is asked to release its own
    /// custody. A committed decision is returned as a replay.
    pub async fn plan_stranded_execution_window_authenticated(
        &self,
        credential: &str,
        conversation: &ConversationId,
        window: Uuid,
        generation: u64,
        decision: Decision,
        actor: Actor,
    ) -> Result<StrandedExecutionWindow> {
        let mut tx = self.pool.begin().await.map_err(db)?;
        let owner = browser_owner(self, &mut tx, credential).await?;
        crate::runtime::scope(&mut tx, &owner, conversation).await?;
        let planned = plan_in(&mut tx, &owner, conversation, window, generation, decision).await?;
        let result = match planned {
            Planned::Replay(receipt) => StrandedExecutionWindow::Reconciled(receipt),
            Planned::Plan(plan) => {
                startup_allowed(&plan, actor)?;
                StrandedExecutionWindow::Pending(plan.public)
            }
        };
        tx.commit().await.map_err(db)?;
        Ok(result)
    }

    /// Commit the audited terminal decision planned (and already reported to
    /// the manager) as `expected`. Idempotent: a repeated identical decision
    /// replays the original receipt; a different decision or a changed plan
    /// (for example a concurrent owner acceptance) conflicts without effects.
    pub async fn reconcile_stranded_execution_window_authenticated(
        &self,
        credential: &str,
        expected: &StrandedExecutionWindowPlan,
        decision: Decision,
        actor: Actor,
    ) -> Result<ExecutionWindowReconciliation> {
        if self.authority.is_some() {
            return Err(RuntimeStoreError::Unauthorized);
        }
        let conversation = &expected.conversation_id;
        let mut tx = self.begin_writer().await?;
        let owner = browser_owner(self, &mut tx, credential).await?;
        crate::runtime::scope(&mut tx, &owner, conversation).await?;
        let plan = match plan_in(
            &mut tx,
            &owner,
            conversation,
            expected.window_id,
            expected.generation,
            decision,
        )
        .await?
        {
            Planned::Replay(receipt) => {
                tx.commit().await.map_err(db)?;
                if receipt.outcome != expected.outcome
                    || receipt.prior_run_id != expected.prior_run_id
                    || receipt.terminal_event_id != expected.terminal_event_id
                {
                    return Err(RuntimeStoreError::Conflict);
                }
                return Ok(receipt);
            }
            Planned::Plan(plan) => plan,
        };
        startup_allowed(&plan, actor)?;
        let p = &plan.public;
        // The deadline flag may legitimately flip between plan and commit.
        if p.outcome != expected.outcome
            || p.prior_run_id != expected.prior_run_id
            || p.terminal_event_id != expected.terminal_event_id
            || p.abandoned_run_ids != expected.abandoned_run_ids
            || p.failed_run_ids != expected.failed_run_ids
            || p.open_failure_cause != expected.open_failure_cause
            || p.restored_window_id != expected.restored_window_id
        {
            return Err(RuntimeStoreError::Conflict);
        }
        let clock = now(&mut tx).await?;
        let id = Uuid::new_v4();
        let released = match &plan.kind {
            Kind::Turns(turns) => {
                commit_turns(
                    &mut tx,
                    &owner,
                    conversation,
                    p,
                    turns,
                    id,
                    decision,
                    actor,
                    clock,
                )
                .await?
            }
            Kind::Open(failure) => {
                open::commit(&mut tx, &owner, p, failure, id, decision, actor, clock).await?;
                Vec::new()
            }
        };
        let receipt = receipt_in(&mut tx, &p.window_id.to_string(), false).await?;
        self.commit_inbox(tx, conversation).await.map_err(db)?;
        self.changes.wake_acceptance();
        released_resume::report(&released, p.window_id, id);
        Ok(receipt)
    }
}

/// Slot runs of this incarnation that never answered their input: proposals
/// this plan abandons and failed turns. Each input is still consumed by that
/// run, belongs to this window and was not handed back already.
async fn slot_returns(
    tx: &mut SqliteConnection,
    window: Uuid,
    context: &str,
    incarnation: &str,
    abandon: &[Abandon],
) -> Result<Vec<(String, String)>> {
    if !super::super::parallel_deep::present(tx).await? {
        return Ok(Vec::new());
    }
    let rows = sqlx::query("SELECT r.id,r.event_id,r.state,(SELECT t.terminal_kind FROM production_terminal_evidence t WHERE t.run_id=r.id) AS terminal FROM production_runs r JOIN reasoning_inbox i ON i.event_id=r.event_id AND i.admitted_run_id=r.id AND i.state='consumed' JOIN execution_window_inputs wi ON wi.event_id=r.event_id AND wi.window_id=? WHERE r.context_id=? AND r.incarnation_id=? AND r.role='deep' AND r.deep_slot>0 AND NOT EXISTS(SELECT 1 FROM production_parallel_deep_deferrals d WHERE d.run_id=r.id OR d.event_id=r.event_id) ORDER BY r.scope_sequence")
        .bind(window.to_string()).bind(context).bind(incarnation)
        .fetch_all(&mut *tx).await.map_err(db)?;
    Ok(rows
        .into_iter()
        .filter(|row| {
            let run: String = row.get("id");
            abandon.iter().any(|a| a.run == run)
                || matches!(row.get::<&str, _>("state"), "failed" | "blocked")
                || row.get::<Option<String>, _>("terminal").as_deref() == Some("failed")
        })
        .map(|row| (row.get("id"), row.get("event_id")))
        .collect())
}

/// Inputs admitted to this window but never consumed by a Deep run.
/// An input a parallel slot deferred back to the writer counts as unconsumed:
/// only a canonical run consumes for good.
async fn unconsumed_inputs(tx: &mut SqliteConnection, window: Uuid) -> Result<Vec<String>> {
    let canonical = if super::super::parallel_deep::present(tx).await? {
        format!(" AND {}", super::super::parallel_deep::canonical_run("r"))
    } else {
        String::new()
    };
    sqlx::query_scalar(&format!("SELECT wi.event_id FROM execution_window_inputs wi JOIN reasoning_inbox i ON i.event_id=wi.event_id WHERE wi.window_id=? AND i.state IN ('queued','claimed') AND NOT EXISTS(SELECT 1 FROM production_runs r WHERE r.event_id=wi.event_id AND r.role='deep'{canonical}) ORDER BY i.sequence"))
        .bind(window.to_string()).fetch_all(&mut *tx).await.map_err(db)
}

async fn lapsed_in(tx: &mut SqliteConnection, run: &str) -> Result<bool> {
    let lapsed: i64 =
        sqlx::query_scalar("SELECT count(*) FROM production_run_lapses WHERE run_id=?")
            .bind(run)
            .fetch_one(&mut *tx)
            .await
            .map_err(db)?;
    Ok(lapsed == 1)
}

fn startup_allowed(plan: &Plan, actor: Actor) -> Result<()> {
    // Automatic recovery only after the hard deadline: the window could never
    // have legitimately produced more work. Earlier abandonment is owner-only.
    if actor == Actor::Startup && !plan.public.hard_deadline_passed {
        return Err(RuntimeStoreError::Fenced);
    }
    // A proposal the owner can still accept is never abandoned automatically
    // before the acceptance grace has passed.
    let acceptable = match &plan.kind {
        Kind::Turns(turns) => turns.abandon.iter().any(|a| a.acceptable),
        Kind::Open(_) => false,
    };
    if actor == Actor::Startup && acceptable && !plan.abandon_grace_passed {
        return Err(RuntimeStoreError::Fenced);
    }
    // The server's immediate recovery of a window whose process is provably
    // gone may close it before the deadline. After Deep rejected its model,
    // a legacy Fast proposal with no live Fast scope is unreadable. Allow
    // only those proposals to be released as part of this failed closure.
    let can_release_fast = matches!(&plan.kind, Kind::Turns(turns)
        if turns.rejected_model_with_only_fast_proposals);
    if actor == Actor::Server && !plan.public.abandoned_run_ids.is_empty() && !can_release_fast {
        return Err(RuntimeStoreError::Fenced);
    }
    Ok(())
}
