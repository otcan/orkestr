//! Task Center status precedence. A successful turn only proves execution.
use orkestr_v2_contracts::ledger::{OwnerTaskStatus, RequestState};
use orkestr_v2_contracts::task_center::TaskCenterState::{self, *};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Status {
    pub state: TaskCenterState,
    pub reason: Option<&'static str>,
}

pub(in crate::ledger) use super::super::task_status::TaskFacts;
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

/// Terminal lifecycle wins, followed by pause, ordinary asks, review, live work,
/// recorded waits, and recovery. The repair projection is separate from task status.
/// An open task without current execution or wait evidence is idle.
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
        Subject::Task(facts) => {
            let (display, reason) = super::super::task_status::derive(facts);
            (project(display), reason)
        }
    };
    Status { state, reason }
}

fn project(display: orkestr_v2_contracts::ledger::DisplayState) -> TaskCenterState {
    use orkestr_v2_contracts::ledger::DisplayState as D;
    match display {
        D::NeedsYou => NeedsYou,
        D::Working => Working,
        D::Waiting => Waiting,
        D::Idle | D::Paused | D::Queued => Idle,
        D::ReadyForReview => ReadyForReview,
        D::NeedsRecovery => Stalled,
        D::Completed => Completed,
        D::Planned | D::Cancelled | D::Unknown => Unknown,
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
        assert_eq!(state(&facts), Idle);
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
