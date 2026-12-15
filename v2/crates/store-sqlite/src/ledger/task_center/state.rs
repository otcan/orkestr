//! Task Center status precedence. A successful turn only proves execution.
use orkestr_v2_contracts::ledger::{OwnerTaskStatus, RequestState};
use orkestr_v2_contracts::task_center::TaskCenterState::{self, *};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Status {
    pub state: TaskCenterState,
    pub reason: Option<&'static str>,
}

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
    pub work_disposition: Option<String>,
}

pub(super) enum Subject<'a> {
    Task(&'a TaskFacts),
    Request { state: RequestState, expired: bool },
}

pub(super) fn owner_status(facts: &TaskFacts, status: Status) -> OwnerTaskStatus {
    match facts.lifecycle.as_str() {
        "completed" => OwnerTaskStatus::Done,
        "cancelled" => OwnerTaskStatus::Dropped,
        _ if facts.paused || status.state == Waiting => OwnerTaskStatus::Waiting,
        "planned" => OwnerTaskStatus::Planned,
        _ => OwnerTaskStatus::Active,
    }
}

/// Terminal lifecycle wins, followed by pause, ordinary asks, review, recovery,
/// live work, and recorded waits. A current alternative run or queue entry
/// supersedes old recovery evidence. Planned or otherwise unverified work is unknown.
/// Requests use the same snapshot's expiry predicate as the badge and task facts.
pub(super) fn derive_status(subject: Subject<'_>) -> Status {
    let (state, reason) = match subject {
        Subject::Request { state, expired } => match state {
            RequestState::Open if !expired => (NeedsYou, Some("Owner response requested")),
            RequestState::ResponseReceived if !expired => {
                (Waiting, Some("Answer under validation"))
            }
            RequestState::Satisfied => (Completed, Some("Answer accepted")),
            RequestState::Open | RequestState::ResponseReceived | RequestState::Expired => {
                (Unknown, Some("Request expired"))
            }
            RequestState::Declined => (Unknown, Some("Request declined")),
            RequestState::Cancelled => (Unknown, Some("Request cancelled")),
            RequestState::Superseded => (Unknown, Some("Request superseded")),
        },
        Subject::Task(facts) => match facts.lifecycle.as_str() {
            "completed" if facts.has_completion => (Completed, Some("Completion recorded")),
            "completed" => (Unknown, Some("Completion evidence unavailable")),
            "cancelled" => (Unknown, Some("Task cancelled")),
            "active" | "planned" => derive_open_task(facts),
            _ => (Unknown, None),
        },
    };
    Status { state, reason }
}

fn derive_open_task(facts: &TaskFacts) -> (TaskCenterState, Option<&'static str>) {
    if facts.paused {
        return (Idle, Some("Task paused"));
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
        Some("source_superseded" | "no_source_run")
    ) {
        return (Stalled, Some("Continuation needs recovery"));
    }
    if matches!(
        facts.hold.as_deref(),
        Some("conversation_unavailable" | "needs_owner_session")
    ) {
        return (Stalled, Some("Continuation cannot resume"));
    }
    if facts.validating_answer {
        return (Idle, Some("Answer under validation"));
    }
    if facts.latest_run.as_deref() == Some("awaiting_acceptance") {
        return (Idle, Some("Run result awaiting Core acceptance"));
    }
    if !facts.queued && matches!(facts.latest_run.as_deref(), Some("failed" | "blocked")) {
        return (Stalled, Some("Latest linked run failed or was blocked"));
    }
    if facts.work_disposition.as_deref() == Some("unreconciled") {
        return (Stalled, Some("Agent must reconcile the previous work turn"));
    }
    if facts.lifecycle == "planned" {
        (Unknown, Some("Task planned"))
    } else {
        (Idle, None)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn task_center_state_precedence() {
        let mut facts = TaskFacts {
            lifecycle: "completed".into(),
            has_completion: true,
            paused: true,
            ordinary_request: true,
            review_with_result: true,
            review_without_result: true,
            validating_answer: true,
            hold: Some("source_superseded".into()),
            latest_run: Some("failed".into()),
            active_run_id: Some("latest-run".into()),
            queued: true,
            wait_label: Some("Review recorded".into()),
            work_disposition: None,
        };
        let state = |facts: &TaskFacts| derive_status(Subject::Task(facts)).state;
        assert_eq!(state(&facts), Completed);
        facts.has_completion = false;
        assert_eq!(state(&facts), Unknown);
        facts.lifecycle = "cancelled".into();
        assert_eq!(state(&facts), Unknown);
        facts.lifecycle = "active".into();
        assert_eq!(state(&facts), Idle);
        facts.paused = false;
        assert_eq!(state(&facts), NeedsYou);
        facts.ordinary_request = false;
        assert_eq!(state(&facts), ReadyForReview);
        facts.review_with_result = false;
        assert_eq!(state(&facts), NeedsYou);
        facts.review_without_result = false;
        assert_eq!(state(&facts), Working);
        facts.active_run_id = None;
        assert_eq!(state(&facts), Waiting);
        facts.wait_label = None;
        assert_eq!(state(&facts), Stalled);
        facts.hold = None;
        assert_eq!(state(&facts), Idle);
        facts.validating_answer = false;
        facts.queued = false;
        assert_eq!(state(&facts), Stalled);
        facts.latest_run = Some("succeeded".into());
        facts.work_disposition = Some("working_internally".into());
        assert_eq!(state(&facts), Idle);
        facts.work_disposition = Some("unreconciled".into());
        assert_eq!(state(&facts), Stalled);
    }

    #[test]
    fn task_center_request_states() {
        for (state, expired, expected) in [
            (RequestState::Open, false, NeedsYou),
            (RequestState::Open, true, Unknown),
            (RequestState::ResponseReceived, false, Waiting),
            (RequestState::ResponseReceived, true, Unknown),
            (RequestState::Satisfied, false, Completed),
            (RequestState::Declined, false, Unknown),
            (RequestState::Expired, false, Unknown),
        ] {
            assert_eq!(
                derive_status(Subject::Request { state, expired }).state,
                expected
            );
        }
    }
}
