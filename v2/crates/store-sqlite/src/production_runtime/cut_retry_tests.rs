use super::*;
use crate::history_import::timers::TimerSchedule;
use crate::{ExecutionConsumption, Store, StrandedExecutionWindow};
use orkestr_v2_application::runtime::{RuntimeStore, RuntimeStoreError};
use orkestr_v2_contracts::{
    ExecutionWindowReconciliationActor as Actor, ExecutionWindowReconciliationDecision as Decision,
    ExecutionWindowStatus, ExecutionWindowTerminalOutcome as Outcome,
};
use std::time::Duration;

struct Incident {
    case: LedgerCase,
    conversation: ConversationId,
    timer: ExecutionWindowRequest,
    namespace: Uuid,
    claim: String,
    next_due: Option<i64>,
    cut: String,
    cut_run: Uuid,
    last_window: Uuid,
}

impl Incident {
    async fn new() -> Self {
        Self::with_schedule(TimerSchedule::Interval { every_ms: 60_000 }).await
    }

    async fn with_schedule(schedule: TimerSchedule) -> Self {
        Self::with_schedule_and_later_input(schedule, None).await.0
    }

    async fn with_schedule_and_later_input(
        schedule: TimerSchedule,
        later_key: Option<&str>,
    ) -> (Self, Option<Uuid>) {
        let (case, conversation, cut_run) = busy().await;
        let message = case
            .timer_input_with_schedule(&conversation, "failed-opens", schedule)
            .await;
        let event: Uuid = event_of(&case, message).await.parse().unwrap();
        let (claim, namespace, next_due): (String, String, Option<i64>) = sqlx::query_as(
            "SELECT i.claim_id,i.namespace,t.next_due_ms FROM dormant_timer_inputs i
             JOIN dormant_timers t ON t.owner_id=i.owner_id AND t.namespace=i.namespace
             WHERE i.message_id=?",
        )
        .bind(message.to_string())
        .fetch_one(&case.store().pool)
        .await
        .unwrap();
        let mut timer = ExecutionWindowRequest {
            request_key: format!("timer-window:{event}"),
            input_message_id: MessageId(message),
            input_event_id: EventId(event),
            input_request_key: format!("timer:{claim}"),
            expected_generation: 0,
            window_id: None,
            predecessor_window_id: None,
        };
        let first = dispatch(&case, &conversation, &timer).await.unwrap();
        fail_open(&case, &conversation, &first, &timer.input_event_id).await;
        timer.request_key.push_str(":retry1");
        timer.expected_generation = first.generation;
        timer.predecessor_window_id = Some(first.window_id);
        let second = dispatch(&case, &conversation, &timer).await.unwrap();
        fail_open(&case, &conversation, &second, &timer.input_event_id).await;
        assert_eq!(intent(&case, message).await.1, "dispatched");
        let later = match later_key {
            Some(key) => Some(owner_input(&case, &conversation, key).await),
            None => None,
        };
        case.stop_turn(&conversation, &release_key(cut_run), Cut::Guarded)
            .await;
        let cut = boundary(&case, cut_run).await;
        assert!(held(&case, message).await);
        (
            Self {
                case,
                conversation,
                timer,
                namespace: namespace.parse().unwrap(),
                claim,
                next_due,
                cut,
                cut_run,
                last_window: second.window_id,
            },
            later,
        )
    }

    async fn pass(&self, wait: bool, deadline_passed: bool) -> CutReleasePass {
        self.case
            .store()
            .release_cut_holds(&self.cut, rule(wait, deadline_passed), &HashSet::new(), 50)
            .await
            .unwrap()
    }

    async fn resume(&self) {
        resume(&self.case, &self.conversation, self.cut_run).await;
        self.case
            .start_turn(&self.conversation, "resume-after-wait")
            .await;
    }

    fn retry(&self) -> ExecutionWindowRequest {
        ExecutionWindowRequest {
            request_key: format!("cut-retry:{}:{}", self.cut, self.claim),
            expected_generation: 2,
            predecessor_window_id: Some(self.last_window),
            ..self.timer.clone()
        }
    }

    async fn run_count(&self) -> i64 {
        sqlx::query_scalar("SELECT count(*) FROM production_runs WHERE event_id=? OR message_id=?")
            .bind(self.timer.input_event_id.to_string())
            .bind(self.timer.input_message_id.to_string())
            .fetch_one(&self.case.store().pool)
            .await
            .unwrap()
    }

    async fn disposition(&self) -> String {
        sqlx::query_scalar("SELECT reason FROM owner_input_retirements WHERE event_id=?")
            .bind(self.timer.input_event_id.to_string())
            .fetch_one(&self.case.store().pool)
            .await
            .unwrap()
    }

