use super::{Candidate, OCCURRENCE_GRACE_MS};
use jiff::{civil::Date, tz::TimeZone, Timestamp};
use orkestr_v2_contracts::{
    ledger::{
        AdvisoryCheck, EvidenceInput, EvidenceReceipt, LedgerGoalId, LedgerTaskId, RecordedWait,
        Verification, WorkEvidenceKind, WorkFields,
    },
    task_center::{
        CoreSignalSource, NeglectSignal, SignalEvidence, SignalKind, SignalScope, SignalState,
    },
    ConversationId,
};
use sha2::{Digest, Sha256};
use uuid::Uuid;

pub(super) fn signal(row: Candidate, owner: &str, now: i64) -> Option<NeglectSignal> {
    let conversation_id = ConversationId(Uuid::parse_str(&row.conversation_id).ok()?);
    let scope_id = Uuid::parse_str(&row.scope_id).ok()?;
    let scope = match row.scope.as_str() {
        "task" => SignalScope::Task {
            id: LedgerTaskId(scope_id),
        },
        "goal" => SignalScope::Goal {
            id: LedgerGoalId(scope_id),
        },
        "conversation" => SignalScope::Conversation {
            id: ConversationId(scope_id),
        },
        _ => return None,
    };
    let mut hash = Sha256::new();
    for piece in [owner, &row.scope, &row.scope_id, &row.code, &row.generation] {
        hash.update((piece.len() as u64).to_le_bytes());
        hash.update(piece.as_bytes());
    }
    let key = format!("{:x}", hash.finalize());
    let mut signal = NeglectSignal {
        key,
        conversation_id,
        scope,
        kind: SignalKind::StateUnverifiable,
        state: SignalState::Raised,
        reason: String::new(),
        rationale: String::new(),
        evidence: Vec::new(),
        suggested_next_action: String::new(),
    };
    match populate(&row, now, &mut signal) {
        Ok(true) => Some(signal),
        Ok(false) => None,
        Err(reason) => {
            signal.reason = "Unknown · signal evidence could not be read".into();
            signal.rationale = reason.into();
            signal.suggested_next_action = "Review the stored facts for this scope.".into();
            Some(signal)
        }
    }
}

fn populate(row: &Candidate, now: i64, signal: &mut NeglectSignal) -> Result<bool, &'static str> {
    let (kind, reason, rationale, action) = explanation(row).ok_or("Unknown signal code.")?;
    let fields = row
        .fields
        .as_deref()
        .map(serde_json::from_str::<WorkFields>)
        .transpose()
        .map_err(|_| "Stored work fields could not be decoded.")?;
    let since = timestamp(row.source_ms.ok_or("Missing source timestamp.")?)?;
    let extra_ms = row.extra_ms.map(timestamp).transpose()?;
    let mut evidence = Vec::with_capacity(2);
    for (source, id, ms) in [
        (row.source.as_deref(), row.source_id.as_deref(), Some(since)),
        (
            row.extra_source.as_deref(),
            row.extra_id.as_deref(),
            extra_ms,
        ),
    ] {
        if let (Some(source), Some(id)) = (source, id) {
            let item = pointer(
                source,
                id,
                ms.ok_or("Missing evidence timestamp.")?.as_millisecond(),
                reason,
            )?;
            if !evidence.contains(&item) {
                evidence.push(item);
            }
        }
    }
    let due = fields
        .as_ref()
        .and_then(|f| advisory_due(&f.next_check, now));
    let intentional = fields
        .as_ref()
        .is_some_and(|f| matches!(f.wait, RecordedWait::Conditions { .. }));
    let no_check = fields
        .as_ref()
        .is_some_and(|f| matches!(f.next_check, AdvisoryCheck::NoCheckNeeded));
    let timed = row
        .detail
        .as_deref()
        .and_then(|value| value.parse::<i64>().ok());
    let timer_pending = row.detail.as_deref() == Some("timer_pending");
    if kind == SignalKind::ExternalResponseOverdue {
        timed.map(timestamp).transpose()?;
        if timed.is_none() && due.is_none() && !timer_pending {
            return Ok(false);
        }
    }
    let suppressed = if row.paused {
        Some("The task or objective is paused.")
    } else if row.release_cut {
        Some("The conversation is within release-cut grace.")
    } else if row.runnable || row.continuation {
        Some("Runnable input or an active continuation accounts for the next step.")
    } else if row.future_wait || (intentional && (due == Some(false) || no_check)) {
        Some("There is an intentional wait with a valid check or an explicit no-check condition.")
    } else if matches!(
        kind,
        SignalKind::AgentFinishedObjectiveOpen
            | SignalKind::NoActiveTaskObjectiveOpen
            | SignalKind::ExecutionFailed
    ) && row.live_run
    {
        Some("A live run may account for the next step.")
    } else if matches!(
        kind,
        SignalKind::AgentFinishedObjectiveOpen | SignalKind::NoActiveTaskObjectiveOpen
    ) && !row.timers_paused
        && (row.scheduled_timer || row.pending_timer)
    {
        Some("An enabled timer or an unfinished claim accounts for scheduled work.")
    } else if kind == SignalKind::ExternalResponseOverdue && row.timers_paused {
        Some("The owner paused this conversation's timers.")
    } else if timer_pending {
        Some("An exact, unfinished timer claim accounts for this check.")
    } else if kind == SignalKind::ExternalResponseOverdue
        && timed.map_or(due == Some(false), |ms| {
            now <= ms.saturating_add(OCCURRENCE_GRACE_MS)
        })
    {
        Some("The advisory check date or timed-wait grace has not elapsed.")
    } else if row.code == "retry_recorded" {
        Some("The recorded cut retry is already queued.")
    } else if row.code == "no_progress" && row.detail.as_deref() == Some("observing") {
        Some("Core has yet to record two separated lease observations after the threshold.")
    } else {
        None
    };
    let mut rationale = rationale.to_owned();
    if kind == SignalKind::RunningWithoutVerifiedProgress {
        rationale.push_str(&format!(" The progress clock began at {since}."));
    }
    if let Some(suppression) = suppressed {
        rationale.push(' ');
        rationale.push_str(suppression);
    }
    signal.kind = kind;
    signal.state = if suppressed.is_some() {
        SignalState::Suppressed
    } else {
        SignalState::Raised
    };
    signal.reason = reason.into();
    signal.rationale = rationale;
    signal.evidence = evidence;
    signal.suggested_next_action = action.into();
    Ok(true)
}

