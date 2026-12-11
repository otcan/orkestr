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
    pub running: bool,
    pub queued: bool,
    pub latest_run: Option<String>,
    pub hold: Option<String>,
    pub system_deferral: Option<String>,
    pub dependency: bool,
}

pub(super) enum Subject<'a> {
    Task(&'a TaskFacts),
    Request { state: RequestState, expired: bool },
}

pub(super) fn owner_status(facts: &TaskFacts, status: Status) -> OwnerTaskStatus {
    match facts.lifecycle.as_str() {
        "completed" => OwnerTaskStatus::Done,
        "cancelled" => OwnerTaskStatus::Dropped,
        _ if status.state == Waiting => OwnerTaskStatus::Waiting,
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
        return (Waiting, Some("Task paused"));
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

    let hold = facts.hold.as_deref();
    if !facts.running && !facts.queued {
        if matches!(hold, Some("source_superseded" | "no_source_run")) {
            return (Stalled, Some("Continuation needs recovery"));
        }
        if matches!(
            hold,
            Some("conversation_unavailable" | "needs_owner_session")
        ) {
            return (Stalled, Some("Continuation cannot resume"));
        }
        if matches!(facts.latest_run.as_deref(), Some("failed" | "blocked"))
            && facts.system_deferral.is_none()
            && !facts.dependency
            && !facts.validating_answer
            && hold.is_none()
        {
            return (Stalled, Some("Latest linked run failed or was blocked"));
        }
    }
    if facts.running {
        (Working, Some("Linked run is starting or running"))
    } else if facts.queued {
        (Waiting, Some("Continuation queued"))
    } else if facts.validating_answer {
        (Waiting, Some("Answer under validation"))
    } else if facts.dependency {
        (Waiting, Some("Waiting on a recorded condition"))
    } else if let Some(deferral) = facts.system_deferral.as_deref() {
        (Waiting, Some(deferral_reason(deferral)))
    } else if hold == Some("queue_full") {
        (Waiting, Some("Continuation waiting for queue capacity"))
    } else if hold == Some("paused") {
        (Waiting, Some("Continuation paused"))
    } else if facts.latest_run.as_deref() == Some("awaiting_acceptance") {
        (Waiting, Some("Run result awaiting Core acceptance"))
    } else if facts.lifecycle == "planned" {
        (Unknown, Some("Task planned"))
    } else {
        (Unknown, None)
    }
}

fn deferral_reason(deferral: &str) -> &'static str {
    match deferral {
        "paused" => "System continuation paused",
        "not_enrolled" => "System continuation waiting for enrollment",
        "conversation_unavailable" => "System continuation waiting for conversation availability",
        "timers_paused" => "System continuation waiting for timers to resume",
        "hourly_limit" => "System continuation waiting for the hourly limit to reset",
        "daily_limit" => "System continuation waiting for the daily limit to reset",
        "queue_full" => "System continuation waiting for queue capacity",
        "needs_direction" => "System continuation waiting for owner direction",
        "carried" => "System continuation waiting for an existing follow-up",
        "disabled" => "System continuations disabled",
        _ => "System continuation deferred",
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
            running: true,
            queued: true,
            system_deferral: Some("timers_paused".into()),
            dependency: true,
        };
        let state = |facts: &TaskFacts| derive_status(Subject::Task(facts)).state;
        assert_eq!(state(&facts), Completed);
        facts.has_completion = false;
        assert_eq!(state(&facts), Unknown);
        facts.lifecycle = "cancelled".into();
        assert_eq!(state(&facts), Unknown);
        facts.lifecycle = "active".into();
        assert_eq!(state(&facts), Waiting);
        facts.paused = false;
        assert_eq!(state(&facts), NeedsYou);
        facts.ordinary_request = false;
        assert_eq!(state(&facts), ReadyForReview);
        facts.review_with_result = false;
        assert_eq!(state(&facts), NeedsYou);
        facts.review_without_result = false;
        assert_eq!(
            state(&facts),
            Working,
            "a concurrent live run supersedes old recovery evidence"
        );
        facts.running = false;
        assert_eq!(
            state(&facts),
            Waiting,
            "a queued continuation supersedes an old failure"
        );
        facts.queued = false;
        assert_eq!(state(&facts), Stalled);
        facts.hold = Some("queue_full".into());
        assert_eq!(state(&facts), Waiting);
        facts.validating_answer = false;
        facts.hold = None;
        assert_eq!(state(&facts), Waiting);
        facts.dependency = false;
        assert_eq!(state(&facts), Waiting);
        facts.system_deferral = None;
        assert_eq!(state(&facts), Stalled);
        facts.latest_run = Some("succeeded".into());
        assert_eq!(state(&facts), Unknown);
        facts.lifecycle = "planned".into();
        assert_eq!(state(&facts), Unknown);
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
