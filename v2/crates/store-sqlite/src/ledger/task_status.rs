//! One task status projection. Callers supply their read snapshot's clock.
use orkestr_v2_contracts::ledger::DisplayState::{self, *};

macro_rules! task_display_columns {
    ($now:literal) => {
        concat!(
            "t.lifecycle,t.control='paused' AS paused,
             coalesce(json_array_length(t.completion,'$.evidence'),0)>0 AS has_completion,
             EXISTS(SELECT 1 FROM ledger_requests r WHERE r.task_id=t.id AND r.owner_id=t.owner_id
                AND r.state='open' AND (r.expires_ms IS NULL OR r.expires_ms>", $now, ") AND r.kind<>'review') AS ordinary_request,
             EXISTS(SELECT 1 FROM ledger_requests r WHERE r.task_id=t.id AND r.owner_id=t.owner_id
                AND r.state='open' AND (r.expires_ms IS NULL OR r.expires_ms>", $now, ") AND r.kind='review'
                AND (nullif(trim(r.context),'') IS NOT NULL OR t.checkpoint IS NOT NULL)) AS review_with_result,
             EXISTS(SELECT 1 FROM ledger_requests r WHERE r.task_id=t.id AND r.owner_id=t.owner_id
                AND r.state='open' AND (r.expires_ms IS NULL OR r.expires_ms>", $now, ") AND r.kind='review'
                AND nullif(trim(r.context),'') IS NULL AND t.checkpoint IS NULL) AS review_without_result,
             EXISTS(SELECT 1 FROM ledger_requests r WHERE r.task_id=t.id AND r.owner_id=t.owner_id
                AND r.state='response_received' AND (r.expires_ms IS NULL OR r.expires_ms>", $now, ")) AS validating_answer,
             (SELECT CASE WHEN p.state='starting' OR (p.state='running' AND p.lease_deadline_ms>", $now, "
                 AND EXISTS(SELECT 1 FROM production_run_leases lease WHERE lease.run_id=p.id
                     AND lease.generation=p.lease_generation AND lease.dispatch_fence=p.dispatch_fence
                     AND lease.purpose='execution' AND lease.lease_deadline_ms=p.lease_deadline_ms)
                 AND NOT EXISTS(SELECT 1 FROM production_acceptances a WHERE a.run_id=p.id)) THEN p.id END
                 FROM ledger_task_runs l LEFT JOIN production_runs p ON p.id=l.run_id
                    AND p.owner_id=l.owner_id AND p.conversation_id=t.conversation_id
                 WHERE l.owner_id=t.owner_id AND l.task_id=t.id
                 ORDER BY l.linked_ms DESC,l.rowid DESC LIMIT 1) AS active_run_id,
             (SELECT p.state FROM ledger_task_runs l LEFT JOIN production_runs p ON p.id=l.run_id AND p.owner_id=l.owner_id
                 WHERE l.owner_id=t.owner_id AND l.task_id=t.id
                 ORDER BY l.linked_ms DESC,l.rowid DESC LIMIT 1) AS latest_run,
             (EXISTS(SELECT 1 FROM ledger_continuations c WHERE c.task_id=t.id AND c.owner_id=t.owner_id
                 AND c.state IN ('pending','queued','carried'))
              OR EXISTS(SELECT 1 FROM ledger_system_continuations s WHERE s.task_id=t.id AND s.owner_id=t.owner_id
                 AND s.state='scheduled' AND s.task_epoch=t.eligibility_epoch AND s.cause='dependency_satisfied' AND s.deferral IS NULL)) AS queued,
             (SELECT c.hold FROM ledger_continuations c WHERE c.task_id=t.id AND c.owner_id=t.owner_id
                 AND c.state='held' ORDER BY c.updated_ms DESC,c.rowid DESC LIMIT 1) AS hold,",
             task_wait_label!(), " AS wait_label"
        )
    };
}
pub(super) use task_display_columns;

#[derive(Clone, Default, sqlx::FromRow)]
pub(super) struct TaskFacts {
    pub lifecycle: String,
    pub has_completion: bool,
    pub paused: bool,
    pub ordinary_request: bool,
    pub review_with_result: bool,
    pub review_without_result: bool,
    pub validating_answer: bool,
    pub active_run_id: Option<String>,
    pub queued: bool,
    pub latest_run: Option<String>,
    pub hold: Option<String>,
    pub wait_label: Option<String>,
}

pub(super) fn derive(facts: &TaskFacts) -> (DisplayState, Option<&'static str>) {
    match facts.lifecycle.as_str() {
        "completed" if facts.has_completion => return (Completed, Some("Completion recorded")),
        "completed" => return (Unknown, Some("Completion evidence unavailable")),
        "cancelled" => return (Cancelled, Some("Task cancelled")),
        "active" | "planned" => {}
        _ => return (Unknown, None),
    }
    if facts.paused {
        return (Paused, Some("Task paused"));
    }
    if facts.ordinary_request {
        return (NeedsYou, Some("Owner response requested"));
    }
    if facts.review_with_result {
        return (ReadyForReview, Some("Owner review requested"));
    }
    if facts.review_without_result {
        return (NeedsYou, Some("Review requested, result unavailable"));
    }
    if facts.active_run_id.is_some() {
        return (Working, Some("Linked run is starting or running"));
    }
    if facts.wait_label.is_some() {
        return (Waiting, None);
    }
    if matches!(
        facts.hold.as_deref(),
        Some(
            "source_superseded"
                | "no_source_run"
                | "conversation_unavailable"
                | "needs_owner_session"
        )
    ) {
        return (NeedsRecovery, Some("Continuation needs recovery"));
    }
    if facts.validating_answer {
        return (Idle, Some("Answer under validation"));
    }
    if facts.latest_run.as_deref() == Some("awaiting_acceptance") {
        return (Idle, Some("Run result awaiting Core acceptance"));
    }
    if !facts.queued && matches!(facts.latest_run.as_deref(), Some("failed" | "blocked")) {
        return (
            NeedsRecovery,
            Some("Latest linked run failed or was blocked"),
        );
    }
    if facts.lifecycle == "planned" {
        (Planned, Some("Task planned"))
    } else {
        (Idle, None)
    }
}