fn timestamp(ms: i64) -> Result<Timestamp, &'static str> {
    Timestamp::from_millisecond(ms)
        .map_err(|_| "Evidence timestamp is outside the supported range.")
}

fn advisory_due(check: &AdvisoryCheck, now: i64) -> Option<bool> {
    let AdvisoryCheck::Date { date, timezone, .. } = check else {
        return None;
    };
    let date: Date = date.parse().ok()?;
    let tz = TimeZone::get(timezone).ok()?;
    let today = Timestamp::from_millisecond(now).ok()?.to_zoned(tz).date();
    Some(today > date)
}

fn pointer(
    source: &str,
    id: &str,
    source_ms: i64,
    reason: &str,
) -> Result<SignalEvidence, &'static str> {
    use CoreSignalSource::*;
    let core = match source {
        "inbox_event" => Some(InboxEvent),
        "acceptance_event" => Some(AcceptanceEvent),
        "goal_record" => Some(GoalRecord),
        "window_open_failure" => Some(WindowOpenFailure),
        "cut_retry_disposition" => Some(CutRetryDisposition),
        "timer_claim" => Some(TimerClaim),
        "archive_source" => Some(ArchiveSource),
        _ => None,
    };
    if let Some(kind) = core {
        return Ok(SignalEvidence::Core {
            kind,
            source_id: id.into(),
            source_ms,
        });
    }
    let kind = WorkEvidenceKind::parse(source).ok_or("Unknown evidence kind.")?;
    let verification = if kind == WorkEvidenceKind::Receipt {
        EvidenceReceipt::from_source_id(id).map_or(Verification::Reported, |receipt| {
            Verification::Verified { receipt }
        })
    } else {
        Verification::Reported
    };
    Ok(SignalEvidence::Work {
        evidence: EvidenceInput {
            kind,
            source_id: id.into(),
            source_ms,
            reason: reason.into(),
            verification,
        },
    })
}