    async fn bind_retry(&self) -> Store {
        let status = dispatch(&self.case, &self.conversation, &self.retry())
            .await
            .unwrap();
        let supervisor = self.case.provider_supervisor();
        let grant = supervisor
            .issue_execution_window_credential(
                self.case.token(),
                status.window_id,
                status.generation,
                "synthetic-cut-retry",
                status.expires_at_ms,
                &"a".repeat(64),
            )
            .await
            .unwrap();
        let bound = supervisor
            .bind_execution_window(self.case.token(), &grant)
            .await
            .unwrap();
        bound
            .activate_execution_window(
                grant.credential(),
                status.window_id,
                status.generation,
                "synthetic-cut-retry",
            )
            .await
            .unwrap();
        bound
    }
}

async fn dispatch(
    case: &LedgerCase,
    conversation: &ConversationId,
    request: &ExecutionWindowRequest,
) -> Result<ExecutionWindowStatus, RuntimeStoreError> {
    case.store()
        .admit_execution_window_authenticated(case.browser(), conversation, request)
        .await
        .map(|receipt| receipt.status)
}

async fn fail_open(
    case: &LedgerCase,
    conversation: &ConversationId,
    status: &ExecutionWindowStatus,
    event: &EventId,
) {
    let store = case.store();
    store
        .reconcile_execution_window_authenticated(
            case.browser(),
            conversation,
            status.window_id,
            status.generation,
        )
        .await
        .unwrap();
    let decision = Decision::AbandonUnaccepted;
    let actor = Actor::Owner;
    let StrandedExecutionWindow::Pending(plan) = store
        .plan_stranded_execution_window_authenticated(
            case.browser(),
            conversation,
            status.window_id,
            status.generation,
            decision,
            actor,
        )
        .await
        .unwrap()
    else {
        panic!("failed window must be pending")
    };
    let receipt = store
        .reconcile_stranded_execution_window_authenticated(case.browser(), &plan, decision, actor)
        .await
        .unwrap();
    assert_eq!(receipt.outcome, Outcome::Failed);
    assert_eq!(
        &receipt.released_input_event_ids,
        std::slice::from_ref(event)
    );
}

#[tokio::test]
async fn two_failed_opens_then_cut_and_late_resume_queue_one_retry_for_the_same_occurrence() {
    let incident = Incident::new().await;
    let message = incident.timer.input_message_id.0;
    let timers = incident
        .case
        .store()
        .conversation_timer_inputs(
            incident.case.browser(),
            incident.case.owner(),
            &incident.conversation,
            0,
            10,
        )
        .await
        .unwrap();
    assert!(timers[0].cut_retry_pending);
    assert_eq!(incident.run_count().await, 0);
    // The server's six-minute blocker wait has not elapsed.
    let waiting = incident.pass(true, false).await;
    assert!(!waiting.resumed);
    assert_eq!(waiting.remaining, 1);
    assert!(waiting.retry_queued.is_empty());
    incident.resume().await;
    let before_deadline = incident.pass(true, false).await;
    assert!(before_deadline.resumed);
    assert!(before_deadline.retry_queued.is_empty());
    assert_eq!(before_deadline.remaining, 1);
    // The resume is now admitted and the server's deadline has elapsed.
    let (a, b) = tokio::join!(incident.pass(false, true), incident.pass(false, true));
    assert_eq!(a.retry_queued.len() + b.retry_queued.len(), 1);
    assert!(a.skipped.is_empty() && b.skipped.is_empty());
    assert!(!held(&incident.case, message).await);
    let reopened = Store::open(&incident.case.database()).await.unwrap();
    assert!(reopened
        .release_cut_holds(&incident.cut, rule(false, true), &HashSet::new(), 50)
        .await
        .unwrap()
        .retry_queued
        .is_empty());
    assert_eq!(
        intent(&incident.case, message).await,
        (incident.retry().request_key, "queued".into())
    );
    let mut stale = incident.retry();
    stale.request_key = incident.timer.request_key.clone();
    assert_eq!(
        dispatch(&incident.case, &incident.conversation, &stale)
            .await
            .unwrap_err(),
        RuntimeStoreError::Fenced
    );
    let (next_due, claims): (Option<i64>, i64) = sqlx::query_as(
        "SELECT next_due_ms,(SELECT count(*) FROM dormant_timer_claims WHERE namespace=t.namespace)
         FROM dormant_timers t WHERE namespace=?",
    )
    .bind(incident.namespace.to_string())
    .fetch_one(&reopened.pool)
    .await
    .unwrap();
    assert_eq!((next_due, claims), (incident.next_due, 1));
    reopened.close().await;

    incident
        .case
        .finish_turn(&incident.conversation, "finish-resume")
        .await;
    let bound = incident.bind_retry().await;
    let binding = bound
        .ensure_role_bindings(incident.case.owner(), &incident.conversation)
        .await
        .unwrap()
        .deep;
    let claim = bound
        .claim_next(
            incident.case.owner(),
            &incident.conversation,
            &binding.session_id,
            Duration::from_secs(30),
        )
        .await
        .unwrap()
        .unwrap();
    assert_eq!(claim.event_id, incident.timer.input_event_id);
    let admission = bound
        .admit_run(
            &claim,
            &binding.session_id,
            binding.generation,
            "execute-cut-retry",
        )
        .await
        .unwrap();
    let orkestr_v2_application::runtime::DispatchClaimResult::Reserved(reserved) = bound
        .claim_provider_dispatch(&admission, "consume-cut-retry")
        .await
        .unwrap()
    else {
        panic!("new provider reservation")
    };
    assert!(matches!(
        bound.consume_execution(&reserved).await.unwrap(),
        ExecutionConsumption::Dispatch(_)
    ));
    assert_eq!(incident.run_count().await, 1);
}

