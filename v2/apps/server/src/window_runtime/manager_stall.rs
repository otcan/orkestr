//! Bounded retries across a short Root manager stall.
//!
//! Root answers every window's control requests one at a time, so one slow
//! pass (a burst of window binds, child cleanup, CPU pressure) delays every
//! caller at once. A caller whose request is safe to send again (an idempotent
//! mutation, a read-only observation or proof) retries a late or refused
//! connection for up to `STALL_GRACE` instead of pausing its window. Each
//! attempt keeps its own per-call deadline; peer, protocol, refusal and request
//! errors are never retried.
use super::manager_client::ManagerError;
use std::future::Future;
use std::time::{Duration, Instant};

/// Half the 60 s run lease, like the timer heartbeat and idle-check graces.
pub(crate) const STALL_GRACE: Duration = Duration::from_secs(30);
/// Pause between attempts; short against the grace, long against a busy loop.
pub(crate) const RETRY_PAUSE: Duration = Duration::from_millis(250);

/// A late answer or a refused connection: the request may not have been read.
pub(crate) fn transient(error: &ManagerError) -> bool {
    matches!(
        error,
        ManagerError::TransportTimeout | ManagerError::Unavailable
    )
}

/// Run `attempt` with `min(now + per_attempt, until)` as its deadline and
/// repeat it after `RETRY_PAUSE` while it fails transiently and another
/// attempt can still start before `until`. Any other outcome, and the last
/// transient error, is returned unchanged.
pub(crate) async fn across_stall<T, F, Fut>(
    until: Instant,
    per_attempt: Duration,
    attempt: F,
) -> Result<T, ManagerError>
where
    F: FnMut(Instant) -> Fut,
    Fut: Future<Output = Result<T, ManagerError>>,
{
    across_stall_paced(until, per_attempt, RETRY_PAUSE, attempt).await
}

async fn across_stall_paced<T, F, Fut>(
    until: Instant,
    per_attempt: Duration,
    pause: Duration,
    mut attempt: F,
) -> Result<T, ManagerError>
where
    F: FnMut(Instant) -> Fut,
    Fut: Future<Output = Result<T, ManagerError>>,
{
    let mut retries = 0u32;
    loop {
        let deadline = Instant::now()
            .checked_add(per_attempt)
            .map_or(until, |own| own.min(until));
        let result = attempt(deadline).await;
        match &result {
            Err(error) if transient(error) && Instant::now() + pause < until => {
                retries += 1;
                if retries == 1 {
                    eprintln!("manager control {error:?}; retrying across a Root stall");
                }
                tokio::time::sleep(pause).await;
            }
            _ => {
                if retries > 0 {
                    eprintln!(
                        "manager control retried {retries} time(s) across a Root stall: {}",
                        if result.is_ok() {
                            "answered"
                        } else {
                            "gave up"
                        }
                    );
                }
                return result;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    const PAUSE: Duration = Duration::from_millis(2);

    type Outcome = Result<u8, ManagerError>;
    type Script = (RefCell<Vec<Instant>>, RefCell<std::vec::IntoIter<Outcome>>);

    fn scripted(outcomes: Vec<Outcome>) -> Script {
        (RefCell::new(Vec::new()), RefCell::new(outcomes.into_iter()))
    }

    #[tokio::test]
    async fn a_stall_shorter_than_the_grace_is_ridden_out() {
        let (deadlines, outcomes) = scripted(vec![
            Err(ManagerError::TransportTimeout),
            Err(ManagerError::Unavailable),
            Err(ManagerError::TransportTimeout),
            Ok(7),
        ]);
        let until = Instant::now() + Duration::from_secs(5);
        let result = across_stall_paced(until, Duration::from_secs(2), PAUSE, |deadline| {
            deadlines.borrow_mut().push(deadline);
            let next = outcomes.borrow_mut().next().expect("scripted");
            async move { next }
        })
        .await;
        assert_eq!(result, Ok(7));
        assert_eq!(deadlines.borrow().len(), 4);
        // Each attempt keeps its own bound, never past the overall one.
        assert!(deadlines.borrow().iter().all(|deadline| *deadline <= until));
    }

    #[tokio::test]
    async fn definite_errors_are_never_retried() {
        for error in [
            ManagerError::Refused,
            ManagerError::Protocol,
            ManagerError::Peer,
            ManagerError::InvalidRequest,
            ManagerError::Deadline,
        ] {
            let (calls, outcomes) = scripted(vec![Err(error), Ok(1)]);
            let until = Instant::now() + Duration::from_secs(5);
            let result = across_stall_paced(until, Duration::from_secs(2), PAUSE, |deadline| {
                calls.borrow_mut().push(deadline);
                let next = outcomes.borrow_mut().next().expect("scripted");
                async move { next }
            })
            .await;
            assert_eq!(result, Err(error));
            assert_eq!(calls.borrow().len(), 1, "{error:?}");
        }
    }

    #[tokio::test]
    async fn an_unanswered_root_still_fails_once_the_grace_is_spent() {
        let until = Instant::now() + Duration::from_millis(40);
        let attempts = RefCell::new(0u32);
        let result: Result<u8, _> =
            across_stall_paced(until, Duration::from_secs(2), PAUSE, |deadline| {
                *attempts.borrow_mut() += 1;
                assert!(deadline <= until);
                async { Err(ManagerError::TransportTimeout) }
            })
            .await;
        assert_eq!(result, Err(ManagerError::TransportTimeout));
        assert!(Instant::now() + PAUSE >= until);
        assert!(*attempts.borrow() >= 2);
    }

    #[tokio::test]
    async fn a_spent_bound_makes_exactly_one_attempt() {
        let until = Instant::now();
        let attempts = RefCell::new(0u32);
        let result: Result<u8, _> =
            across_stall_paced(until, Duration::from_secs(2), PAUSE, |deadline| {
                *attempts.borrow_mut() += 1;
                assert_eq!(deadline, until);
                async { Err(ManagerError::Unavailable) }
            })
            .await;
        assert_eq!(result, Err(ManagerError::Unavailable));
        assert_eq!(*attempts.borrow(), 1);
    }

    #[test]
    fn only_late_or_refused_connections_are_transient() {
        assert!(transient(&ManagerError::TransportTimeout));
        assert!(transient(&ManagerError::Unavailable));
        for error in [
            ManagerError::Refused,
            ManagerError::Protocol,
            ManagerError::Peer,
            ManagerError::InvalidRequest,
            ManagerError::Deadline,
        ] {
            assert!(!transient(&error));
        }
        assert_eq!(STALL_GRACE, Duration::from_secs(30));
    }
}