fn explanation(row: &Candidate) -> Option<(SignalKind, &'static str, &'static str, &'static str)> {
    use SignalKind::*;
    Some(match row.code.as_str() {
        "finished" => (AgentFinishedObjectiveOpen, "Agent finished with the objective open",
            "Core accepted a linked Deep result. The objective remains open and no recorded next step accounts for it. A result can finish one step or precede an unlinked handoff.",
            "Review the accepted result and record the next step or close the objective."),
        "owner_card" => (OwnerRequestWithoutCard, "Recorded owner condition has no matching card",
            "A structured owner condition references verified work evidence. No card for that question accounts for it. A reworded or off-platform answer may already cover the condition.",
            "Reconcile the condition with the owner’s existing request or answer."),
        "agent_dependency" => (WaitingOnAgent, "Agent dependency is still waiting",
            "The exact M2 task or fact dependency is waiting. A collected result, returned reply or completed upstream task may provide evidence while the required condition remains outstanding.",
            "Check the upstream outcome or reply and reconcile the dependency."),
        "agent_ask" => (WaitingOnAgent, "Thread ask has no recorded outcome",
            "The exact ask has neither an outcome nor a returned or collected receipt. The target may still be working or have answered through another channel.",
            "Review the ask and check whether the target has a result."),
        "external" if row.detail.is_some() => (ExternalResponseOverdue, "Timed wait needs a check",
            "The recorded M2 timed condition is still waiting. Core checks live input, continuations, timer pause and any exact timer claim and outcome. A timer occurrence elsewhere in the thread may be unrelated.",
            "Check the timed condition and update the wait if it has changed."),
        "external" => (ExternalResponseOverdue, "External response check is overdue",
            "The fact dependency is waiting past its advisory date in the recorded time zone. External silence cannot establish whether a response arrived.",
            "Check for the response and reconcile the dependency or its advisory date."),
        "no_progress" => (RunningWithoutVerifiedProgress, "No recent verified progress",
            "Core checked the linked Deep lease history, start receipt, verified marks, accepted results and active workers. Long experiments, uploads or sparse evidence can account for the gap.",
            "Review the live run and record a verified checkpoint when available."),
        "missing_task" => (NoActiveTaskObjectiveOpen, "Open objective has no active task",
            "The owner approved this objective. Core found no active or planned task and checked runs, pending timers, inbox and asks. Early enrollment or unlinked historical work can leave a gap.",
            "Check whether the objective needs a task, a recorded wait or closure."),
        "run_failure" => (ExecutionFailed, "Execution failed",
            match row.detail.as_deref() {
                Some("cancel_unacknowledged") => "Core recorded an unacknowledged Worker cancellation as a failure. The original turn did not supply a stopped or accepted result.",
                Some("lease_expired_process_gone") => "Core recorded a lapse after the lease expired and the process was gone. Work done outside the recorded run may need reconciliation.",
                Some("proposal_execution_missing") => "Core recorded a result proposal whose execution could not be recovered. The proposal alone cannot establish a result.",
                Some("worker_lost") => "Core recorded a lost Worker run. Review the parent turn for independently completed work.",
                _ => "The runtime reports a failed run and no linked replacement accounts for it. Independent work may already have recovered it.",
            },
            "Review the run evidence and decide whether recovery is appropriate."),
        "retry_refused" => (ExecutionFailed, "Release-cut retry was refused",
            "The exact input has a persisted cut retry disposition. It records an admission refusal. The underlying run or window attempt has its own evidence.",
            "Review the disposition and reconcile the held timer occurrence."),
        "retry_recorded" => (ExecutionFailed, "Release-cut retry recorded",
            "An exact replacement intent is queued for the timer occurrence after the earlier failed opening.",
            "Review the replacement intent’s outcome when Core records it."),
        "failed_open" => (ExecutionFailed, "Execution window failed to open",
            "The exact inbox input has a reconciled failed opening and no replacement window is active. The attempt may have ended before any provider started.",
            "Review the failed opening receipt and the input’s current disposition."),
        "withdrawn" => (ExecutionFailed, "Execution intent was withdrawn",
            "The inbox input still waits and its window intent was withdrawn. Core checked retirement, Stop, release-cut grace and replacement work.",
            "Review the withdrawal and reconcile the input."),
        "continuation_failed" => (ExecutionFailed, "Continuation remains held",
            "The ledger records a recovery hold for the same request or live input. A replacement may require an owner decision.",
            "Review the continuation hold and its source input."),
        "unknown_run" => (StateUnverifiable, "Unknown · linked run is unmatched",
            "The ledger links a run ID with no matching runtime row in this owner and conversation. The link or the runtime coverage may be incomplete.",
            "Reconcile the run link with the runtime history."),
        "unknown_acceptance" => (StateUnverifiable, "Unknown · acceptance receipt is missing",
            "The linked run says it succeeded, but no matching Core acceptance receipt establishes that result.",
            "Reconcile the run and its acceptance receipt."),
        "unknown_conflict" => (StateUnverifiable, "Unknown · acceptance conflicts with runtime state",
            "A persisted Core acceptance and the linked run disagree about the result. Check the original event before treating either status as current.",
            "Reconcile the conflicting runtime and acceptance receipts."),
        "unknown_receipt" => (StateUnverifiable, "Unknown · completion evidence is missing",
            "The task is marked completed and its completion evidence is absent. A legacy record may need reconciliation.",
            "Review the task’s completion evidence."),
        "unknown_goal" => (StateUnverifiable, "Unknown · objective status is unverified",
            "The objective state lacks an approval receipt or has an explicit unknown status. Goal text alone cannot establish current work state.",
            "Review the objective and its approval or update its status."),
        "unknown_archive" => (StateUnverifiable, "Unknown · archived history has no current ledger coverage",
            "An older retained archive is the only task context Core found here. Historical text cannot establish current status.",
            "Review whether this conversation has current work to reconcile."),
        _ => return None,
    })
}