#[tokio::test]
async fn a_failed_cut_retry_is_settled_and_a_second_cut_does_not_queue_another() {
    let incident = Incident::new().await;
    incident.resume().await;
    assert_eq!(incident.pass(false, true).await.retry_queued.len(), 1);
    let request = incident.retry();
    let window = dispatch(&incident.case, &incident.conversation, &request)
        .await
        .unwrap();
    let (run, _) = incident.case.running_run(&incident.conversation).await;
    incident
        .case
        .stop_turn(&incident.conversation, &release_key(run), Cut::Guarded)
        .await;
    let second_cut = boundary(&incident.case, run).await;
    assert!(held(&incident.case, request.input_message_id.0).await);
    let second = incident
        .case
        .store()
        .release_cut_holds(&second_cut, rule(false, true), &HashSet::new(), 50)
        .await
        .unwrap();
    assert!(second.retry_queued.is_empty());
    assert_eq!(
        second.skipped[0].disposition,
        Some("the timer occurrence already used its cut retry")
    );
    fail_open(
        &incident.case,
        &incident.conversation,
        &window,
        &request.input_event_id,
    )
    .await;
    assert!(incident
        .disposition()
        .await
        .contains("released the occurrence unrun"));
    assert_eq!(
        intent(&incident.case, request.input_message_id.0).await,
        (request.request_key, "withdrawn".into())
    );
    let second = incident
        .case
        .store()
        .release_cut_holds(&second_cut, rule(false, true), &HashSet::new(), 50)
        .await
        .unwrap();
    assert!(second.retry_queued.is_empty());
    assert_eq!(incident.run_count().await, 0);
}

#[tokio::test]
async fn a_stop_pause_or_generation_change_after_recovery_fences_the_retry() {
    for change in ["stop", "timer-pause", "conversation-pause", "generation"] {
        let incident = Incident::new().await;
        incident.resume().await;
        assert_eq!(incident.pass(false, true).await.retry_queued.len(), 1);
        let case = &incident.case;
        let store = case.store();
        match change {
            "stop" => {
                case.stop_turn(
                    &incident.conversation,
                    &Uuid::new_v4().to_string(),
                    Cut::Owner { hold: true },
                )
                .await
            }
            "timer-pause" => {
                store
                    .pause_timer(
                        case.browser(),
                        case.owner(),
                        incident.namespace,
                        Some(now_ms() + 60_000),
                    )
                    .await
                    .unwrap();
            }
            "conversation-pause" => {
                store
                    .pause_conversation_timers(
                        case.browser(),
                        case.owner(),
                        &incident.conversation,
                        Some(now_ms() + 60_000),
                    )
                    .await
                    .unwrap();
            }
            "generation" => {
                store
                    .revoke_durable_timer(
                        case.browser(),
                        case.owner(),
                        incident.namespace,
                        2,
                        "disable-after-cut".into(),
                    )
                    .await
                    .unwrap();
            }
            _ => unreachable!(),
        }
        let retry = incident.retry();
        assert_eq!(
            dispatch(case, &incident.conversation, &retry)
                .await
                .unwrap_err(),
            RuntimeStoreError::Fenced,
            "{change}"
        );
        let withdrawn = store
            .withdraw_queued_execution_window_authenticated(
                case.browser(),
                &incident.conversation,
                &retry.request_key,
                QueuedWindowWithdrawal::InputUnavailable,
            )
            .await
            .unwrap();
        assert_eq!(withdrawn.state, QueuedWindowState::Withdrawn, "{change}");
        assert!(incident.disposition().await.contains("no longer eligible"));
        assert_eq!(incident.run_count().await, 0);
    }
}

#[path = "cut_retry_evidence_tests.rs"]
mod evidence;
